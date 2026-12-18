#!/usr/bin/env bash
# Build q2screen for the QIDI Q2 (aarch64, Debian 11) inside Docker.
# Result: target/aarch64-unknown-linux-gnu/release/q2screen
set -euo pipefail
cd "$(dirname "$0")/.."

IMAGE=q2screen-cross:bullseye
docker build -q -t "$IMAGE" -f docker/Dockerfile.aarch64 docker >/dev/null

docker run --rm \
  --user "$(id -u):$(id -g)" \
  -v "$PWD:/work" -w /work \
  -e CARGO_HOME=/work/.cargo-docker \
  "$IMAGE" \
  cargo build --locked --release --target aarch64-unknown-linux-gnu --no-default-features --features device "$@"

ls -la target/aarch64-unknown-linux-gnu/release/q2screen
