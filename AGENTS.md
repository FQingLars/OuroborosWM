# AGENTS.md

## Проект

OuroborosWM — нативный Wayland-композитор/оконный менеджер на Rust поверх Smithay.
Каждый объект рабочего стола (окно, панель, иконка, виджет, слой, тень) — узел
дерева с ID, атрибутами и событиями. Аналог DevTools из веба, но без веб-стека:
тонкое Rust-ядро + кастомизация на Lua.

Архитектурный контракт и правила миграции — в `ARCHITECTURE.md`. Если код и
документ расходятся, это технический долг: не добавляй новое исключение,
которое расширяет расхождение.

## Не бояться глобальных изменений

- Архитектурная корректность важнее сохранения текущего стека и обратной
  совместимости. Если контракт требует переписать слой, сменить API, мигрировать
  весь конфиг или удалить legacy — делай это целиком, а не оборачивай старое в
  адаптер «на всякий случай».
- Не сохраняй legacy-путь без владельца, тестов и причины. Либо он нужен и
  покрыт, либо удаляется в той же серии изменений.
- Внутренние Rust API ломать можно и нормально. Публичный Lua API ломай только
  по решению пользователя, вместе с миграцией `default.lua`, README и AGENTS.
- Глобальное изменение считается завершённым, только когда обновлены все call
  sites, тесты, `ARCHITECTURE.md`, AGENTS/TEMP_ISSUES и прогнан полный verify.
- Это не отменяет «Сначала спроси»: сначала согласуй направление, потом выполняй
  его глобально. Согласованное решение не должно упираться в легаси-мусор.

## Сначала спроси

Перед крупной реализацией или изменением зафиксированных решений (модель объектов,
API Lua, каскад, протокол инспектора, раскладка, темы, IPC) — задай вопросы
пользователю. Не додумывай дизайн и не фиксируй публичные API без подтверждения.

## Зафиксированные решения

- **Объект — каждый узел дерева.** Окно, панель, кнопка, текст, тень — узлы с
  `ObjectId`, типом, атрибутами, детьми и событиями; сложное собирается композицией.
- **Полный self-hosting.** Панель, рамки, инспектор и оверлеи — обычные объекты
  сцены на том же API и рендере, что и клиентские окна. Привилегированного UI-слоя нет.
- **Стили — CSS-подобный каскад на Lua DSL.** Селекторы, наследование, specificity,
  переменные; правила — таблицы/функции Lua, без CSS-парсера. Слои:
  `Default → Theme → User`.
- **Минимальный CSS-subset.** Type, `.class`, `#id`, `:state`, descendant/child.
  Не добавляй `@media`, `@supports`, сложные функции и CSS-совместимость без запроса.
- **Каскад не управляет геометрией.** Стили задают визуальные свойства; позиции и
  размеры считает Lua-раскладка.
- **Вся раскладка — в Lua.** В ядре нет тайлинга/floating-алгоритмов и валидации
  геометрии. Ядро хранит и отдаёт дерево, геометрию, фокус, события и поверхности.
- **Ядро — только механизмы; поведение окон — в конфиге и стилях.** Ядро
  владеет протоколом, поверхностями, вводом, деревом, геометрией и рендером.
  Фокус, стек, открытие/закрытие, drag/resize-политика, раскладка, оформление и
  реакции на события задаются Lua-конфигом и стилями. Новое user-visible
  поведение окна добавляй в Lua; в Rust — только недостающий примитив.
- **Rust рисует примитивы, Lua решает что и как рисовать.** Ядро даёт draw-команды,
  материалы и композицию; выбор объектов, оформления, состояний и реакций —
  в Lua. Не переноси визуальную политику в Rust ради удобства.
- **Декомпозиция bin-крейта.** `crates/ouroboroswm/src/compositor.rs` не должен
  оставаться god object: выноси `workspace/`, `inspector/`, `scene_builder.rs` и
  другие связные зоны. Новые функции не добавляй в монолит без необходимости.
- **Декомпозиция `Workspace`/`behavior`.** `workspace/` уже разделён на
  `config`, `clocks`, `setup`, `focus`, `assets`, `animation`, `state`,
  `dispatch`, `effects`, `paths`; `ui/behavior/` — на `types`, `runtime`,
  `parse`. Не возвращай методы в `mod.rs`/одноимённые файлы и не обходи
  `Effects`/`ui-ir` ради короткого пути.
- **Стабильный `ObjectPath`.** Для внешнего инспектора, overrides и IPC нужен
  путь объекта (тип/имя/родитель/индекс), а не `ObjectId`: id меняется при
  hot reload. Не строй долговременную идентичность на `ObjectId`.
- **Версионирование Lua API — последний приоритет.** Публичных пользователей и
  релизов пока нет; сначала полнота и консистентность. Версию вводи, когда API
  начнёт использоваться вне репозитория.
- **Damage — после измерений.** Сейчас кадр гейтится, но перерисовывается
  целиком; per-output/incremental damage делай только по профилю, а не заранее.
- **Recovery layer.** Ошибки делятся на recoverable (изолируем объект/тип/клиента)
  и fatal (завершаем сессию с restore). Не смешивай их и не глотай fatal-ошибки.
  `recovery.rs` классифицирует `WaylandClient`/`Renderer`; protocol dispatch
  логируется и не роняет остальных клиентов, `VK_ERROR_DEVICE_LOST` в
  `--window` завершает event loop, в `--drm` ставит `terminate` и проходит
  штатный `shutdown`/KMS restore. Новые runtime-ошибки добавляй через
  `Disposition`, а не локальный `return`/`process::exit`.
- **Lua-типы с поведением.** Пользователь объявляет типы, методы и обработчики
  событий на Lua; типы регистрируются в реестре и получают схему атрибутов.
- **Lua-тип полностью контролирует рендер.** Может добавлять draw-команды и
  подключать свои SPIR-V-материалы. Рендер всё равно идёт через единый Vulkan-пайплайн.
- **SPIR-V только офлайн.** Lua указывает путь/байты уже скомпилированного `.spv`;
  компиляция GLSL в рантайме запрещена.
- **Инспектор встроен и публичен.** Оверлей по хоткею — объект сцены; тот же API
  доступен внешним клиентам, без обходных прав.
- **Автосохранение.** Правки инспектора сразу пишутся в слой `User`; запись
  атомарная и с debounce.
- **Lua в sandbox.** Только API композитора, чтение ассетов из whitelist, лимит
  инструкций. Без сети, процессов и FFI.

## Инварианты

- Только Wayland-композитор на Smithay; не X11 и не Wayland-клиент.
- Один путь рендера: Vulkan + SPIR-V. Не добавляй GLES/EGL fallback или отдельные
  рендер-пути на тип объекта.
- Никакого HTML/JS/webview/браузерного движка. «CSS-подобность» — семантика
  каскада в Lua, а не CSS-парсер.
- Ядро WM занимается только своими основными функциями: протоколы, поверхности,
  ввод, жизненный цикл, дерево и геометрия, рендер. Полное поведение окон
  описывают конфиг и стили. Если поведение нельзя выразить в Lua — это пробел в
  API, а не повод хардкодить его в Rust.
- Любой новый визуальный тип (Rust или Lua) обязан регистрироваться в реестре и
  отдавать схему атрибутов (get/set/подписка). Без этого тип не готов.
- Зафиксированные решения выше не меняй без явного согласования с пользователем.
- Стек: Smithay git main, `mlua` (Lua 5.4), `ash` 0.38, `ash-window` 0.13,
  `raw-window-handle` 0.6, `winit` 0.30, `shaderc`/`glslc` для офлайн-сборки
  SPIR-V, `chrono` (только локальное время для `event.time` таймеров).
  Rust stable; MSRV не фиксирован.

## Границы workspace

Cargo workspace. Не сваливай всё в один crate, но и не плоди crates без нужды
(YAGNI). Целевые границы:

- `wm-core` — дерево, геометрия, фокус, события, жизненный цикл. Без Vulkan, Lua
  и алгоритмов раскладки.
- `renderer` — Vulkan/ash, единый пайплайн, материалы, draw-команды, damage,
  батчинг. Не знает политику WM.
- `style` — селекторы, каскад `Default → Theme → User`, вычисление computed-свойств.
  Без Lua и Vulkan.
- `inspect` — `ObjectId`, реестр типов (Rust и Lua), схема атрибутов, подписки,
  source/computed стилей.
- `config` — mlua-рантайм, sandbox, API конфигурации, hot-reload.
- `layout` — Lua-раскладка: снимок дерева в `ctx`, вызов глобального `layout(ctx)`,
  применение возвращённых rect'ов. Без алгоритмов раскладки и валидации в Rust.
- `ui-ir` — типизированный контракт декларативного UI: `StableKey`, `TreeSpec`,
  `StyleSheetSpec`, `EffectBatch`, `GeometryProposal`, `DrawList`, `Validator`.
  Без Lua, Vulkan и Wayland; только данные и валидация. Это единственный IR:
  `UiConfig` собирает его, `Validator` принимает целиком, apply читает только
  validated tree/styles, а draw-команды приходят как `DrawList`. Не заводи
  параллельные `UiNode`/`UiStyleRule`/`Vec<DrawCommand>`-структуры.
  Архитектурные инварианты и миграция — в `ARCHITECTURE.md`; не обходи
  валидатор новыми исключениями.
- `ui` — Lua-мост декларативных типов/дерева/стилей: `wm.type`, `wm.spawn`,
  `wm.style`, `...ui()`, построение `StyleRuntime`. Не рендерит и не считает layout.
- `shell` — панель, иконки, рамки, виджеты, оверлей инспектора.
- `inspector-client` — отдельный GUI-клиент к JSON-lines IPC (eframe/egui,
  только просмотр/редактирование, без доступа к ядру).
