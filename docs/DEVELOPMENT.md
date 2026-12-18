# Разработка

[Главная](../README.md) · [Готовая сборка для Q2](INSTALL.md)

Для разработки под Linux нужны Rust 1.92+ и Cargo. Зависимости зафиксированы в Cargo.lock. Приложение использует Unix-сокеты, DRM/KMS и evdev. Для запуска демо доступ к принтеру не нужен.

## Демо на ПК

```bash
cargo run --locked -- --mock printing
cargo run --locked -- --mock idle --page 1 --snapshot files.png
cargo run --locked -- --help
```

Страницы 12 и 13 показывают нагрузку и выравнивание. Для схемы результатов используйте `--mock idle --page 13 --demo corners`. Другие сценарии — `paused`, `runout`, `complete`, `shutdown`, `offline`. В демо без `--settings` параметры хранятся до закрытия окна. Для просмотра живого принтера с ПК подставьте его IP.

```bash
cargo run --locked -- --moonraker ws://192.168.1.50:7125/websocket --view-only
```

Для удалённого Moonraker управление по умолчанию отключено. Флаг `--allow-control` разрешает его явно. Флаг `--view-only` имеет приоритет. Переменная `Q2SCREEN_MOONRAKER` задаёт URL для приложения, а установщик проверяет штатный локальный Moonraker на порту 7125. Доступ к сети устройства требует wpa_supplicant.

## Проверки

```bash
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
./tests/screenshots.sh
./scripts/screenshots.sh
```

Для временных кадров без изменения файлов в Git задайте `Q2_SHOTS=/tmp/q2shots`. Для уже собранного бинарника укажите `Q2_DESKTOP=target/debug/q2screen`. Рендерер работает без графической сессии. В тестах используются локальный WebSocket, подставной HTTP-сервер и Slint без окна.

## Сборка для принтера

```bash
./scripts/build-device.sh
./tests/installer.sh
./scripts/package.sh
```

Нужен Docker. Первая команда создаёт образ Debian 11 и собирает `target/aarch64-unknown-linux-gnu/release/q2screen` с программным рендерером. Вторая запускает изолированную проверку установки в этом образе с имитацией systemd, Moonraker и оборудования. Третья пересобирает программу и помещает комплект, отдельный бинарник и их SHA-256 в `target/release-v0.6.0/`. Для повторной сборки с уже скачанными зависимостями можно добавить `--offline`.

Установщик из корня репозитория берёт бинарник из target. Для своего файла задайте `Q2_BIN`. При интеграционных проверках `Q2_YES=1` пропускает интерактивный вопрос о простое. Проверка состояния печати на устройстве остаётся включённой.

## Где искать код

| Участок | Файлы |
|---|---|
| Запуск и параметры | `src/main.rs`, `src/settings.rs` |
| Сеанс Moonraker, ответы и изображения | `src/moonraker.rs`, `src/moonraker/` |
| Команды и правила отправки | `src/link.rs` |
| Обработчики интерфейса и карточки моделей | `src/bridge.rs`, `src/bridge/files.rs` |
| Смена прутка, пауза, очистка и сушка | `src/change.rs`, `src/runout.rs`, `src/nozzle.rs`, `src/dryer.rs` |
| Экран, касания, блокировка | `src/display.rs`, `src/touch.rs`, `src/lock.rs` |
| Страницы и компоненты | `ui/*.slint` |

Проект рассчитан на штатные макросы `M603`, `M604`, `CLEAR_NOZZLE`, `MOVE_TO_TRASH`, `G29`, управление камерой через `M141`, датчик `filament_switch_sensor`, пин `caselight` и вентиляторы `cooling_fan`, `auxiliary_cooling_fan`, `chamber_circulation_fan`. Проверка установки не проверяет поведение этих макросов.
