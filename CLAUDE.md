# Project context for Claude

Discord bot (Rust, [serenity](https://github.com/serenity-rs/serenity)) that
watches "results" channels in AoE2 tournament servers, parses match
reports, uploads attachments to GCS, and appends a row to a Google Sheet.

## Code layout

Single binary crate `aoe2-tournament-bot`. Modules:

- [src/parse.rs](src/parse.rs) — regex parsing of result messages. Pure,
  unit-tested (`TEST_MESSAGE1/2/3` cover the supported formats).
- [src/entry.rs](src/entry.rs) — `ResultsEntry` struct + `get_row()` that
  must produce the 14-column row in [this exact, fixed order](src/entry.rs#L34-L49)
  (`Vec<String>`) — existing sheet readers depend on it.
- [src/config.rs](src/config.rs) — figment-loaded TOML config. **Splits
  across two files** (see "Configuration" below). `Tournament` is the
  validated form; `RawTournament` is what TOML deserializes into.
  `validate_id()` checks each tournament's explicit `id` field (kebab-case)
  and turns it into the GCS prefix.
- [src/tournament.rs](src/tournament.rs) — `match_tournament(input)`
  picks which tournament an incoming message belongs to. Walks the config
  list in order; first match wins; warns on overlapping non-catch-all
  matches. **Match criteria**: `guild_id` (if set), `category` (if set,
  exact Discord category-name match), `channel_pattern` (regex). A
  trailing `catch_all = true` entry catches everything else; overlap with
  it does NOT trigger the dup-match warning.
- [src/sheets.rs](src/sheets.rs) — google-sheets4 wrapper. `ensure_tabs()`
  creates missing tabs on startup via `batchUpdate(AddSheetRequest)`.
  `append_row(tab, row)` does the per-message write.
- [src/gcs.rs](src/gcs.rs) — `gcloud-storage` wrapper (the Yoshidan crate;
  note this differs from the `google-cloud-storage` name on crates.io).
  Picked because `cloud-storage` 0.11 doesn't support the ADC auth path
  the deployment uses: a downloaded service-account key via
  `GOOGLE_APPLICATION_CREDENTIALS`. Pin uses `jwt-rust-crypto` to keep the
  build free of aws-lc/cmake.
- [src/handler.rs](src/handler.rs) — serenity `EventHandler`. Handles
  `message_create` + `message_update`. Resolves the channel + category,
  matches a tournament, builds a `ResultsEntry`, parses, looks up player
  display names, downloads attachments and uploads to GCS, appends the
  row. Failures are just `error!`-logged.
- [src/shutdown.rs](src/shutdown.rs) — SIGTERM handling: disconnect from
  Discord, then let the worker finish its queue, within the pod's 30s
  termination grace period.
- [src/main.rs](src/main.rs) — wires it up. `tokio::main`. Takes the
  two config paths as clap args `--config` (env `CONFIG_PATH`, default
  `./config.toml`) and `--tournaments` (env `TOURNAMENTS_PATH`, default
  `./tournaments.toml`). Installs a `tracing-subscriber` registry once, at
  startup, emitting structured JSON to stdout (`fmt::layer().json()`).
  There is no Discord-based alerting in-process anymore — the infra
  layer is expected to tail stdout and alert on `level=ERROR` records.
  Because there's no dependency on config (unlike the old Discord layer,
  which needed the bot token), init happens before `Config::load` and
  stays a single step — no `reload` layer needed.

## Configuration

Two files, merged via figment at startup. **Don't conflate them.**

- **`tournaments.toml`** — **not in this repo**. Holds the
  `[[tournaments]]` list. The live routing is
  `k8s/aoe2-tournament-bot/tournaments.toml` in the `infrastructure` repo,
  turned into a ConfigMap by kustomize's `configMapGenerator` and mounted
  into the pod. Editing it needs no image rebuild. Locally it's a
  gitignored `./tournaments.toml`; the schema is in
  [tournaments.example.toml](tournaments.example.toml).
- **`config.toml`** — gitignored. Holds `[bot]` (Discord token) and
  `[gcp]` (bucket, sheet ID). In production this is
  `ansible-vault`-encrypted in the `infrastructure` repo and applied as a
  Kubernetes Secret. See [config.example.toml](config.example.toml).

Rotating a Discord token = update `config.toml` in the `infrastructure`
repo's vault, `make ansible-apply` there. Adding a tournament = edit
`infrastructure`'s `k8s/aoe2-tournament-bot/tournaments.toml`, commit, push
there (the ConfigMap name carries a content hash, so Flux rolls the pod).

## Sheet columns

Row layout is fixed — don't change without coordinating with existing
sheet readers. Order:

`timestamp, message_link, poster, bracket, p1_id, p1_name, p1_score,
p2_id, p2_name, p2_score, map_draft, civ_draft, replays_link,
message_contents`

`bracket` is the Discord category name (distinguishes brackets *within*
a tournament — that's why category isn't part of the match criteria by
default and is recorded in this column regardless).

## Deployment

- **Runtime**: a single-replica Kubernetes `Deployment` on a self-hosted
  k3s cluster (see the sibling `infrastructure` repo), namespace
  `aoe2-tournament-bot`. Runs with `GOOGLE_APPLICATION_CREDENTIALS`
  pointing at a downloaded key for the existing service account
  `tournament-bot@aoe2-tournaments.iam.gserviceaccount.com`, since bare
  k3s has no equivalent to Cloud Run's keyless attached-SA auth.
- **Scaling**: `replicas: 1`, no HPA. Discord gateway is a single
  persistent WebSocket; autoscaling would fight that.
- **Image source**: on push to `main`, [ci.yml](.github/workflows/ci.yml) builds
  the release binary and [deploy.yml](.github/workflows/deploy.yml) packages
  and pushes it as `ghcr.io/zetatwo/aoe2-tournament-bot:<sha>`. Pushing a `vX.Y.Z` tag retags it as `:vX.Y.Z` and triggers
  `infrastructure`'s `deploy` workflow, which pins
  `k8s/aoe2-tournament-bot/deployment.yaml` to the newest release tag and
  commits. Flux CD (running in the cluster) reconciles that commit — no
  `kubectl`/deploy step run by CI itself.
- **Auth (GitHub → registry / infra repo)**: GHCR push uses the default
  `GITHUB_TOKEN`. The deploy trigger uses a GitHub App
  (`DEPLOY_APP_CLIENT_ID` / `DEPLOY_APP_PRIVATE_KEY` secrets) installed on
  `infrastructure` with Actions: write only — it can't push there.
- **Infra-as-code**: this repo's [terraform/](terraform/) now only
  references the runtime SA and the replay bucket (`data` blocks, nothing
  managed). The actual Kubernetes manifests and secret-provisioning
  Ansible role live in the `infrastructure` repo:
  `k8s/aoe2-tournament-bot/` and `ansible/roles/aoe2_tournament_bot/`.

### Mount paths inside the container (important)

- `/etc/aoe2-tournament-bot/config/tournaments.toml` — ConfigMap volume
  mount (`aoe2-tournament-bot-tournaments`, kustomize-generated). The
  Deployment passes it as `--tournaments` in `args`.
- `/etc/aoe2-tournament-bot/secrets/config.toml` and
  `/etc/aoe2-tournament-bot/secrets/service-account.json` — Kubernetes
  Secret volume mount (`aoe2-tournament-bot-secrets`). Bot finds the config
  via `CONFIG_PATH`.
- Same layout as aoe2-groups: one directory per volume, since a
  directory-level mount replaces whatever is at its path.

### Secret bootstrapping

`config.toml` and the SA key are `ansible-vault`-encrypted files in
`infrastructure`'s `ansible/roles/aoe2_tournament_bot/files/`. That role's
tasks read them via `lookup('file', ...)` (which transparently decrypts
vault content) straight into a `kubernetes.core.k8s` Secret definition —
nothing is ever written to disk on the node. The role also ensures the
`aoe2-tournament-bot` namespace exists, idempotently, since Flux creating
the same namespace from `k8s/aoe2-tournament-bot/namespace.yaml` isn't
guaranteed to run first.

## CI conventions

- `ci.yml` is read-only and uses no deploy credentials; only `deploy.yml`
  and `release.yml` may write.
- `test` job (`cargo test`) **blocks** the `deploy` job.
- `lint` job (`cargo fmt --check` + `cargo clippy -- -D warnings`) runs
  in parallel and **does NOT block** deploy. Intentional: fmt/clippy
  drift shouldn't keep a fix from shipping.

## Common gotchas

- Neither config file needs an image rebuild. A `tournaments.toml` change
  rolls the pod by itself (hashed ConfigMap name); a `config.toml` change
  (vault file in `infrastructure`, `make ansible-apply`) only updates the
  Secret, so the pod needs a restart to pick it up.
- `tournaments.toml` entries' `name` is the Sheet tab name (created on
  startup if missing); `id` is the explicit, separately-set GCS prefix
  (`id = "sf-2026"` → GCS prefix `sf-2026/`).
- The runtime service account needs **Editor** access on the spreadsheet
  (not just Viewer) for `values_append` + `batchUpdate` to work.
- Alerting is out-of-process: the bot only writes structured JSON logs to
  stdout ([src/main.rs](src/main.rs)). There is no in-app Discord DM path
  anymore — whatever watches the pod's logs (e.g. a log-based alert rule
  in `infrastructure`) owns notifying humans on `level=ERROR`.
