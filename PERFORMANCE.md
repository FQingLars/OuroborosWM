# Performance baseline

Measured on 2026-11-30.

Hardware: AMD Radeon 780M (RADV PHOENIX), 2560x1600 panel. Nested `--window`
runs inside a KDE Wayland session, so GPU/CPU percentages are for the
OuroborosWM process only, not the whole machine.

## Method

Live frames:

```sh
OUROBOROSWM_FRAME_STATS=1 ./target/release/ouroboroswm --window
```

In parallel, the compositor process' GPU time is sampled from
`/proc/<pid>/fdinfo/*`, field `drm-engine-gfx`. The percentage is the delta of
that counter over wall time. This excludes the KDE compositor and other
processes, which makes it usable on a shared desktop.

Per-frame shader cost:

```sh
cargo run --release -p ouroboroswm --example wallpaper_bench
```

The offscreen benchmark renders a 2560x1600 quad for 120 frames and reports
wall time; the same `drm-engine-gfx` delta gives GPU milliseconds per frame.
Readback is identical for all variants, so the solid/sea difference is the
shader.

## Results

Live desktop, default UI, no client windows:

| Variant | FPS | GPU engine | Process CPU | `prepare` avg | `prepare` max |
|---|---:|---:|---:|---:|---:|
| `sea30` (default, one Voronoi, `frame_interval = 33`) | 30 | **8.8%** | 10.2% | 0.74 ms | 1.9 ms |
| `sea60` (`frame_interval = 16`) | 60 | **16.0%** | 19.1% | 0.90 ms | 2.0 ms |
| `solid30` (animation armed, flat quad instead of sea) | 30 | **3.0%** | 9.5% | 0.80 ms | 1.7 ms |
| `static` (no desktop `on_frame`) | idle | **0.3%** | 3.5% | — | — |
| `plain` (no animation, no material) | idle | 0.1% | 3.5% | — | — |

All variants render the complete 123-command scene on every presented frame.
No outputs were skipped in these runs.

Offscreen at exactly 2560x1600:

| Variant | GPU time per frame |
|---|---:|
| solid quad | 0.92 ms |
| sea shader | 2.94 ms |
| shader delta | **2.02 ms** |

## Interpretation

- Throttling to 30 fps and removing the second Voronoi layer took the
  wallpaper from the old ~31% (60 fps, two layers) to **~9% at 2560x1600**.
  At 60 fps the current shader would be ~17-18%.
- At 30 fps the shader is roughly **two thirds** of the GPU load: ~5.8 points
  of the 8.8%. The rest (~3%) is the full-scene composite and swapchain.
- CPU is not the bottleneck. Scene preparation is under 1 ms on average;
  process CPU is ~10%, mostly the event loop and command recording.
- The idle compositor still burns ~3.5% CPU with no animation. That is the
  polling/event-loop path, not rendering. It is the next CPU-side target.
- Scissor/KMS partial updates would not help the animated wallpaper: a
  full-screen animated material damages the whole output every frame.

## Next optimization options

1. Half-resolution wallpaper target, upscaled to the output. Shader cost
   should drop ~4x, leaving roughly 3% composite + ~1.5% shader at 30 fps.
2. 20-24 fps wallpaper instead of 30. Roughly linear: ~6-7% GPU.
3. Stop the wallpaper when it is fully covered by opaque content.
4. Reduce idle CPU with a calloop-style event loop instead of the fixed 8 ms
   poll.

Do not add per-pixel scissor or KMS partial present for this workload without
new measurements; it does not address the dominant cost.
