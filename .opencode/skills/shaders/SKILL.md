---
name: Shaders
description: Пересобрать и проверить SPIR-V шейдеры OuroborosWM офлайн (glslc + spirv-val), не компилируя GLSL в рантайме. Использовать после правок *.vert/*.frag, при ошибке загрузки SPIR-V или добавлении материала.
---

# Shaders

SPIR-V компилируется только офлайн. Рантайм грузит готовые `.spv`; `shaderc` в
зависимостях не для runtime-компиляции.

## Пересборка тестовых шейдеров

Из `crates/renderer/tests/shaders/`:

```sh
glslc -fshader-stage=vert -O -o basic.vert.spv basic.vert
glslc -fshader-stage=frag -O -o basic.frag.spv basic.frag
glslc -fshader-stage=vert -O -o textured.vert.spv textured.vert
glslc -fshader-stage=frag -O -o textured.frag.spv textured.frag
```

Проверь модули:

```sh
for f in *.spv; do spirv-val --target-env vulkan1.1 "$f"; done
```

Коммить и исходник, и `.spv`: тесты и `SceneRenderer` используют `include_bytes!`.
`basic.*` — solid-пайплайн сцены, `textured.*` — пайплайн текстурированных квадов.

## Контракт вершин

`Vertex` — `repr(C)`, stride 32:

- location 0: `vec2` position, offset 0
- location 1: `vec2` uv, offset 8
- location 2: `vec4` color, offset 16

Точки входа — `main` для vert и frag. Новый материал регистрируй через
`Material::from_stages` / `MaterialRegistry::register_stages`; entry points
валидируются при загрузке.

## Диагностика

- `SpirvError` — битый заголовок, версия, bound, обрезанная инструкция или
  entry point. Сначала проверь `spirv-val`, потом парсер.
- `MissingEntryPoint` / `WrongExecutionModel` — имя стадии или тип entry point
  не совпадает с `Material`.
- Ошибка одного материала изолируется до объекта/типа, но не глотай её: логируй
  и оставляй last-known-good материал.
