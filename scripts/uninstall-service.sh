#!/usr/bin/env bash
# Give the screen back to QIDI's makerbase-client (q2screen stays in ~/q2screen on the printer).
set -euo pipefail
ROOT=${Q2_ROOT_HOST:-printer-root}
ssh "$ROOT" '
    systemctl disable --now q2screen || true
    systemctl enable --now makerbase-client
    echo "makerbase-client: $(systemctl is-active makerbase-client) ($(systemctl is-enabled makerbase-client))"
'
