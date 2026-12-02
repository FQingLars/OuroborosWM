//! Shared frame composition for the windowed and DRM output frontends.
//!
//! Both backends upload client shm textures, build the same `Workspace` scene
//! and cursor overlay, then present through the same Vulkan `Swapchain`. Only
//! the event loop and surface creation differ.

use std::collections::HashMap;
use std::error::Error;
use std::time::{Duration, Instant};

use ouroboroswm_core::Rect;
use ouroboroswm_renderer::{
    Color, Damage, DamageTracker, DrawCommand, Scene, SceneRenderer, Swapchain, TextureId,
    VulkanContext, VulkanError,
};
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use crate::compositor::Protocol;
use crate::compositor::capture::PendingFrame;
use crate::cursor;
use crate::screencopy::{capture_bounds, deliver_frame, render_capture};
use crate::workspace::{ChildDraw, DesktopConfig, WindowDraw, Workspace, quad};

/// Scene plus the outputs that need a new frame.
pub(crate) struct PreparedFrame {
    pub(crate) scene: Scene,
    pub(crate) outputs: Vec<usize>,
    /// Logical damage that produced this frame.
    pub(crate) damage: Damage,
    /// True when global dirty/force made every output a full redraw.
    pub(crate) full: bool,
}

#[derive(Default)]
struct FrameStats {
    frames: u64,
    presented_outputs: u64,
    skipped_outputs: u64,
    full_frames: u64,
    commands: u64,
    prepare_total: Duration,
    prepare_max: Duration,
}

impl FrameStats {
    fn finish(&mut self, outputs: usize, total: usize, commands: usize, elapsed: Duration) {
        self.frames += 1;
        self.presented_outputs += outputs as u64;
        self.skipped_outputs += total.saturating_sub(outputs) as u64;
        if outputs == total {
            self.full_frames += 1;
        }
        self.commands += commands as u64;
        self.prepare_total += elapsed;
        self.prepare_max = self.prepare_max.max(elapsed);
    }

    fn report(&self) {
        let frames = self.frames.max(1);
        let average = self.prepare_total.as_micros() / u128::from(frames);
        eprintln!(
            "frame stats: frames={} outputs_presented={} outputs_skipped={} full_frames={} avg_prepare={average}us max_prepare={}us commands={}",
            self.frames,
            self.presented_outputs,
            self.skipped_outputs,
            self.full_frames,
            self.prepare_max.as_micros(),
            self.commands
        );
    }
}

#[derive(Clone, Copy)]
struct CursorMeta {
    width: u32,
    height: u32,
    hotspot_x: f32,
    hotspot_y: f32,
    scale: f32,
}

pub(crate) struct Presenter {
    /// Uploaded client buffers keyed by the surface that committed them: the
    /// toplevel itself and every subsurface of its tree.
    textures: HashMap<WlSurface, TextureId>,
    dnd_texture: Option<TextureId>,
    cursor_named_texture: Option<TextureId>,
    cursor_named_meta: Option<CursorMeta>,
    cursor_named_scale: f64,
    cursor_named_icon: Option<CursorIcon>,
    cursor_named_failed: Option<CursorIcon>,
    cursor_client_texture: Option<TextureId>,
    cursor_client_meta: Option<CursorMeta>,
    cursor_client_surface: Option<WlSurface>,
    cursor_visible: bool,
    damage: DamageTracker,
    last_cursor: Option<(f64, f64)>,
    /// The first frame after startup or a renderer rebuild must always draw.
    force: bool,
    stats: FrameStats,
    stats_enabled: bool,
    stats_window: u32,
}

impl Default for Presenter {
    fn default() -> Self {
        Self {
            textures: HashMap::new(),
            dnd_texture: None,
            cursor_named_texture: None,
            cursor_named_meta: None,
            cursor_named_scale: 0.0,
            cursor_named_icon: None,
            cursor_named_failed: None,
            cursor_client_texture: None,
            cursor_client_meta: None,
            cursor_client_surface: None,
            cursor_visible: false,
            damage: DamageTracker::new(),
            last_cursor: None,
            force: true,
            stats: FrameStats::default(),
            stats_enabled: std::env::var_os("OUROBOROSWM_FRAME_STATS").is_some(),
            stats_window: 0,
        }
    }
}