- `ouroboroswm` (bin) — composition root: только сборка компонентов.

Зависимости направлены внутрь: `shell -> inspect/style/wm-core`; `config ->
inspect/style/wm-core`; `ui -> config/inspect/style/shell/wm-core`; `renderer`
получает scene/display list, а не читает состояние WM. Связывай через трейты и
данные.

## Неочевидные правила

- **Source vs computed.** Инспектор редактирует source-свойства (слой `User`),
  computed-стиль пересчитывается каскадом и не сохраняется.
- **`ui()` выполняется только в config-рантайме.** `layout`-рантайм исполняет тот
  же исходник, но глобальный `ui()` не вызывает; UI-декларации держи внутри
  `ui()`, иначе они применятся дважды. `wm.spawn` возвращает `StableKey` —
  строку, стабильную между hot reload; `parent` принимает такую же строку,
  `parent=nil` — корень. Дубликат ключа и ссылка вперёд — ошибка загрузки.
  В `windows`-действиях `id` может быть числовым `ObjectId` (`event.windows`,
  `self.id`, `0` = root) или строковым declaration key; `Workspace::resolve_target`
  различает их явно. Не полагайся на случайное совпадение чисел.
- **Поведение Lua: тип + override объекта.** `wm.type`, `wm.spawn` и
  `wm.behavior(type, spec)` принимают `draw` и
  `on_click`/`on_double_click`/`on_pointer_down|up|move|leave`/`on_key_down|up`/`on_window_open`/
  `on_window_restore`/`on_window_close_request`/`on_focus`. `wm.behavior`
  навешивает поведение на уже
  существующий тип, включая встроенные `window` и `popup`; неизвестный тип —
  ошибка на apply. Сигнатура `function(self, event)`; `self.attributes` —
  effective-стиль, `self.focused` — фокус дерева. Верни `true` или
  `{ consume, stop, present = { opacity, x, y, rect = {...} },
  effects = { wm.effect.* } }`. Доступны `wm.effect.set(id, property, value)`,
  `rect(id, rect)`, `focus(id)`, `raise(id)`, `close(id)`,
  `request_frame(id)`, `capture(id, bool)` и `window(id, options)`; target —
  числовой `ObjectId` (`self.id`, `event.windows`, `0` = root) или строковый
  `StableKey` из `wm.spawn`. Старые поля `set`/`windows`/`focus`/`raise`/
  `close`/`capture`/`rect`/`request_frame` удалены: handler с ними получает
  ошибку, а не тихий no-op.
  `Workspace::apply_outcome` переводит `effects` в `ui-ir::EffectBatch` +
  `GeometryBatch` по `StableKey`/`ObjectPath`, валидирует всю пачку против
  `TreeSpec` и применяет только после успешной проверки; невалидный эффект
  отменяет весь batch (никаких частичных правок). `wm.effect.set` идёт через
  `set_style_attribute` (inline + autosave), `wm.effect.rect` применяется
  к объекту, `wm.effect.capture` удерживает pointer-события за объектом до
  `pointer_up`, `wm.effect.close` проходит через `Workspace::request_close`: сначала
  `on_window_close_request` (direct, без всплытия) может отменить закрытие
  `consume`/эффекты, иначе объект попадает в `take_close_requests`. События
  всплывают от topmost-объекта к родителям до первого consumed; consumed
  pointer/key не уходят клиенту. `pointer_up`/`click` адресуются объекту,
  получившему `pointer_down`; `window_open` — новому клиентскому окну;
  `window_restore` — после применения persisted-атрибутов в `name_object`, чтобы
  Lua скрыл окна чужого workspace/minimized и поправил фокус. `window_restore`
  не эмитится при повторном присвоении того же имени.
  `pointer_leave` — direct-событие объекту, который последним получил
  `pointer_move`; движок шлёт его один раз при уходе курсора (в пустоту,
  на инспектор или при popup grab) и сбрасывает hover. Используй его для
  снятия hover-подсветок, не жди следующего `pointer_move` по другому виджету.
  `double_click` — второй `click` по тому же объекту и кнопке в пределах
  400 мс и 6 logical px; дефолтный titlebar максимизирует окно.
  `on_focus` — direct-событие старому (`self.focused=false`) и новому
  (`true`) объекту при смене `tree.focus`; эффекты из него применяются обычным
  outcome, но вложенная смена фокуса не запускает вторую цепочку.
  В событии есть `x`/`y`, `local_x`/`local_y`, `screen {width,height}`,
  `button`, `key`, `alt`, `ctrl`, `shift`, `super`, `text`, `windows`; не
  используй `event.local` — `local` зарезервирован в Lua. `event.text` — уже
  разрешённый xkb-символ нажатия (с учётом активной раскладки и Shift), а не
  evdev-код; он `nil` для release, модификаторов, control-символов и
  Ctrl/Alt/Super-шорткатов. Для текстового ввода в Lua используй `event.text`,
  не строй US-таблицу по `event.key`.
- **`on_frame` — единственный путь анимаций.** Тип/объект объявляет
  `on_frame = function(self, event) ... end`; обработчик не всплывает и получает
  `event.dt_ms` — реальное время с предыдущего анимационного кадра, первый кадр
  после простоя получает `0`, значения клампятся до 100 мс. Результат идёт через
  обычный outcome (`effects`, `present`, `consume`, `stop`); `nil`/`false`
  тоже останавливают объект.
  `Workspace::tick_frame` вызывается из `Presenter::prepare` до damage-гейта, а
  `needs_frame`/`prepare` учитывают `animations_active(now)`: кадры запрашиваются,
  только пока есть незавершённые `on_frame` и подошёл их срок, плюс один
  финальный кадр. `frame_interval` (мс, целое > 0) на типе/объекте задаёт
  минимальный период между вызовами; без него — каждый тик. `dt_ms` считается
  отдельно для каждого объекта, поэтому 30 fps обои не сбивают 60 fps анимации
  окна. Ошибка или кривой результат снимает только этот объект с анимации.
  Глобальный `wm.global` не принимает `on_frame` — анимация принадлежит объекту.
  Обработчик, который завершил анимацию, возвращает `false`/`{ stop = true }`
  и больше не стоит в очереди кадров. Чтобы запустить её снова из события,
  верни `wm.effect.request_frame(self.id)` или `animate = true` в
  `wm.effect.window(...)`; это снимает объект из `finished` и снова ставит в
  очередь. `frame_interval`
  остаётся статическим, поэтому обои на 30 fps и окно на 60 fps не мешают друг
  другу. `Workspace::finish_animations()` прогоняет очередь для offscreen
  `--dump-frame`/`--capture`, где нет presentation loop.
- **`present` — presentation-only анимация.** `on_frame` может вернуть
  `present = { opacity = 0..1, x = number, y = number, rect = {...} }`; это
  кадровый transform, который `Workspace` применяет при сборке сцены.
  Canonical `tree.rect`, layout, hit-test, xdg configure, ObjectPath и autosave
  не меняются. `present.rect` (finite, width/height > 0) задаёт визуальный
  прямоугольник: локальные draw-команды масштабируются по
  `visual/canonical`, content rect пересчитывается с сохранением inset'ов.
  Transform накапливается по родителям (opacity перемножается, offset
  складывается) и очищается, когда `on_frame` завершился/не вернул `present`.
  Для анимации открытия/закрытия/minimize/restore используй `present`, а не
  `rect`: `rect` — это настоящая геометрия, которая вызовет configure.
- **`wm.command`/`wm.exec` — allowlist для своих команд; лаунчер идёт через
  `wm.apps`/`wm.launch_app`.** `wm.command(name, argv)` объявляет программу,
  `wm.exec(name)` запускает уже объявленную и возвращает pid. `argv` — непустая
  последовательность непустых строк; оболочки, интерполяции и произвольного
  argv из обработчика нет. Дубликат имени — ошибка загрузки, неизвестное
  имя/пустой argv — ошибка вызова (внутри обработчика логируется, композитор не
  падает). `wm.apps()` сканирует XDG `.desktop` (`XDG_DATA_HOME` +
  `XDG_DATA_DIRS`, рекурсивно, первый каталог побеждает), фильтрует
  `NoDisplay`/`Hidden`/`Type!=Application`/`OnlyShowIn`/`TryExec`, читает
  локализованные `Name[xx]`/`Comment[xx]` и возвращает `id/name/comment/icon/
  command/terminal/keywords/launch_count/last_launch_age`. `wm.launch_app(id,
  terminal_prefix?)` запускает только существующий id; для `Terminal=true`
  префикс (по умолчанию `config.launcher.terminal = {"kitty","-e"}`)
  подставляется перед `Exec`. `Exec` токенизируется без shell, field codes
  `%f/%F/%u/%U` вырезаются, `%i/%c/%k` раскрываются. История — `launcher.json`
  рядом с конфигом, `{version:1,apps:{id:{count,last}}}`, atomic rename.
  `wm.exec` остаётся для хоткеев; лаунчер по умолчанию allowlist не использует.
  Запуск detached: stdin = null, stdout/stderr наследуются, отдельный
  reaper-поток ждёт `wait`, поэтому event loop не блокируется. Декларации
  команд лежат в `BehaviorRuntime` и доступны из
  `on_click`/`on_key_down`/`on_timer`.
