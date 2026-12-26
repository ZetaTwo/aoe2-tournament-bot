//! Clean exit on SIGTERM, which Kubernetes sends before it kills the pod.
//!
//! First disconnect from Discord, so no new messages arrive, then let the
//! background worker finish the jobs it already has. The bot is PID 1 in its
//! container, where Linux ignores SIGTERM unless the process handles it.

use std::time::Duration;

use anyhow::Result;
use serenity::Client;
use tokio::{
    signal::unix::Signal,
    sync::mpsc::UnboundedReceiver,
    task::JoinHandle,
    time::{error::Elapsed, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

/// How long the worker may take to finish its jobs. Disconnecting takes up to
/// 5s more, and together they must fit in the pod's 30s termination grace
/// period.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(20);

/// After disconnecting, how long the queue must stay empty to count as done.
/// Covers a message handler that is still looking up its channel, and
/// serenity keeping the handler (so its sender) alive if SIGTERM comes while
/// it is connecting.
const QUEUE_IDLE: Duration = Duration::from_secs(2);

/// Runs the Discord client until it fails or SIGTERM arrives, then
/// disconnects.
pub async fn run_client(client: &mut Client, sigterm: &mut Signal) -> Result<()> {
    let shard_manager = client.shard_manager.clone();
    tokio::select! {
        result = client.start() => Ok(result?),
        _ = sigterm.recv() => {
            info!("Received SIGTERM, disconnecting from Discord");
            shard_manager.shutdown_all().await;
            Ok(())
        }
    }
}

/// Tells the worker that no new jobs are coming, and waits for it to finish.
pub async fn drain_worker(worker: JoinHandle<()>, disconnected: &CancellationToken) {
    disconnected.cancel();
    match timeout(DRAIN_TIMEOUT, worker).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => error!("background worker failed: {e}"),
        Err(Elapsed { .. }) => {
            error!("background worker did not finish within {DRAIN_TIMEOUT:?}; results may be lost")
        }
    }
}

/// The next job, or `None` when there are no more: every sender is gone, or
/// the bot has disconnected and the queue stays empty.
pub async fn next_job<T>(
    jobs: &mut UnboundedReceiver<T>,
    disconnected: &CancellationToken,
) -> Option<T> {
    tokio::select! {
        biased;
        job = jobs.recv() => return job,
        () = disconnected.cancelled() => {}
    }
    timeout(QUEUE_IDLE, jobs.recv()).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use tokio::{sync::mpsc, time::sleep};

    use super::*;

    async fn collect(
        mut jobs: UnboundedReceiver<u32>,
        disconnected: CancellationToken,
    ) -> Vec<u32> {
        let mut seen = Vec::new();
        while let Some(job) = next_job(&mut jobs, &disconnected).await {
            seen.push(job);
        }
        seen
    }

    #[tokio::test(start_paused = true)]
    async fn queued_jobs_are_finished_after_disconnect() {
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(1).unwrap();
        tx.send(2).unwrap();
        let disconnected = CancellationToken::new();
        disconnected.cancel();

        // `tx` stays alive, as when serenity holds on to the handler.
        assert_eq!(collect(rx, disconnected).await, [1, 2]);
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn job_from_a_handler_still_running_at_disconnect_is_finished() {
        let (tx, rx) = mpsc::unbounded_channel();
        let disconnected = CancellationToken::new();
        disconnected.cancel();
        tokio::spawn(async move {
            sleep(QUEUE_IDLE / 2).await;
            tx.send(1).unwrap();
        });

        assert_eq!(collect(rx, disconnected).await, [1]);
    }

    #[tokio::test(start_paused = true)]
    async fn idle_queue_stays_open_while_connected() {
        let (tx, rx) = mpsc::unbounded_channel();
        let worker = tokio::spawn(collect(rx, CancellationToken::new()));

        sleep(QUEUE_IDLE * 100).await;
        assert!(!worker.is_finished());

        tx.send(1).unwrap();
        drop(tx);
        assert_eq!(worker.await.unwrap(), [1]);
    }

    #[tokio::test(start_paused = true)]
    async fn drain_gives_up_on_a_stuck_worker() {
        let worker = tokio::spawn(std::future::pending());
        let start = tokio::time::Instant::now();

        drain_worker(worker, &CancellationToken::new()).await;

        assert_eq!(start.elapsed(), DRAIN_TIMEOUT);
    }
}