impl Presenter {
    pub(crate) fn set_cursor_visible(&mut self, visible: bool) {
        self.cursor_visible = visible;
    }

    /// Drops texture handles after the renderer itself was recreated.
    pub(crate) fn clear_textures(&mut self) {
        self.textures.clear();
        self.dnd_texture = None;
        self.cursor_named_texture = None;
        self.cursor_named_meta = None;
        self.cursor_named_scale = 0.0;
        self.cursor_named_icon = None;
        self.cursor_named_failed = None;
        self.cursor_client_texture = None;
        self.cursor_client_meta = None;
        self.cursor_client_surface = None;
    }

    /// Invalidates every GPU handle after the renderer was recreated.
    ///
    /// `TextureId`/`MaterialId` are owned by one `SceneRenderer`. Keeping them
    /// after hotplug or VT resume makes the first frame fail with
    /// `TextureNotFound`/`UnknownMaterial` and the display stays black. Reset
    /// the workspace caches and force one full frame.
    pub(crate) fn on_renderer_recreated(&mut self, workspace: &mut Workspace) {
        self.clear_textures();
        workspace.reset_images();
        workspace.reset_materials();
        self.invalidate_full();
    }

    /// Forces the next frame, e.g. after a swapchain or config rebuild.
    pub(crate) fn invalidate_full(&mut self) {
        self.damage.add_full();
        self.force = true;
    }

    /// True when a frame would change anything. Also records cursor damage.
    ///
    /// A ready screencopy frame also requests a redraw even though it does not
    /// change the presented desktop, so captures are serviced on idle output.
    pub(crate) fn needs_frame(&mut self, protocol: &Protocol) -> bool {
        let now = Instant::now();
        self.note_cursor(protocol.state.cursor, &protocol.state.cursor_status);
        self.force
            || protocol.dirty()
            || !self.damage.is_empty()
            || protocol.state.workspace.animations_active(now)
            || protocol.state.workspace.timers_active(now)
            || protocol.state.screencopy.has_ready()
    }

    fn note_cursor(&mut self, cursor: (f64, f64), status: &CursorImageStatus) {
        let current = if self.cursor_visible
            && !matches!(status, CursorImageStatus::Hidden)
            && cursor.0.is_finite()
            && cursor.1.is_finite()
            && cursor.0 >= 0.0
            && cursor.1 >= 0.0
        {
            Some(cursor)
        } else {
            None
        };
        if current == self.last_cursor {
            return;
        }
        let image = self.cursor_meta(status).map(|meta| {
            (
                meta.width,
                meta.height,
                meta.hotspot_x,
                meta.hotspot_y,
                f64::from(meta.scale),
            )
        });
        for rect in cursor_damage(self.last_cursor, current, image) {
            self.damage.add(rect);
        }
        self.last_cursor = current;
    }

    fn cursor_meta(&self, status: &CursorImageStatus) -> Option<CursorMeta> {
        match status {
            CursorImageStatus::Named(icon) if self.cursor_named_icon == Some(*icon) => {
                self.cursor_named_meta
            }
            CursorImageStatus::Surface(surface)
                if self.cursor_client_surface.as_ref() == Some(surface) =>
            {
                self.cursor_client_meta
            }
            _ => None,
        }
    }

