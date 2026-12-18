#!/usr/bin/env bash
# Run from the unpacked release on a computer with OpenSSH, or locally on the Q2.
set -euo pipefail
base=$(cd "$(dirname "$0")" && pwd)
usage() {
    cat <<'HELP'
q2screen 0.5.0 • QIDI Q2
  ./q2screen.sh                         интерактивное меню
  ./q2screen.sh check   mks@192.168.1.50  проверить принтер
  ./q2screen.sh try     mks@192.168.1.50  попробовать на 3 минуты
  ./q2screen.sh install mks@192.168.1.50  установить или обновить
  ./q2screen.sh status  mks@192.168.1.50  состояние служб
  ./q2screen.sh restore mks@192.168.1.50  вернуть экран QIDI
Вместо адреса можно указать SSH-псевдоним или --local на принтере.
Q2_HOST задаёт адрес, Q2_PORT — порт SSH, Q2_BIN — свой бинарник.
HELP
}
action=${1:-}
host=${2:-${Q2_HOST:-}}
if [[ -z $action ]]; then
    usage
    printf '\n1 Проверить   2 Попробовать   3 Установить   4 Состояние   5 Вернуть QIDI\n'
    read -rp 'Номер действия: ' choice
    case $choice in 1) action=check;; 2) action=try;; 3) action=install;; 4) action=status;; 5) action=restore;; *) exit 1;; esac
fi
case $action in
    help|-h|--help) usage; exit 0;;
    check|try|install|status|restore) ;;
    *) usage >&2; exit 2;;
esac
[[ -n $host ]] || read -rp 'SSH-адрес принтера (например mks@192.168.1.50): ' host
if [[ $host != --local && ! $host =~ ^[a-zA-Z0-9_][a-zA-Z0-9_.@-]*$ ]]; then
    echo 'Укажите пользователя и адрес либо SSH-псевдоним.' >&2; exit 2
fi
if [[ $action == try || $action == install || $action == restore ]]; then
    echo "Устройство: $host. Действие: $action. Дождитесь окончания печати, сушки и калибровки."
    if [[ ${Q2_YES:-} != 1 ]]; then
        read -rp 'Принтер свободен? [y/N] ' ok
        case $ok in y|Y|д|Д) ;; *) echo 'Отменено'; exit 1;; esac
    fi
fi
args=(-o ConnectTimeout=10 -o ServerAliveInterval=10 -o ServerAliveCountMax=3)
if [[ -n ${Q2_PORT:-} ]]; then
    [[ $Q2_PORT =~ ^[0-9]+$ ]] || { echo 'Неверный порт SSH' >&2; exit 2; }
    args+=(-p "$Q2_PORT")
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$base/scripts/device.sh" "$base/scripts/q2screen.service" "$base/scripts/q2screen-preview.service" "$work/"
if [[ $action == install || $action == try ]]; then
    bin=${Q2_BIN:-"$base/q2screen"}
    if [[ -z ${Q2_BIN:-} && ! -f $bin ]]; then bin="$base/target/aarch64-unknown-linux-gnu/release/q2screen"; fi
    [[ -f $bin ]] || { echo 'Нет бинарника. Распакуйте архив релиза или запустите scripts/build-device.sh.' >&2; exit 1; }
    cp "$bin" "$work/q2screen"
    if [[ -z ${Q2_BIN:-} && -f $base/SHA256SUMS ]]; then
        if command -v sha256sum >/dev/null; then (cd "$base" && sha256sum -c SHA256SUMS)
        else (cd "$base" && shasum -a 256 -c SHA256SUMS); fi
    fi
fi
if [[ $host == --local ]]; then
    if [[ $(id -u) == 0 ]]; then bash "$work/device.sh" "$action"
    else sudo bash "$work/device.sh" "$action"; fi
else
    command -v ssh >/dev/null || { echo 'Установите клиент OpenSSH.' >&2; exit 1; }
    # The first connection transfers files. The second allocates a terminal for sudo.
    remote=$(tar -C "$work" -cf - . | ssh "${args[@]}" "$host" 'set -e; dir=$(mktemp -d /tmp/q2screen.XXXXXXXX); tar -xf - -C "$dir"; echo "$dir"')
    [[ $remote =~ ^/tmp/q2screen\.[a-zA-Z0-9]+$ ]] || { echo 'Не удалось подготовить каталог на принтере.' >&2; exit 1; }
    ssh -t "${args[@]}" "$host" "cd '$remote' || exit 1; trap 'rm -rf -- $remote' EXIT; if [ \$(id -u) = 0 ]; then bash ./device.sh $action; else sudo bash ./device.sh $action; fi"
fi
