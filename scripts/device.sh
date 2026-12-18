#!/usr/bin/env bash
# Printer-side helper. Run via q2screen.sh, including for a local installation.
set -euo pipefail
cd "$(dirname "$0")"
action=${1:?}
fail() { echo "$*" >&2; exit 1; }
[[ $(id -u) == 0 ]] || fail 'Нужны права root или sudo.'
status() {
    for name in makerbase-client q2screen q2screen-preview; do
        printf '%s  %s  %s\n' "$name" "$(systemctl is-active "$name" || :)" "$(systemctl is-enabled "$name" 2>/dev/null || :)"
    done
}
if [[ $action == status ]]; then status; exit; fi
systemctl cat makerbase-client.service >/dev/null || fail 'Штатная служба makerbase-client не найдена.'
restore() {
    systemctl stop q2screen-preview.service 2>/dev/null || :
    if systemctl cat q2screen.service >/dev/null 2>&1; then systemctl disable --now q2screen.service || return 1; fi
    systemctl enable --now makerbase-client.service && systemctl is-active --quiet makerbase-client.service
}
if [[ $action == restore ]]; then restore; status; exit; fi
[[ $(uname -m) == aarch64 ]] || fail 'Нужна архитектура aarch64.'
for cmd in taskset flock python3; do command -v "$cmd" >/dev/null || fail "Нет $cmd"; done
[[ -e /dev/dri/card0 ]] || fail 'Нет дисплея DRM /dev/dri/card0.'
compgen -G '/dev/input/by-path/*i2c*-event' >/dev/null || grep -q '^Q2SCREEN_TOUCH=' /etc/default/q2screen 2>/dev/null || fail 'Тачскрин не найден. Проверьте /dev/input/by-path.'
systemctl is-active --quiet moonraker || fail 'Moonraker не запущен.'
echo '✓ aarch64, дисплей, тачскрин, службы QIDI и Moonraker'
status

[[ $action == try || $action == install || $action == check ]] || fail 'Неизвестное действие.'
exec 9>/run/q2screen-setup.lock
flock -n 9 || fail 'Уже идёт установка или пробный запуск.'
systemctl is-active --quiet q2screen-preview && fail 'Дождитесь завершения пробного запуска.'
# Check before touching either screen service. This release targets stock local Moonraker.
python3 - <<'PY'
import json, urllib.request
try:
    with urllib.request.urlopen("http://127.0.0.1:7125/printer/objects/query?print_stats&webhooks&idle_timeout&bed_screws&extruder=target&heater_bed=target&heater_generic%20chamber=target",timeout=5) as r:
        state=json.load(r)["result"]["status"]
    if state["webhooks"]["state"] != "ready" or state["print_stats"]["state"] not in ("standby","complete","cancelled","error"):
        raise ValueError("Принтер занят или Klipper не готов")
    if state["idle_timeout"]["state"] not in ("Idle", "Ready") or state.get("bed_screws",{}).get("is_active"):
        raise ValueError("Идёт движение или регулировка стола")
    if any(state.get(name,{}).get("target",0) for name in ("extruder","heater_bed","heater_generic chamber")):
        raise ValueError("Сначала отключите нагрев и завершите сушку")
except Exception as e:
    raise SystemExit(f"Проверка Moonraker не пройдена: {e}")
PY
echo '✓ Klipper готов, печать не запущена'
if [[ $action == check ]]; then exit; fi
chmod +x ./q2screen
./q2screen --version || fail 'Бинарник не запускается. Проверьте версию прошивки и архитектуру.'
if [[ $action == try ]]; then
    systemctl is-active --quiet makerbase-client || fail 'Для пробы нужен работающий штатный экран. Сначала выполните restore.'
    echo 'Пробный запуск на 3 минуты. Ctrl+C завершает пробу. Автозапуск не меняется.'
    preview=/run/q2screen-preview
    service=/run/systemd/system/q2screen-preview.service
    install -d -m 700 "$preview"
    install -m 755 q2screen "$preview/q2screen"
    install -m 644 q2screen-preview.service "$service"
    finish_preview() {
        trap - EXIT INT TERM HUP
        systemctl stop q2screen-preview || :
        systemctl start makerbase-client
        rm -f "$service" "$preview/q2screen" "$preview/settings.json"
        systemctl daemon-reload
        echo 'Штатный экран QIDI запущен.'
    }
    trap finish_preview EXIT
    trap 'exit 130' INT TERM HUP
    systemctl daemon-reload
    systemctl reset-failed q2screen-preview 2>/dev/null || :
    systemctl start q2screen-preview
    while systemctl is-active --quiet q2screen-preview; do sleep 1; done
    result=$(systemctl show -p Result --value q2screen-preview)
    case $result in success|timeout) ;; *) fail "Ошибка пробы: $result. См. journalctl -u q2screen-preview";; esac
    exit
fi
app=/opt/q2screen
state=/var/lib/q2screen
unit=/etc/systemd/system/q2screen.service
install -d -m 755 "$app"
install -d -m 700 "$state"
# The previous service specifies its own settings path. Preserve it when upgrading.
old=$(systemctl show -p ExecStart --value q2screen.service 2>/dev/null | sed -n 's/.*--settings \([^ ;]*\).*/\1/p' || :)
if [[ ! -e $state/settings.json && -n $old && -f $old ]]; then
    install -m 600 "$old" "$state/settings.json"
fi
install -m 755 q2screen "$app/q2screen.new"
install -m 644 q2screen.service "$unit.new"
rollback() {
    trap - EXIT INT TERM HUP
    echo 'Не удалось запустить q2screen. Возвращаю экран QIDI.' >&2
    restore || echo 'Проверьте systemctl status makerbase-client' >&2
    exit 1
}
trap rollback EXIT INT TERM HUP
mv -f "$app/q2screen.new" "$app/q2screen"
mv -f "$unit.new" "$unit"
systemctl daemon-reload
systemctl reset-failed q2screen 2>/dev/null || :
systemctl enable q2screen
systemctl restart q2screen
sleep 5
systemctl is-active --quiet q2screen
systemctl disable makerbase-client
trap - EXIT INT TERM HUP
echo '✓ q2screen установлен. Настройки в /var/lib/q2screen/settings.json'
status