- **`wm.session` — фиксированный allowlist действий.** `wm.session(action)`
  принимает только `logout`, `reboot`, `poweroff`, `suspend`; argv, unit'ы и
  shell-строки из Lua не передаются. Неизвестное имя — ошибка вызова. Запрос
  кладётся в `SessionQueue` (`crates/ui/src/session.rs`), общую для Lua-замыкания
  и `BehaviorRuntime`; `Workspace::take_session_actions` отдаёт её
  `Protocol::poll`, который и запускает команду на compositor-потоке. `logout`
  идёт через `loginctl terminate-session "$XDG_SESSION_ID"` или self-`SIGTERM`,
  а не `process::exit`, чтобы DRM/KMS восстановились штатным drop path;
  `reboot`/`poweroff`/`suspend` — `systemctl` с фиксированным argv. Ошибки
  запуска логируются, композитор не падает. В `--compositor`/`--capture`/
  `--dump-frame` действий нет: нет ввода и presentation loop.
- **`on_timer` — период, а не кадр.** `timer_interval` (мс, по умолчанию 1000)
  задаётся на типе, объекте или через `wm.behavior`; `on_timer` не всплывает.
  `nil`/`false` — обычный no-op (в отличие от `on_frame`), останавливает только
  `stop = true` или ошибка. `event.dt_ms` — реальное время с прошлого тика;
  первый тик после arming отдаёт прошедшее время (обычно интервал).
  `event.time` — локальное настенное время (`hour`, `minute`, `second`, `year`,
  `month`, `day`, `weekday`, `utc_offset_seconds`), читается в Rust через
  `chrono::Local` на каждом тике; `os` в песочнице нет, поэтому формат (`HH:MM`,
  12h, дата) целиком остаётся в Lua. `Workspace::tick_timers(now)` arms новые
  цели и диспатчит только просроченные,
  `timers_active(now)` гейтит `Presenter::needs_frame`, поэтому секундный
  таймер не рисует 60 fps: idle-кадров нет. Остановленный таймер не
  перевзводится до hot reload; `timer_interval` на `wm.global` запрещён.
  В `--compositor`/`--capture`/`--dump-frame` цикла презентации нет, таймеры
  не тикают.
- **`draw(self, ctx)` видит `ctx.windows` и `ctx.all_windows`.** Формат
  совпадает с `event.windows` (`id`, `type`, `name`, `title`, `app_id`, `z`,
  `visible`, `focused`, `rect`, `attributes`). `ctx.windows` — только видимые
  клиентские окна (декоративный chrome не должен рекламировать скрытое);
  `ctx.all_windows` — полный политический снапшот, включая minimized/hidden,
  чтобы taskbar мог восстановить окно. `event.windows` всегда отдаёт полный
  список с `visible`. Снапшот строится только для объектов, у которых есть
  `draw`.
- **`wm.global` — оконные хоткеи вне фокуса.** Глобальный `on_key_down` получает
  тот же `event` (включая `event.windows` — снапшот клиентских окон с
  `id`/`visible`/`z`/`focused`/`rect`/`attributes`) и возвращает `windows = {
  { id, visible?, rect?, set?, focus?, raise?, close? } }`. `set` пишет
  атрибуты через inline + autosave; `id = 0` фокусирует root и снимает keyboard
  focus. Rust применяет действия, ставит `rect`-изменения в `resized_windows` и
  шлёт `xdg_toplevel.configure`. Workspace/minimize/maximize — это атрибуты окна
  (`workspace`, `minimized`, `maximized`, `restore_rect`), а не состояние ядра.
- **Workspace-бар — обычный Lua-объект.** Тип `workspace-bar` рисует слоты из
  `current_workspace`, клик по слоту вызывает `switch_workspace`; Shift+Tab
  передаётся как `event.shift` и листает стек назад. Maximize пересчитывается
  на resize через `layout_rules.window` по атрибуту `maximized`, без Rust-кода.
- **Панель в `default.lua` — меню, workspace-bar, title, taskbar, clock,
  session.**
  Слоты считает `panel_slots(width)`, поэтому на 1920 и на узких выходах виджеты
  не перекрываются (title/taskbar схлопываются в нулевую ширину, остальные
  остаются). `clock` — `on_timer` 1 с, метка живёт в Lua-upvalue, а не в
  атрибуте, чтобы не писать `user.json` каждую минуту. Кнопка питания
  (`session-button`) закреплена в правом углу, часы стоят слева от неё, слоты
  сжимаются на узких выходах; `session-menu` — обычный scene-объект под кнопкой
  с пунктами Log out / Reboot / Shut down / Suspend, которые вызывают
  `wm.session` с фиксированным именем. Версия OuroborosWM рисуется в футере меню,
  отдельного `version-chip` на рабочем столе нет. Оба меню закрываются по `Esc`,
  клику по панели/окну/рабочему столу, и не открываются одновременно.
  `taskbar` строит элементы из `ctx.all_windows` (фильтр по workspace) и
  переиспользует rect'ы в `on_pointer_down`; minimized-окна остаются в списке,
  приглушены и клик возвращает их. `launcher` — обычный scene-объект
  (`visible=false`), меню-кнопка или Super переключает его; Super срабатывает
  только на чистом release, поэтому Super+key не открывает launcher. Это Rofi-подобный
  вертикальный список 520×420: приложения из `wm.apps()` (XDG `.desktop`),
  fuzzy-subsequence по name и точная подстрока по keywords/executable (comment
  в поиске не участвует) + frecency из `launch_count`/`last_launch_age`,
  прокрутка по `launcher_rows()`.
  Enter/клик запускают `wm.launch_app(entry.id, config.launcher.terminal)`,
  стрелки/Tab/PageUp/PageDown/Home/End двигают выбор и скроллят его в вид,
  Backspace правит, Esc очищает/закрывает. Иконка — PNG из XDG icon theme
  (резолвится по `.desktop` Icon, id и имени, 48 px), затем встроенные
  `icon-terminal|files|browser`, иначе буквенная плитка. Под карточкой лежит отдельный
  `launcher-scrim` на весь output, поэтому клик вне модалки не проходит в
  клиент, а закрывает её. Ошибка запуска логируется. `floating_apps`/`floating_titles` и
  `place_window` — оконные правила: диалоги центрируются, остальные каскадом;
  Wayland отдаёт `app_id` после `window_open`, поэтому `on_window_restore`
  центрирует диалог, когда имя стало известно. `--init-config` пишет встроенный
  `assets/default.lua` в конфиг-путь; README — входная точка для пользователя.
- **`draw` возвращает локальные команды.** `{ x, y, width, height, color,
  material?, z? }`, `{ text, x, y, size, color, material?, z? }`,
  `{ texture = true, x, y, width, height, tint?, z? }` для собственной
  поверхности клиента и `{ image = name, x, y, width, height, tint?, z? }` для
  ассета `wm.image`; координаты отсчитываются от rect объекта. У `image` rect
  обязан быть конечным и положительным, имя резолвится через карту
  `Workspace` (неизвестное/битое — один лог и пропуск команды, объект жив).
  Ошибка или неизвестный материал изолируются до объекта (fallback на обычный
  `push_object`); кастомный материал на тексте не поддерживается.
- **`wm.material` — только `.spv`.** Байты читаются через asset-whitelist
  (корень — каталог конфига) либо `builtin:<name>` (`builtin:sea.vert|frag`
  встроены в бинарь), GLSL в рантайме не компилируется. Регистрация идёт один
  раз в `Workspace::ensure_materials`; ошибка материала не роняет кадр.
  Кастомный шейдер получает 48-байтовый push-constant блок: `time`, `width`,
  `height`, `reserved` и восемь параметров. Имена параметров задаются в
  `wm.material(... parameters = { "speed", ... })`, значения — в обычном
  стиле объекта `shader = { speed = 1.0, ... }`; список или массив в стиле
  заполняет слоты позиционно. В рендерер это идёт как `DrawCommand::ShaderQuad`
  (только когда есть ненулевые параметры), так что новый материал не требует
  Rust-кода. Built-in пайплайны блок игнорируют. Стилевое свойство
  `shader_scale` (0.25..1.0) включает half-res путь: `SceneRenderer::prepare_scene`
  рисует материал в offscreen-текстуру уменьшенного размера и композитит её
  LINEAR-фильтром; значения вне диапазона трактуются как 1.0. Анимированный
  материал сам кадры не запрашивает: объект должен держать `on_frame` +
  `frame_interval`, иначе presenter остановит idle-кадры и картинка замрёт.
  `builtin:wake.vert|frag` — пример динамического материала: desktop draw
  передаёт в `params` предыдущий/текущий центр каждого `ctx.windows` и затухающую
  энергию, поэтому движущееся окно оставляет волновой след без Rust-кода и без
  специальной ветки для окон.
- **`wm.image` — PNG через тот же asset-whitelist.** `wm.image(name, path)`
  объявляется в `ui()`; `path` читается через whitelist, а `builtin:<name>`
  берёт встроенный ассет (`builtin:wallpaper` из `assets/wallpaper.png`,
  `builtin:icon-terminal|files|browser` из `assets/icons/*.png`,
  `include_bytes!`). Пустое/дублирующееся имя — ошибка загрузки; PNG
  декодируется в RGBA8 один раз, битый/пустой файл тоже ошибка загрузки.
  `UiConfig`/`AppliedUi` отдают `Vec<UiImage>`; `Workspace::ensure_images`
  загружает их в `SceneRenderer::textures_mut()` как `R8G8B8A8_UNORM` и держит
  `name -> TextureId` (ошибка загрузки запоминается как `None`, ретрая нет).
  После пересоздания рендерера вызывай `Workspace::reset_images` — `TextureId`
  принадлежит конкретному `SceneRenderer`.
