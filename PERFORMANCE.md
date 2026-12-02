# Performance baseline

Measured on 2026-11-30 (`--window`) and 2026-12-02 (`--drm`).

Hardware: AMD Radeon 780M (RADV PHOENIX), 2560x1600 panel. The `--window`
numbers are from a nested window inside KDE; the `--drm` numbers are a real
TTY session on the panel. See each section for what the GPU percentage covers.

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

These runs predate the persistent composition image, so every presented frame
redrew the whole scene. No outputs were skipped in these runs.

Offscreen at exactly 2560x1600:

| Variant | GPU time per frame |
|---|---:|
| solid quad | 0.92 ms |
| sea shader | 2.94 ms |
| shader delta | **2.02 ms** |

## Half-resolution result

`shader_scale = 0.5` renders the sea material into a 1280x800 texture and
composites it with linear filtering. Same session, 2560x1600, no clients:

| Variant | FPS | GPU | CPU | prepare avg |
|---|---:|---:|---:|---:|
| full-res sea | 30 | 8.8% | 10.2% | 0.74 ms |
| half-res sea | 30 | **4.3%** | 9.8% | 1.56 ms |

The shader portion dropped from ~5.8 points to ~1.3 points (about 4.4x); the
remaining ~3 points are the full-scene composite and swapchain. Scene
preparation is higher because the low-res pass records and waits on its own
command buffer, but total CPU is slightly lower and GPU more than halved.

## DRM/KMS result

Real TTY session (`--drm`, eDP-1 at 2560x1600@60.002), no client windows. Each
variant ran 2 s warm-up plus 10 s sampling. CPU is `/proc/<pid>/stat` ticks
divided by `CLK_TCK` and wall time (percentage of one core). The compositor's
`drm-engine-gfx` fdinfo counters stayed at zero with the Vulkan display path,
so GPU is the system-wide `gpu_busy_percent`; it includes idle Xwayland, hence
the static row is the useful baseline.

| Variant | FPS | GPU busy | Process CPU | `prepare` avg | `prepare` max |
|---|---:|---:|---:|---:|---:|
| `sea30` half-res (default) | 30 | **7.1%** | 9.85% | 2.08 ms | 3.19 ms |
| `sea30` full-res | 30 | 10.2% | 9.15% | 0.74 ms | 1.44 ms |
| `sea60` half-res | 60 | 15.9% | 15.81% | 1.72 ms | 2.96 ms |
| `static` (no desktop `on_frame`) | idle | **0.0%** | 0.60% | — | — |

All animated variants held a stable 14 760 commands and 120/120 full frames per
stats window. The static desktop presented no frames at all.

Half-resolution saves about 3.1 GPU points (~30%) but costs roughly 0.7 CPU
points and raises `prepare` max from 1.4 ms to 3.2 ms because it adds an
offscreen pass and a composition sample. That is still well under the 33 ms
budget. 60 fps costs about 1.6x GPU and 1.7x CPU versus 30 fps half-res, which is
not worth it for a decorative wallpaper. The static row confirms the DRM
`poll(2)` idle loop and animation gating: 0.6% CPU and zero presented frames.

The only shutdown noise is `idle poll failed: Interrupted system call` on
SIGTERM; there is no KMS restore error or abort.

## Interpretation

- Throttling to 30 fps and removing the second Voronoi layer took the
  wallpaper from the old ~31% (60 fps, two layers) to **~9% at 2560x1600**.
  At 60 fps the current shader would be ~17-18%.
- At 30 fps the shader is roughly **two thirds** of the GPU load: ~5.8 points
  of the 8.8%. The rest (~3%) is the full-scene composite and swapchain.
- CPU is not the bottleneck. Scene preparation is under 1 ms on average;
  process CPU is ~10%, mostly the event loop and command recording.
- The measured ~3.5% idle CPU came from the winit frontend's 8 ms polling
  loop, not from rendering. The DRM frontend now blocks in `poll(2)` instead
  (see below).
- Scissor/KMS partial updates would not help the animated wallpaper: a
  full-screen animated material damages the whole output every frame.

## Persistent composition

Every `Swapchain` now owns a full-size composition image. A full frame clears
and redraws it; a partial frame (`scissor` + `LOAD_OP_LOAD`) rewrites only the
conservative physical bounding box of the logical damage, then the whole
composition image is copied into the acquired swapchain image. The copy is
required because swapchain images rotate and their previous contents are not
guaranteed. Cursor-only and small-commit frames therefore stop re-recording the
entire command list; the animated wallpaper still produces full damage on its
own 30 fps ticks, so its shader cost is unchanged.

Resize, hotplug, scale changes, `damage.full`, and global `dirty` force a full
composition. KMS direct scanout still goes through the same swapchain copy;
`FB_DAMAGE_CLIPS`/KMS partial present is not implemented.

## Idle loop

`--drm` no longer sleeps for a fixed 12 ms. `DrmApp::wait_for_events` polls the
Wayland display, libinput, udev, libseat and XWayland file descriptors, so
input, client commits, X11 traffic, hotplug and VT switches wake the loop
immediately. The timeout is 16 ms only when a frame is due; otherwise it is the
nearest animation/timer/key-repeat deadline, capped at 250 ms for config mtime
and autosave. An idle desktop therefore wakes a few times per second instead of
80-250 times.

`--window` now uses the same idle strategy through a wake proxy.
`window.rs` builds a typed `EventLoop<AppEvent>` and starts one `IdleProxy`
thread that duplicates the Wayland and XWayland file descriptors with
`BorrowedFd::try_clone_to_owned` and waits on them with edge-triggered
`epoll` (`EPOLLIN|ET`, registered once, sent as `AppEvent::Wake`). A
level-triggered `poll` on a persistently readable fd would wake the loop
continuously; edge triggering delivers one wake per new batch of data.
`about_to_wait` and `user_event` share `poll_sources`; the winit loop
sleeps until the nearest frame/timer/key-repeat deadline, using 16 ms only when
a frame is due with no scheduled deadline, and caps the wait at 250 ms for
config mtime and autosave. The unconditional `WaitUntil(8ms)` polling is gone.
Measured on this machine: an animation-free `--window` config presents zero
frames and uses about 2% CPU; the full `default.lua` with desktop animations
removed also presents zero frames at about 3.5% CPU. The same static desktop
under `--drm` uses 0.6% CPU and presents zero frames.

KMS `FB_DAMAGE_CLIPS`/partial scanout is not implemented: `--drm` presents
through a Vulkan `VK_KHR_display` surface, so RADV owns the KMS framebuffers
and the compositor cannot attach damage clips or issue atomic page-flip ioctls
on them. The existing persistent composition image and scissor reduce redraw
work, but every presented output still copies the full composition into the
acquired swapchain image. Direct KMS page-flip output would be a separate
backend, not a small damage patch.

## Next optimization options

1. Half-resolution wallpaper target, upscaled to the output. Shader cost
   dropped ~4.4x, leaving ~3% composite + ~1.3% shader at 30 fps. Implemented
   as the `shader_scale` style property, with `desktop.shader_scale = 0.5` in
   the default config.
2. 20-24 fps wallpaper instead of 30. Roughly linear: ~6-7% GPU.
3. Stop the wallpaper when it is fully covered by opaque content.

Do not add per-pixel scissor or KMS partial present for this workload without
new measurements; it does not address the dominant cost.
