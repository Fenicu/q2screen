#!/bin/sh
# Runs on the printer, as root:  sudo ~/q2screen/try-on-printer.sh
# Swaps QIDI's screen program for q2screen until you press Ctrl+C (or q2screen exits),
# then always starts QIDI's screen again.
set -u
DIR=$(dirname "$(readlink -f "$0")")

if [ "$(id -u)" != 0 ]; then
    echo "Needs root (display, touchscreen, backlight): sudo $0" >&2
    exit 1
fi

restore() {
    trap - EXIT INT TERM HUP
    echo
    echo "Starting QIDI's screen again..."
    systemctl start makerbase-client
    exit 0
}
# HUP too: a dropped ssh session must also bring QIDI's screen back
trap restore EXIT INT TERM HUP

echo "Stopping QIDI's screen (makerbase-client)..."
systemctl stop makerbase-client
sleep 1

echo "Starting q2screen. Ctrl+C returns QIDI's screen. Log: $DIR/q2screen.log"
# Core 0, like QIDI's client, so Klipper keeps the other cores.
RUST_LOG=${RUST_LOG:-info} taskset -c 0 "$DIR/q2screen" --settings "$DIR/settings.json" "$@" 2>&1 | tee "$DIR/q2screen.log"
