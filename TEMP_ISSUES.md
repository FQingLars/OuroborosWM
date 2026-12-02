# TEMP_ISSUES.md

Актуальный список известных ограничений OuroborosWM. Файл временный: при
закрытии пункта удаляй строку, а не помечай «сделано».

## Clipboard / DnD

- Touch-DnD следует за пальцем; `TouchHandle::grab_start_data()` отдаёт первый
  контакт жеста, поэтому multi-finger drag следует за первым слотом. Touch идёт
  в Lua как `on_touch_*` с fallback на pointer-обработчики и tap→`click`,
  поэтому панель, workspace-bar, лаунчер и инспектор работают пальцем; отдельные
  touch-жесты (кроме глобального `on_gesture`) пока не определены.
- X11↔Wayland clipboard-мост поддерживает только текст; смерть Wayland-источника
  обнаруживается при следующем X11-чтении, а не сразу. X11-selection, уже
  существовавшая до старта XWM, не запрашивается (Smithay не даёт getter);
  `STRING`/`TEXT` не перекодируются из Latin-1.
- DnD не покрыт автоматическим end-to-end тестом: нужен реальный drag;
  clipboard-путь проверен `examples/clipboard_client.rs`.

## Inspector / IPC

- IPC-формат `VIEW_FORMAT_VERSION=1`: `ping` сообщает `protocol_version` и
  `features`, но гарантий обратной совместимости для breaking changes нет.
- Undo/redo инспектора живёт в памяти (лимит настраивается
  `OUROBOROSWM_UNDO_LIMIT`, по умолчанию 128) и покрывает только правки
  инспектора; Lua `set` в историю не попадает.
- Внешний GUI-клиент не умеет multi-select и не показывает историю изменений
  из композитора.

## Rendering / GPU

- Тени — один hard-edged quad (`shadow`) без blur; скруглённых прямоугольников
  как примитива нет, «rounded-ish» в `default.lua` собран inset-полосами и
  акцентами. `opacity` generic-объекта не масштабирует текст и
  `background_image`, только `background`/градиент/рамку.
- Курсор: поддержаны XCursor-темы и клиентские `wl_pointer.set_cursor`
  поверхности (shm, hotspot, buffer_scale); анимационные кадры XCursor не
  проигрываются, dmabuf-курсоры не поддерживаются.
- Нет HDR и multi-GPU.
- `zwp_linux_dmabuf_v1` рекламирует только linear single-plane ARGB8888/
  XRGB8888. Буфер импортируется через Vulkan external memory + explicit DRM
  modifier (`VK_EXT_external_memory_dma_buf`,
  `VK_EXT_image_drm_format_modifier`) и копируется в owned texture; после
  импорта `wl_buffer` отпускается. Multi-plane и произвольные modifier'ы,
  dmabuf-курсоры и dmabuf-DnD-иконки не поддержаны. Explicit fence sync нет:
  считаем, что клиент закончил запись до commit.
- Нет тестов реального scanout на нескольких GPU/коннекторах.

## Output / DRM

- VT pause/resume не покрыт автотестами: проверен только запуск и чистый выход
  на свободном VT. На текущей машине ручной VT-switch не срабатывает даже из
  DRM-сессии (пользователь подтвердил), поэтому pause/activate нужно проверять
  на другой машине/консоли; это не считать регрессией композитора.
- Hotplug слушает udev-события `drm` и сразу реагирует на `Add|Remove|Change`;
  раз в секунду остаётся fallback-опрос на случай пропущенных событий. При
  ошибке применяется только старый набор, без частичного отката.
- Per-output scale и привязка surface к выходу реализованы: клиент выбирает
  output по максимальному пересечению rect, layer — по протокольному output;
  preferred fractional scale выдаётся per-surface. Winit остаётся
  одно-выходным. Per-output damage сверх frame gating и scissor/KMS partial
  update не сделаны.
- Screencopy только `wl_shm`, без dmabuf. `copy_with_damage` инкрементальный
  (первый кадр/после resize — full), но рендер всегда идёт на весь регион;
  `protocol.dirty()` без региональной атрибуции пока даёт full.

