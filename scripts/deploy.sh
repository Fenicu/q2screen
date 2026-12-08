#!/usr/bin/env bash
# Copy the printer build and the try-out script to the printer (ssh alias "printer").
# Build first with scripts/build-device.sh, or point Q2_BIN at a binary from the releases page.
set -euo pipefail
Q2_BIN=${Q2_BIN:+$(realpath "$Q2_BIN")}
cd "$(dirname "$0")/.."
HOST=${Q2_HOST:-printer}
BIN=${Q2_BIN:-target/aarch64-unknown-linux-gnu/release/q2screen}
[ -f "$BIN" ] || { echo "no $BIN: run scripts/build-device.sh or set Q2_BIN" >&2; exit 1; }

ssh "$HOST" 'mkdir -p ~/q2screen'
scp -q "$BIN" "$HOST":q2screen/q2screen.new
scp -q scripts/try-on-printer.sh "$HOST":q2screen/try-on-printer.sh
ssh "$HOST" 'cd ~/q2screen && mv q2screen.new q2screen && chmod +x q2screen try-on-printer.sh && ls -la'
