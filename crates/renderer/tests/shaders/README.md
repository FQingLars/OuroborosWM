# Test shaders

SPIR-V is compiled offline; the renderer never invokes a GLSL compiler at
runtime. Both the source and the `.spv` files are committed so tests do not
need `glslc`.

Rebuild after editing a shader:

```sh
glslc -fshader-stage=vert -O -o basic.vert.spv basic.vert
glslc -fshader-stage=frag -O -o basic.frag.spv basic.frag
glslc -fshader-stage=vert -O -o custom.vert.spv custom.vert
glslc -fshader-stage=frag -O -o custom.frag.spv custom.frag
```

The vertex layout is fixed by `ouroboroswm_renderer::Vertex`:

| location | type | field |
| --- | --- | --- |
| 0 | `vec2` | `position` |
| 1 | `vec2` | `uv` |
| 2 | `vec4` | `color` |

`VulkanContext::new()` skips pipeline tests with a diagnostic when no Vulkan
loader/device is available; it must not fail the suite on headless CI.
