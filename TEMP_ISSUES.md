# TEMP_ISSUES.md

Актуальный список известных ограничений OuroborosWM. Файл временный: при
закрытии пункта удаляй строку, а не помечай «сделано».

## Clipboard / DnD

- Иконка Drag-and-Drop не рисуется: `dnd_requested` принимает `icon`, но
  поверхность игнорируется. Сам перенос данных работает.
- Touch-DnD отменяется: touch-ввода в композиторе нет.
- Нет протоколов `wlr_data_control` / `ext_data_control` — clipboard-менеджеры
  и `wl-clipboard`-подобные утилиты с data-control не подключатся.
- Нет моста clipboard между Wayland и X11 (XWayland). DnD в X11 проксируется,
  clipboard — нет.
- DnD не покрыт автоматическим end-to-end тестом: нужен реальный drag;
  clipboard-путь проверен `examples/clipboard_client.rs`.

## Inspector / IPC

- IPC-формат `VIEW_FORMAT_VERSION=1` без переговоров версии и без гарантии
  совместимости: клиент должен терпеть новые поля, breaking changes возможны.
- Внешний инспектор не получает push-события: клиенты опрашивают `tree`.
- Undo/redo истории инспектора живёт в памяти, максимум 128 правок и только
  для правок инспектора. Lua `set` в историю не попадает.
- `List`/`Map`-атрибуты только читаются.
 - Внешний GUI-клиент (`inspector-client`) умеет дерево/атрибуты/редактирование
  и polling, но пока без undo/redo, push-событий, сравнения default и выбора
  сокета из UI (только `--socket`/env).

## Rendering / GPU

- `DrawCommand::Custom` (произвольная геометрия) всё ещё не поддерживается
  `SceneRenderer`; кастомные SPIR-V-материалы работают только на квадах.
- Кастомный материал на тексте не поддерживается.
- Курсор — две заглушки-квада, без темы, изображения и масштабирования.
- Нет HDR и multi-GPU.
- Нет тестов реального scanout на нескольких GPU/коннекторах.

## Output / DRM

- VT pause/resume не покрыт автотестами: проверен только запуск и чистый выход
  на свободном VT.
- Hotplug реализован опросом раз в секунду: нет udev-событий, при смене набора
  коннекторов возможна задержка до секунды. При ошибке применяется только
  старый набор, без частичного отката.
- Fractional scaling есть в глобальном виде (`config.desktop.scale`); per-output scale и per-output damage не сделаны.
- Layer-shell exclusive zone не двигает окна автоматически: это политика Lua.
- Screencopy только `wl_shm`, без dmabuf; `copy_with_damage` присылает damage
  на весь регион, а не инкрементально.

## Performance

- Damage гейтит кадр и per-output present: при не-full damage презентуются
  только пересекающиеся выходы. Сцена на каждом показанном выходе всё ещё
  перерисовывается целиком; scissor/KMS partial update не сделаны.
- Не-cursor изменения (commit, конфиг, глобальный dirty) презентуют все выходы.
- `OUROBOROSWM_FRAME_STATS=1` печатает frame stats раз в 120 кадров.
- Нет профилирования frame time/аллокаций в CI; оптимизации — по замерам.

## Window management / Lua

- Нет анимаций (workspace switch, maximize/minimize, open/close).
- Свёрнутые окна скрыты на уровне сцены, но не unmapped на уровне протокола;
  клиент продолжает жить и не получает frame callbacks.
- Политика фокуса не формализована в AGENTS: текущее поведение задаёт
  `assets/default.lua`.
- Lua API не версионирован: внешних пользователей и релизов пока нет.
- Нет touch/tablet/stylus-ввода.

## Config / Persistence

- `user.json` хранит overrides по `ObjectPath`; при переименовании объекта или
  изменении порядка однотипных siblings путь меняется.
- Несколько окон одного `app_id` делят overrides (`window:<app_id>`).
- Hot reload восстанавливает клиентские окна по типу/имени/атрибутам, но
  `pending`-кадры сбрасываются.
- Нет миграции/схемы версий для `user.json`.

## Testing / Release

- Нет CI, remote и упаковки; git только локальный.
- Нет автотестов реального DRM scanout, VT switch, XWayland и DnD.
- Wayland-интеграционные тесты ограничены headless-сокетом и примерами.
