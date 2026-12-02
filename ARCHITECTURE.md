# Архитектура OuroborosWM

Этот документ — контракт, а не описание текущего кода. Сейчас runtime ещё
использует старый императивный путь; `crates/ui-ir` добавляет типизированные
структуры и валидатор, через которые этот путь будет постепенно заменён.

## 1. Цель

OuroborosWM — декларативная оболочка над небольшим Wayland/Vulkan-ядром.
Конфигурация описывает **что** должно быть на экране и **как** оно реагирует,
но не исполняет произвольные мутации дерева в момент загрузки.

Один Lua-синтаксис обслуживает пять разных грамматик:

1. **Manifest / schema** — типы, атрибуты, события, эффекты, материалы.
2. **Component / tree IR** — узлы, ключи, родители, дети, начальные данные.
3. **Style DSL** — селекторы, слои, свойства, значения.
4. **Behavior / layout** — чистые функции над снимком, возвращающие эффекты.
5. **Draw / material package** — display list и ссылки на ассеты.

Смешивать их в одной динамической таблице нельзя: именно это порождает
исключения, скрытые поля и «магические» ветки в ядре.

## 2. Инварианты

- **Дерево — единственный канонический источник состояния.** IR только
  предлагает изменения; committed-дерево меняется через валидированную
  транзакцию.
- **ObjectId — runtime-деталь.** Внешняя идентичность — `StableKey` и
  версионированный `ObjectPath`; id меняется при hot reload.
- **Один источник геометрии.** Layout, drag, restore, maximize, fullscreen и
  tiling возвращают `GeometryProposal`; анимация — только presentation
  projection, не запись canonical rect.
- **Computed style — производное значение.** Оно не сохраняется, не
  редактируется напрямую и не подменяется через `set_computed` в обход
  каскада.
- **Нет style-only свойств.** Любое визуальное свойство объявлено в схеме типа;
  иначе оно не существует для инспектора, IPC и валидатора.
- **Неизвестное — ошибка загрузки.** Неизвестный тип, атрибут, эффект,
  материал, draw-op или селектор не логируются «назад» и не подменяются
  fallback’ом в production-пути.
- **Поведение не мутирует напрямую.** Обработчик возвращает `EffectBatch`;
  ядро проверяет весь батч и применяет его атомарно.
- **Внешние действия не транзакционны.** Запуск процесса, logout, reboot,
  session-lock — отдельные effects с reconciliation, их нельзя откатить.
- **Ядро не знает политику.** Focus, stacking, launcher, темы, анимации,
  workspace и декорации живут в конфиге/стилях; Rust даёт механизм.
- **Vulkan — ограничение, не источник гибкости.** Гибкость даёт display-list
  IR и контрактные тесты, а не второй render path.

## 3. Слои и зависимости

```
wm-core        дерево, геометрия, фокус, события, lifecycle
style          селекторы, каскад, computed style
inspect        типы, схемы атрибутов, source/computed, ObjectPath
ui-ir          StableKey, TreeSpec, StyleSheetSpec, EffectBatch,
               GeometryProposal, DrawList, Validator
config         sandboxed mlua, hot reload, asset whitelist
layout         чистые Lua-функции раскладки
ui             адаптер Lua ↔ IR, behavior runtime, стили, материалы
shell          встроенные типы и схемы
renderer       Vulkan/SPIR-V, display list, damage, composition
backend-drm    KMS, libseat, libinput, udev
ouroboroswm    composition root: склеивает слои, не содержит политику
```

Зависимости направлены внутрь. `ui-ir` не зависит от Vulkan, Wayland, Lua или
конкретных типов shell. `renderer` получает данные, а не читает состояние WM.

## 4. Источники истины

| Данные | Владелец | Производные |
| --- | --- | --- |
| Committed tree, фокус, z, видимость | ядро | hit-test, scene |
| Геометрия узла | committed tree | layout snapshot |
| Содержимое клиентской поверхности | клиент | texture |
| Состояние выходов | hardware adapter | layout bounds, scale |
| Source-атрибуты | inspect | autosave `user.json` |
| Computed style | style engine | renderer, инспектор |
| Display list | builder | renderer batches |
| История запусков | launcher adapter | сортировка |

Никакой слой не пишет в чужой source of truth. Например, анимация не меняет
canonical rect, а renderer не меняет computed style.

## 5. Пять грамматик

### 5.1 Manifest / schema

Объявляет типы, атрибуты и их kinds. Схема — публичный контракт: по ней
работают инспектор, стили, IPC и autosave. Новый визуальный ключ без схемы
считается ошибкой.

### 5.2 Component / tree IR

`TreeSpec` — плоский список `NodeSpec` с `StableKey`, `parent`, `rect`,
`attributes`, `classes`, `states`, `z`, `visible`. Создание декларации не имеет
side effects. Порядок объявления не задаёт идентичность.

### 5.3 Style DSL

`StyleSheetSpec` содержит `StyleRuleSpec` с `Layer`, `Selector` и
декларированными значениями. Селекторы — существующий минимальный CSS-subset:
type, `.class`, `#id`, `:state`, descendant/child. Каскад управляет только
визуальными свойствами; геометрию задаёт layout.

### 5.4 Behavior / layout

Обработчик получает read-only снимок и событие, возвращает `EffectBatch`.
Layout получает снимок и возвращает `GeometryBatch`. Оба — чистые функции:
никаких прямых изменений `ObjectTree`, `Inspector` или рендерера.