    /// Uploads pending shm frames and builds the composed scene for `desktop`.
    /// Returns `None` when nothing changed, so callers can skip presentation.
    pub(crate) fn prepare(
        &mut self,
        renderer: &mut SceneRenderer<'_>,
        protocol: &mut Protocol,
        desktop: &DesktopConfig,
    ) -> Result<Option<PreparedFrame>, Box<dyn Error>> {
        // Run Lua animations and due timers before the dirty check so their
        // style/rect edits are part of this frame. Both ticks are no-ops when
        // nothing is animating, preserving idle-frame skipping.
        let now = Instant::now();
        if protocol.state.workspace.tick_frame(now) {
            protocol.state.mark_dirty();
        }
        if protocol.state.workspace.tick_timers(now) {
            protocol.state.mark_dirty();
        }
        let status = protocol.state.cursor_status.clone();
        self.note_cursor(protocol.state.cursor, &status);
        if !self.force
            && !protocol.dirty()
            && self.damage.is_empty()
            && !protocol.state.workspace.animations_active(now)
            && !protocol.state.workspace.timers_active(now)
        {
            return Ok(None);
        }
        let started = Instant::now();

        let damage = self.damage.take();
        let full = self.force || protocol.dirty() || damage.full;
        // Mirror the drained damage into the screencopy accumulators. This is
        // an observation only: presentation keeps its own copy and gating.
        protocol
            .state
            .screencopy
            .note_frame_damage(&protocol.state.outputs, full, &damage.regions);
        let total = protocol.outputs().len();
        let outputs = if full {
            (0..total).collect()
        } else {
            damaged_output_indices(
                &protocol
                    .outputs()
                    .iter()
                    .map(|entry| entry.rect)
                    .collect::<Vec<_>>(),
                &damage.regions,
            )
        };
        if outputs.is_empty() {
            self.force = false;
            protocol.clear_dirty();
            self.record_stats(0, total, 0, started);
            return Ok(None);
        }

        self.upload_pending(renderer, protocol);
        self.upload_dnd_icon(renderer, protocol);
        self.upload_cursor_surface(renderer, protocol);
        self.ensure_cursor(renderer, desktop.scale, &protocol.state.cursor_status);
        renderer.set_frame_time(protocol.elapsed_seconds());
        let mut scene = self.build_scene(renderer, protocol, desktop)?;
        self.add_dnd_icon(&mut scene, renderer, protocol, desktop);
        self.add_cursor(&mut scene, renderer, protocol, desktop);
        let commands = scene.len();

        self.force = false;
        protocol.clear_dirty();
        self.record_stats(outputs.len(), total, commands, started);
        Ok(Some(PreparedFrame {
            scene,
            outputs,
            damage,
            full,
        }))
    }

    fn record_stats(&mut self, outputs: usize, total: usize, commands: usize, started: Instant) {
        if !self.stats_enabled {
            return;
        }
        self.stats
            .finish(outputs, total, commands, started.elapsed());
        self.stats_window += 1;
        if self.stats_window >= 120 {
            self.stats.report();
            self.stats = FrameStats::default();
            self.stats_window = 0;
        }
    }

    /// Drains `State::pending` into GPU textures, replacing the previous frame
    /// of the same surface (toplevel or subsurface).
    pub(crate) fn upload_pending(
        &mut self,
        renderer: &mut SceneRenderer<'_>,
        protocol: &mut Protocol,
    ) {
        for surface in protocol.state.pending_removals.drain() {
            if let Some(texture) = self.textures.remove(&surface) {
                renderer.textures_mut().remove(texture);
            }
        }
        for frame in protocol.state.pending.drain(..) {
            let Some(surface) = frame.surface().cloned() else {
                continue;
            };
            let texture = match frame {
                PendingFrame::Shm(frame) => renderer.textures_mut().upload(
                    frame.width,
                    frame.height,
                    frame.format,
                    &frame.pixels,
                ),
                PendingFrame::Dmabuf(frame) => renderer.textures_mut().import_dmabuf(frame.image),
            };
            match texture {
                Ok(texture) => {
                    if let Some(old) = self.textures.insert(surface, texture) {
                        renderer.textures_mut().remove(old);
                    }
                }
                Err(error) => eprintln!("cannot upload client frame: {error}"),
            }
        }
    }

    /// Removes textures for surfaces that no longer belong to a window tree:
    /// destroyed toplevels/popups/layers and destroyed subsurfaces. Hot reload
    /// keeps the protocol surfaces, so their textures stay valid; frontends
    /// clear all handles only when the renderer itself is recreated.
    fn prune_textures(&mut self, renderer: &mut SceneRenderer<'_>, protocol: &Protocol) {
        let state = &protocol.state;
        let dead: Vec<WlSurface> = self
            .textures
            .keys()
            .filter(|surface| {
                !state.windows.contains_key(*surface) && !state.subsurfaces.contains_key(*surface)
            })
            .cloned()
            .collect();
        for surface in dead {
            if let Some(texture) = self.textures.remove(&surface) {
                renderer.textures_mut().remove(texture);
            }
        }
    }