## Performance

- Damage гейтит кадр и per-output present: при не-full damage презентуются
  только пересекающиеся выходы. Каждый `Swapchain` держит persistent
  composition image: полный кадр перерисовывает её, частичный — только bbox
  damage (scissor + `LOAD`), затем composition копируется в acquired
  swapchain image. Полная перерисовка всё ещё нужна на `full`/`dirty`/resize/
  hotplug; KMS `FB_DAMAGE_CLIPS` и scissor на прямом scanout не сделаны:
  `--drm` сканирует через Vulkan `VK_KHR_display`, KMS-framebuffer принадлежит
  RADV, поэтому compositor не может приложить damage clips или сделать atomic
  page flip; для этого нужен отдельный прямой KMS-бэкенд.
- `--drm` в простое блокируется в `poll(2)` на Wayland/libinput/udev/session/
  XWayland fd; таймаут — 16 ms только при готовом кадре, иначе ближайший
  frame/timer/repeat, но не больше 250 ms. `--window` использует
  `EventLoop<AppEvent>` + фоновый `IdleProxy` с edge-triggered `epoll`
  (`idle::EdgeWaiter`, регистрация один раз), который дублирует Wayland/
  XWayland fd и будит UI только по новой готовности; `WaitUntil(8ms)` больше
  нет. Замер: idle-min без анимаций — 0 кадров и ~2% CPU; полный `default.lua`
  с выключенными анимациями — 0 кадров и ~3.5% CPU на этой машине; статический
  desktop в `--drm` — 0 кадров и 0.6% CPU. Полная таблица DRM-замеров — в
  `PERFORMANCE.md`.
- Не-cursor изменения (commit, конфиг, глобальный dirty) презентуют все выходы.
- `OUROBOROSWM_FRAME_STATS=1` печатает frame stats раз в 120 кадров.
- Нет профилирования frame time/аллокаций в CI; оптимизации — по замерам.

## Window management / Lua

- Лаунчер: Rofi-подобный вертикальный список из XDG `.desktop`-файлов
  (`wm.apps`), fuzzy-subsequence по name/keywords/comment/command и frecency
  из `launcher.json`. Super/меню открывают его, Enter/клик запускают через
  `wm.launch_app`, для `Terminal=true` подставляется `config.launcher.terminal`.
  Навигация стрелками/Tab/PageUp/PageDown/Home/End, Backspace правит, Esc
  очищает/закрывает, скролл следует за выбором. Поиск идёт по `event.text` из
  xkb, поэтому раскладка, Shift и compose учитываются. `launcher-scrim`
  блокирует клики вне модалки. Иконки приложений берутся из XDG icon theme
  (48 px, поиск по `.desktop` Icon/id/name), затем встроенные PNG, иначе
  буквенная плитка.
  Действия session-menu и кнопок titlebar выполняются на release; hover/press
  есть. Свёрнутые окна остаются в taskbar (по `ctx.all_windows`) и
  восстанавливаются кликом.
- Анимации открытия/закрытия/сворачивания/восстановления окон, maximize/fullscreen
  pulse, workspace fade-in и открытие/закрытие лаунчера/меню питания описаны в
  `default.lua` через `on_frame`/`request_frame`. Скрытие и закрытие откладываются
  до конца fade, поэтому тесты, которые сразу проверяют `visible`/close, должны
  прокрутить `tick_frame`. Анимации идут только в `--window`/`--drm`; offscreen
  `--dump-frame`/`--capture` прогоняют очередь через `finish_animations()`.
- Свёрнутые xdg-окна скрыты на уровне сцены и не получают frame callbacks.
  `visible=false` из Lua-действия шлёт advisory `xdg_toplevel` configure с
  `XDG_TOPLEVEL_STATE_SUSPENDED` (v6), но не unmap; клиент может продолжать
  рендерить. X11-окно при том же действии получает `X11Surface::set_hidden`.
  Клиентский `WM_CHANGE_STATE` (`XwmHandler::minimize_request`) диспатчится как
  `on_window_minimize_request` только целевому окну; решение и видимость
  задаёт Lua, Rust политику не хардкодит.
