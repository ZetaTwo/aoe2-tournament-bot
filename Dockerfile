# The runtime image only: the binary is built outside it (by CI, or `just image` locally). The build
# context is a directory holding `aoe2-tournament-bot`, built on a glibc no newer than this image's
# (Debian trixie: 2.41).
FROM docker.io/library/debian:trixie-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# --chmod: a binary passed through a CI artifact loses its execute bit.
COPY --chmod=755 aoe2-tournament-bot /usr/local/bin/aoe2-tournament-bot

WORKDIR /app
# tournaments.toml and config.toml are provided at runtime — locally as bind
# mounts, in production via a ConfigMap and a Secret volume mount.
# --tournaments and --config (or TOURNAMENTS_PATH and CONFIG_PATH) point at the
# mounted locations; for local runs the defaults ./tournaments.toml and
# ./config.toml work.
ENV RUST_LOG=info
# ENTRYPOINT, not CMD, so arguments (e.g. a Kubernetes `args:`) are passed
# to the binary instead of replacing it.
ENTRYPOINT ["/usr/local/bin/aoe2-tournament-bot"]