    fn upload_dnd_icon(&mut self, renderer: &mut SceneRenderer<'_>, protocol: &mut Protocol) {
        if let Some(frame) = protocol.state.dnd_icon_frame.take() {
            match renderer.textures_mut().upload(
                frame.width,
                frame.height,
                frame.format,
                &frame.pixels,
            ) {
                Ok(texture) => {
                    if let Some(old) = self.dnd_texture.replace(texture) {
                        renderer.textures_mut().remove(old);
                    }
                }
                Err(error) => eprintln!("cannot upload drag icon: {error}"),
            }
        }
        if protocol.state.dnd_icon.is_none()
            && let Some(old) = self.dnd_texture.take()
        {
            renderer.textures_mut().remove(old);
        }
    }

    fn add_dnd_icon(
        &self,
        scene: &mut Scene,
        renderer: &SceneRenderer<'_>,
        protocol: &Protocol,
        desktop: &DesktopConfig,
    ) {
        let (Some(texture), Some(_)) = (self.dnd_texture, protocol.state.dnd_icon.as_ref()) else {
            return;
        };
        let Some((width, height)) = renderer.textures().texture_size(texture) else {
            return;
        };
        let scale = desktop.scale.max(f64::EPSILON) as f32;
        let (x, y) = dnd_anchor(
            protocol.state.dnd_from_touch,
            protocol.state.touch_dnd_pos,
            protocol.state.cursor,
        );
        scene.push(DrawCommand::Texture {
            source: None,
            rect: Rect::new(
                x as f32,
                y as f32,
                width as f32 / scale,
                height as f32 / scale,
            ),
            texture,
            tint: Color::WHITE,
            z: i32::MAX - 1,
        });
    }

    /// Builds the shared global scene without the compositor cursor.
    ///
    /// Cursor composition is separate so a screencopy request with
    /// `overlay_cursor = 0` never contains the cursor even though the presented
    /// scene does.
    fn build_scene(
        &mut self,
        renderer: &mut SceneRenderer<'_>,
        protocol: &mut Protocol,
        desktop: &DesktopConfig,
    ) -> Result<Scene, Box<dyn Error>> {
        // `build_scene` is also used by screencopy without a preceding
        // `prepare`, so drop orphaned textures here rather than only in the
        // regular frame path.
        self.prune_textures(renderer, protocol);
        let windows: Vec<WindowDraw> = {
            let state = &protocol.state;
            let textures = renderer.textures();
            state
                .windows
                .iter()
                .map(|(surface, object)| {
                    let texture = self.textures.get(surface).copied();
                    let buffer_size = texture.and_then(|texture| textures.texture_size(texture));
                    let geometry = state.window_geometry(surface);
                    let scale = state.surface_buffer_scale(surface);
                    let children = state
                        .child_surfaces(surface)
                        .into_iter()
                        .filter_map(|child| {
                            let texture = self.textures.get(&child.surface).copied()?;
                            let buffer_size = textures.texture_size(texture)?;
                            Some(ChildDraw {
                                texture,
                                buffer_size,
                                offset: child.offset,
                            })
                        })
                        .collect();
                    WindowDraw {
                        object: *object,
                        texture,
                        buffer_size,
                        geometry,
                        scale,
                        children,
                    }
                })
                .collect()
        };
        protocol.state.workspace.ensure_materials(renderer)?;
        protocol.state.workspace.ensure_images(renderer)?;
        let scene = protocol
            .state
            .workspace
            .scene(desktop, &windows, renderer.material())?;
        Ok(renderer.prepare_scene(&scene)?)
    }

