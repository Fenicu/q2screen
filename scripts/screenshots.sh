#!/bin/sh
# Re-render every screenshot of the README (docs/screenshots) with the demo printer.
# Usage: ./scripts/screenshots.sh   (builds the release binary first)
set -eu
cd "$(dirname "$0")/.."
if [ -z "${Q2_DESKTOP:-}" ]; then cargo build --release --locked --quiet; fi
B=${Q2_DESKTOP:-./target/release/q2screen}
D=${Q2_SHOTS:-docs/screenshots}
mkdir -p "$D"
shot() { name=$1; shift; "$B" "$@" --snapshot "$D/$name.png" >/dev/null; }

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
shot hardware         --mock idle --page 12
shot leveling         --mock idle --page 13
shot corners          --mock idle --page 13 --demo corners
shot service-z        --mock idle --page 13 --confirm cal-service
shot autocal          --mock idle --page 13 --confirm cal-auto
shot runout           --mock runout --demo runout-insert
shot runout-load      --mock runout --demo runout-load
shot klipper-error    --mock shutdown --page 0
shot readonly         --mock printing --view-only
shot confirm          --mock complete --confirm reprint:mini-frames-x12_ABS_3h46m.gcode
shot lock             --mock printing --lock
echo "screenshots in $D"