- **Стилевые ассеты generic-объекта.** `background_image` (имя `wm.image`)
  рисуется внутри rect поверх `background` и под рамкой/текстом; отсутствующая
  картинка логируется один раз и оставляет фон. `background_fit` —
  `stretch` (по умолчанию) или `contain` (вписывание с сохранением пропорций);
  `tile` документированно падает в `stretch` с одним логом, потому что общий
  сэмплер `CLAMP_TO_EDGE` не умеет repeat. `icon` у `button` и `source` у
  `icon` рисуют картинку 16 px у левого края; `material` (String) выбирает
  зарегистрированный SPIR-V для фона объекта, неизвестный — default-материал с
  логом. `config.desktop.wallpaper` — имя `wm.image`, которое рисуется
  full-screen над непрозрачным `config.desktop.background` и под всеми
  объектами (`DESKTOP_BACKGROUND_Z + 1`).
- **Градиент, тень и прозрачность generic-объекта.** `background_gradient` —
  вертикальный переход из двух цветов: список `{ "#top", "#bottom" }` или map
  `{ from = ..., to = ... }`; рисуется `DrawCommand::Custom` на basic-материале
  внутри rect, поверх `background` и под image/рамкой/текстом, без нового
  шейдера. Кривая форма логируется один раз и оставляет плоский фон.
  `shadow` (цвет, пропускается при `a == 0`) и `shadow_offset` (список `{x,y}`
  или map, по умолчанию `{0,4}`) дают простую тень без blur одним quad'ом на
  `z - 1`. `opacity` (0..1) умножает alpha `background`/градиента/рамки; текст
  и `background_image` не масштабируются. Всё это только generic-renderer:
  объект с собственным `draw` рисует градиент/тень сам (в `default.lua` — полосы
  для taskbar/launcher и offset-quad для окон).
- **Визуальные свойства — только через схему.** `ShellTypes::with_visual_attributes`
  добавляет общий набор (`background`, градиент, тень, image/fit, opacity,
  `material`, `shader`, `shader_scale`) всем built-in типам, а `wm.type`
  применяет его к Lua-типам. `AttributeKind::Structured` принимает JSON-массив
  **или** объект (`background_gradient`, `shadow_offset`, `content_inset`).
  `ui-ir::Validator` проверяет `wm.spawn`/`wm.style` до мутации дерева:
  неизвестный тип/атрибут/свойство/значение — ошибка загрузки. Не добавляй
  style-only свойства и не обходи валидатор; новое визуальное свойство — запись
  в общей схеме, после чего оно доступно инспектору.
- **Computed пишется только в схему.** `StyleRuntime::compute` кладёт в
  `Inspector::set_computed` лишь свойства, объявленные в схеме типа.
  `set_computed` отвергает неизвестные атрибуты — не обходи этот фильтр и не
  используй его как публичный API правки стилей.
- **Inline-правки выше слоя `User`.** `StyleEngine::set_inline` ранжируется выше
  `User`; после правки пересчитывай каскад и не сохраняй computed. Перед
  перезаписью computed вызывай `clear_computed`, иначе останутся старые значения.
- **Автосохранение:** debounce, запись во временный файл + atomic rename; не
  сохраняй computed/производные поля. Ошибка записи логируется, live-состояние
  не откатывается.
- **Изоляция Lua:** каждый вызов — через `pcall`; ошибка не роняет композитор.
  Зависание ограничивай instruction budget.
- **Геометрия — только `GeometryProposal`.** Layout, действия, drag/resize,
  restore, fullscreen, popup/layer/X11-адаптеры идут через
  `Workspace::apply_geometry`/`apply_geometry_proposal`; `Validator` проверяет
  известный target и finite/non-negative rect, затем `write_geometry` меняет
  дерево. Политику (тайлинг, клампы, min-size) по-прежнему задаёт Lua; ядро
  только структурно валидирует всю пачку и не выбирает геометрию. Не вызывай
  `tree.set_rect` напрямую — это обход контракта.
- **Self-inspection:** инспектор — объект, поэтому обход дерева должен иметь guard
  от циклов и не рекурсировать в собственные производные буферы.
- **Инспектор не сканирует дерево каждый кадр:** обновления через подписки/диффы.
- **Custom SPIR-V:** валидируй модуль при загрузке (entry points, interface,
  лимиты); ошибка материала изолируется до объекта/типа, не до композитора.
- **Vulkan loader живёт в `VulkanContext`.** Не держи `ash::Entry` в локальной
  переменной: его Drop выгружает `libvulkan`, и последующее уничтожение
  instance/device падает. `GraphicsPipeline<'a>` заимствует контекст — RAII
  гарантирует порядок destroy.
- `unsafe_code` включён как `deny` на workspace; исключения — модули
  `renderer/src/{vulkan,gpu,offscreen,texture,swapchain,pass}.rs`,
  `ouroboroswm/src/{compositor,window,screencopy}.rs` и
  `backend-drm/src/{vulkan,login}.rs` через `#[allow(unsafe_code)]`.
  `screencopy` — только потому, что Smithay отдаёт shm-пул сырым `*mut u8`;
  указатель оборачивается в срез ровно на время `with_buffer_contents_mut`.
  Не расширяй список на новые модули без реальной необходимости.
- **DRM fd принадлежит Vulkan после acquire.** RADV закрывает fd, переданный в
  `vkAcquireDrmDisplayEXT`. `backend-drm` делает `dup` и передаёт владение через
  `into_raw_fd`; нельзя отдавать fd самого `Card`, иначе KMS-restore получит
  `EBADF` и `OwnedFd` упадёт с IO Safety violation.
- **Устройства открываются через `SessionBackend`.** `--drm` по умолчанию идёт
  через libseat (`LibSeatSession`); `Card` и libinput закрывают fd через тот же
  backend, иначе seatd не освободит устройство. С libseat не вызывай
  `drmSetMaster`: seatd/logind выдаёт уже master-capable fd и сам управляет
  handoff'ом. Прямой TTY-путь (`OUROBOROSWM_DRM_DIRECT=1`) наоборот сам вызывает
  `drmSetMaster` (`EINVAL` = уже master) и release. На pause `DrmSession`
  закрывает `Card` через сессию, на activate открывает его заново по сохранённому
  пути; libinput делает то же через `suspend`/`resume`. VT-события приходят из
  `LibSeatSessionNotifier` в `DrmApp::poll_session`. `LIBSEAT_BACKEND=logind|seatd`
  читает сам libseat.
- **`RecordedFrame` живёт до конца submission.** `pass::record_scene` держит
  framebuffers и vertex buffers; дропай guard только после `wait_for_fences`.
  Иначе драйвер читает освобождённую память, и все draw-тесты падают.
- **Winit-контекст утекает намеренно.** `window.rs` делает `Box::leak` для
  `VulkanContext`, чтобы `Swapchain<'static>` и `SceneRenderer<'static>` не
  были самоссылающимися. Один контекст на процесс — это допустимо; не плоди
  утечки на каждый кадр/ресайз.
- **Текстуры:** `TextureRenderer` владеет пулом на 64 descriptor set и пайплайном.
  Не создавай `VkDescriptorSet`/sampler в обход. `upload` принимает только
  4-байтовые RGBA/BGRA и копирует данные сразу: указатель из
  `with_buffer_contents` жив, только пока работает колбэк.
- **UV ↔ Vulkan:** NDC `y=-1` — верхняя строка кадра. У shm-буфера Wayland
  верхняя строка соответствует `v=0`, поэтому `v=0` крепится к `y=-1`, иначе
  изображение перевёрнуто. Для `Scene` с top-left координатами: `y=0` даёт
  NDC `-1`, `y=height` даёт `+1`; не используй OpenGL-формулу `1 - 2*y/h`.
- **`SceneRenderer` рисует `Quad`, `Text` и `Custom`.** Текст идёт через
  глиф-атлас (`renderer/src/text.rs`, встроенный Noto Sans). `Custom` — indexed
  geometry с logical top-left координатами; кастомные SPIR-V-материалы работают
  на всех типах команд. Пустые/нефинитные прямоугольники скипаются.
- **shm-buffer забирай до `on_commit_buffer_handler`.** Он потребляет
  `SurfaceAttributes::buffer`; после вызова буфера уже нет. Копируй пиксели в
  колбэке `with_buffer_contents` и не храни указатель. Сразу после копирования
  вызывай `buffer.release()`: Smithay не увидит забранный буфер и не освободит
  его, клиент исчерпает shm-пул и зависнет после первых кадров.
- **`zwp_linux_dmabuf_v1` — linear ARGB/XRGB, импорт в Vulkan.** Глобал
  регистрируется через Smithay `DmabufState`/`DmabufHandler` и рекламирует
  только `DRM_FORMAT_MOD_LINEAR` с `Argb8888`/`Xrgb8888`. `capture.rs` строит
  `DmabufImage` (dup fd, offset, stride), а `Presenter::upload_pending`
  вызывает `TextureRenderer::import_dmabuf`: external `VkImage` с explicit
  modifier, импорт fd через `VK_EXT_external_memory_dma_buf`, копирование в
  owned texture и `wl_buffer.release()` после fence. XRGB получает alpha=1 во
  view, иначе текстура становится прозрачной. Multi-plane и произвольные
  modifier'ы, dmabuf-курсоры и dmabuf-DnD-иконки не поддержаны; explicit fence
  sync нет — считаем, что клиент закончил запись до commit.
- **Рамка окна рисуется поверх текстуры.** Заголовок — `title_background` /
  `title_color` / `title_height` из схемы `window` (тема ставит 30 px; fallback
  Lua — `TITLEBAR_HEIGHT = 30`), затем `border_color` / `border_width`. Текстура
  клиента идёт под ними; не возвращай старый порядок, иначе рамка и заголовок
  снова окажутся скрыты.