- Политика фокуса не формализована в AGENTS: текущее поведение задаёт
  `assets/default.lua`.
- `wm.api_version = 1` есть, но внешних пользователей и гарантий стабильности
  Lua API пока нет.
- Tablet/stylus реализован для DRM/libinput, но `zwp_tablet_pad_v2` отсутствует в
  Smithay: pad buttons/rings/strips не транслируются. Pen не эмулирует
  `wl_pointer`, X11-окна tablet-события не получают.
- Touchpad-жесты приходят только из libinput (`--drm`); вложенный `--window` и
  `--compositor` их не получают. `on_gesture` глобальный, привязки к объекту нет.
  `default.lua` claim'ит 3/4-finger swipe: горизонтальный переключает workspace,
  вертикальный вверх максимизирует focused-окно, вниз — сворачивает; порог
  масштабируется от высоты выхода (`clamp(height * 0.14, 120, 260)`). Pinch и
  hold не claim'ятся и уходят клиенту. Визуального feedback/анимации во время
  жеста нет. Реальный touchpad в автотестах не используется: покрыты трансляция,
  маршрут Lua/Smithay и workspace-политика.
- `wm.exec` умеет запускать только объявленный allowlist. Рабочий каталог,
  окружение, аргументы сверх декларации и группа процессов не настраиваются;
  stdout/stderr наследуются от композитора, а завершение команды ждёт
  reaper-поток (по потоку на запуск).
- `wm.session` ограничен четырьмя действиями (`logout`, `reboot`, `poweroff`,
  `suspend`): нет `lock`, `hibernate`, пользовательских unit'ов и выбора между
  `systemctl`/`logind`. `logout` полагается на `$XDG_SESSION_ID`; без него
  посылает self-`SIGTERM`, поэтому сессия завершается, но `loginctl` не
  участвует. Реальные logout/reboot/suspend и восстановление после suspend не
  покрыты автотестами: проверены только парсинг, очередь, argv и Lua-путь.
- Кнопки titlebar имеют hover/press, но иконки нарисованы квадами, а не глифами
  шрифта: их форма зашита в `default.lua` и не настраивается стилем.
- `on_timer` нельзя перевзвести или сменить интервал в рантайме — только
  `stop=true`/ошибка и hot reload. Таймеры не тикают без цикла презентации
  (`--compositor`/`--capture`/`--dump-frame`), поэтому панельные часы в этих
  режимах остаются на `--:--`; `dt_ms` не клампится после suspend.
  `event.time` даёт только локальные поля (`hour`/`minute`/...), часового пояса
  как имени и произвольного `strftime`-формата нет — раскладку 12h/24h задаёт Lua.
- Панель по умолчанию рассчитана на 1920 и сжимается: taskbar скрывается
  (нулевая ширина) примерно ниже 520 px, title сжимается и исчезает на совсем
  узких выходах (~330 px и меньше), workspace-bar уменьшается; menu, clock и
  кнопка питания остаются, но на очень узких выходах часы и питание сжимаются.
  Taskbar требует минимум 120 px; на 1920 и 1366 слоты проверены тестом.
- `ctx.windows` в `draw` собирается на каждый вызов draw (без кэша на кадр):
  для каждого объекта с кастомным draw это O(число окон).

## Config / Persistence

- `user.json` хранит overrides по `ObjectPath`; при переименовании объекта или
  изменении порядка однотипных siblings путь меняется.
- Hot reload восстанавливает клиентские окна по типу/имени/атрибутам;
  `pending`-кадры сбрасываются намеренно — они относятся к прежним `ObjectId`,
  и применять их к новому дереву нельзя.

## Testing / Release

- Готовых пакетов для дистрибутивов нет; есть `packaging/install-session.sh`
  и CI на GitHub.
- Нет автотестов реального DRM scanout, VT switch, XWayland и DnD.
- Wayland-интеграционные тесты ограничены headless-сокетом и примерами.
