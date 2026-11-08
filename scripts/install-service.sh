#!/usr/bin/env bash
# Make q2screen the printer's screen program, started at boot.
# QIDI's makerbase-client stays installed: it is the fallback if q2screen keeps crashing,
# and scripts/uninstall-service.sh brings it back for good.
# Needs ssh aliases "printer" (mks) and "printer-root" (root by key).
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=${Q2_ROOT_HOST:-printer-root}

./scripts/deploy.sh >/dev/null
scp -q scripts/q2screen.service "$ROOT":/etc/systemd/system/q2screen.service
ssh "$ROOT" '
    pkill -f "[t]ry-on-printer.sh" || true  # [t]: must not match this ssh command itself
    pkill -x q2screen || true
    sleep 1
    systemctl daemon-reload
    systemctl disable makerbase-client
    systemctl enable q2screen
    systemctl restart q2screen
    sleep 3
    echo "q2screen: $(systemctl is-active q2screen) ($(systemctl is-enabled q2screen)), makerbase-client: $(systemctl is-active makerbase-client) ($(systemctl is-enabled makerbase-client))"
    journalctl -u q2screen -n 6 --no-pager -o cat
'
