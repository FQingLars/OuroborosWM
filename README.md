# OuroborosWM

Нативный Wayland-композитор и оконный менеджер на Rust поверх
[Smithay](https://github.com/Smithay/smithay). Каждый объект рабочего стола —
окно, панель, кнопка, часы, список окон, инспектор — узел одного дерева с ID,
атрибутами и событиями. Ядро отвечает за протоколы, поверхности, ввод, дерево,
геометрию и рендер; поведение окон, панель и раскладка описаны на Lua.

Проект экспериментальный: публичных релизов и гарантий стабильности Lua API
пока нет. Известные ограничения собраны в [TEMP_ISSUES.md](TEMP_ISSUES.md).

## Что умеет

- Wayland-композитор (xdg-shell, layer-shell, popups, XWayland, clipboard/DnD,
  screencopy, fractional scale, pointer gestures, IDLE/inhibit — см. `AGENTS.md`).
- Единый Vulkan-рендер: клиентские текстуры, текст, кастомные draw-команды и
  SPIR-V-материалы.
- Self-hosting UI: панель, workspace-bar, taskbar, часы, лаунчер и инспектор —
  обычные объекты сцены на том же API, что и окна.
- Горячая перезагрузка конфига с last-known-good при ошибке.
- Встроенный инспектор (F12) и внешний GUI по JSON-lines IPC.

## Зависимости

Нужен Rust stable и Vulkan-драйвер. Первая сборка тянет Smithay с git, поэтому
требуется сеть.

Arch Linux:

```sh
sudo pacman -S --needed base-devel rust pkg-config git \
  vulkan-icd-loader vulkan-tools mesa \
  libinput libdrm pixman wayland wayland-protocols libxkbcommon \
  libseat seatd xorg-xwayland xcursor glslc
```

Ubuntu / Debian:

```sh
sudo apt install build-essential pkg-config git \
  libvulkan-dev vulkan-tools mesa-vulkan-drivers \
  libinput-dev libdrm-dev libpixman-1-dev libwayland-dev wayland-protocols \
  libxkbcommon-dev libseat-dev seatd xwayland libxcursor-dev libudev-dev glslc
```

Для DRM-режима нужен активный seat и работающий `seatd` или `logind`
(`systemctl enable --now seatd`, пользователь в группе `seat`). Для шейдеров
используется офлайн-`glslc`; GLSL в рантайме не компилируется.

## Сборка и запуск

```sh
cargo build --release -p ouroboroswm

# вложенное окно winit + Vulkan swapchain, удобно для разработки
cargo run -p ouroboroswm -- --window

# прямой DRM/KMS-вывод (нужен активный seat/VT)
cargo run -p ouroboroswm -- --drm

# headless Wayland-сокет: принимает клиентов, печатает WAYLAND_DISPLAY
cargo run -p ouroboroswm -- --compositor

# только проверить Lua-конфиг
cargo run -p ouroboroswm -- --check-config path.lua

# снять кадр без output-бэкенда
cargo run -p ouroboroswm -- --capture frame.ppm      # первый shm-кадр клиента
cargo run -p ouroboroswm -- --dump-frame frame.ppm   # desktop + panel + окно

# записать встроенный default.lua в пользовательский конфиг
cargo run -p ouroboroswm -- --init-config
cargo run -p ouroboroswm -- --init-config --force
```

Без аргументов бинарь строит демо-граф объектов и печатает его состав.
`--window`, `--drm` и `--compositor` также поднимают XWayland, если `Xwayland`
есть в `PATH`, и печатают `DISPLAY`. `--compositor`, `--capture` и
`--dump-frame` не имеют цикла презентации: таймеры, анимации и часы там не
тикают, это ожидаемо.

Курсор берётся из XCursor-темы (`XCURSOR_THEME`, `XCURSOR_SIZE`) или из
клиентской `wl_pointer.set_cursor` поверхности; при отсутствии обоих остаётся
заглушка. Frame stats включаются `OUROBOROSWM_FRAME_STATS=1`.

### Установка как Wayland-сессия

```sh
cargo build --release -p ouroboroswm
sudo ./packaging/install-session.sh
```

Скрипт ставит бинарь в `/usr/local/bin/ouroboroswm` и session-файл в
`/usr/share/wayland-sessions/ouroboroswm.desktop` с запуском `--drm`. После
этого в plasmalogin/SDDM появляется пункт **OuroborosWM**. Вернуться обратно
можно выбором Plasma при следующем входе.

## Конфигурация

Порядок поиска базового конфига:

1. `OUROBOROSWM_CONFIG` — явный путь к файлу;
2. `$XDG_CONFIG_HOME/ouroboroswm/init.lua`;
3. `$HOME/.config/ouroboroswm/init.lua`.

Если файла нет, используется встроенный `assets/default.lua`. `--init-config`
создаёт каталоги и пишет туда встроенную копию; существующий файл не
перезаписывается без `--force`. Правки инспектора сохраняются отдельно в
`user.json` рядом с конфигом (атомарно, с debounce); computed-стили не
сохраняются.

Конфиг перечитывается по изменению mtime без перезапуска. Новое состояние
собирается и валидируется целиком; при ошибке остаётся последняя рабочая
версия. Клиентские окна переживают перезагрузку по типу/имени/атрибутам.
Проверить синтаксис и загрузку можно через `--check-config`.

### Что есть в `default.lua`

- Панель (36 px): кнопка меню с встроенной иконкой терминала, 9 workspace-пилюль
  (активная залита акцентом), заголовок, список видимых окон (taskbar), часы и
  кнопка питания в правом углу: `HH:MM` плюс мелкая дата (`on_timer` 1 с,
  локальное время из `event.time`). По умолчанию 24-часовой формат; атрибут
  `hour12` объекта `clock` включает 12-часовой (`1:05 PM`), его можно поменять
  в инспекторе.
- Меню питания: компактная карточка под кнопкой с пунктами Log out / Reboot /
  Shut down / Suspend; версия OuroborosWM живёт мелким текстом в футере меню, а
  не отдельным чипом на рабочем столе. Закрывается по `Esc`, клику по панели,
  окну или пустому рабочему столу; открытие лаунчера закрывает меню и наоборот.
- Окна: заголовок 30 px с цветной меткой приложения, кнопки minimize/maximize/
  close на одной базовой линии (20 px, иконки нарисованы примитивами), усиленная
  тень и акцентная рамка у сфокусированного окна. Заголовок центрируется по
  вертикали и обрезается с `...` перед кнопками. Перетаскивание за заголовок,
  resize за края, floating/tile-раскладка (`config.layout.window_mode`),
  workspace'ы и minimize/maximize как атрибуты окна.
- Правила окон: `floating_apps`/`floating_titles` в `ui()` открывают известные
  диалоги и утилиты по центру; остальные окна каскадом. Списки — обычные данные,
  их можно дополнять без Rust.
- Лаунчер: Rofi-подобная модальная карточка 520x420 с вертикальным списком,
  поиском и счётчиком результатов. Список приложений собирается из XDG
  `.desktop`-файлов (`XDG_DATA_HOME` + `XDG_DATA_DIRS`), а не из allowlist;
  `NoDisplay`/`Hidden`/`TryExec`/`OnlyShowIn` учитываются, локализованные
  `Name[xx]`/`Comment[xx]` читаются. Фильтр — fuzzy-subsequence по имени,
  точная подстрока по keywords и имени исполняемого файла (comment в поиске не
  участвует), с бонусом за историю запусков (frecency).
  История лежит в `launcher.json` рядом с конфигом. Enter запускает выбранное
  через `wm.launch_app`; для `Terminal=true` подставляется
  `config.launcher.terminal` (по умолчанию `kitty -e`). Стрелки/Tab/PageUp/
  PageDown/Home/End двигают выбор, Backspace правит строку, Esc очищает поиск
  или закрывает. Ввод идёт через `event.text` из xkb, поэтому учитывает
  активную раскладку и Shift. Иконки берутся из встроенных PNG по типу
  приложения, иначе рисуется буквенная плитка; полноценного icon-theme loader
  пока нет. Под карточкой лежит полноэкранный `launcher-scrim`, поэтому клик
  вне модалки закрывает её и не уходит в клиент.
- Рабочий стол: анимированные обои `sea` — SPIR-V-шейдер с одним слоем
  диаграммы Вороного, который медленные волны искажают в пену; мягкая виньетка
  и объект `desktop`, который ловит клики по пустому месту (в том числе для
  закрытия лаунчера). Шейдер встроен в бинарь как `builtin:sea.*`, картинка
  `wallpaper` остаётся фолбэком под ним. Скорость, масштаб ячеек, пена, блики,
  виньетка и контраст задаются обычным стилем `desktop.shader` и правятся через
  инспектор; `frame_interval = 33` ограничивает обои ~30 fps, не замедляя
  остальные анимации. `shader_scale = 0.5` рисует шейдер в половинном
  разрешении и растягивает его — вода низкочастотная, разница почти незаметна,
  а стоимость фрагментов падает примерно вчетверо.
- Workspace-bar, taskbar, кнопки заголовка и меню питания — обычные объекты
  сцены на том же Lua API, что и клиентские окна.
- Переходы — тоже Lua-политика: открытие окна, закрытие, minimize/restore,
  maximize/fullscreen pulse и появление workspace-окон идут коротким fade/slide
  (120–170 мс). Скрытие и `xdg_toplevel.close` откладываются до конца анимации,
  чтобы окно не исчезало мгновенно. Лаунчер и меню питания открываются и
  закрываются fade-переходом, включая scrim.

Панель считается `panel_slots(width)`: проверено на 1920, 1366, 1280, 800 и
400 px. Часы и кнопка питания закреплены справа, при сужении taskbar
скрывается (ниже ~120 px свободного места), заголовок сжимается и исчезает на
совсем узких выходах, workspace-bar уменьшается, меню, часы и питание
остаются; на 1920 и 1366 слоты не пересекаются.

### Горячие клавиши по умолчанию

| Комбинация | Действие |
| --- | --- |
| `Alt+1` … `Alt+9` | переключить workspace |
| `Alt+Tab` / `Alt+Shift+Tab` | следующее / предыдущее окно в стеке |
| `Alt+F4` | закрыть активное окно |
| `Alt+F9` | свернуть активное окно |
| `Alt+F10` | развернуть / восстановить окно |
| `Alt+F11` | полноэкранный режим |
| `Super` | открыть/закрыть лаунчер |
| `Esc` | очистить поиск / закрыть лаунчер или меню питания |
| `F12` | показать/скрыть встроенный инспектор |
| `Esc` (инспектор) | скрыть инспектор |

Перетаскивание окна — за заголовок, resize — за левый/правый/нижний край
(`window.resize_grip`, по умолчанию 16 logical px). Клик по пункту taskbar
фокусирует и поднимает окно; свёрнутые окна остаются в списке приглушёнными и
восстанавливаются тем же кликом.

Трёх- и четырёхпальцевый свайп влево/вправо переключает workspace: глобальный
`on_gesture` копит `dx`/`dy` и срабатывает на отпускании после ~150 libinput
units. Pinch и двухпальцевые свайпы не перехватываются и уходят focused-клиенту
через `zwp_pointer_gestures_v1`. Жесты доступны только в `--drm`: вложенный
`--window` не получает libinput-устройства.

## Запуск приложений: `wm.command` / `wm.exec` / `wm.launch_app`

- `wm.command(name, argv)` объявляет программу один раз при загрузке конфига.
  `argv` — непустой список непустых строк, без shell-подстановок.
- `wm.exec(name)` принимает **только имя** из объявленных; произвольную строку
  или argv из обработчика передать нельзя. Оболочка не запускается.
- `wm.apps()` возвращает приложения, найденные в XDG `.desktop`-файлах:
  `{ id, name, comment, icon?, command, terminal, keywords,
  launch_count, last_launch_age }`.
- `wm.launch_app(id, terminal_prefix?)` запускает только **существующий id**
  из этого списка. Это Rofi-модель: лаунчер может запускать любые видимые
  приложения, а не только захардкоженный allowlist. `terminal_prefix` — массив
  строк, который подставляется перед `Exec` для `Terminal=true`; по умолчанию
  конфиг использует `{ "kitty", "-e" }`.
- `wm.command`/`wm.exec` остаются для собственных команд и хоткеев. Лаунчер
  по умолчанию использует `wm.apps`/`wm.launch_app`, а не `wm.exec`.
- Дубликат имени команды — ошибка загрузки конфига; неизвестное имя/id — ошибка
  вызова внутри обработчика (логируется, композитор не падает).
- Запуск detached: `stdin = null`, `stdout/stderr` наследуются, отдельный поток
  ждёт завершения, event loop не блокируется. Ошибка запуска (нет бинаря)
  логируется, композитор остаётся жив.
- История запусков (`launcher.json`) хранит только id, count и timestamp; она
  используется для сортировки и не влияет на права запуска.
- Песочница Lua не даёт `os`, `io`, `package`, `debug`, `dofile`, `loadfile`,
  `require`, сети и FFI; инструкции ограничены бюджетом.

## `wm.session`: завершение сессии

`wm.session(action)` — такой же allowlist, как `wm.exec`, но с фиксированным
набором действий:

| `action` | Что делает |
| --- | --- |
| `logout` | `loginctl terminate-session "$XDG_SESSION_ID"`, fallback — self-`SIGTERM` |
| `reboot` | `systemctl reboot` |
| `poweroff` | `systemctl poweroff` |
| `suspend` | `systemctl suspend` |

- Конфиг передаёт только имя действия; argv, unit'ы и shell-строки недоступны.
  Неизвестное имя — ошибка вызова (логируется, композитор не падает).
- Запрос попадает в очередь `crates/ui` и выполняется в `Protocol::poll`, а не
  внутри Lua-обработчика.
- `logout` не вызывает `process::exit`: сессия завершается через обычный
  SIGTERM/drop path, поэтому DRM/KMS восстанавливает состояние. Без
  `XDG_SESSION_ID` используется self-`SIGTERM`; `--window` (nested winit)
  выходит тем же сигналом.
- Ошибка запуска (нет `systemctl`/`loginctl`) логируется, композитор продолжает
  работу. В `--compositor`/`--capture`/`--dump-frame` действий нет, потому что
  нет ни ввода, ни presentation loop.

## Инспектор

`F12` открывает встроенный overlay справа (это обычный объект сцены). В нём:

- `↑`/`↓` — выбор объекта, `PageUp`/`PageDown` — страница, `←`/`→` — атрибут;
- `Space` — свернуть/развернуть узел, `c` — source/computed;
- `-`/`=` — изменить bool/enum, `Enter` — редактировать значение;
- `Ctrl+Z` / `Ctrl+Y` — undo/redo правок инспектора;
- `f` — фильтр, `Esc` — закрыть/очистить.

Правки идут в слой `User` и сразу автосохраняются в `user.json`. Внешний
клиент говорит по Unix-сокету JSON-lines (`OUROBOROSWM_INSPECTOR_SOCKET`,
по умолчанию `$XDG_RUNTIME_DIR/ouroboroswm-inspector.sock`, `off` отключает):

```sh
cargo run -p ouroboroswm-inspector -- --socket "$XDG_RUNTIME_DIR/ouroboroswm-inspector.sock"
```

## Разработка

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

GPU-тесты `renderer` пропускаются, если нет Vulkan loader/device. Шейдеры
собираются офлайн (`glslc` + `spirv-val`), исходники и `.spv` лежат в
`crates/renderer/tests/shaders/`, а встроенные материалы — в `assets/shaders/`.
Архитектура и инварианты описаны в `AGENTS.md`, известные ограничения — в
`TEMP_ISSUES.md`, замеры производительности — в `PERFORMANCE.md`.

## Лицензия

MIT OR Apache-2.0.
