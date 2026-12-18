#!/usr/bin/env bash
# Run only in a disposable container. Simulate systemd / hardware, run the actual installer.
set -euo pipefail
cd "$(dirname "$0")/.."
docker run --rm -i --network none -v "$PWD:/src:ro" -w /src q2screen-cross:bullseye bash -eu <<'INNER'
mkdir -p /dev/dri /dev/input/by-path /etc/systemd/system /run/systemd/system /tmp/stubs /tmp/old
touch /dev/dri/card0 /dev/input/by-path/i2c-test-event /tmp/makerbase-client /tmp/moonraker
echo '{"brightness":60}' >/tmp/old/settings.json
export PATH=/tmp/stubs:$PATH Q2_BIN=/tmp/testbin Q2_YES=1
printf '#!/bin/sh\necho aarch64\n' >/tmp/stubs/uname
printf '#!/bin/sh\necho q2screen 0.6.0\n' >"$Q2_BIN"
printf '#!/bin/sh\nexit 0\n' >/tmp/stubs/sleep
cat >/tmp/stubs/systemctl <<'STUB'
#!/usr/bin/env bash
set -eu
name=${!#}
name=${name%.service}
case "$1" in
    cat|daemon-reload|reset-failed) ;;
    show) if [[ $3 == Result ]]; then echo timeout; else echo 'ExecStart=foo --settings /tmp/old/settings.json ;'; fi;;
    is-enabled) echo enabled;;
    is-active) [[ -f /tmp/$name ]];;
    disable|stop) rm -f "/tmp/$name";;
    enable|start|restart)
        if [[ $name == q2screen-preview ]]; then
            grep -q -- '--view-only' /run/systemd/system/q2screen-preview.service
            rm -f /tmp/makerbase-client
        elif [[ $name == q2screen && $1 == restart ]]; then
            rm -f /tmp/makerbase-client
            [[ ! -e /tmp/broken ]] || exit 1
            touch "/tmp/$name"
        elif [[ $name == makerbase-client ]]; then touch /tmp/makerbase-client; fi;;
    *) echo "Unexpected: $*" >&2; exit 1;;
esac
STUB
chmod +x /tmp/stubs/*
# Use the actual HTTP readiness check against a local stub.
python3 - <<'PY' &
import http.server,os
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        state=b'printing' if os.path.exists('/tmp/printing') else b'standby'
        motion=b'Printing' if os.path.exists('/tmp/moving') else b'Ready'
        self.wfile.write(b'{"result":{"status":{"idle_timeout":{"state":"'+motion+b'"},"webhooks":{"state":"ready"},"print_stats":{"state":"'+state+b'"}}}}')
server=http.server.HTTPServer(('127.0.0.1',7125),Handler)
open('/tmp/listening','w').close()
server.serve_forever()
PY
for i in {1..50}; do [[ -f /tmp/listening ]] && break; /bin/sleep .1; done
./q2screen.sh status --local
./q2screen.sh check --local
touch /tmp/printing
if ./q2screen.sh install --local; then exit 1; fi
[[ -e /tmp/makerbase-client && ! -e /opt/q2screen/q2screen ]]
rm /tmp/printing
touch /tmp/moving
if ./q2screen.sh install --local; then exit 1; fi
rm /tmp/moving
./q2screen.sh try --local
[[ -e /tmp/makerbase-client && ! -e /run/systemd/system/q2screen-preview.service ]]
./q2screen.sh install --local
cmp /tmp/old/settings.json /var/lib/q2screen/settings.json
echo '{"brightness":80}' >/var/lib/q2screen/settings.json
./q2screen.sh install --local
grep -q 80 /var/lib/q2screen/settings.json
[[ -e /tmp/q2screen && ! -e /tmp/makerbase-client ]]
./q2screen.sh restore --local
[[ ! -e /tmp/q2screen && -e /tmp/makerbase-client ]]
touch /tmp/broken
if ./q2screen.sh install --local; then exit 1; fi
[[ ! -e /tmp/q2screen && -e /tmp/makerbase-client ]]
echo 'Installer scenarios passed'
INNER