- **Titlebar-геометрия — одна функция на draw и hit-test.** `window_buttons(self)`
  считает три 20 px контрола на общей базовой линии (4 px gap, 8 px отступ
  справа); `push_window_icon` рисует иконки примитивами, а не глифами шрифта.
  Заголовок центрируется по вертикали и обрезается `fit_text` до `x` первого
  контрола. Полоса градиента заканчивается ровно на `title_height`; не добавляй
  полупрозрачные hairline-квады поперёк заголовка и не рассинхронизируй
  нарисованный rect с hitbox'ом. Hover/press-подсветка хранится в Lua
  (`window_button_hover`/`window_button_pressed`); действие выполняется на
  `on_click`, а `on_pointer_down` только вооружает кнопку, поэтому увод
  курсора отменяет клик.
- **Ввод идёт через winit → evdev.** `window.rs::map_key` переводит
  `PhysicalKey::Code` в Linux-сканкоды, `map_button` — в `BTN_*`; неизвестные
  клавиши/кнопки игнорируются. Не привязывайся к `KeyCode` в compositor.
- **Tap-to-click включает композитор.** libinput по умолчанию не генерирует
  `BTN_LEFT` на тап. `backend-drm/src/input.rs` на `DeviceEvent::Added` для
  pointer-устройства с `config_tap_finger_count() > 0` вызывает
  `config_tap_set_enabled(true)` и `config_dwt_set_enabled(true)`. Не убирай
  это: без него тачпад в `--drm` остаётся без ЛКМ.
- **Все клавиатурные коды — raw evdev.** `Protocol::key` сам добавляет XKB-offset
  (`+8`) для `smithay::Keycode`; backend-drm/libinput и winit передают evdev без
  смещения. Не добавляй `+8` в бэкендах и не сравнивай с XKB-кодами.
- **Инспектор — обычное поддерево типа `inspector`.** `F12` создаёт/показывает
  overlay справа, `Esc` прячет. `↑/↓` выбирают объект, `PageUp/PageDown` —
  страница, `←/→` — атрибут, колесо мыши скроллит список, `Space` сворачивает/
  разворачивает узел, `c` переключает source/computed. `-`/`=` меняют значение
  (bool/enum), `Enter` переключает bool/enum или открывает текстовый редактор
  для `Color/String/Int/Float/Asset` (Enter — commit, Esc — cancel, Backspace —
  удалить). Цвет — `#RRGGBB`/`#RRGGBBAA` (решётка необязательна, нижний регистр).
  `f` включает фильтр по label/id (Enter применить, Esc очистить); `r`
  сбрасывает inline-override выбранного атрибута к каскаду. Пока
  `inspector_typing()` (редактор или фильтр), ввод не уходит клиенту.
  `Ctrl+Z`/`Ctrl+Y` — undo/redo правок инспектора. Мышь выбирает строки,
  повторный клик активирует атрибут; клики внутри overlay не уходят клиенту.
  Source-правки идут через `set_inspector_attribute` (inline + autosave),
  computed не сохраняется; `*` отмечает override. История undo — in-memory,
  лимит задаётся `OUROBOROSWM_UNDO_LIMIT` (по умолчанию 128, максимум 10 000),
  только правки инспектора (Lua `set` не записывается). `List/Map` редактируются
  как JSON (массив/объект). Не добавляй отдельный привилегированный UI-слой.
- **Внешний инспектор — Unix-socket JSON-lines.** `crates/ouroboroswm/src/ipc.rs`
  слушает `OUROBOROSWM_INSPECTOR_SOCKET` (по умолчанию
  `$XDG_RUNTIME_DIR/ouroboroswm-inspector.sock`, `off` отключает) только у
  config-driven frontends. Методы `ping/tree/get/set/reset`; запрос
  `{id, method, path?, property?, value?}`, ответ `{id, ok, result|error}`.
  `ObjectPath` — стабильный ключ (`type:name`, `type#index`, `/`-разделитель,
  escapes `%25/%2F/%3A/%23`), не `ObjectId`. `set`/`reset` идут через
  `set_inspector_attribute`/`reset_inspector_attribute` (inline + autosave) и
  применяются к сцене. Push-событие `tree_changed` рассылается после изменений,
  `ping` отдаёт `protocol_version`/`features`; клиент может опрашивать `tree`
  как fallback. `VIEW_FORMAT_VERSION=1` без гарантии совместимости. Отдельный
  GUI: `cargo run -p ouroboroswm-inspector -- --socket PATH` (или env); дерево,
  атрибуты, undo/redo, diff с default, выбор сокета, List/Map JSON и push с
  polling-fallback. Autosave остаётся на стороне композитора.
- **Hit-test: topmost = максимальный `(z, id)`.** `topmost_object` сортирует
  окна по `(z, id)`, поэтому явный `set_z` поднимает окно выше; при равном z
  побеждает более новый `ObjectId`. Не обходи дерево в другом месте. Клик по
  окну двигает keyboard focus, координаты указателя переводятся в surface-local.
- **Интерактивные окна — политика в Lua, Rust применяет координаты.** Заголовок,
  края и минимальные размеры определяет `wm.behavior("window", ...)` в
  `assets/default.lua`; обработчик возвращает `{ capture = true, rect = {...} }`.
  Rust только hit-test'ит, шлёт `pointer_*` и применяет `rect`; захваченный
  объект получает `pointer_move`/`pointer_up` до отпускания вне своего rect.
  `event.screen` даёт размер root, `event.local_x`/`event.local_y` — координаты
  внутри объекта. Толщина края — стилевой атрибут `window.resize_grip` (по
  умолчанию 16 logical px, минимум 6), верхняя кромка принадлежит заголовку.
  `Workspace.drag` и `interaction.rs` удалены — не возвращай зоны/кламп в Rust.
  `content_inset` (map `{top,right,bottom,left}` или массив) отделяет chrome от
  клиента: `Workspace::content_rect` отдаёт область поверхности, `configure`
  шлёт клиенту её размер/позицию, сцена рисует `Surface` только там, а
  `window_at` не отдаёт клиенту клики по заголовку/рамке. Не рисуй текстуру на
  весь rect окна — это снова спрячет 30 верхних строк контента. CSD-клиентам
  отвечаем `ServerSide` через `zxdg_decoration_manager_v1`, иначе они рисуют
  второй titlebar внутри нашего.
- **`fullscreen` — такой же Lua-атрибут, как `maximized`.** `WindowConfigure`
  выставляет `xdg_toplevel::State::Fullscreen`, `layout_rules.window` растягивает
  окно на весь output, а `raise_window` поднимает fullscreen на `8000..8999`
  (выше панели/слоёв, ниже overlay/инспектора/курсора). Дефолтный конфиг
  переключает по `Alt+F11`; выход возвращает `fullscreen_restore`, а вход из
  maximized — исходный floating rect. Не добавляй отдельный Rust-путь для
  геометрии fullscreen.
- **Клиентские `move`/`resize` — те же Lua-события.** `xdg_toplevel.move`/
  `resize` и X11 EWMH `move_request`/`resize_request` диспатчатся напрямую окну
  как `on_window_move_request`/`on_window_resize_request`; `event.edges` —
  `left/right/top/bottom` и комбинации. Обработчик возвращает
  `{ capture = true }`, Rust ставит `pointer_capture`; следующий release
  заканчивает drag. `poll_xwayland` сразу устанавливает capture, не дожидаясь
  следующего Wayland-тика. Политика остаётся в Lua.
- **`wl_surface.set_input_region` учитывается в hit-test.** `window_at`
  перебирает окна сверху вниз и берёт первое, чей input region содержит точку;
  пустой/вычтенный регион пропускает клик к окну ниже. Регион задан в
  surface-координатах, поэтому к точке уже добавлен `set_window_geometry`.
  Не возвращай простой `max_by_key(z,id)` без проверки региона.
  При ресайзе `Protocol::configure_window` шлёт `xdg_toplevel.configure` с новым
  размером (throttle по последнему размеру), иначе клиентская текстура просто
  растягивается и шрифт мылится.
  Нажатие на клиентское окно фокусирует и поднимает его только если этого
  потребовал Lua-обработчик (`focus=true`/`raise=true`); попапы не поднимаются
  этим путём. Оформление окна (заголовок, рамка, фокусная подсветка, текстура
  клиента) целиком задаётся `wm.behavior("window", { draw = ... })` в
  `assets/default.lua`; `Workspace::scene` больше не имеет отдельной ветки для
  клиентских окон. Обычная рамка — `border_color`/`border_width`, фокусная —
  `focus_border`/`focus_width` из стиля. Кнопки titlebar (minimize/maximize/
  close) — те же Lua-команды `draw`; их прямоугольники считает
  `window_buttons(self)`, а `on_pointer_down` проверяет их до drag/resize.
  Нажатие только запоминает кнопку; `windows`-действие уходит из `on_click`
  после release на той же кнопке. Не переноси эту геометрию в Rust.
  `Alt+F4`/`Alt+Tab`/`Alt+1..9`/`Alt+F9`/`Alt+F10` не хардкодятся в Rust:
  дефолтный `wm.global` возвращает `windows`-действия, а
  `Protocol::drain_window_requests` шлёт `xdg_toplevel.close` через
  `State.toplevels` и конфигурирует изменённые размеры. После dispatch
  `sync_keyboard_focus_if_changed` зеркалит Lua-фокус в Smithay. Окно должно
  оставаться в `toplevels` до `toplevel_destroyed`.
