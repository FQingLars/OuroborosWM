---
name: Verify
description: Прогнать проверки OuroborosWM — fmt, clippy, все тесты или точечный пакет/тест. Использовать перед коммитом, после правок в crates/*, при запросах «прогони тесты», «проверь сборку», «всё зелёное?».
---

# Verify

Порядок важен: сначала форматирование, потом clippy, потом тесты. Не считай
сборку зелёной, если clippy упал.

## Полный прогон

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Если `fmt --check` упал — выполни `cargo fmt --all` и повтори проверку. Не
правь форматирование вручную.

## Точечно

```sh
cargo test -p ouroboroswm-core
cargo test -p ouroboroswm-renderer --all-targets
cargo test -p ouroboroswm-renderer offscreen -- --nocapture
cargo test -p ouroboroswm-style cascade -- --nocapture
cargo test -p ouroboroswm-ui --all-targets
cargo test -p ouroboroswm-inspect --all-targets
cargo test -p ouroboroswm inspector -- --nocapture
```

Инспектор покрыт unit-тестами `demo.rs`: иерархия/fold, скролл, source/computed,
фильтр, undo/redo, текстовый редактор. Визуальный смоук — `--drm` в свободном
TTY или `--window`; автоматического скриншота нет.

Имя пакета = `ouroboroswm-<crate>`; бинарник — `ouroboroswm`. Фильтр после `-p`
идёт как подстрока имени теста.

## Что считать нормой

- GPU-тесты `renderer` (реальный Vulkan instance/pipeline/offscreen) при
  отсутствии loader/device печатают `skipping ... Vulkan test` и проходят.
  Это не ошибка и не повод ставить `#[ignore]`.
- `--compositor` — протокольный этап: сокет и xdg-toplevel без рендера/ввода.
  Его падение — баг, отсутствие картинки — нет.
- Тесты не должны требовать DRM/TTY; для GPU достаточно доступного ICD.

## Смоук композитора

```sh
cargo run -p ouroboroswm -- --check-config assets/default.lua
cargo run -p ouroboroswm -- --dump-frame /tmp/opencode/frame.ppm
timeout 2 cargo run -p ouroboroswm -- --compositor
```

`--dump-frame` использует реальный Vulkan; при отсутствии loader/device это
ошибка, а не скип. Проверь размер файла (P6 header + width*height*3). Второй
смоук печатает `WAYLAND_DISPLAY`; `timeout` завершает его с кодом 124 — это
ожидаемо. Клиента запускай с этим `WAYLAND_DISPLAY`, например
`WAYLAND_DISPLAY=wayland-N kitty --class smoke`.

## Смоук shm → кадр

`kitty` тоже работает через `wl_shm`, потому что композитор не рекламирует
dmabuf, но его первый кадр может быть только фоном. `--capture` ждёт первый
commit, затем ещё ~400 мс собирает свежие кадры и пишет последний. Для
стабильного смоука используй пример-клиент:

```sh
cargo build -p ouroboroswm --example shm_client
rm -f /tmp/opencode/cap.out /tmp/opencode/cap.ppm
timeout 15 target/debug/ouroboroswm --capture /tmp/opencode/cap.ppm > /tmp/opencode/cap.out 2>&1 &
pid=$!
for i in $(seq 1 50); do grep -q listening /tmp/opencode/cap.out && break; sleep 0.1; done
sock=$(sed -n 's/.*listening on \([^ ]*\).*/\1/p' /tmp/opencode/cap.out | head -1)
WAYLAND_DISPLAY=$sock timeout 8 target/debug/examples/shm_client
wait $pid
```

Композитор пишет PPM и выходит после первого shm-commit + короткого settle
(последний полученный кадр). Проверь, что окно (100,100) красное, панель сверху
тёмная, фон снаружи другой:

```sh
python3 - <<'PY'
from pathlib import Path
p=Path('/tmp/opencode/cap.ppm').read_bytes(); w,h=map(int,p.split(b'\n',3)[1].split()); d=p.split(b'\n',3)[3]
px=lambda x,y: tuple(d[(y*w+x)*3:(y*w+x)*3+3])
print(px(101,101), px(5,5), px(950,700))
PY
```

Не выдумывай имена пакетов и фич: смотри `crates/*/Cargo.toml`.

## Смоук окна (winit + swapchain)

```sh
cargo build -p ouroboroswm --example shm_client
rm -f /tmp/opencode/win.out
timeout 20 target/debug/ouroboroswm --window > /tmp/opencode/win.out 2>&1 &
pid=$!
for i in $(seq 1 50); do grep -q windowed /tmp/opencode/win.out && break; sleep 0.1; done
sock=$(sed -n 's/.*WAYLAND_DISPLAY=\([^ ]*\).*/\1/p' /tmp/opencode/win.out | head -1)
WAYLAND_DISPLAY=$sock timeout 8 target/debug/examples/shm_client
sleep 1
kill -0 $pid && echo "compositor alive"
kill $pid; wait $pid 2>/dev/null
cat /tmp/opencode/win.out
```

Успех: клиент печатает `configured` → `buffer committed` → `done`, композитор
жив, в выводе нет Vulkan/swapchain ошибок. `grim`/`grimshot` в окружении нет,
поэтому пиксельная проверка окна не обязательна; для неё используй внешний
скриншот-инструмент, не добавляй зависимость в проект.

## Смоук clipboard

```sh
cargo build -p ouroboroswm --examples
rm -f /tmp/opencode/clip.out
timeout 20 target/debug/ouroboroswm --compositor > /tmp/opencode/clip.out 2>&1 &
pid=$!
for i in $(seq 1 50); do grep -q 'listening on' /tmp/opencode/clip.out && break; sleep 0.1; done
sock=$(sed -n 's/.*listening on \(wayland-[0-9]*\).*/\1/p' /tmp/opencode/clip.out | head -1)
WAYLAND_DISPLAY=$sock timeout 15 target/debug/examples/clipboard_client set hello-clipboard &
setter=$!
sleep 1
WAYLAND_DISPLAY=$sock timeout 10 target/debug/examples/clipboard_client get
kill $setter $pid 2>/dev/null
wait $setter $pid 2>/dev/null
```

Успех: `get` печатает `hello-clipboard` и выходит 0. `set` специально остаётся
жить, пока selection source нужен читателю. Клиент должен быть фокусирован:
Smithay отклоняет `set_selection` от нефокусированного клиента, поэтому каждый
запуск создаёт свой toplevel.

## Смоук конфига и hot-reload

```sh
mkdir -p /tmp/opencode/owm
cp assets/default.lua /tmp/opencode/owm/init.lua
rm -f /tmp/opencode/owm/reload.out
OUROBOROSWM_CONFIG=/tmp/opencode/owm/init.lua \
  timeout 12 target/debug/ouroboroswm --compositor > /tmp/opencode/owm/reload.out 2>&1 &