### 5.5 Draw / material

`DrawList` — renderer-neutral данные: rect/text/image/surface, имена
материалов, параметры, z. Материал — `.spv`-пакет из whitelist; GLSL в runtime
не компилируется.

## 6. Транзакции

Любое изменение проходит фазы:

```
begin → validate → prepare → commit → reconcile
```

- `validate` проверяет всю пачку: типы, атрибуты, значения, эффекты,
  геометрию, ссылки.
- `prepare` строит новое состояние, не трогая текущее.
- `commit` атомарно подменяет committed-состояние.
- `reconcile` догоняет внешний мир: xdg configure, X11 visibility, frame
  callbacks, autosave.

Ошибка на любой фазе до `commit` оставляет last-known-good состояние. Ошибка
после `commit` (внешнее действие) логируется и reconcile’ится, но не
откатывает уже применённое состояние.

`ValidatedChangeSet` в `ui-ir` — пример такого токена: его нельзя получить без
успешной валидации.

Практический адаптер уже включён: `Workspace::apply_outcome` переводит
`BehaviorOutcome` (Lua-намерение) в `EffectBatch` + `GeometryBatch`, строит
снимок `TreeSpec` по `ObjectPath`/`StableKey`, проверяет его `Validator`-ом и
только затем применяет эффекты. Невалидный эффект отменяет всю пачку — частичных
изменений нет. Legacy-путь остаётся только в грамматике Lua-таблицы
(`consume/capture/set/rect/...`), а не в применении.

## 7. Идентичность и persistence

- `StableKey` — человекочитаемый ключ объявления.
- `ObjectPath` — версионированный внешний путь (`type:name`, `type#index`,
  `/`-разделитель, escapes).
- `ObjectId` — только runtime.
- Autosave пишет source-правки по `ObjectPath`, не computed и не id.
- Переименование/перестановка sibling’ов — явная миграция, а не тихая смена
  ключа.

## 8. Ошибки

- **Load error** — неизвестный тип/атрибут/эффект/селектор, кривое значение,
  цикл родителей. Конфиг не применяется.
- **Runtime recoverable** — ошибка одного Lua-обработчика, материала, клиента.
  Изолируется до объекта/типа; остальные продолжают работу.
- **Fatal** — потеря устройства/сессии, разрушение committed-инварианта.
  Завершение с восстановлением KMS/DRM.
- Ошибки не «проглатываются»: load — fail fast, runtime — лог + изоляция.

## 9. Текущие исключения (технический долг)

| Исключение | Правило удаления |
| --- | --- |
| `set_computed` доступен как обход каскада | Оставить только внутреннему style engine |
| Анимация всё ещё может вернуть `rect` и изменить canonical geometry | Presentation через `present`; canonical rect — только layout/явные действия |
| Lua handler всё ещё возвращает ad-hoc таблицу `{consume,capture,set,rect,...}`; adapter переводит её в `EffectBatch` | Типизированный Lua outcome/прямой `EffectBatch` без промежуточной таблицы |
| `wm.behavior` заменяет поведение целиком | Явный merge с версионированием |
| `Workspace` ~2k строк, `behavior.rs` ~1.9k, `default.lua` ~3.2k | Разрезать по ответственности после IR-адаптера |
| IR-адаптер пока валидирует `spawn/style`, но legacy pre-validation и ad-hoc эффекты ещё рядом | Удалить legacy-путь после перевода handlers на `EffectBatch` |

## 10. План миграции

Правило: архитектурная корректность важнее сохранения текущего стека. Если
инвариант требует глобального изменения, его выполняют целиком — с удалением
legacy-путей в той же серии. Обратная совместимость внутренних API не является
целью; публичный Lua API меняется только по решению пользователя и вместе с
миграцией `default.lua`.

0. **Этот документ** — инварианты и границы.
1. **`ui-ir`** — типы и валидатор без изменения runtime. (Текущий шаг.)
2. **Адаптер** — `wm.spawn/style/behavior` проходят через IR; неизвестное —
   ошибка загрузки; `default.lua` мигрирует.
3. **Геометрия** — все canonical изменения через `GeometryProposal` (сделано).
   **Анимации** — `present` transform в сцене (сделано); `on_frame` всё ещё
   может вернуть `rect`, если нужно намеренно изменить committed geometry.
   Отдельная presentation-геометрия (rect/scale) пока не реализована.
4. **Computed style** — единственный источник рендера; инспектор видит всю
   схему.
5. **Декомпозиция** — `Workspace`, `behavior`, `config`, `scene_builder`,
   `screencopy`, `xwayland` по ответственности.
6. **Удаление legacy** — старые API и исключения после того, как конфиг и
   тесты живут на IR.

Критерий успеха: новое визуальное свойство — одна запись в схеме; инспектор
показывает его без спецкода; hot reload либо применяет всё, либо ничего;
неизвестное свойство падает на загрузке, а не в рантайме.

## 11. Чего здесь нет

- Webview/HTML/CSS/JS и CSS-парсер.
- GLES/EGL fallback и второй render path.
- «Любой объект» в буквальном смысле: fd, буферы, fences и GPU-кэши — только
  read-only диагностика, не мутируемые UI-объекты.
- Бесконечная расширяемость без версионирования: новые протоколы и GPU-
  механизмы требуют trusted API и миграций.
- Гарантия атомарности внешних действий: logout/reboot/launch reconciliation,
  не rollback.
