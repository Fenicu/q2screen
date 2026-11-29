# q2screen

Свой интерфейс сенсорного экрана для 3D-принтера **QIDI Q2** вместо закрытой программы QIDI (`makerbase-client`).
Написан на Rust и [Slint](https://slint.dev), с Klipper общается через Moonraker и рисует всё программно
(у RK3308 в принтере нет GPU).

> Неофициальный проект, с QIDI никак не связан. Пользуйтесь на свой страх и риск. Штатная программа QIDI
> остаётся на принтере, и вернуть её можно одной командой (см. [Установка](#установка)).

![Печать](docs/screenshots/status-printing.png)

## Скриншоты

Все кадры сняты в демо-режиме (`--snapshot`), тем же программным рендерером, что работает на принтере, в родном
разрешении экрана 480×272.

| | |
|---|---|
| ![](docs/screenshots/status-idle.png)<br>В простое: последняя печать из истории | ![](docs/screenshots/status-complete.png)<br>Печать завершена |
| ![](docs/screenshots/preview.png)<br>Модель во весь экран (нажатие на миниатюру) | ![](docs/screenshots/status-drying.png)<br>Идёт сушка пластика |
| ![](docs/screenshots/temperature.png)<br>Выбор температуры (нажатие на плитку) | ![](docs/screenshots/files.png)<br>Файлы: миниатюры и сортировка |
| ![](docs/screenshots/file-details.png)<br>Карточка файла | ![](docs/screenshots/filament.png)<br>Пластик и очистка сопла |
| ![](docs/screenshots/change-setup.png)<br>Замена пластика: что было и что будет | ![](docs/screenshots/change-insert.png)<br>Замена пластика: вставьте новый пруток |
| ![](docs/screenshots/motion.png)<br>Перемещение и преднагрев | ![](docs/screenshots/fans.png)<br>Вентиляторы |
| ![](docs/screenshots/tune.png)<br>Скорость, поток и Z-offset во время печати | ![](docs/screenshots/objects.png)<br>Исключение объектов |
| ![](docs/screenshots/runout.png)<br>Закончился пластик | ![](docs/screenshots/klipper-error.png)<br>Ошибка Klipper |
| ![](docs/screenshots/network.png)<br>Ethernet и Wi-Fi | ![](docs/screenshots/wifi-password.png)<br>Ввод пароля Wi-Fi |
| ![](docs/screenshots/dryer.png)<br>Сушка пластика в камере | ![](docs/screenshots/calibration.png)<br>Калибровки и карта сетки стола |
| ![](docs/screenshots/stats.png)<br>Статистика печати | ![](docs/screenshots/lock.png)<br>Блокировка экрана PIN-кодом |
| ![](docs/screenshots/system.png)<br>Система: калибровки, статистика, PIN, сон экрана, яркость | |

## Возможности

- **Главный экран:** температуры сопла, стола и камеры (нажатие на плитку открывает выбор температуры),
  прогресс, слой, прошедшее и оставшееся время и время окончания («конец в 21:40»), миниатюра модели (нажатие
  открывает её во весь экран). Кнопки: пауза, отмена, исключение объектов,
  тюнинг. После печати показывается итог и кнопка «Напечатать снова». В простое видна последняя печать из истории
  Moonraker; повторная печать запускается после подтверждения.
- **Файлы:** миниатюры из G-code. Сортировка по дате загрузки, имени или последней печати (выбор запоминается).
  Карточка файла показывает время, массу пластика, материал и высоту слоя. Список прокручивается пальцем.
  После запуска печати экран сам переходит на главную страницу.
- **Замена пластика по шагам:** выбираете, что сейчас в экструдере и что будет. Принтер нагревает сопло, отрезает
  пруток штатным резаком и вытягивает его (макрос QIDI `M603`). Затем экран просит вытащить остаток и вставить
  новый пруток. Когда датчик в голове его видит, загрузка и прочистка (`M604`) начинаются сами, при температуре
  более горячего из двух пластиков. В конце «Ещё 30 мм», если цвет ещё не чистый, или «Готово»: втянуть, выключить
  нагрев, вытереть сопло. Если экран 5 минут ждёт человека, нагрев выключается. Что заряжено, запоминается.
- **Пластик:** PLA, TPU, PETG, ABS/ASA, PA, PA-CF; выдавить и втянуть 10 мм. Очистка сопла поднимает стол на
  уровень печати и вызывает макрос QIDI `CLEAR_NOZZLE`.
- **Сушка пластика:** катушка стоит на столе, камера и стол греются до одной температуры (не выше 65°, предел
  нагревателя камеры). Пресеты: PLA 45° 6 ч, TPU 50° 6 ч, PETG 60° 6 ч, ABS/ASA 65° 4 ч, PA и PA-CF 65° 10 ч;
  температура и время правятся. Обратный отсчёт виден на главном экране, в конце нагрев выключается. Сушка
  переживает перезапуск q2screen и прекращается, если началась печать или нагрев камеры выключили.
- **Калибровки:** PID сопла и стола (`PID_CALIBRATE` при выбранной температуре), сетка стола (нагрев и QIDI `G29`:
  профиль `kamp` сохраняется сам), input shaper (QIDI `SHAPER_CALIBRATE`). Тепловая карта сетки, текущие значения
  PID и шейпера, новые значения из ответа Klipper и кнопка «Сохранить» (`SAVE_CONFIG`).
- **Статистика:** всего печатей и доля успешных, время печати, расход пластика (м и ≈ кг по данным слайсера),
  последние 30 дней, отмены и ошибки, средняя печать, самые частые файлы.
- **Блокировка экрана:** PIN из 4 цифр. Экран блокируется во сне, при запуске и кнопкой с замком в шапке; на экране
  блокировки остаются состояние печати и «СТОП». Забытый PIN: удалить `lock_pin` из `settings.json`.
- **Перемещение:** оси с шагом 0.1–50 мм, парковка, преднагрев PLA, ABS и PA, остывание, отключение моторов.
- **Вентиляторы:** обдув детали, боковой и циркуляция камеры. Лопасти крутятся тем быстрее, чем выше мощность.
- **Тюнинг во время печати:** скорость (`M220`), поток (`M221`), Z-offset (`SET_GCODE_OFFSET`).
- **Исключение объектов** (`EXCLUDE_OBJECT`) со схемой стола.
- **Конец пластика:** отдельный экран с выгрузкой, загрузкой и продолжением печати.
- **Ошибки Klipper:** текст ошибки, перезапуск прошивки и Klipper.
- **Сеть:** состояние Ethernet и Wi-Fi. Через `wpa_supplicant` можно искать сети, подключаться (пароль вводится
  с экранной клавиатуры) и забывать сети.
- **Система:** гашение экрана по таймеру (просыпается от касания или события печати), яркость, перезапуски.
- **Шапка:** состояние, часы, связь с Moonraker, свет в камере, аварийный «СТОП» с подтверждением.
- **Только просмотр:** если Moonraker не на этой же машине, команды не отправляются (пока не задан
  `--allow-control`). Удобно смотреть живой принтер с ПК.

## Что нужно

- QIDI Q2 со штатной прошивкой QIDI (Klipper + Moonraker, Debian 11, RK3308B, экран 480×272 с тачем GT911).
  q2screen рассчитан на штатную конфигурацию принтера: макросы `M603`, `M604`, `CLEAR_NOZZLE` и `MOVE_TO_TRASH`,
  датчик `filament_switch_sensor`, пин `caselight`,
  вентиляторы `cooling_fan`, `auxiliary_cooling_fan` и `chamber_circulation_fan`, нагреватель камеры (`M141`).
- ssh-доступ к принтеру: alias `printer` для пользователя `mks` и `printer-root` для root (по ключу).
  Скрипты берут имена из переменных `Q2_HOST` и `Q2_ROOT_HOST`, если они заданы.
- Для разработки: Rust 1.92+. Для сборки под принтер: Docker.

## Запуск на ПК

Демо-принтер, ничего не трогает:

```bash
cargo run --release -- --mock printing
```

Сценарии: `printing`, `paused`, `runout`, `complete`, `idle`, `shutdown`, `offline`.

Живой принтер, только просмотр:

```bash
cargo run --release -- --moonraker ws://АДРЕС_ПРИНТЕРА:7125/websocket
```

Кадр в PNG без окна (так сняты скриншоты):

```bash
cargo run --release -- --mock idle --page 1 --snapshot files.png
```

## Сборка для принтера

```bash
./scripts/build-device.sh
```

Сборка идёт в Docker на Debian 11 (glibc 2.31, как на принтере) под aarch64. Результат:
`target/aarch64-unknown-linux-gnu/release/q2screen`. Для принтера используется бэкенд Slint `linuxkms` (DRM/KMS),
программный рендерер и собственное чтение тача из evdev: драйвер панели сообщает 800×480, а экран 480×272, поэтому
масштабирование libinput промахивается.

## Установка

Попробовать, не меняя автозапуск:

```bash
./scripts/deploy.sh
ssh -t printer sudo ~/q2screen/try-on-printer.sh
```

Скрипт останавливает экран QIDI и запускает q2screen. По Ctrl+C, при выходе q2screen или обрыве ssh экран QIDI
запускается снова.

Поставить насовсем:

```bash
./scripts/install-service.sh
```

Устанавливает службу `q2screen.service` и выключает автозапуск `makerbase-client` (сама программа QIDI остаётся
на месте). Обе службы взаимоисключающие: экран может вести только одна программа. Если q2screen упадёт 4 раза за
5 минут, systemd сам запустит экран QIDI. q2screen работает на ядре 0, как и штатный клиент, чтобы Klipper
оставались остальные ядра. В простое он берёт около 4 % одного ядра и около 14 МБ памяти.

Вернуть экран QIDI:

```bash
./scripts/uninstall-service.sh
```

## Настройки

`/home/mks/q2screen/settings.json` (по умолчанию `~/.config/q2screen/settings.json`) пишется самим экраном:

```json
{
  "sleep_minutes": 5,
  "brightness": 80,
  "files_sort": "date",
  "loaded_material": "abs",
  "touch": { "min_x": 0, "max_x": 480, "min_y": 0, "max_y": 272, "swap_xy": false, "invert_x": false, "invert_y": false }
}
```

`loaded_material` (`pla`, `tpu`, `petg`, `abs`, `pa`, `pa-cf`) экран обновляет сам после замены пластика.
`touch` нужен, только если тач промахивается. Это сырые значения на краях экрана после `swap_xy`.

## Параметры командной строки

```text
--moonraker URL     Moonraker websocket (default ws://127.0.0.1:7125/websocket, env Q2SCREEN_MOONRAKER)
--allow-control     send commands even when Moonraker is not on this machine
--mock SCENARIO     demo printer and network: printing | paused | runout | complete | idle | shutdown | offline
--net MODE          network page: local (wpa_supplicant on this machine) | mock | none
--settings FILE     screen settings (default ~/.config/q2screen/settings.json)
--snapshot FILE     render one 480x272 frame to a PNG and exit
  --page N          0 status, 1 files, 2 filament, 3 motion, 4 fans, 5 network, 6 system, 7 objects, 8 tune
  --select PATH     open this file's card on the files page
  --confirm KIND    cancel | estop | fw | klipper | exclude:NAME | forget:SSID | reprint:FILE
  --wifi SSID       show the password keyboard for this network
  --temp HEATER     open the temperature dialog: nozzle | bed | chamber
  --change STEP     show the filament change: setup | unloading | remove | insert | loading | check | finishing | failed
  --toast TEXT      show a toast
  --sleep           show the screen asleep
  --preview         show the printing model full screen
  --lock            show the lock screen (PIN 1234)
  --dry             show a filament drying in progress
```

## Устройство

| Файл | Что делает |
|---|---|
| `src/main.rs` | параметры, выбор бэкенда, запуск |
| `src/moonraker.rs` | WebSocket JSON-RPC: подписка на статус, файлы, миниатюры, история, команды |
| `src/state.rs` | статус Klipper в свойства интерфейса |
| `src/bridge.rs` | обработчики кнопок, список файлов, клавиатура, часы |
| `src/change.rs` | замена пластика по шагам |
| `src/dryer.rs` | сушка пластика в камере |
| `src/calib.rs` | PID, сетка стола, input shaper |
| `src/stats.rs` | статистика по истории Moonraker |
| `src/lock.rs` | блокировка экрана PIN-кодом |
| `src/material.rs` | материалы и их температуры |
| `src/display.rs` | подсветка, сон, сохранение настроек |
| `src/touch.rs` | чтение тача GT911 из evdev |
| `src/net.rs` | управляющий сокет `wpa_supplicant` и `dhcpcd` |
| `src/mock.rs` | демо-принтер и демо-сеть |
| `src/snapshot.rs` | отрисовка кадра в PNG |
| `ui/*.slint` | экраны, виджеты, иконки |

## Заметки

- **Часы и даты файлов.** У Q2 нет часов реального времени. Без NTP после каждой загрузки дата откатывается, и
  даты файлов и истории печати путаются. Стоит включить NTP, например файлом
  `/etc/systemd/timesyncd.conf.d/ntp.conf` со строкой `NTP=адрес_сервера` в секции `[Time]`.
- Порядок «последней печати» и сортировка «Печать» берутся по номеру задания в истории Moonraker, а не по времени,
  поэтому они верны даже для заданий со сбитыми часами.

## Лицензия

[MIT](LICENSE). Шрифты Noto Sans распространяются по SIL Open Font License 1.1 ([assets/fonts/OFL.txt](assets/fonts/OFL.txt)).
Миниатюры в `assets/mock` взяты из собственных G-code файлов автора и нужны только демо-режиму.