sleep 2
printf '\n-- reload probe\n' >> /tmp/opencode/owm/init.lua
sleep 2
grep -q 'reloaded config' /tmp/opencode/owm/reload.out
```

Успех: в логе есть `reloaded config /tmp/opencode/owm/init.lua`, процесс жив.
Ошибка Lua в файле не должна ронять композитор: в логе будет ошибка, а старое
состояние останется. Sidecar `user.json` пишется только через
`Workspace::set_style_attribute`/`save_overrides_now`; вручную его не редактируй.

## Смоук внешнего инспектора

```sh
cp assets/default.lua /tmp/opencode/ipc-config.lua
rm -f /tmp/opencode/ipc-smoke.sock /tmp/opencode/user.json
OUROBOROSWM_CONFIG=/tmp/opencode/ipc-config.lua \
OUROBOROSWM_INSPECTOR_SOCKET=/tmp/opencode/ipc-smoke.sock \
  timeout 20 target/debug/ouroboroswm --compositor > /tmp/opencode/ipc.out 2>&1 &
pid=$!
for i in $(seq 1 50); do [ -S /tmp/opencode/ipc-smoke.sock ] && break; sleep 0.1; done
python3 - <<'PYCLIENT'
import json, socket
s = socket.socket(socket.AF_UNIX); s.connect('/tmp/opencode/ipc-smoke.sock')
buf = b''
def rq(method, **params):
    global buf
    s.sendall((json.dumps({'id': 1, 'method': method, **params}) + '\n').encode())
    while b'\n' not in buf:
        buf += s.recv(65536)
    line, buf = buf.split(b'\n', 1)
    return json.loads(line)
t = rq('tree'); assert t['ok'] and t['result']['format_version'] == 1
assert any(o['path'] == 'panel' for o in t['result']['objects'])
assert rq('set', path='panel', property='background', value='#123456')['ok']
assert rq('get', path='panel')['ok']
assert rq('reset', path='panel', property='background')['ok']
print('ipc ok')
PYCLIENT
kill $pid; wait $pid 2>/dev/null
```

Успех: `ipc ok`. Сокет удаляется при выходе; `set` пишет `user.json` рядом с
конфигом (не в репозиторий), `reset` снимает override.

## Смоук fractional scaling

```sh
cp assets/default.lua /tmp/opencode/scale2.lua
printf '\nconfig.desktop.scale = 2.0\n' >> /tmp/opencode/scale2.lua
OUROBOROSWM_CONFIG=/tmp/opencode/scale2.lua \
  cargo run -q -p ouroboroswm -- --dump-frame /tmp/opencode/frame-scale2.ppm
head -c 20 /tmp/opencode/frame-scale2.ppm | tr '\n' ' '
```

Ожидается `P6 3840 2160 255` для desktop 1920×1080 при scale 2. Панель должна
занимать 64 физических пикселя, а не 32. Для протокола:
`wayland-info` должен показать `wp_fractional_scale_manager_v1` и
`wl_output ... scale: 2` (при `--compositor` с тем же конфигом).

## Смоук frame stats

```sh
timeout 6 env OUROBOROSWM_FRAME_STATS=1 \
  cargo run -q -p ouroboroswm -- --window 2>&1 | grep 'frame stats'
```

Раз в 120 кадров печатается `frames/presented/skipped/full_frames/prepare/commands`.
На одном выходе `full_frames` может совпадать с `frames`; пропуски выходов видны
только при нескольких выходах и cursor-only damage. `--window` требует активную
Wayland/X-сессию.

## Смоук GUI-инспектора

```sh
cp assets/default.lua /tmp/opencode/gui.lua
OUROBOROSWM_CONFIG=/tmp/opencode/gui.lua \
OUROBOROSWM_INSPECTOR_SOCKET=/tmp/opencode/gui.sock \
  target/debug/ouroboroswm --compositor &
# дождаться сокета
timeout 5 target/debug/ouroboroswm-inspector --socket /tmp/opencode/gui.sock
```

Окно должно открыться без паники; `timeout` завершает его с кодом 124. Клиент
переподключается сам, если композитор перезапущен. Для проверки IPC без GUI
используй Python-смоук выше.