    /// Loads and uploads the themed cursor for `scale`, or marks it failed so
    /// the placeholder quads are used without a retry every frame.
    fn ensure_cursor(
        &mut self,
        renderer: &mut SceneRenderer<'_>,
        scale: f64,
        status: &CursorImageStatus,
    ) {
        let CursorImageStatus::Named(icon) = status else {
            return;
        };
        let icon = *icon;
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        if self.cursor_named_icon == Some(icon)
            && self.cursor_named_texture.is_some()
            && (self.cursor_named_scale - scale).abs() < 0.001
        {
            return;
        }
        if self.cursor_named_failed == Some(icon) {
            return;
        }
        let Some(image) = cursor::load_cursor_icon(scale, icon) else {
            eprintln!("cannot load cursor icon {icon:?}; using placeholder cursor");
            self.cursor_named_failed = Some(icon);
            self.cursor_named_icon = None;
            if let Some(old) = self.cursor_named_texture.take() {
                renderer.textures_mut().remove(old);
            }
            return;
        };
        match renderer.textures_mut().upload(
            image.width,
            image.height,
            ash::vk::Format::R8G8B8A8_UNORM,
            &image.pixels,
        ) {
            Ok(texture) => {
                if let Some(old) = self.cursor_named_texture.replace(texture) {
                    renderer.textures_mut().remove(old);
                }
                self.cursor_named_meta = Some(CursorMeta {
                    width: image.width,
                    height: image.height,
                    hotspot_x: image.hotspot_x,
                    hotspot_y: image.hotspot_y,
                    scale: image.scale as f32,
                });
                self.cursor_named_scale = image.scale;
                self.cursor_named_icon = Some(icon);
            }
            Err(error) => {
                eprintln!("cannot upload cursor image: {error}");
                self.cursor_named_failed = Some(icon);
                self.cursor_named_icon = None;
            }
        }
    }

    /// Uploads a buffer committed by the current client cursor surface.
    fn upload_cursor_surface(&mut self, renderer: &mut SceneRenderer<'_>, protocol: &mut Protocol) {
        let Some(frame) = protocol.state.cursor_surface_frame.take() else {
            return;
        };
        let CursorImageStatus::Surface(surface) = &protocol.state.cursor_status else {
            return;
        };
        if surface != &frame.surface {
            return;
        }
        match renderer
            .textures_mut()
            .upload(frame.width, frame.height, frame.format, &frame.pixels)
        {
            Ok(texture) => {
                if let Some(old) = self.cursor_client_texture.replace(texture) {
                    renderer.textures_mut().remove(old);
                }
                self.cursor_client_meta = Some(CursorMeta {
                    width: frame.width,
                    height: frame.height,
                    hotspot_x: frame.hotspot_x,
                    hotspot_y: frame.hotspot_y,
                    scale: frame.scale,
                });
                self.cursor_client_surface = Some(frame.surface);
            }
            Err(error) => eprintln!("cannot upload client cursor: {error}"),
        }
    }

    /// Appends the themed cursor texture, or the two placeholder quads.
    fn add_cursor(
        &self,
        scene: &mut Scene,
        renderer: &SceneRenderer<'_>,
        protocol: &Protocol,
        desktop: &DesktopConfig,
    ) {
        if !self.cursor_visible
            || matches!(&protocol.state.cursor_status, CursorImageStatus::Hidden)
        {
            return;
        }
        let (x, y) = protocol.state.cursor;
        if !x.is_finite()
            || !y.is_finite()
            || x < 0.0
            || y < 0.0
            || x >= f64::from(desktop.width)
            || y >= f64::from(desktop.height)
        {
            return;
        }
        let meta = self.cursor_meta(&protocol.state.cursor_status);
        let texture = match &protocol.state.cursor_status {
            CursorImageStatus::Named(_) => self.cursor_named_texture,
            CursorImageStatus::Surface(_) => self.cursor_client_texture,
            CursorImageStatus::Hidden => None,
        };
        if let (Some(texture), Some(meta)) = (texture, meta) {
            let scale = meta.scale.max(f32::EPSILON);
            scene.push(DrawCommand::Texture {
                source: None,
                rect: Rect::new(
                    x as f32 - meta.hotspot_x / scale,
                    y as f32 - meta.hotspot_y / scale,
                    meta.width as f32 / scale,
                    meta.height as f32 / scale,
                ),
                texture,
                tint: Color::WHITE,
                z: i32::MAX,
            });
            return;
        }
        let material = renderer.material();
        let [border, body] = cursor_quads(x, y);
        scene.push(quad(
            border,
            Color::new(0.05, 0.05, 0.08, 1.0),
            material,
            i32::MAX,
        ));
        scene.push(quad(
            body,
            Color::new(0.96, 0.96, 0.96, 1.0),
            material,
            i32::MAX,
        ));
    }