- **`visible` — механизм протокола, политика — в Lua.** `WindowAction.visible`
  меняет только дерево; `Workspace::take_visibility_changes` отдаёт последнее
  значение на объект, `Protocol::drain_window_requests` шлёт один configure.
  Скрытое окно получает `xdg_toplevel::State::Suspended`, видимое — без него;
  `Activated` выводится только из `tree.focused()`, поэтому
  `Activated|Suspended` вместе не уходят, а окно, потерявшее фокус, тоже
  получает configure из `sync_keyboard_focus_if_changed`. Это advisory: окно не
  unmapped, размер не обнуляется, роль не уничтожается и не закрывается.
  `State::configured_windows` сравнивает `(size, visible, activated, maximized)`,
  поэтому смена видимости при том же размере всё равно шлёт configure, а повтор
  неизменного состояния — нет; pointer-drag сбрасывает запись точечно.
  `WindowConfigure::with_maximized` читает computed-атрибут `maximized` и
  выставляет `xdg_toplevel::State::Maximized`; атрибут применяется и при
  неизменном rect, чтобы клиент увидел состояние.
  X11-объекты вместо configure-состояний получают `X11Surface::set_hidden`,
  когда `is_hidden()` разошёлся с видимостью. После hot reload
  `resync_window_configures` чистит кэш и пересылает состояние всем окнам,
  иначе мог бы остаться чужой `Suspended`. `window_open`/`window_restore`
  проходят ту же очередь, потому что `Protocol::poll`/`poll_xwayland` дренят её
  до следующего кадра. Клиентский `WM_CHANGE_STATE` (`minimize_request`)
  диспатчится как `on_window_minimize_request` только самому окну (без
  всплытия), а политику задаёт Lua через обычный outcome; `assets/default.lua`
  переиспользует `minimize_window`, поэтому Alt+F9, кнопка titlebar и запрос
  клиента сходятся в одно действие.
- **Курсор — XCursor-тема или клиентская поверхность.** `State.cursor_status`
  хранит последний `CursorImageStatus` из `wl_pointer.set_cursor`:
  `Hidden`, `Named(icon)` или `Surface(wl_surface)`. `cursor.rs` грузит
  `XCURSOR_THEME`/`XCURSOR_SIZE`, пробует `icon.name()` и `alt_names()` (плюс
  fallback на `left_ptr`), а при отсутствии темы — `Adwaita`, `breeze_cursors`,
  `breeze`. Клиентская cursor-поверхность копируется в `CursorFrame` до
  `on_commit_buffer_handler`; буфер, закоммиченный до `set_cursor`, лежит в
  `cursor_candidates` и подхватывается при назначении роли. `Presenter` рисует
  либо themed-текстуру, либо текстуру клиента (`buffer_scale` + hotspot) на
  `z = i32::MAX`; `Hidden` убирает курсор. Точка клика — `state.cursor`, то есть
  hotspot, а не центр спрайта. Поддерживается только shm-буфер курсора;
  `buffer_scale`/hotspot учитываются, но анимационные кадры XCursor
  (несколько `Image.delay`) не проигрываются. Если ничего не загрузилось,
  остаются две заглушки-квада. Системный курсор скрыт через
  `window.set_cursor_visible(false)`, видимость переключают
  `CursorEntered`/`CursorLeft` (`App.cursor_visible`).
- **Popup — обычный объект сцены.** `new_popup` находит родителя через
  `get_parent_surface` + `windows`, строит rect из `positioner.get_geometry()`
  относительно родителя, вызывает `Shell::spawn_popup`, кладёт z =
  `parent.z + popup.z_offset` (стилевой атрибут, по умолчанию 1000) и шлёт
  `send_configure`. `popup_destroyed` удаляет объект и
  mapping. Popup живёт в том же `windows: HashMap<WlSurface, ObjectId>`, поэтому
  shm-текстура, commit и hit-test работают без отдельного пути. Popup grab
  хранится в `State.popup_grab`: `grab` фокусирует popup, клик вне его rect
  шлёт `send_popup_done` и возвращает фокус родителю, `popup_destroyed` чистит
  grab. Pointer constraints (locked/confined) реализованы в `compositor.rs`:
`zwp_pointer_constraints_v1`, `State.constraints`, clamp/freeze в `pointer_motion`,
popup grab имеет приоритет. IME реализован: `zwp_text_input_manager_v3` +
`zwp_input_method_manager_v2`, фокус синхронизируется через
`State::set_keyboard_focus`/`FocusState`; Smithay пересылает commit/preedit,
своего IME UI нет.
- **Clipboard/DnD — протокол в Rust, фокус следует за клавиатурой.**
  `DataDeviceState` (`wl_data_device_manager`) и `PrimarySelectionState`
  (`zwp_primary_selection_device_manager_v1`) живут в `State`. Любая смена
  keyboard focus проходит через `sync_selection_focus`: клиент получает
  clipboard/primary focus, X11-таргет его очищает. Smithay сам отклоняет
  `set_selection` от нефокусированного клиента. Wayland-DnD стартует
  `DnDGrab` для `GrabType::Pointer`; touch-DnD использует `DnDGrab::new_touch`
  с `TouchGrabStartData`; `FocusTarget::DndFocus` делегирует в
  `WlSurface`/`X11Surface` через `SceneOfferData`. Touch-события libinput идут
  через `TouchHandle<State>` (`touch_down/motion/up/cancel/frame`), координаты
  уже logical; DnD-иконка следует за пальцем для touch-drag (`State.touch_dnd_pos`)
  и за курсором для pointer-drag.
  Иконка drag'а рисуется из shm-кадра (`State.dnd_icon`/`dnd_icon_frame`);
  зарегистрированы `wlr_data_control` и `ext_data_control`. X11↔Wayland
  clipboard/primary-мост живёт в `xwayland/selection.rs` +
  `compositor/selection.rs`: XWM `new_selection`/`send_selection` и Wayland
  `new_selection`/`send_selection` зеркалят владельца и переносят только
  текстовые MIME (`UTF8_STRING`, `TEXT`, `STRING`, `text/plain*`), включая X11
  INCR; не-текстовые selection'ы не рекламируются.
- **Touch → Lua UI.** `EventKind` содержит `touch_down/move/up/cancel`, в
  событии есть `event.touch_id`. Если у типа/объекта нет touch-обработчика,
  `BehaviorRuntime` падает обратно на pointer-handler (`TouchDown→PointerDown`,
  `TouchMove→PointerMove`, `TouchUp→PointerUp`), поэтому старые конфиги
  работают без дублирования. `Protocol.touch_lua` прибивает слот к topmost
  объекту: обработанный touch или non-window target не уходит клиенту;
  необработанный touch по клиентскому окну идёт в Smithay. На `touch_up` без
  capture и при том же объекте синтезируется `Click`, поэтому tap работает как
  ЛКМ. Инспектор перехватывает touch через `handle_inspector_pointer` и
  проглатывает всю последовательность. `touch_cancel` и hot reload чистят
  `touch_lua`. DnD-иконка у пальца при touch-drag и у курсора при pointer-drag.
- **Touchpad gestures — libinput в Lua `on_gesture` или клиенту.**
  `backend-drm` переводит libinput Swipe/Pinch/Hold в `InputEvent::Gesture`
  (`kind`, `phase`, `fingers`, `dx`, `dy`, `scale`, `rotation`, `cancelled`,
  `time_usec`); `dx`/`dy` есть только у update, `scale`/`rotation` — у pinch
  update, `cancelled` — у end. `Protocol::pointer_gesture` на Begin предлагает
  жест глобальному `on_gesture`: если Lua вернул consumed, вся последовательность
  (begin/update/end) остаётся в Lua и клиент не получает ни одного события; иначе
  begin/update/end идут через `State.pointer` в `zwp_pointer_gestures_v1` для
  focused surface. Маршрут (`Idle`/`Lua`/`Smithay`) фиксируется на Begin и
  сбрасывается на End и при hot reload, поэтому update/end не могут сменить
  владельца на середине жеста. `EventKind::Gesture` — только глобальный:
  `parse_behavior` отвергает `on_gesture` на `wm.type`/`wm.spawn`/`wm.behavior`.
  `Workspace::dispatch_gesture` берёт focused → object_at → root и применяет
  outcome, поэтому `windows`-действия работают. `default.lua` claim'ит только
  `swipe` с `fingers >= 3`: копит `dx`/`dy` в Lua-upvalue, на end сравнивает с
  порогом, который масштабируется от высоты выхода (`clamp(height * 0.14, 120,
  260)`, а не сырые 150 units). Горизонтальный свайп переключает workspace
  (влево — следующий, вправо — предыдущий); вертикальный вверх максимизирует
  focused-окно, вниз — сворачивает. 2-finger pinch/swipe не claim'ятся и уходят
  клиенту.
  `zwp_pointer_gestures_v1` регистрируется в `State` (`_pointer_gestures_state`).
  В `--window`/`--compositor` touchpad-жестов нет: libinput есть только у `--drm`.
- **Tablet/stylus — только инструмент, pad не поддержан Smithay.**
  `zwp_tablet_manager_v2` регистрируется через `TabletManagerState`; libinput
  tablet-события (`proximity`, `motion`, `axis`, `tip`, `button`) идут в
  `compositor/tablet.rs` через `TabletToolHandle`, координаты logical, фокус —
  общий hit-test с surface-origin. Frame шлётся после каждого tool-события.
  `zwp_tablet_pad_v2` в Smithay отсутствует, поэтому pad buttons/rings/strips
  не транслируются. Pen не эмулирует `wl_pointer`; X11 tablet-события не получает.
