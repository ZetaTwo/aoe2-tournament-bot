# List available recipes
default:
    @just --list

# List outdated dependencies: crates, npm packages, then images, actions and toolchain pins (--all: list current ones too). Needs cargo-outdated.
outdated *args:
    -cargo outdated --root-deps-only
    python3 scripts/outdated.py {{ args }}

# Build the image locally, as CI does: a release binary copied into the runtime image.
image tag="aoe2-tournament-bot:local":
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --release --locked
    context="$(mktemp -d)"
    trap 'rm -r "$context"' EXIT
    cp target/release/aoe2-tournament-bot "$context/"
    docker build --file Dockerfile --tag "{{ tag }}" "$context"
    docker run --rm "{{ tag }}" --help > /dev/null

# Run the local image with ./config.toml, ./tournaments.toml and ./service-account.json. Connects to Discord.
run-image tag="aoe2-tournament-bot:local":
    docker run --rm -it --user 0 \
        -v "$PWD/config.toml:/app/config.toml:ro" \
        -v "$PWD/tournaments.toml:/app/tournaments.toml:ro" \
        -v "$PWD/service-account.json:/app/service-account.json:ro" \
        -e GOOGLE_APPLICATION_CREDENTIALS=/app/service-account.json \
        "{{ tag }}"