    /// Renders queued `wlr-screencopy` frames from the current composed scene.
    ///
    /// Client shm buffers must already be uploaded as textures (through
    /// [`Presenter::prepare`] or [`Presenter::upload_pending`]). Each request
    /// is rendered once, into an offscreen target sized to the clipped output
    /// region, then copied into the client buffer from the event loop (never
    /// from the protocol handler).
    pub(crate) fn capture_pending(
        &mut self,
        context: &VulkanContext,
        renderer: &mut SceneRenderer<'_>,
        protocol: &mut Protocol,
        desktop: &DesktopConfig,
    ) {
        debug_assert!(
            !protocol.state.screencopy.has_ready() || protocol.state.screencopy.has_pending()
        );
        let pending = protocol.state.screencopy.take_ready();
        if pending.is_empty() {
            return;
        }

        // Draw handlers run once per capture batch; only the cursor differs
        // between `overlay_cursor` requests, so clone the plain scene for that.
        let plain = match self.build_scene(renderer, protocol, desktop) {
            Ok(scene) => scene,
            Err(error) => {
                eprintln!("screencopy: cannot build scene: {error}");
                for request in pending {
                    request.frame.failed();
                }
                return;
            }
        };
        self.upload_cursor_surface(renderer, protocol);
        self.ensure_cursor(renderer, desktop.scale, &protocol.state.cursor_status);
        let with_cursor =
            if self.cursor_visible && pending.iter().any(|request| request.overlay_cursor) {
                let mut scene = plain.clone();
                self.add_cursor(&mut scene, renderer, protocol, desktop);
                Some(scene)
            } else {
                None
            };

        // Batch semantics: every frame captured now sees the same pre-batch
        // damage, and an output's accumulator is cleared only when at least one
        // of its frames was delivered successfully.
        let mut captured: Vec<String> = Vec::new();
        for request in pending {
            let Some(entry) = protocol.state.outputs.get(request.output) else {
                request.frame.failed();
                continue;
            };
            let output_name = entry.info.name.clone();
            let bounds = capture_bounds(entry, request.region);
            let scale = entry.info.scale as f32;
            let damage = protocol.state.screencopy.damage_for(entry, request.region);
            let scene = if request.overlay_cursor {
                with_cursor.as_ref().unwrap_or(&plain)
            } else {
                &plain
            };
            let scaled = if (scale - 1.0).abs() > f32::EPSILON {
                Some(scene.scaled(scale))
            } else {
                None
            };
            let source = scaled.as_ref().unwrap_or(scene);
            match render_capture(
                context,
                renderer,
                source,
                (bounds.x, bounds.y),
                request.region.size(),
            ) {
                Ok(frame) => {
                    if deliver_frame(&request, &frame, &damage) {
                        captured.push(output_name);
                    }
                }
                Err(error) => {
                    eprintln!("screencopy: cannot render capture: {error}");
                    request.frame.failed();
                }
            }
        }
        for output_name in captured {
            protocol.state.screencopy.clear_damage(&output_name);
        }
    }
}