- **Layer-shell — такие же объекты сцены, без привилегированного слоя.**
  `zwlr_layer_shell_v1` регистрируется через `WlrLayerShellState` в `State`.
  `new_layer_surface` выбирает output (явный `wl_output`, иначе output под
  курсором/ближайший/первый), создаёт объект типа `layer` под root, кладёт
  surface→object в `State.windows` и запись в `State.layers`. Поэтому
  shm-capture, commit, текстура, hit-test и frame callbacks идут общим путём, а
  рисует объект обычный fallback `push_object` + `push_surface`.
  Геометрия — чистая `layer_placement` (`output rect` + anchor + margin +
  requested size; margin только у заякоренных краёв, размер клампится, 0 =
  половина, оба параллельных якоря = растянуть). Z задаётся только слоем:
  desktop-фон `-10000`, `background -2000`, `bottom -1000`, окна `0`, панель
  `1000`, `top 2000`, `overlay 9000`, инспектор `10000`, курсор `i32::MAX`.
  Initial configure уходит на первом commit (клиент успевает прислать set_*),
  `ack_configure` и последующие commit пересчитывают rect и шлют новый
  configure только при смене выбранного размера; `set_layer` меняет z; surface
  без buffer скрыт и не участвует в hit-test. Resize единственного
  window-выхода идёт через `Protocol::resize_output` (обновляет rect/mode и
  пересчитывает layer-геометрию).
  Схема `layer`: `namespace`, `layer`, `anchors` (`top|left|...`),
  `margin_top|right|bottom|left`, `exclusive_zone` (-1 dont-care, 0 neutral,
  >0 exclusive), `exclusive_edge`, `exclusive_inset` (дистанция с margin),
  `keyboard_interactivity`, `output`. Protocol-значения пишутся как source
  (как `title`/`app_id`), Lua читает их из layout-снапшота.
  **Exclusive zone не двигает окна в Rust** — это политика Lua.
  Keyboard: `exclusive` на `top`/`overlay` фокусируется при появлении buffer;
  `none` не фокусируется кликом; `ondemand` отложен (клик фокусирует, но
  автоматической политики нет). Layer popup создаётся через
  `WlrLayerShellHandler::new_popup` и общий popup-путь: xdg `get_popup` с
  parent=nil видит родителя только после layer `get_popup`.
  При hot reload `State.layers` переживает пересборку, object id
  переставляется из `State.windows`; `layer_destroyed`/`destroyed` чистят
  mapping, grab и keyboard focus.
- **Output hotplug — пересборка без перезапуска.** `DrmApp` слушает udev
  (`MonitorBuilder::match_subsystem("drm")`); `Add|Remove|Change` сразу
  запускает проверку, а раз в секунду остаётся fallback-опрос
  `select_outputs()` по именам/таймингам. Изменение идёт через
  `Protocol::replace_outputs`: существующие `wl_output` переиспользуются
  по имени, исчезнувшие глобалы удаляются, `state.layers` перемапливается по
  имени, desktop bounds и Lua-layout пересчитываются. Новый `Gpu` (surface +
  swapchain на выход) строится, пока старый ещё жив; при любой ошибке новый
  набор освобождается и остаются текущие выходы. При resume список коннекторов
  обновляется заново. Per-output damage пока не сделан.
- **Fractional scaling — logical desktop, physical output.** `config.desktop.scale`
  задаёт глобальный масштаб; `OutputInfo.width/height` остаются physical-режимом,
  а `OutputInfo::rect()`/`logical_size()` — logical-геометрией (`width/scale`).
  `Scene::scaled` переводит logical-сцену в physical-пиксели перед present,
  screencopy и `--dump-frame`; курсор и Lua-layout остаются logical. `wl_output`
  получает `Scale::Fractional`, а `wp_fractional_scale_v1` сообщает preferred
  scale новым поверхностям и обновляет существующие при `replace_outputs`.
  В winit host `scale_factor` меняет масштаб через `Protocol::set_output_scale`.
  `config.outputs.<name>.scale` задаёт per-output override (глобальный
  `config.desktop.scale` — fallback); DRM раскладывает выходы по их logical
  ширине, `OutputInfo.scale` и `wl_output` получают своё значение.
  Surface привязан к выходу лениво: layer — по протокольному output, клиент —
  по максимальному пересечению rect с viewport (fallback — output под курсором,
  затем первый). `State::preferred_scale_for_surface` выдаёт scale этого выхода,
  `fractional_scales` дедуплицирует `set_preferred_scale`, а `drain_window_requests`,
  layer commit, resize/hotplug/scale change пересинхронизируют surface. Winit
  по-прежнему одно-выходной.
- **XWayland — обычные объекты `window`.** `crates/ouroboroswm/src/xwayland.rs`
  владеет `XWayland`, `X11Wm` и calloop-циклом X11-событий; фронтенды
  (`--compositor`, `--window`, `--drm`) вызывают `Protocol::start_xwayland()` и
  `poll_xwayland()` каждый тик, поэтому X11 не блокирует Wayland. `X11Wm`
  стартует из `XWaylandEvent::Ready`. Каждый managed X11-объект создаётся через
  `Shell::spawn_window`, получает `window_open`/`window_restore`, имя
  `window:<class|instance|title>` и атрибуты `title`/`app_id` из
  `property_notify`. `XWaylandShellState`/`surface_associated` связывают
  `WlSurface` с `X11Surface`; только после этого commit/`shm`-текстура идут
  общим путём через `State.windows`. Фокус — `FocusTarget::{Wayland,X11}`:
  `X11Surface` реализует `KeyboardTarget`/`PointerTarget`, поэтому ввод нельзя
  отправлять на его `wl_surface`. Lua-close и `Alt+F4` идут в
  `X11Surface::close`; `configure_request` чтит явный размер клиента, но
  позицию оставляет Lua. При hot reload X11-объекты входят в снапшот, включая
  ещё не связанные с `wl_surface`; на выходе XWayland объекты удаляются, а
  `X11Wm` не дропается до конца `State`, чтобы поздний commit не паниковал в
  `xwm_state`. DnD для X11 проксируется, Wayland-DnD не реализован (нет
  `wl_data_device_manager`).
- **Screencopy — `zwlr_screencopy_unstable_v1`, только wl_shm.**
  `ScreencopyState::new` регистрирует глобал версии 3 в `Protocol::new_inner`,
  поэтому он есть на `--compositor`, `--window` и `--drm`. Клиент получает
  `buffer`/`buffer_done` с `argb8888`; `copy`/`copy_with_damage` только ставит
  кадр в очередь, а фронтенд после презентации рендерит регион вывода
  (`output.rect + region`) тем же `SceneRenderer` в `OffscreenTarget` и копирует
  пиксели в shm внутри `with_buffer_contents_mut`, затем вызывает `release()`.
  `overlay_cursor` учитывается: курсор добавляется только при ненулевом флаге и
  видимом курсоре. `copy_with_damage` не ждёт внешнего damage-события:
  `ScreencopyState` держит `OutputDamage` на каждый output (ключ — имя), куда
  `Presenter::prepare` зеркалит уже снятый compositor-damage, не потребляя его
  и не меняя frame pacing. Первый захват после connect/hotplug/смены геометрии —
  full region; дальше damage инкрементальный (output-local buffer-координаты:
  logical-регионы умножаются на scale и клипаются), пересекающиеся регионы
  объединяются, пустой accumulator не шлёт damage вовсе. Очистка — только после
  успешного копирования в shm; все кадры одного output в батче получают один
  pre-batch snapshot. Запрос `copy` намеренно не вызывает `mark_dirty`:
  фронтенды просыпаются по `ScreencopyState::has_ready`, иначе запрос сам
  инвалидировал бы damage. `Protocol::replace_outputs`/`resize_output`/
  `set_output_scale` вызывают `sync_outputs`: исчезнувшие outputs удаляются,
  resize/move/scale начинают с full. `--compositor` без цикла презентации не
  имеет damage-регионов, поэтому перед захватом любой `dirty` инвалидирует все
  outputs (full), а после захвата флаг сбрасывается. Рендер всегда полного
  региона; сам screencopy предлагает только `wl_shm`, глобальный
  `zwp_linux_dmabuf_v1` к нему отношения не имеет.
  `--compositor` лениво создаёт offscreen-контекст при первом `copy` и держит
  последний shm-кадр каждого объекта; без Vulkan кадры получают `failed`, а
  композитор продолжает работу. Неверный буфер/размер — `failed`, повторный
  `copy` — protocol error `already_used`. В `--window`/`--drm` захват идёт после
  `present`, чтобы не задерживать видимый кадр.
- **Frame pacing: idle-кадры не презентуются.** `Presenter` держит
  `DamageTracker` + `dirty`-флаги `Protocol`/`State`; `prepare` возвращает
  `Ok(None)`, если ничего не изменилось, и frontends пропускают `present`
  (и frame callbacks). Любой ввод, commit, создание/удаление поверхности,
  смена конфига и движение курсора (старый+новый rect) помечают damage. Не
  вызывай `present` безусловно по таймеру. Если damage не `full` и протокол не
  dirty, презентуются только выходы, пересекающиеся с damage-регионами
  (`damaged_output_indices`); неизменённые выходы пропускаются целиком.
  Каждый `Swapchain` владеет persistent composition image: полный кадр
  очищает и рисует её целиком, частичный — только conservative bbox
  damage-регионов (`damage_region` в physical-координатах выхода), после чего
  composition копируется в acquired swapchain image. `record_scene_partial`
  использует `LOAD_OP_LOAD` и scissor; копирование полного изображения
  обязательно, потому что swapchain images ротируются и их старое содержимое
  не гарантировано. `composition_valid=false` (первый кадр, resize,
  hotplug/scale) и `damage.full`/`protocol.dirty()` форсируют полный кадр;
  `invalidate_composition` сбрасывает её при пересоздании. Анимированный
  full-screen материал всё равно даёт full damage на своих тиках, поэтому
  scissor не экономит его шейдер. KMS `FB_DAMAGE_CLIPS`/scissor на прямом
  scanout не сделаны: `--drm` идёт через Vulkan `VK_KHR_display`, и
  KMS-framebuffer принадлежит RADV — compositor не может приложить damage clips
  или сделать atomic page flip без отдельного прямого KMS-бэкенда.
  `OUROBOROSWM_FRAME_STATS=1` печатает статистику раз
  в 120 кадров для замеров.
