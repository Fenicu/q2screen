#!/usr/bin/env bash
# Copy the printer build and the try-out script to the printer (ssh alias "printer").
# Build first with scripts/build-device.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
HOST=${Q2_HOST:-printer}
BIN=target/aarch64-unknown-linux-gnu/release/q2screen

ssh "$HOST" 'mkdir -p ~/q2screen'
scp -q "$BIN" "$HOST":q2screen/q2screen.new
scp -q scripts/try-on-printer.sh "$HOST":q2screen/try-on-printer.sh
ssh "$HOST" 'cd ~/q2screen && mv q2screen.new q2screen && chmod +x q2screen try-on-printer.sh && ls -la'
