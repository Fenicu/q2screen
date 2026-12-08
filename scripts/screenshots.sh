#!/bin/sh
# Re-render every screenshot of the README (docs/screenshots) with the demo printer.
# Usage: ./scripts/screenshots.sh   (builds the release binary first)
set -e
cd "$(dirname "$0")/.."
cargo build --release --quiet
B=./target/release/q2screen
D=docs/screenshots
shot() { name=$1; shift; "$B" "$@" --snapshot "$D/$name.png" >/dev/null 2>&1 || echo "failed: $name"; }

shot status-idle      --mock idle --page 0
shot status-printing  --mock printing --page 0
shot status-complete  --mock complete --page 0
shot status-drying    --mock idle --page 0 --dry
shot print-prep       --mock printing --demo prep
shot temperature      --mock printing --page 0 --temp nozzle
shot preview          --mock printing --preview
shot files            --mock idle --page 1
shot file-details     --mock idle --page 1 --select cover-A_switch-1u_keystone-1u_ABS_11h0m.gcode
shot filament         --mock idle --page 2
shot change-setup     --mock idle --page 2 --change setup
shot change-insert    --mock idle --page 2 --change insert
shot nozzle-clean     --mock idle --demo nozzle
shot motion           --mock idle --page 3
shot busy             --mock idle --page 3 --demo busy
shot fans             --mock printing --page 4
shot network          --mock idle --net mock --page 5
shot wifi-password    --mock idle --net mock --page 5 --wifi Keenetic-5G
shot system           --mock idle --page 6
shot objects          --mock printing --page 7
shot tune             --mock printing --page 8
shot dryer            --mock idle --page 9 --dry
shot calibration      --mock idle --page 10
shot calibration-run  --mock idle --demo cal-mesh
shot stats            --mock idle --page 11
shot runout           --mock runout --demo runout-insert
shot runout-load      --mock runout --demo runout-load
shot klipper-error    --mock shutdown --page 0
shot lock             --mock printing --lock
echo "screenshots in $D"
