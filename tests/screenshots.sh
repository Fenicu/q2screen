#!/usr/bin/env bash
# Verify layering and dimensions using the same software renderer as the printer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${Q2_DESKTOP:-} ]]; then
    cargo build --locked
    export Q2_DESKTOP=target/debug/q2screen
fi
Q2_SHOTS=$(mktemp -d)
export Q2_SHOTS
trap 'rm -rf "$Q2_SHOTS"' EXIT
scripts/screenshots.sh
python3 - "$Q2_SHOTS" <<'PY'
from pathlib import Path
import struct,sys
shots=list(Path(sys.argv[1]).glob('*.png'))
assert len(shots)>=30
for shot in shots:
    header=shot.read_bytes()[:24]
    assert header[:8]==b'\x89PNG\r\n\x1a\n' and struct.unpack('>II',header[16:])==(480,272),shot
PY
shot() { "$Q2_DESKTOP" --mock printing --lock --snapshot "$Q2_SHOTS/$1.png" "${@:2}"; }
# Render the reference adjacent to the other frames so the clock is the same.
for kind in temperature password cancel; do
    shot reference
    case $kind in
        temperature) shot "$kind" --temp nozzle;;
        password) shot "$kind" --wifi Mock;;
        cancel) shot "$kind" --confirm cancel;;
    esac
    cmp -s "$Q2_SHOTS/reference.png" "$Q2_SHOTS/$kind.png" || {
        shot reference
        cmp "$Q2_SHOTS/reference.png" "$Q2_SHOTS/$kind.png"
    }
done
shot emergency --confirm estop
if cmp -s "$Q2_SHOTS/reference.png" "$Q2_SHOTS/emergency.png"; then
    echo 'Emergency confirmation is hidden' >&2
    exit 1
fi
echo 'Screenshots, PIN overlay and emergency confirmation passed'
