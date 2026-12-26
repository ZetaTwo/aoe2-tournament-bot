use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use clap::Parser;
use serenity::{all::GatewayIntents, Client};
use tokio::signal::unix::{signal, SignalKind};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::{fmt, prelude::*, registry, EnvFilter};

mod config;
mod diag;
mod entry;
mod gcs;
mod handler;
mod parse;
mod retry;
mod sheets;
mod shutdown;
mod tournament;
mod worker;

use crate::{config::Config, gcs::GcsClient, handler::Handler, sheets::SheetsClient};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Secrets and per-environment settings ([bot], [gcp]).
    #[arg(long, env = "CONFIG_PATH", default_value = "config.toml")]
    config: PathBuf,
    /// Tournament-to-channel routing ([[tournaments]]).
    #[arg(long, env = "TOURNAMENTS_PATH", default_value = "tournaments.toml")]
    tournaments: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    // rustls 0.23 has both `ring` and `aws-lc-rs` compiled in (pulled by
    // google-sheets4 and reqwest respectively), so it can't auto-select a
    // process-level CryptoProvider. Pin it before any TLS handshake.
    // Deprecated only for lacking post-quantum key exchange.
    #[expect(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    provider
        .install_default()
        .expect("install rustls ring CryptoProvider");

    // Structured JSON logs to stdout; infra tails and alerts on these.
    registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with(fmt::layer().json().flatten_event(true))
        .init();

    // Before the slow startup steps, so a SIGTERM during them isn't lost.
    let mut sigterm = signal(SignalKind::terminate()).context("installing SIGTERM handler")?;

    info!(
        "Loading config from {} and tournaments from {}",
        args.config.display(),
        args.tournaments.display()
    );
    let config = Arc::new(Config::load(&args.config, &args.tournaments)?);

    info!("Replays will be saved to bucket \"{}\"", config.gcp.bucket);

    let sheets = Arc::new(
        SheetsClient::new(config.gcp.sheet_id.clone())
            .await
            .context("constructing Sheets client")?,
    );
    let configured_tabs: Vec<&str> = config
        .tournaments
        .iter()
        .map(|t| t.sheet_tab.as_str())
        .collect();
    sheets
        .ensure_tabs(&configured_tabs)
        .await
        .context("ensuring tournament tabs exist")?;
    info!(
        "Results sheet set up; {} tournament tab(s) verified",
        configured_tabs.len()
    );

    let gcs = Arc::new(
        GcsClient::new(config.gcp.bucket.clone())
            .await
            .context("constructing GCS client")?,
    );

    let (job_tx, job_rx) = tokio::sync::mpsc::unbounded_channel();
    let disconnected = CancellationToken::new();
    let worker = tokio::spawn(worker::run(job_rx, sheets, gcs, disconnected.clone()));

    let token = config.bot.discord_token.clone();
    let intents = GatewayIntents::GUILD_MESSAGES | GatewayIntents::MESSAGE_CONTENT;
    let handler = Handler {
        config: config.clone(),
        job_tx,
    };
    let mut client = Client::builder(token, intents)
        .event_handler(handler)
        .await
        .context("building Discord client")?;

    info!("Connecting to Discord...");
    let result = shutdown::run_client(&mut client, &mut sigterm).await;
    // The handler holds the job queue's sender.
    drop(client);
    shutdown::drain_worker(worker, &disconnected).await;
    if let Err(e) = result {
        warn!("Discord client exited with error: {e:#}");
        return Err(e);
    }
    info!("Shutting down...");
    Ok(())
}