- **DRM idle-loop блокируется в `poll(2)`.** `DrmApp::wait_for_events` собирает
  fd Wayland display, libinput, udev, libseat-calloop и XWayland-calloop,
  поэтому input/commit/X11/hotplug/VT будят цикл мгновенно. Таймаут — 16 ms,
  только если `Presenter::needs_frame`; иначе ближайший `Workspace::
  next_wakeup` (frame/timer/клавиатурный repeat) с потолком 250 ms для mtime
  конфига и autosave. Не возвращай фиксированный `sleep(12ms)` — это снова
  поднимет idle CPU.
- **Winit idle — через fd-proxy, не 8 ms polling.** `window.rs` создаёт
  `EventLoop<AppEvent>`, а `IdleProxy` в фоновом потоке дублирует Wayland и
  XWayland fd (`BorrowedFd::try_clone_to_owned`) и шлёт `AppEvent::Wake` при
  готовности. Ожидание — edge-triggered `epoll` (`EPOLLIN|ET`, `idle::
  EdgeWaiter`, регистрация один раз): level-triggered `poll` на постоянно
  читаемом fd будит цикл без остановки. `App::poll_sources` общий для
  `about_to_wait` и `user_event`; `wake_deadline` берёт ближайший
  frame/timer/repeat, 16 ms только при готовом кадре без дедлайна и потолок
  250 ms для конфига/autosave. Не возвращай `WaitUntil(8ms)`, не полли чужой fd
  из UI-потока и не пересоздавай epoll на каждый wait.
- **Frame callbacks — только после успешного `present`.** `Protocol::
  send_frame_callbacks_for(outputs)` вручную обходит `with_surface_tree_downward`
  и вызывает `frame_callbacks.drain(..).done(time)` после `Ok(())` из
  `Swapchain::present`; на `SwapchainOutOfDate`/ошибке не отправляй. Callback
  получают только видимые окна, пересекающиеся с реально презентованными
  выходами. Не используй `send_frames_surface_tree`: забранный до
  `on_commit_buffer_handler` буфер делает surface «unmapped» для Smithay, и все
  callbacks молча теряются — клиент зависает. Время — `start.elapsed().as_millis()`. Скрытые/свёрнутые
  окна callbacks не получают: проверяй `tree.object(...).visible()` перед
  отправкой, иначе клиент продолжает анимироваться в фоне.
- GPU-smoke-тест в `renderer` пропускается, если нет Vulkan loader/device;
  не делай его обязательным для headless CI.
- **Hot-reload:** собери новое состояние, провалидируй, затем атомарно подмени;
  ошибка — last-known-good конфиг. Базовый файл — `$XDG_CONFIG_HOME/ouroboroswm/
  init.lua` (или `OUROBOROSWM_CONFIG`), при отсутствии берётся встроенный
  `assets/default.lua`. mtime опрашивается в event loop; при перезагрузке
  клиентские поверхности восстанавливаются по типу/имени/атрибутам, поэтому
  окна не теряются, а `pending`-кадры сбрасываются. Следится только mtime
  базового Lua-файла: правки `.spv`/PNG-ассетов сами reload не вызывают —
  коснись конфига или перезапусти сессию. Fallible `refresh_styles`/`resize`
  идут до коммита `state.windows`/X11 mappings; при ошибке протокольные
  mappings и текущий workspace остаются прежними.
- **Autosave — отдельный `user.json`.** Правки инспектора пишутся по имени
  объекта в sidecar рядом с конфигом (temp + rename, debounce в `settings.rs`),
  а не в Lua и не в computed. Имя нужно для персистентности: безымянные объекты
  переживут только сессию. При старте sidecar накладывается inline-правками
  поверх каскада. Клиентские окна получают уникальное имя `window:<app_id>`
  (`#2`, `#3` при совпадении), чтобы правки переживали перезапуск. `user.json`
  версионирован (`version:1`, `values`); legacy bare map читается.
  `set_inspector_attribute` сначала валидирует значение по схеме; при ошибке
  recompute inline-карта и sidecar откатываются к предыдущему состоянию.
- Не блокируй calloop event loop: тяжёлое — в отдельные потоки/задачи.
- Публичный API ядра меняй только при реальной потребности, не ради одного
  потребителя. Новые зависимости — только под конкретную задачу (YAGNI).

## TDD

- Сначала падающий тест, потом реализация. Багфикс начинается с регрессионного теста.
- Юнит-тесты — рядом с модулем (`#[cfg(test)]`), интеграционные — в `tests/`.
- Каскад — golden-тесты computed-стилей; layout-модули гоняй через реальный `mlua`,
  не мокай его.
- Тестируй на чистых данных то, что не требует GPU/DRM: дерево, реестр атрибутов,
  каскад, layout, `ui`-декларации, autosave, разбор конфига, инспектор.
- Тонкие обёртки над Smithay/Vulkan покрывай smoke-тестом, а не моками ради
  покрытия.

## Проверка

Рутинные прогоны вынесены в скиллы: `verify` (fmt/clippy/тесты, точечные
фильтры, смоук композитора) и `shaders` (офлайн-сборка и `spirv-val`). Не
дублируй их команды вручную и не выдумывай имена пакетов — смотри
`crates/*/Cargo.toml`.

GPU-тесты `renderer` пропускаются, если нет Vulkan loader/device; это норма, а
не повод ставить `#[ignore]`.

Реальная сессия требует DRM/TTY и прав; для разработки используй winit/headless
бэкенд Smithay.

Запуск:

```sh
cargo run -p ouroboroswm                   # демо-сборка графа объектов
cargo run -p ouroboroswm -- --window       # nested winit-окно + Vulkan swapchain
cargo run -p ouroboroswm -- --drm          # прямой DRM/KMS + Vulkan display plane
cargo run -p ouroboroswm -- --compositor   # headless Wayland-сокет, печатает WAYLAND_DISPLAY
cargo run -p ouroboroswm -- --capture frame.ppm  # кадр с shm-буфером клиента
cargo run -p ouroboroswm -- --check-config path.lua
cargo run -p ouroboroswm -- --init-config [--force]  # bootstrap $XDG_CONFIG_HOME/ouroboroswm/init.lua
cargo run -p ouroboroswm -- --dump-frame frame.ppm  # offscreen-кадр desktop+panel+window
```

`--window` и `--drm` — режимы с живым выводом: `--window` создаёт окно winit,
Vulkan surface/swapchain и презентует тот же `Scene`; `--drm` открывает DRM и
ввод через libseat, строит `VK_KHR_display` surface через
`VK_EXT_acquire_drm_display` и презентует на KMS. Оба печатают
`WAYLAND_DISPLAY` для клиентов. `--drm` требует активный seat/VT и работающий
seatd или logind; при ошибке libseat падает до Vulkan с подсказкой.
`OUROBOROSWM_DRM_DIRECT=1` — прямой TTY-путь без seat-менеджера. Scanout и
VT pause/resume на свободном VT не покрыты автотестами.
`--window` подстраивает размер сцены: `Resized` пересчитывает root/panel через
`Workspace::resize`, клампит курсор и пересоздаёт swapchain; окна клиентов не
масштабируются — раскладка принадлежит Lua.
`--compositor`, `--window` и `--drm` также запускают XWayland (если `Xwayland`
есть в `PATH`) и печатают `DISPLAY`; при отсутствии бинаря композитор
продолжает без X11. `--capture` XWayland не стартует.

`--dump-frame` и `--capture` — способы увидеть пиксели без output-бэкенда:
рендерят `Scene` через Vulkan и пишут бинарный PPM. `--capture` ждёт первый
shm-commit, затем ~400 мс собирает свежие кадры и пишет последний. Для смоука
есть `crates/ouroboroswm/examples/shm_client.rs`
(`cargo run -p ouroboroswm --example shm_client`). `kitty` тоже умеет `wl_shm`
и выбирает его, хотя dmabuf теперь поддержан; оба пути приходят к одному
upload/import текстур. Первый commit может быть только фоном. `--compositor`
остаётся протокольным:
принимает клиентов и xdg-toplevel, но без output и ввода. Это ожидаемый этап,
а не баг.

Тестовые SPIR-V лежат в `crates/renderer/tests/shaders/` вместе с исходниками.
Пересобирай офлайн и коммить оба файла:

```sh
glslc -fshader-stage=vert -O -o basic.vert.spv basic.vert
glslc -fshader-stage=frag -O -o basic.frag.spv basic.frag
glslc -fshader-stage=vert -O -o textured.vert.spv textured.vert
glslc -fshader-stage=frag -O -o textured.frag.spv textured.frag
```

## Открытые вопросы

Пока не решены и требуют вопроса перед реализацией: multi-GPU, HDR, политика
фокуса.

## Инженерные правила

SOLID (SRP, OCP, DIP), DRY, KISS, YAGNI, composition вместо наследования,
separation of concerns. Fail Fast: валидируй конфиг, атрибуты и SPIR-V на границе,
возвращай `Result` с контекстом, не глотай ошибки. Геометрия layout проходит
структурную валидацию (`GeometryProposal`: известный target, finite/non-negative),
но политику раскладки и клампы по-прежнему задаёт Lua. Measure First: сначала профиль
(frame time, damage, аллокации), потом оптимизация.