/// Presents the shared global scene to every output and notifies clients only
/// after all outputs succeeded.
///
/// Each output gets a viewport-sized copy of `scene` translated by its global
/// origin. The GPU viewport clips that copy, so the single global cursor and any
/// window straddling a boundary appear on each output only where they belong.
/// Client textures live in one map and are sampled by every output.
pub(crate) fn present_scene(
    swapchains: &mut [Swapchain<'_>],
    renderer: &SceneRenderer<'_>,
    protocol: &mut Protocol,
    scene: &Scene,
    outputs: &[usize],
    damage: &Damage,
    full: bool,
) -> Result<(), VulkanError> {
    let entries = protocol.outputs();
    if swapchains.len() != entries.len() {
        return Err(VulkanError::OutputMismatch {
            swapchains: swapchains.len(),
            outputs: entries.len(),
        });
    }

    let mut presented = Vec::with_capacity(outputs.len());
    for &index in outputs {
        let (Some(swapchain), Some(output)) = (swapchains.get_mut(index), entries.get(index))
        else {
            return Err(VulkanError::OutputMismatch {
                swapchains: swapchains.len(),
                outputs: entries.len(),
            });
        };
        let scale = output.info.scale as f32;
        let scaled = if (scale - 1.0).abs() > f32::EPSILON {
            Some(scene.scaled(scale))
        } else {
            None
        };
        let source = scaled.as_ref().unwrap_or(scene);
        let region = if full || damage.full {
            None
        } else {
            let Some(region) = damage_region(&damage.regions, output.rect, scale) else {
                continue;
            };
            Some(region)
        };
        if output.rect.x == 0.0 && output.rect.y == 0.0 && scaled.is_none() {
            swapchain.present(renderer, source, Color::BLACK, region)?;
        } else {
            let local = source.translated(-output.rect.x * scale, -output.rect.y * scale);
            swapchain.present(renderer, &local, Color::BLACK, region)?;
        }
        presented.push(index);
    }
    protocol.send_frame_callbacks_for(&presented);
    Ok(())
}

/// Physical bounding box of all logical damage regions for one output.
///
/// The returned rectangle is conservative: it starts at the floored top-left
/// and ends at the ceiled bottom-right, so fractional scaling never clips a
/// damaged pixel. `None` means nothing on this output changed.
fn damage_region(regions: &[Rect], output: Rect, scale: f32) -> Option<ash::vk::Rect2D> {
    let mut left = f32::INFINITY;
    let mut top = f32::INFINITY;
    let mut right = f32::NEG_INFINITY;
    let mut bottom = f32::NEG_INFINITY;
    for region in regions {
        let Some(visible) = output.intersection(*region) else {
            continue;
        };
        left = left.min(visible.x);
        top = top.min(visible.y);
        right = right.max(visible.right());
        bottom = bottom.max(visible.bottom());
    }
    if !left.is_finite() || !top.is_finite() || !right.is_finite() || !bottom.is_finite() {
        return None;
    }
    if right <= left || bottom <= top {
        return None;
    }
    let x = ((left - output.x) * scale).floor().max(0.0) as i32;
    let y = ((top - output.y) * scale).floor().max(0.0) as i32;
    let right = ((right - output.x) * scale).ceil().max(0.0) as i32;
    let bottom = ((bottom - output.y) * scale).ceil().max(0.0) as i32;
    let width = right - x;
    let height = bottom - y;
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(ash::vk::Rect2D {
        offset: ash::vk::Offset2D { x, y },
        extent: ash::vk::Extent2D {
            width: width.unsigned_abs(),
            height: height.unsigned_abs(),
        },
    })
}

/// Outputs whose logical rect intersects at least one damage region.
#[must_use]
fn damaged_output_indices(output_rects: &[Rect], regions: &[Rect]) -> Vec<usize> {
    output_rects
        .iter()
        .enumerate()
        .filter(|(_, output)| {
            regions
                .iter()
                .any(|region| output.intersection(*region).is_some())
        })
        .map(|(index, _)| index)
        .collect()
}

/// Touch drags follow the finger; pointer drags follow the cursor.
fn dnd_anchor(from_touch: bool, touch: Option<(f64, f64)>, cursor: (f64, f64)) -> (f64, f64) {
    if from_touch {
        touch.unwrap_or(cursor)
    } else {
        cursor
    }
}

fn cursor_damage(
    old: Option<(f64, f64)>,
    new: Option<(f64, f64)>,
    image: Option<(u32, u32, f32, f32, f64)>,
) -> Vec<Rect> {
    let mut rects = Vec::with_capacity(4);
    for cursor in [old, new].into_iter().flatten() {
        if let Some((width, height, hotspot_x, hotspot_y, scale)) = image {
            let scale = if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            } as f32;
            rects.push(Rect::new(
                cursor.0 as f32 - hotspot_x / scale,
                cursor.1 as f32 - hotspot_y / scale,
                width as f32 / scale,
                height as f32 / scale,
            ));
        } else {
            let [border, body] = cursor_quads(cursor.0, cursor.1);
            rects.push(border);
            rects.push(body);
        }
    }
    rects
}

fn cursor_quads(x: f64, y: f64) -> [Rect; 2] {
    let x = x as f32;
    let y = y as f32;
    [
        Rect::new(x - 1.0, y - 1.0, 12.0, 16.0),
        Rect::new(x, y, 10.0, 14.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::{cursor_damage, cursor_quads, damage_region, damaged_output_indices, dnd_anchor};
    use ouroboroswm_core::Rect;

    #[test]
    fn dnd_anchor_follows_the_finger_only_for_touch_drags() {
        assert_eq!(
            dnd_anchor(false, Some((10.0, 20.0)), (30.0, 40.0)),
            (30.0, 40.0)
        );
        assert_eq!(
            dnd_anchor(true, Some((10.0, 20.0)), (30.0, 40.0)),
            (10.0, 20.0)
        );
        assert_eq!(dnd_anchor(true, None, (30.0, 40.0)), (30.0, 40.0));
    }

    #[test]
    fn cursor_quads_places_a_border_around_the_pointer() {
        let [border, body] = cursor_quads(100.0, 50.0);
        assert_eq!(border, Rect::new(99.0, 49.0, 12.0, 16.0));
        assert_eq!(body, Rect::new(100.0, 50.0, 10.0, 14.0));
    }

    #[test]
    fn damaged_outputs_only_include_intersecting_viewports() {
        let outputs = [
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            Rect::new(1920.0, 0.0, 2560.0, 1440.0),
        ];
        assert_eq!(
            damaged_output_indices(&outputs, &[Rect::new(2000.0, 40.0, 40.0, 40.0)]),
            vec![1]
        );
        assert_eq!(
            damaged_output_indices(&outputs, &[Rect::new(1800.0, 40.0, 200.0, 40.0)]),
            vec![0, 1]
        );
        assert!(damaged_output_indices(&outputs, &[]).is_empty());
        assert!(damaged_output_indices(&outputs, &[Rect::new(5000.0, 0.0, 10.0, 10.0)]).is_empty());
    }

    #[test]
    fn damage_region_is_a_scaled_conservative_bbox() {
        let output = Rect::new(100.0, 50.0, 800.0, 600.0);
        let region = damage_region(&[Rect::new(150.0, 100.0, 20.0, 20.0)], output, 2.0)
            .expect("damage intersects the output");
        assert_eq!(region.offset.x, 100);
        assert_eq!(region.offset.y, 100);
        assert_eq!(region.extent.width, 40);
        assert_eq!(region.extent.height, 40);
        assert!(damage_region(&[Rect::new(0.0, 0.0, 10.0, 10.0)], output, 1.0).is_none());
    }

    #[test]
    fn damage_region_unions_disjoint_regions() {
        let output = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let region = damage_region(
            &[
                Rect::new(200.0, 100.0, 10.0, 10.0),
                Rect::new(300.0, 200.0, 10.0, 10.0),
            ],
            output,
            1.0,
        )
        .expect("both regions intersect the output");
        assert_eq!(region.offset, ash::vk::Offset2D { x: 200, y: 100 });
        assert_eq!(
            region.extent,
            ash::vk::Extent2D {
                width: 110,
                height: 110
            }
        );
    }

    #[test]
    fn cursor_damage_covers_both_old_and_new_positions() {
        let rects = cursor_damage(Some((10.0, 10.0)), Some((40.0, 20.0)), None);
        assert_eq!(rects.len(), 4);
        assert!(rects.contains(&Rect::new(9.0, 9.0, 12.0, 16.0)));
        assert!(rects.contains(&Rect::new(39.0, 19.0, 12.0, 16.0)));
        assert!(cursor_damage(None, None, None).is_empty());
    }

    #[test]
    fn themed_cursor_damage_uses_the_hotspot_and_scale() {
        let rects = cursor_damage(Some((100.0, 50.0)), None, Some((32, 32, 4.0, 6.0, 2.0)));
        assert_eq!(rects, vec![Rect::new(98.0, 47.0, 16.0, 16.0)]);
        assert!(cursor_damage(None, None, Some((32, 32, 4.0, 6.0, 0.0))).is_empty());
    }
}
