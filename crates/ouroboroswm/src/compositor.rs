//! Headless Wayland compositor skeleton.
//!
//! Protocol handling and optional frame capture are implemented here. There is
//! still no output/input backend: `--capture` proves the client-buffer path by
//! rendering one composed frame to a PPM, while `--compositor` stays
//! protocol-only.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ash::vk;
use serde_json::json;

use smithay::backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState};
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::input::keyboard::{FilterResult, KeyboardHandle, KeyboardSource, Keycode, XkbConfig};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent, PointerHandle,
};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::{
    wl_buffer, wl_output::WlOutput, wl_seat, wl_shm, wl_surface::WlSurface,
};
use smithay::reexports::wayland_server::{Client, Display, ListeningSocket};
use smithay::utils::{Logical, Physical, Point, Raw, Rectangle, Serial, Size, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, RectangleKind,
    RegionAttributes, SurfaceAttributes, TraversalAction, with_states, with_surface_tree_downward,
};
use smithay::wayland::input_method::{
    InputMethodHandler, InputMethodManagerState, PopupSurface as InputMethodPopup,
};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::pointer_constraints::{
    ConstraintRemove, PointerConstraint, PointerConstraintsHandler, PointerConstraintsState,
    with_pointer_constraint,
};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerSurface, LayerSurfaceCachedState, LayerSurfaceConfigure,
    WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgPopupSurfaceData, XdgShellHandler,
    XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{BufferData, ShmHandler, ShmState, with_buffer_contents};
use smithay::wayland::text_input::{TextInputActivation, TextInputManagerState, TextInputSeat};
use smithay::wayland::xwayland_shell::XWaylandShellState;
use smithay::xwayland::XWaylandClientData;

use ouroboroswm_core::{ObjectId, Rect};
use ouroboroswm_inspect::Inspector;
use ouroboroswm_renderer::{Color, DEFAULT_FORMAT, OffscreenTarget, SceneRenderer, VulkanContext};
use ouroboroswm_ui::EventKind;

use crate::xwayland::{FocusTarget, XWaylandHost, XWaylandState, configure_surface};

use crate::layer::{
    anchor_names, edge_name, exclusive_zone_value, keyboard_interactivity_name, layer_name,
    layer_placement, layer_strut, layer_z, output_index_for_point,
};
use crate::presenter::Presenter;
use crate::screencopy::ScreencopyState;
use crate::settings::{ConfigInput, ConfigPaths, Overrides};
use crate::workspace::{DesktopConfig, WindowDraw, Workspace, dimension, ppm_bytes};

pub fn run(
    desktop: &DesktopConfig,
    config: Option<&ConfigInput>,
    capture: Option<&Path>,
) -> Result<(), Box<dyn Error>> {
    // The headless frontend keeps the latest client shm frame per object so a
    // later screencopy request can composite current window content even
    // though there is no presentation loop to upload textures every frame.
    let mut protocol = match config {
        Some(config) => Protocol::new_configured(
            desktop,
            true,
            None,
            config.source.clone(),
            &config.paths,
            config.overrides.clone(),
        )?,
        None => Protocol::new(desktop, true)?,
    };
    println!(
        "OuroborosWM listening on {} — set WAYLAND_DISPLAY to this value",
        protocol.socket_name()
    );
    if capture.is_none()
        && let Err(error) = protocol.start_xwayland()
    {
        eprintln!("XWayland unavailable, continuing without X11 support: {error}");
    }

    let mut captured = None;
    let mut capture_deadline = None;
    let mut headless_gpu: Option<HeadlessGpu> = None;
    let mut capture_unavailable = false;

    loop {
        protocol.poll_config()?;
        protocol.state.workspace.autosave_tick()?;
        protocol.poll()?;
        protocol.poll_xwayland();

        if let Some(path) = capture {
            if let Some(frame) = protocol.state.pending.pop() {
                captured = Some(frame);
                capture_deadline.get_or_insert_with(|| Instant::now() + Duration::from_millis(400));
            }

            if capture_deadline.is_some_and(|deadline| Instant::now() >= deadline)
                && let Some(frame) = captured.take()
            {
                let rendered = render_capture(desktop, &protocol.state.workspace, frame)?;
                std::fs::write(path, ppm_bytes(&rendered))?;
                println!(
                    "wrote {} ({}x{})",
                    path.display(),
                    rendered.width(),
                    rendered.height()
                );
                break;
            }
        } else {
            if capture_unavailable {
                protocol.state.screencopy.fail_all();
                protocol.retain_latest_pending_frames();
            } else {
                if headless_gpu.is_none() && protocol.state.screencopy.has_ready() {
                    match HeadlessGpu::new() {
                        Ok(gpu) => headless_gpu = Some(gpu),
                        Err(error) => {
                            eprintln!(
                                "screencopy unavailable, continuing without captures: {error}"
                            );
                            capture_unavailable = true;
                            protocol.state.screencopy.fail_all();
                        }
                    }
                }
                if let Some(gpu) = headless_gpu.as_mut() {
                    gpu.presenter
                        .upload_pending(&mut gpu.renderer, &mut protocol);
                    gpu.presenter.capture_pending(
                        gpu.context,
                        &mut gpu.renderer,
                        &mut protocol,
                        desktop,
                    );
                } else {
                    protocol.retain_latest_pending_frames();
                }
            }
        }

        std::thread::sleep(Duration::from_millis(16));
    }

    Ok(())
}

/// Lazily created offscreen renderer for the headless `--compositor` backend.
///
/// Vulkan is only initialized once a screencopy client appears, so the plain
/// protocol frontend still starts without a GPU. The context is leaked for the
/// same single-process lifetime reason as the window backend.
struct HeadlessGpu {
    context: &'static VulkanContext,
    renderer: SceneRenderer<'static>,
    presenter: Presenter,
}

impl HeadlessGpu {
    fn new() -> Result<Self, Box<dyn Error>> {
        let context = VulkanContext::new()?;
        let context: &'static VulkanContext = Box::leak(Box::new(context));
        let renderer = SceneRenderer::new(context, DEFAULT_FORMAT)?;
        Ok(Self {
            context,
            renderer,
            presenter: Presenter::default(),
        })
    }
}

/// Smithay display, listening socket and WM state shared by the headless and
/// windowed frontends.
pub(crate) struct Protocol {
    /// Declared before `display` so the XWayland source and its kill-client
    /// handle are dropped while the Wayland display is still alive.
    xwayland_host: Option<XWaylandHost>,
    pub(crate) display: Display<State>,
    pub(crate) listener: ListeningSocket,
    pub(crate) state: State,
    desktop: DesktopConfig,
    serial: u32,
    start: Instant,
    /// Base Lua file; `None` means the embedded config (tests/headless).
    config_path: Option<PathBuf>,
    config_modified: Option<SystemTime>,
    reloaded: bool,
    consumed_keys: HashSet<u32>,
    /// A press was consumed by the inspector and its release must be swallowed.
    inspector_pressed: bool,
    /// Object that received a Lua `pointer_down` and must get the release/click.
    lua_pressed: Option<ObjectId>,
    /// Object that requested `capture` and must get move/up until release.
    pointer_capture: Option<ObjectId>,
    /// Keys whose `key_down` was consumed by Lua; their release stays local.
    lua_keys: HashSet<u32>,
    /// Alt modifier state, used for compositor-level shortcuts (Alt+F4).
    alt_pressed: bool,
    /// Control modifier state, used for inspector undo/redo.
    ctrl_pressed: bool,
    /// Shift modifier state, used for reverse window cycling.
    shift_pressed: bool,
    /// Last size sent to a client during a Lua-driven resize.
    configured_size: Option<(i32, i32)>,
    /// Set by input/config/protocol changes; consumed by the presenter.
    dirty: bool,
}

#[derive(Clone)]
enum SnapshotSurface {
    Wayland(WlSurface),
    X11(smithay::xwayland::xwm::X11Window),
}

struct WindowSnapshot {
    surface: SnapshotSurface,
    type_name: String,
    name: Option<String>,
    rect: Rect,
    z: i32,
    visible: bool,
    attributes: BTreeMap<String, serde_json::Value>,
}

/// Describes the real hardware output to the Wayland protocol frontend.
#[derive(Clone, Debug)]
pub(crate) struct OutputInfo {
    pub name: String,
    pub make: String,
    pub model: String,
    /// Physical size in millimetres.
    pub physical_size: (i32, i32),
    /// Top-left corner in shared global desktop coordinates.
    pub position: (i32, i32),
    pub width: i32,
    pub height: i32,
    /// Refresh in millihertz.
    pub refresh: i32,
}

impl OutputInfo {
    /// Viewport of this output in the global desktop space.
    #[must_use]
    pub(crate) fn rect(&self) -> Rect {
        Rect::new(
            self.position.0 as f32,
            self.position.1 as f32,
            self.width as f32,
            self.height as f32,
        )
    }
}

/// One physical output as a viewport into the shared global desktop.
pub(crate) struct OutputEntry {
    pub info: OutputInfo,
    pub rect: Rect,
    pub output: Output,
}

/// Places output sizes left-to-right in selection order, starting at `x = 0`.
///
/// This is pure geometry, not window policy: Lua still decides where windows
/// live inside the resulting global desktop.
#[must_use]
pub(crate) fn left_to_right_positions(sizes: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let mut x = 0_i32;
    sizes
        .iter()
        .map(|&(width, _)| {
            let position = (x, 0);
            x = x.saturating_add(width.max(0));
            position
        })
        .collect()
}

/// Bounding box of output viewports in global desktop coordinates.
#[must_use]
pub(crate) fn global_bounds(rects: &[Rect]) -> Rect {
    let Some((first, rest)) = rects.split_first() else {
        return Rect::default();
    };
    rest.iter().fold(*first, |bounds, rect| bounds.union(*rect))
}

fn normalize_desktop(desktop: &DesktopConfig, outputs: &[OutputInfo]) -> DesktopConfig {
    let mut desktop = desktop.clone();
    if !outputs.is_empty() {
        let rects: Vec<Rect> = outputs.iter().map(OutputInfo::rect).collect();
        let bounds = global_bounds(&rects);
        desktop.width = bounds.width;
        desktop.height = bounds.height;
    }
    desktop
}

fn headless_output(desktop: &DesktopConfig) -> OutputInfo {
    OutputInfo {
        name: "headless-1".to_owned(),
        make: "OuroborosWM".to_owned(),
        model: "Virtual".to_owned(),
        physical_size: (0, 0),
        position: (0, 0),
        width: desktop.width as i32,
        height: desktop.height as i32,
        refresh: 60_000,
    }
}

impl Protocol {
    pub(crate) fn new(desktop: &DesktopConfig, copy_shm: bool) -> Result<Self, Box<dyn Error>> {
        Self::new_with_output(desktop, copy_shm, None)
    }

    /// Output frontends always need client shm frames copied into textures.
    /// Keep this separate from [`Protocol::new`] so a presentation path cannot
    /// accidentally build a protocol frontend that drops every buffer.
    #[allow(dead_code)] // covered by `output_protocols_copy_client_shm_buffers`
    pub(crate) fn new_for_output(
        desktop: &DesktopConfig,
        output_info: Option<OutputInfo>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::new_with_output(desktop, true, output_info)
    }

    /// Creates the protocol frontend with an explicit hardware output. The
    /// headless and windowed modes keep using [`Protocol::new`].
    pub(crate) fn new_with_output(
        desktop: &DesktopConfig,
        copy_shm: bool,
        output_info: Option<OutputInfo>,
    ) -> Result<Self, Box<dyn Error>> {
        let outputs: Vec<OutputInfo> = output_info.into_iter().collect();
        Self::new_multi_output(desktop, copy_shm, &outputs)
    }

    /// Creates the protocol frontend with one `wl_output` global per output.
    ///
    /// `desktop` is normalized to the bounding box of the output viewports, so
    /// the Lua layout and hit-testing see one shared global desktop. An empty
    /// slice keeps the headless single-output default.
    pub(crate) fn new_multi_output(
        desktop: &DesktopConfig,
        copy_shm: bool,
        outputs: &[OutputInfo],
    ) -> Result<Self, Box<dyn Error>> {
        let desktop = normalize_desktop(desktop, outputs);
        let workspace = Workspace::new(&desktop)?;
        Self::new_inner(&desktop, copy_shm, outputs, workspace, None, None)
    }

    /// Creates a frontend driven by a real config file and persisted overrides.
    pub(crate) fn new_configured(
        desktop: &DesktopConfig,
        copy_shm: bool,
        output_info: Option<OutputInfo>,
        source: String,
        paths: &ConfigPaths,
        overrides: Overrides,
    ) -> Result<Self, Box<dyn Error>> {
        let outputs: Vec<OutputInfo> = output_info.into_iter().collect();
        Self::new_configured_multi(desktop, copy_shm, &outputs, source, paths, overrides)
    }

    /// Config-file frontend with one `wl_output` global per output.
    pub(crate) fn new_configured_multi(
        desktop: &DesktopConfig,
        copy_shm: bool,
        outputs: &[OutputInfo],
        source: String,
        paths: &ConfigPaths,
        overrides: Overrides,
    ) -> Result<Self, Box<dyn Error>> {
        let desktop = normalize_desktop(desktop, outputs);
        let asset_root = paths.base.parent().map(Path::to_path_buf);
        let workspace = Workspace::with_source_and_assets(
            &desktop,
            &source,
            overrides,
            Some(paths.overrides.clone()),
            asset_root,
        )?;
        let modified = std::fs::metadata(&paths.base)
            .and_then(|metadata| metadata.modified())
            .ok();
        Self::new_inner(
            &desktop,
            copy_shm,
            outputs,
            workspace,
            Some(paths.base.clone()),
            modified,
        )
    }

    fn new_inner(
        desktop: &DesktopConfig,
        copy_shm: bool,
        outputs: &[OutputInfo],
        workspace: Workspace,
        config_path: Option<PathBuf>,
        config_modified: Option<SystemTime>,
    ) -> Result<Self, Box<dyn Error>> {
        let display: Display<State> = Display::new()?;
        let dh = display.handle();

        let compositor_state = CompositorState::new::<State>(&dh);
        let layouts: Vec<OutputInfo> = if outputs.is_empty() {
            vec![headless_output(desktop)]
        } else {
            outputs.to_vec()
        };
        let mut output_entries = Vec::with_capacity(layouts.len());
        for info in layouts {
            let output = Output::new(
                info.name.clone(),
                PhysicalProperties {
                    size: Size::<i32, Raw>::new(info.physical_size.0, info.physical_size.1),
                    subpixel: Subpixel::Unknown,
                    make: info.make.clone(),
                    model: info.model.clone(),
                    serial_number: "0".into(),
                },
            );
            output.change_current_state(
                Some(Mode {
                    size: Size::<i32, Physical>::new(info.width, info.height),
                    refresh: info.refresh.max(1),
                }),
                Some(Transform::Normal),
                None,
                None,
            );
            output.create_global::<State>(&dh);
            let rect = info.rect();
            output_entries.push(OutputEntry { info, rect, output });
        }
        let shm_state = ShmState::new::<State>(
            &dh,
            vec![wl_shm::Format::Argb8888, wl_shm::Format::Xrgb8888],
        );
        let xdg_shell_state = XdgShellState::new::<State>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<State>(&dh);
        PointerConstraintsState::new::<State>(&dh);
        // Required so XWayland can associate its rendering `wl_surface` with
        // the X11 window the XWM manages.
        let xwayland_shell_state = XWaylandShellState::new::<State>(&dh);
        // Text-input v3 and the matching input-method v2 global. Registering
        // both is what makes the routing protocol-correct: Smithay forwards an
        // input method's commit_string / preedit_string / delete_surrounding_text
        // to the focused text-input client, and the client's surrounding text,
        // content hints, cursor rectangle and text-change cause back to the
        // input method. Keyboard focus drives enter/leave itself.
        TextInputManagerState::new::<State>(&dh);
        InputMethodManagerState::new::<State, _>(&dh, |_client| true);
        let screencopy = ScreencopyState::new::<State>(&dh);
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&dh, "seat0");
        let keyboard = seat.add_keyboard(XkbConfig::default(), 200, 25)?;
        let pointer = seat.add_pointer();

        let state = State {
            compositor_state,
            xdg_shell_state,
            layer_shell_state,
            shm_state,
            screencopy,
            seat_state,
            seat,
            keyboard,
            pointer,
            workspace,
            outputs: output_entries,
            windows: HashMap::new(),
            layers: HashMap::new(),
            toplevels: HashMap::new(),
            pending: Vec::new(),
            copy_shm,
            cursor: (0.0, 0.0),
            popup_grab: None,
            constraints: HashMap::new(),
            text_input_focus: FocusState::default(),
            xwayland_shell_state,
            xwayland: XWaylandState::default(),
            dirty: false,
        };
        if std::env::var_os("OUROBOROSWM_INPUT_DEBUG").is_some() {
            state.workspace.debug_objects();
        }
        let listener = ListeningSocket::bind_auto("wayland", 1..33)?;

        Ok(Self {
            display,
            listener,
            state,
            desktop: desktop.clone(),
            serial: 1,
            start: Instant::now(),
            config_path,
            config_modified,
            reloaded: false,
            consumed_keys: HashSet::new(),
            inspector_pressed: false,
            lua_pressed: None,
            pointer_capture: None,
            lua_keys: HashSet::new(),
            alt_pressed: false,
            ctrl_pressed: false,
            shift_pressed: false,
            configured_size: None,
            xwayland_host: None,
            dirty: true,
        })
    }

    pub(crate) fn socket_name(&self) -> String {
        self.listener
            .socket_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Outputs in deterministic selection order; swapchains must match this
    /// order so each viewport presents its own region of the global scene.
    pub(crate) fn outputs(&self) -> &[OutputEntry] {
        &self.state.outputs
    }

    /// Resizes the single windowed output after a host window resize.
    ///
    /// DRM outputs have fixed modes and never call this. Layer surfaces are
    /// re-arranged with their committed anchors/margins and receive a new
    /// configure when the compositor-chosen size changes.
    pub(crate) fn resize_output(&mut self, width: f32, height: f32) {
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return;
        }
        if self.state.outputs.len() != 1 {
            return;
        }
        let width_i = width.round().max(1.0) as i32;
        let height_i = height.round().max(1.0) as i32;
        self.desktop.width = width;
        self.desktop.height = height;
        if let Some(entry) = self.state.outputs.first_mut() {
            entry.info.width = width_i;
            entry.info.height = height_i;
            entry.rect = Rect::new(
                entry.info.position.0 as f32,
                entry.info.position.1 as f32,
                width,
                height,
            );
            entry.output.change_current_state(
                Some(Mode {
                    size: Size::<i32, Physical>::new(width_i, height_i),
                    refresh: entry.info.refresh.max(1),
                }),
                None,
                None,
                None,
            );
        }
        let layers: Vec<(WlSurface, ObjectId)> = self
            .state
            .layers
            .keys()
            .filter_map(|surface| {
                self.state
                    .windows
                    .get(surface)
                    .map(|object| (surface.clone(), *object))
            })
            .collect();
        for (surface, object) in layers {
            self.state
                .commit_layer(&surface, object, BufferCommit::Unchanged);
        }
        self.mark_dirty();
    }

    pub(crate) const fn dirty(&self) -> bool {
        self.dirty || self.state.dirty
    }

    pub(crate) fn clear_dirty(&mut self) {
        self.dirty = false;
        self.state.dirty = false;
    }

    /// Keeps only the newest pending shm frame per object.
    ///
    /// The headless frontend has no presentation loop uploading textures every
    /// tick. Retaining the latest frame keeps a later screencopy capture
    /// current without growing an unbounded queue for animated clients.
    pub(crate) fn retain_latest_pending_frames(&mut self) {
        let mut seen = HashSet::new();
        let mut kept = Vec::with_capacity(self.state.pending.len());
        for frame in self.state.pending.drain(..).rev() {
            if seen.insert(frame.object) {
                kept.push(frame);
            }
        }
        kept.reverse();
        self.state.pending = kept;
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Accepts at most one waiting client, then dispatches and flushes.
    pub(crate) fn poll(&mut self) -> Result<(), Box<dyn Error>> {
        if let Some(stream) = self.listener.accept()? {
            self.display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))?;
        }
        self.display.dispatch_clients(&mut self.state)?;
        self.state.screencopy.prune();
        self.display.flush_clients()?;
        Ok(())
    }

    /// Starts XWayland once. Frontends call this after construction so unit
    /// tests and one-shot frame dumps never spawn an X server.
    ///
    /// A missing `Xwayland` binary is reported to the caller rather than
    /// failing the compositor: X11 support is additive to the Wayland session.
    pub(crate) fn start_xwayland(&mut self) -> Result<(), Box<dyn Error>> {
        if self.state.xwayland.is_failed() {
            return Ok(());
        }
        if self.xwayland_host.is_some() {
            return Ok(());
        }
        let mut host = XWaylandHost::new()?;
        host.start(&self.display.handle())?;
        self.xwayland_host = Some(host);
        Ok(())
    }

    /// Dispatches queued XWayland/X11 events without blocking the frame loop.
    pub(crate) fn poll_xwayland(&mut self) {
        if let Some(host) = self.xwayland_host.as_mut() {
            host.poll(&mut self.state);
        }
    }

    /// True once after a hot reload; frontends clear stale texture ids.
    pub(crate) fn take_reloaded(&mut self) -> bool {
        std::mem::take(&mut self.reloaded)
    }

    /// Re-reads the Lua file when its mtime changes. Failures keep the current
    /// workspace, so a broken edit never kills a live session.
    pub(crate) fn poll_config(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(path) = self.config_path.as_deref() else {
            return Ok(());
        };
        let modified = match std::fs::metadata(path).and_then(|metadata| metadata.modified()) {
            Ok(modified) => modified,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if self.config_modified.take().is_some() {
                    eprintln!(
                        "config {} disappeared; keeping the current workspace",
                        path.display()
                    );
                }
                return Ok(());
            }
            Err(error) => {
                eprintln!("cannot stat config {}: {error}", path.display());
                return Ok(());
            }
        };
        if self.config_modified == Some(modified) {
            return Ok(());
        }

        let source = match std::fs::read_to_string(path) {
            Ok(source) => source,
            Err(error) => {
                eprintln!("cannot reload config {}: {error}", path.display());
                return Ok(());
            }
        };
        let overrides = self.state.workspace.overrides().clone();
        let overrides_path = self
            .state
            .workspace
            .overrides_path()
            .map(std::path::Path::to_path_buf);
        let asset_root = self
            .config_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let mut workspace = Workspace::with_source_and_assets(
            &self.desktop,
            &source,
            overrides,
            overrides_path,
            asset_root,
        )?;

        let snapshots = self.window_snapshots();
        self.state.windows.clear();
        for snapshot in snapshots {
            let type_id = match workspace
                .shell
                .inspector()
                .registry()
                .id_by_name(&snapshot.type_name)
            {
                Ok(type_id) => type_id,
                Err(error) => {
                    eprintln!(
                        "cannot restore surface as `{}` after reload: {error}",
                        snapshot.type_name
                    );
                    continue;
                }
            };
            let id = workspace.shell.spawn(
                &mut workspace.tree,
                type_id,
                Some(workspace.root),
                snapshot.rect,
            )?;
            {
                let inspector = workspace.shell.inspector_mut();
                for (name, value) in snapshot.attributes {
                    inspector.set(id, &name, value)?;
                }
            }
            workspace.tree.set_z(id, snapshot.z)?;
            workspace.tree.set_visible(id, snapshot.visible)?;
            if let Some(name) = snapshot.name {
                workspace.name_object(id, name)?;
            }
            match snapshot.surface {
                SnapshotSurface::Wayland(surface) => {
                    self.state.windows.insert(surface, id);
                }
                SnapshotSurface::X11(window) => {
                    self.state.xwayland.bind_object(window, id);
                }
            }
        }
        // Layer surfaces keep their protocol records across a reload; only the
        // scene object IDs are recreated by the restore above.
        for (surface, record) in &mut self.state.layers {
            if let Some(object) = self.state.windows.get(surface) {
                record.object = *object;
            }
        }
        // X11 windows that are already associated with a `wl_surface` also
        // appear in `windows`; keep the XWM bookkeeping pointing at the new
        // object so configure/close routing survives the reload.
        self.state.xwayland.sync_objects(&self.state.windows);
        workspace.refresh_styles()?;
        workspace.resize(self.desktop.width, self.desktop.height)?;

        println!("reloaded config {}", path.display());
        self.state.workspace = workspace;
        self.state.pending.clear();
        self.config_modified = Some(modified);
        self.reloaded = true;
        self.mark_dirty();
        Ok(())
    }

    fn window_snapshots(&self) -> Vec<WindowSnapshot> {
        let workspace = &self.state.workspace;
        let inspector = workspace.shell.inspector();
        let registry = inspector.registry();
        let mut snapshots = Vec::new();
        let mut push = |surface: SnapshotSurface, object: ObjectId| {
            let Ok(type_id) = inspector.bound_type(object) else {
                return;
            };
            let Ok(type_name) = registry.name(type_id) else {
                return;
            };
            let Ok(node) = workspace.tree.object(object) else {
                return;
            };
            let Ok(attributes) = inspector.source(object) else {
                return;
            };
            snapshots.push(WindowSnapshot {
                surface,
                type_name: type_name.to_owned(),
                name: workspace.object_name(object).map(str::to_owned),
                rect: node.rect(),
                z: node.z(),
                visible: node.visible(),
                attributes: attributes.clone(),
            });
        };
        let mut covered: HashSet<ObjectId> = HashSet::new();
        for (surface, object) in &self.state.windows {
            covered.insert(*object);
            push(SnapshotSurface::Wayland(surface.clone()), *object);
        }
        // X11 windows that have not received a `wl_surface` yet are not in the
        // Wayland map but still own objects and must survive a reload.
        for (object, window) in self.state.x11_hit_targets() {
            if covered.insert(object) {
                push(SnapshotSurface::X11(window), object);
            }
        }
        snapshots
    }

    /// Flushes pending inspector edits (called on clean shutdown).
    pub(crate) fn flush_autosave(&mut self) {
        if !self.state.workspace.overrides().is_dirty() {
            return;
        }
        if let Err(error) = self.state.workspace.save_overrides_now() {
            eprintln!("cannot save inspector overrides: {error}");
        }
    }

    /// Notifies clients that the presented frame is on screen.
    ///
    /// This does not use Smithay's `send_frames_surface_tree`: we consume the
    /// client buffer before `on_commit_buffer_handler`, so Smithay's renderer
    /// state considers the surface unmapped and would drop every callback.
    pub(crate) fn send_frame_callbacks(&mut self) {
        let time = self.start.elapsed().as_millis() as u32;
        let surfaces: Vec<WlSurface> = self
            .state
            .windows
            .iter()
            .filter(|(_, object)| {
                self.state
                    .workspace
                    .tree
                    .object(**object)
                    .is_ok_and(|node| node.visible())
            })
            .map(|(surface, _)| surface.clone())
            .collect();
        for surface in surfaces {
            with_surface_tree_downward(
                &surface,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |_, states, _| {
                    let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                    for callback in attributes.current().frame_callbacks.drain(..) {
                        callback.done(time);
                    }
                },
                |_, _, _| true,
            );
        }
    }

    fn next_serial(&mut self) -> Serial {
        self.serial = self.serial.wrapping_add(1).max(1);
        Serial::from(self.serial)
    }

    /// Forwards a physical key (Linux evdev scancode) to the focused client.
    pub(crate) fn key(&mut self, scancode: u32, pressed: bool) {
        self.mark_dirty();
        if scancode == 56 || scancode == 100 {
            self.alt_pressed = pressed;
        }
        if scancode == 29 || scancode == 97 {
            self.ctrl_pressed = pressed;
        }
        if scancode == 42 || scancode == 54 {
            self.shift_pressed = pressed;
        }
        if !pressed && self.consumed_keys.remove(&scancode) {
            return;
        }
        // F12 stays global even while the inline editor is open.
        if pressed && scancode == 88 {
            match self
                .state
                .workspace
                .handle_inspector_key(scancode, self.ctrl_pressed)
            {
                Ok(true) => {
                    self.consumed_keys.insert(scancode);
                    return;
                }
                Ok(false) => {}
                Err(error) => eprintln!("inspector key handling failed: {error}"),
            }
        }
        // Alt+F4 and other window actions are Lua policy (`on_key_down`).
        if self.state.workspace.inspector_typing() {
            // Feed the compositor's xkb state (modifiers included) without
            // forwarding anything to the focused client.
            let keyboard = self.state.keyboard.clone();
            let state = if pressed {
                KeyState::Pressed
            } else {
                KeyState::Released
            };
            keyboard.input_intercept(
                KeyboardSource::MAIN,
                &mut self.state,
                Keycode::new(scancode + 8),
                state,
                |data, _, sym| {
                    if pressed
                        && let Err(error) =
                            data.workspace.handle_inspector_edit_sym(sym.modified_sym())
                    {
                        eprintln!("inspector text editing failed: {error}");
                    }
                },
            );
            return;
        }
        if pressed {
            match self
                .state
                .workspace
                .handle_inspector_key(scancode, self.ctrl_pressed)
            {
                Ok(true) => {
                    self.consumed_keys.insert(scancode);
                    return;
                }
                Ok(false) => {}
                Err(error) => eprintln!("inspector key handling failed: {error}"),
            }
        }
        let (cursor_x, cursor_y) = self.state.cursor;
        if !self.state.workspace.inspector_contains(cursor_x, cursor_y) {
            let kind = if pressed {
                EventKind::KeyDown
            } else {
                EventKind::KeyUp
            };
            let focus_before = self.state.workspace.tree.focused();
            match self.state.workspace.dispatch_key(
                kind,
                scancode,
                cursor_x,
                cursor_y,
                self.alt_pressed,
                self.shift_pressed,
            ) {
                Ok(true) => {
                    if pressed {
                        self.lua_keys.insert(scancode);
                    }
                    self.drain_window_requests();
                    self.sync_keyboard_focus_if_changed(focus_before);
                    return;
                }
                Ok(false) => {}
                Err(error) => eprintln!("lua key handler failed: {error}"),
            }
            self.drain_window_requests();
            self.sync_keyboard_focus_if_changed(focus_before);
        }
        if !pressed && self.lua_keys.remove(&scancode) {
            return;
        }
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let serial = self.next_serial();
        let keyboard = self.state.keyboard.clone();
        let _: Option<()> = keyboard.input(
            &mut self.state,
            Keycode::new(scancode + 8),
            state,
            serial,
            InputTime::now(),
            |_, _, _| FilterResult::Forward,
        );
    }

    /// Moves the pointer and sends enter/motion/leave to the surface under it.
    ///
    /// An active client constraint is applied before the event reaches Smithay,
    /// so clients only ever see surface-local coordinates that respect the
    /// lock/confinement. A locked pointer emits no motion at all. A popup grab
    /// wins over any constraint.
    pub(crate) fn pointer_motion(&mut self, x: f64, y: f64) {
        self.mark_dirty();
        if let Some(target) = self.pointer_capture {
            if !self.state.workspace.tree.contains(target) {
                self.pointer_capture = None;
            } else {
                self.state.cursor = (x, y);
                if let Err(error) = self.state.workspace.dispatch_pointer_to(
                    EventKind::PointerMove,
                    target,
                    x,
                    y,
                    None,
                ) {
                    eprintln!("lua pointer_move failed: {error}");
                }
                if self.state.workspace.is_window_object(target) {
                    self.configure_window(target);
                }
                let serial = self.next_serial();
                let event = MotionEvent {
                    location: Point::<f64, Logical>::from((x, y)),
                    serial,
                    time: InputTime::now(),
                };
                let pointer = self.state.pointer.clone();
                pointer.motion(&mut self.state, None, &event);
                pointer.frame(&mut self.state);
                return;
            }
        }
        let requested = Point::<f64, Logical>::from((x, y));
        let popup_grab_active = self.state.popup_grab.is_some();
        let location = match self.state.constrain_motion(requested, popup_grab_active) {
            PointerMotion::Send(location) => location,
            PointerMotion::Frozen => return,
        };
        self.state.cursor = (location.x, location.y);
        let lua_handled = if popup_grab_active
            || self
                .state
                .workspace
                .inspector_contains(location.x, location.y)
        {
            false
        } else {
            match self.state.workspace.dispatch_pointer(
                EventKind::PointerMove,
                location.x,
                location.y,
                None,
            ) {
                Ok(outcome) => outcome.handled(),
                Err(error) => {
                    eprintln!("lua pointer_move failed: {error}");
                    false
                }
            }
        };
        let serial = self.next_serial();
        let event = MotionEvent {
            location,
            serial,
            time: InputTime::now(),
        };
        let focus = if lua_handled {
            None
        } else {
            self.state
                .window_at(location.x, location.y)
                .map(|(_, surface, local)| (surface, local))
        };
        if std::env::var_os("OUROBOROSWM_INPUT_DEBUG").is_some() {
            match &focus {
                Some((_, local)) => eprintln!(
                    "input: motion scene=({:.1},{:.1}) local=({:.1},{:.1})",
                    location.x, location.y, local.x, local.y
                ),
                None => eprintln!(
                    "input: motion scene=({:.1},{:.1}) local=None",
                    location.x, location.y
                ),
            }
        }
        let pointer = self.state.pointer.clone();
        pointer.motion(&mut self.state, focus, &event);
        pointer.frame(&mut self.state);

        if !popup_grab_active {
            self.state.activate_constraint_at_cursor();
        }
    }

    /// Ends an active popup grab as if the user clicked outside of it.
    fn dismiss_popup_grab(&mut self) {
        if let Some(grab) = self.state.popup_grab.take() {
            grab.surface.send_popup_done();
            self.state.set_keyboard_focus(
                grab.parent.clone().map(FocusTarget::Wayland),
                Serial::from(0),
            );
        }
    }

    /// Sends `xdg_toplevel.configure` or an X11 configure with the current
    /// tree geometry so the client redraws instead of being stretched.
    fn configure_window(&mut self, object: ObjectId) {
        let Ok(node) = self.state.workspace.tree.object(object) else {
            return;
        };
        let rect = node.rect();
        let width = rect.width.round().max(1.0) as i32;
        let height = rect.height.round().max(1.0) as i32;
        if let Some(surface) = self.state.xwayland.surface_for_object(object).cloned() {
            // X11 windows need a ConfigureNotify for moves as well as resizes;
            // dedupe against the surface's own last configure instead of the
            // size-only throttle used for xdg toplevels.
            let target = Rectangle::<i32, Logical>::new(
                Point::from((rect.x.round() as i32, rect.y.round() as i32)),
                Size::from((width, height)),
            );
            if surface.last_configure() != target {
                configure_surface(&surface, rect);
            }
            return;
        }
        if self.configured_size == Some((width, height)) {
            return;
        }
        let Some(surface) = self
            .state
            .windows
            .iter()
            .find_map(|(surface, candidate)| (*candidate == object).then(|| surface.clone()))
        else {
            return;
        };
        let Some(toplevel) = self.state.toplevels.get(&surface) else {
            return;
        };
        toplevel.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Activated);
            state.size = Some(Size::<i32, Logical>::new(width, height));
        });
        toplevel.send_configure();
        self.configured_size = Some((width, height));
    }

    /// Sends `xdg_toplevel.close` or the X11 WM_DELETE_WINDOW message to the
    /// given client window.
    fn close_window(&mut self, object: ObjectId) {
        if let Some(surface) = self.state.xwayland.surface_for_object(object).cloned() {
            if let Err(error) = surface.close() {
                eprintln!("cannot close X11 window: {error}");
            }
            return;
        }
        let Some(surface) = self
            .state
            .windows
            .iter()
            .find_map(|(surface, candidate)| (*candidate == object).then(|| surface.clone()))
        else {
            return;
        };
        if let Some(toplevel) = self.state.toplevels.get(&surface) {
            toplevel.send_close();
        }
    }

    /// Applies close and resize requests returned by Lua handlers.
    fn drain_window_requests(&mut self) {
        for object in self.state.workspace.take_close_requests() {
            self.close_window(object);
        }
        for object in self.state.workspace.take_resized_windows() {
            self.configure_window(object);
        }
    }

    /// Mirrors a Lua-driven tree focus change to the Smithay keyboard.
    fn sync_keyboard_focus_if_changed(&mut self, before: Option<ObjectId>) {
        if self.state.workspace.tree.focused() == before {
            return;
        }
        let serial = self.next_serial();
        let target = self
            .state
            .workspace
            .tree
            .focused()
            .and_then(|object| self.state.focus_target_for_object(object));
        self.state.set_keyboard_focus(target, serial);
    }

    /// Sends a mouse button event; a press also focuses the window under it.
    pub(crate) fn pointer_button(&mut self, button: u32, pressed: bool) {
        self.mark_dirty();
        if !pressed && self.inspector_pressed {
            self.inspector_pressed = false;
            return;
        }
        if pressed {
            match self
                .state
                .workspace
                .handle_inspector_pointer(self.state.cursor.0, self.state.cursor.1)
            {
                Ok(true) => {
                    // The overlay is above client popups: an inspector click is
                    // an outside click for an active popup grab.
                    self.dismiss_popup_grab();
                    self.inspector_pressed = true;
                    return;
                }
                Ok(false) => {}
                Err(error) => eprintln!("inspector pointer handling failed: {error}"),
            }
        }

        let (cursor_x, cursor_y) = self.state.cursor;
        if std::env::var_os("OUROBOROSWM_INPUT_DEBUG").is_some() {
            let target = self.state.workspace.object_at(cursor_x, cursor_y);
            eprintln!(
                "input: button={button:#x} pressed={pressed} cursor=({cursor_x:.1},{cursor_y:.1}) target={:?} name={:?}",
                target,
                target.and_then(|object| self.state.workspace.object_name(object))
            );
        }
        let focus_before = self.state.workspace.tree.focused();
        if pressed {
            let target = if self.state.workspace.inspector_contains(cursor_x, cursor_y) {
                None
            } else {
                self.state.workspace.object_at(cursor_x, cursor_y)
            };
            if let Some(target) = target {
                let owned = self.state.workspace.wants_pointer(target);
                match self.state.workspace.dispatch_pointer_to(
                    EventKind::PointerDown,
                    target,
                    cursor_x,
                    cursor_y,
                    Some(button),
                ) {
                    Ok(outcome) if outcome.capture => {
                        // Lua owns the gesture (move/resize or any custom
                        // drag): route every move/up to this object until
                        // release, even outside its rect.
                        self.pointer_capture = Some(target);
                        self.lua_pressed = None;
                        self.configured_size = None;
                        self.dismiss_popup_grab();
                        self.drain_window_requests();
                        self.sync_keyboard_focus_if_changed(focus_before);
                        return;
                    }
                    Ok(outcome) if owned || outcome.consumed => {
                        // An object with any pointer handler owns the whole
                        // gesture, even if `pointer_down` itself was not
                        // consumed. This keeps `on_click` from leaking the
                        // press to the client underneath.
                        self.lua_pressed = Some(target);
                        self.dismiss_popup_grab();
                        self.drain_window_requests();
                        self.sync_keyboard_focus_if_changed(focus_before);
                        return;
                    }
                    Ok(_) => {}
                    Err(error) => eprintln!("lua pointer_down failed: {error}"),
                }
            }
        } else if let Some(target) = self.pointer_capture.take() {
            if let Err(error) = self.state.workspace.dispatch_pointer_to(
                EventKind::PointerUp,
                target,
                cursor_x,
                cursor_y,
                Some(button),
            ) {
                eprintln!("lua pointer_up failed: {error}");
            }
            if self.state.workspace.is_window_object(target) {
                self.configure_window(target);
            }
            self.configured_size = None;
            self.drain_window_requests();
            self.sync_keyboard_focus_if_changed(focus_before);
            return;
        } else if let Some(target) = self.lua_pressed.take() {
            if let Err(error) = self.state.workspace.dispatch_pointer_to(
                EventKind::PointerUp,
                target,
                cursor_x,
                cursor_y,
                Some(button),
            ) {
                eprintln!("lua pointer_up failed: {error}");
            }
            if self.state.workspace.object_at(cursor_x, cursor_y) == Some(target)
                && let Err(error) = self.state.workspace.dispatch_pointer_to(
                    EventKind::Click,
                    target,
                    cursor_x,
                    cursor_y,
                    Some(button),
                )
            {
                eprintln!("lua click failed: {error}");
            }
            self.drain_window_requests();
            self.sync_keyboard_focus_if_changed(focus_before);
            return;
        }

        let serial = self.next_serial();
        let event = ButtonEvent {
            serial,
            time: InputTime::now(),
            button,
            state: if pressed {
                ButtonState::Pressed
            } else {
                ButtonState::Released
            },
        };
        if pressed && let Some(grab) = self.state.popup_grab.take() {
            let outside = self
                .state
                .windows
                .get(grab.surface.wl_surface())
                .and_then(|object| self.state.workspace.tree.object(*object).ok())
                .is_none_or(|object| {
                    !object.rect().contains(ouroboroswm_core::Point::new(
                        self.state.cursor.0 as f32,
                        self.state.cursor.1 as f32,
                    ))
                });
            if outside {
                grab.surface.send_popup_done();
                self.state.set_keyboard_focus(
                    grab.parent.clone().map(FocusTarget::Wayland),
                    Serial::from(0),
                );
            } else {
                self.state.popup_grab = Some(grab);
            }
        }
        if pressed && let Some((object, target, _)) = self.state.window_at_point() {
            // Popups are not client windows: their z is managed by the popup
            // grab and must not be normalized by window raising.
            if self.state.workspace.is_window_object(object) {
                // Focus/raise is Lua policy; only mirror it into keyboard
                // focus when the handler actually focused this window.
                if self.state.workspace.tree.focused() == Some(object) {
                    self.state.set_keyboard_focus(Some(target), serial);
                }
            } else if self.state.accepts_click_focus(object) {
                self.state.set_keyboard_focus(Some(target), serial);
            }
        }
        self.drain_window_requests();
        let pointer = self.state.pointer.clone();
        if std::env::var_os("OUROBOROSWM_INPUT_DEBUG").is_some() {
            eprintln!(
                "input: forwarding button={button:#x} to pointer focus {:?}",
                pointer.current_focus()
            );
        }
        pointer.button(&mut self.state, &event);
        pointer.frame(&mut self.state);
    }

    /// Sends a wheel axis frame to the focused client.
    pub(crate) fn pointer_axis(&mut self, horizontal: f64, vertical: f64) {
        self.mark_dirty();
        let (cursor_x, cursor_y) = self.state.cursor;
        if self.state.workspace.inspector_contains(cursor_x, cursor_y) {
            match self.state.workspace.handle_inspector_scroll(vertical) {
                Ok(_) => return,
                Err(error) => eprintln!("inspector scroll failed: {error}"),
            }
        }
        let time = InputTime::now();
        let frame = AxisFrame::new(time)
            .source(AxisSource::Wheel)
            .value(Axis::Horizontal, horizontal)
            .value(Axis::Vertical, vertical);
        let pointer = self.state.pointer.clone();
        pointer.axis(&mut self.state, frame);
        pointer.frame(&mut self.state);
    }
}

fn render_capture(
    desktop: &DesktopConfig,
    workspace: &Workspace,
    frame: ShmFrame,
) -> Result<ouroboroswm_renderer::RenderedFrame, Box<dyn Error>> {
    let width = dimension(desktop.width, "config.desktop.width")?;
    let height = dimension(desktop.height, "config.desktop.height")?;
    let context = VulkanContext::new()?;
    let target = OffscreenTarget::new(&context, width, height, DEFAULT_FORMAT)?;
    let mut renderer = SceneRenderer::new(&context, DEFAULT_FORMAT)?;
    let texture =
        renderer
            .textures_mut()
            .upload(frame.width, frame.height, frame.format, &frame.pixels)?;
    let windows = [WindowDraw::new(frame.object, Some(texture))];
    let scene = workspace.scene(desktop, &windows, renderer.material())?;
    Ok(renderer.render(&target, &scene, Color::BLACK)?)
}

struct PopupGrab {
    surface: PopupSurface,
    parent: Option<WlSurface>,
    _seat: wl_seat::WlSeat,
    _serial: Serial,
}

/// A `zwlr_layer_shell_v1` surface mapped into the shared scene.
struct LayerRecord {
    /// Protocol handle used to send configures.
    surface: LayerSurface,
    object: ObjectId,
    /// Index into [`State::outputs`].
    output: usize,
    namespace: String,
    layer: Layer,
    keyboard_interactivity: KeyboardInteractivity,
    /// A buffer has been attached and not yet removed.
    mapped: bool,
    /// Size last sent in a `zwlr_layer_surface_v1.configure`.
    configured: Option<(i32, i32)>,
}

/// What the current commit did to the surface's attached buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferCommit {
    Attached,
    Removed,
    Unchanged,
}

/// Kind of pointer constraint a client requested for a surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConstraintKind {
    Locked,
    Confined,
}

/// Tracks which surface owns keyboard focus so text-input transitions can be
/// mirrored and cleaned up when a focused surface disappears.
///
/// Smithay couples text-input focus to keyboard focus itself: `set_focus`
/// forwards `enter`/`leave` to the text-input instances of the focused surface.
/// This mirror exists so the compositor can notice focus loss caused by surface
/// destruction and clear the protocol focus explicitly.
#[derive(Debug)]
struct FocusState<T> {
    focused: Option<T>,
}

impl<T> Default for FocusState<T> {
    fn default() -> Self {
        Self { focused: None }
    }
}

impl<T: Clone + PartialEq> FocusState<T> {
    /// Returns `(left, entered)` for a focus change. An unchanged focus
    /// produces `(None, None)` and must not emit protocol events.
    fn transition(&mut self, next: Option<T>) -> (Option<T>, Option<T>) {
        if self.focused == next {
            return (None, None);
        }
        let left = self.focused.take();
        self.focused = next.clone();
        (left, next)
    }

    /// Re-synchronizes the mirror with the authoritative keyboard focus.
    fn sync(&mut self, focused: Option<T>) {
        self.focused = focused;
    }

    /// Clears the mirror only when `surface` is the focused one.
    fn blur(&mut self, surface: &T) -> bool {
        if self.focused.as_ref() == Some(surface) {
            self.focused = None;
            true
        } else {
            false
        }
    }
}

/// A client constraint resolved from Smithay's surface data into plain values,
/// so constraint math stays independent of the protocol objects.
#[derive(Debug)]
struct ActiveConstraint {
    kind: ConstraintKind,
    region: Option<RegionAttributes>,
}

/// What a motion request should do after constraints were applied.
#[derive(Debug, Clone, Copy, PartialEq)]
enum PointerMotion {
    /// Send the pointer event at this scene-space location.
    Send(Point<f64, Logical>),
    /// A locked pointer must not emit motion or leave events.
    Frozen,
}

/// Client constraint bookkeeping keyed by the constrained surface.
#[derive(Debug)]
struct PointerConstraintRecord {
    pointer: PointerHandle<State>,
    /// Surface-local pointer position frozen when a lock activated.
    locked_at: Option<Point<f64, Logical>>,
}

pub(crate) struct State {
    compositor_state: CompositorState,
    xdg_shell_state: XdgShellState,
    layer_shell_state: WlrLayerShellState,
    shm_state: ShmState,
    /// `zwlr_screencopy_unstable_v1` global and its pending frame objects.
    pub(crate) screencopy: ScreencopyState,
    seat_state: SeatState<State>,
    seat: Seat<State>,
    keyboard: KeyboardHandle<State>,
    pointer: PointerHandle<State>,
    pub(crate) workspace: Workspace,
    /// Physical outputs as viewports into the shared global desktop.
    pub(crate) outputs: Vec<OutputEntry>,
    pub(crate) windows: HashMap<WlSurface, ObjectId>,
    /// Layer surfaces keyed by their `wl_surface`.
    layers: HashMap<WlSurface, LayerRecord>,
    /// Toplevel protocol handles for buttons the compositor sends itself.
    toplevels: HashMap<WlSurface, ToplevelSurface>,
    pub(crate) pending: Vec<ShmFrame>,
    copy_shm: bool,
    pub(crate) cursor: (f64, f64),
    popup_grab: Option<PopupGrab>,
    constraints: HashMap<WlSurface, PointerConstraintRecord>,
    text_input_focus: FocusState<WlSurface>,
    pub(crate) xwayland_shell_state: XWaylandShellState,
    pub(crate) xwayland: XWaylandState,
    /// Surface-level changes (commit/create/destroy) seen by protocol handlers.
    dirty: bool,
}

impl State {
    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Sets keyboard focus and mirrors the text-input transition.
    ///
    /// Smithay sends text-input `enter`/`leave` inside `KeyboardHandle::set_focus`
    /// (to the client of the newly focused surface, once an input method is
    /// present), so the protocol focus always follows keyboard focus here.
    /// X11 targets route text input through the associated `wl_surface` when
    /// XWayland has already associated one.
    pub(crate) fn set_keyboard_focus(&mut self, focus: Option<FocusTarget>, serial: Serial) {
        let wl_surface = focus
            .as_ref()
            .and_then(smithay::wayland::seat::WaylandFocus::wl_surface)
            .map(std::borrow::Cow::into_owned);
        let _ = self.text_input_focus.transition(wl_surface);
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(self, focus, serial);
    }

    /// Current keyboard focus, used by XWayland teardown to avoid clearing a
    /// Wayland client's focus.
    pub(crate) fn current_focus_target(&self) -> Option<FocusTarget> {
        self.keyboard.current_focus()
    }

    /// Resolves the output viewport for a layer surface.
    ///
    /// An explicit `wl_output` wins. Otherwise the output under the cursor is
    /// used, falling back to the nearest viewport and finally to the first one.
    fn layer_output_index(&self, output: Option<&WlOutput>) -> usize {
        let explicit = output
            .and_then(Output::from_resource)
            .and_then(|output| self.outputs.iter().position(|entry| entry.output == output));
        explicit.unwrap_or_else(|| {
            let rects: Vec<Rect> = self.outputs.iter().map(|entry| entry.rect).collect();
            output_index_for_point(&rects, self.cursor).unwrap_or(0)
        })
    }

    fn layer_output_rect(&self, index: usize) -> Rect {
        self.outputs
            .get(index)
            .map_or_else(Rect::default, |entry| entry.rect)
    }

    fn layer_output_name(&self, index: usize) -> String {
        self.outputs
            .get(index)
            .map_or_else(String::new, |entry| entry.info.name.clone())
    }

    fn layer_record_for_object(&self, object: ObjectId) -> Option<&LayerRecord> {
        self.layers.values().find(|record| record.object == object)
    }

    /// Whether a clicked object may take keyboard focus.
    ///
    /// Layer surfaces with `KeyboardInteractivity::None` must never be focused
    /// by the compositor. Every other object keeps the existing behavior.
    fn accepts_click_focus(&self, object: ObjectId) -> bool {
        match self.layer_record_for_object(object) {
            Some(record) => record.keyboard_interactivity != KeyboardInteractivity::None,
            None => true,
        }
    }

    /// Mirrors the committed layer state into the object schema so Lua layout
    /// can read anchors, margins, exclusive zones and the output name.
    fn set_layer_attributes(
        &mut self,
        object: ObjectId,
        namespace: &str,
        output_name: &str,
        state: LayerSurfaceCachedState,
    ) -> bool {
        apply_layer_attributes(&mut self.workspace, object, namespace, output_name, state)
    }

    /// Applies committed layer geometry and sends a configure when the
    /// compositor-chosen size changed.
    fn commit_layer(&mut self, surface: &WlSurface, object: ObjectId, buffer: BufferCommit) {
        let Some(record) = self.layers.get(surface) else {
            return;
        };
        let layer_surface = record.surface.clone();
        let output_index = record.output;
        let namespace = record.namespace.clone();
        let was_mapped = record.mapped;
        let previous_interactivity = record.keyboard_interactivity;
        let mut state = layer_surface.with_cached_state(|state| *state);
        let layer = record.layer;
        // The role handler stores the requested layer in pending state before
        // the first commit; keep the object in the requested band meanwhile.
        if !was_mapped && record.configured.is_none() {
            state.layer = layer;
        }
        let output_rect = self.layer_output_rect(output_index);
        let output_name = self.layer_output_name(output_index);
        let rect = layer_placement(
            output_rect,
            (state.size.w, state.size.h),
            state.anchor,
            state.margin,
        );
        self.set_layer_attributes(object, &namespace, &output_name, state);
        if let Err(error) = self.workspace.tree.set_rect(object, rect) {
            eprintln!("cannot place layer surface: {error}");
        }
        if let Err(error) = self.workspace.tree.set_z(object, layer_z(state.layer)) {
            eprintln!("cannot stack layer surface: {error}");
        }

        let desired = (
            rect.width.round().max(0.0) as i32,
            rect.height.round().max(0.0) as i32,
        );
        let needs_configure = self
            .layers
            .get(surface)
            .and_then(|record| record.configured)
            != Some(desired);
        if needs_configure {
            layer_surface.with_pending_state(|pending| {
                pending.size = Some(Size::<i32, Logical>::new(desired.0, desired.1));
            });
            let _ = layer_surface.send_configure();
        }

        let mapped = match buffer {
            BufferCommit::Attached => true,
            BufferCommit::Removed => false,
            BufferCommit::Unchanged => was_mapped,
        };
        if let Some(record) = self.layers.get_mut(surface) {
            record.layer = state.layer;
            record.keyboard_interactivity = state.keyboard_interactivity;
            record.configured = Some(desired);
            record.mapped = mapped;
        }
        if let Err(error) = self.workspace.tree.set_visible(object, mapped) {
            eprintln!("cannot map layer surface: {error}");
        }

        if !self.accepts_click_focus(object)
            && self
                .keyboard
                .current_focus()
                .as_ref()
                .is_some_and(|focus| focus.is_wl_surface(surface))
        {
            self.set_keyboard_focus(None, Serial::from(0));
        }
        let exclusive = state.keyboard_interactivity == KeyboardInteractivity::Exclusive;
        let above_windows = matches!(state.layer, Layer::Top | Layer::Overlay);
        if mapped
            && (!was_mapped || previous_interactivity != KeyboardInteractivity::Exclusive)
            && exclusive
            && above_windows
        {
            // On-demand focus is intentionally left to Lua/pointer policy.
            self.set_keyboard_focus(Some(FocusTarget::Wayland(surface.clone())), Serial::from(0));
        }
    }

    /// Creates the scene object for a popup under an already mapped parent.
    ///
    /// Both xdg toplevels and layer surfaces use this path; only the source of
    /// the positioner geometry differs.
    fn spawn_popup_under(
        &mut self,
        parent_surface: &WlSurface,
        surface: &PopupSurface,
        geometry: Rectangle<i32, Logical>,
    ) {
        let Some(parent_object) = self.windows.get(parent_surface).copied() else {
            return;
        };
        let Ok(parent_rect) = self
            .workspace
            .tree
            .object(parent_object)
            .map(|object| object.rect())
        else {
            return;
        };
        let rect = popup_rect(parent_rect, &geometry);
        match self
            .workspace
            .shell
            .spawn_popup(&mut self.workspace.tree, Some(parent_object), rect)
        {
            Ok(object) => {
                self.windows.insert(surface.wl_surface().clone(), object);
                let parent_z = self
                    .workspace
                    .tree
                    .object(parent_object)
                    .map_or(0, |object| object.z());
                if let Err(error) = self.workspace.refresh_styles() {
                    eprintln!("cannot refresh popup styles: {error}");
                }
                let offset = self
                    .workspace
                    .shell
                    .inspector()
                    .get_computed(object, "z_offset")
                    .ok()
                    .and_then(|value| value.as_f64())
                    .unwrap_or(1000.0)
                    .clamp(0.0, f64::from(i32::MAX)) as i32;
                let _ = self
                    .workspace
                    .tree
                    .set_z(object, parent_z.saturating_add(offset));
            }
            Err(error) => eprintln!("failed to create popup object: {error}"),
        }
    }

    /// Topmost client window under a scene-space point, with surface-local
    /// coordinates for the pointer.
    fn window_at(&self, x: f64, y: f64) -> Option<(ObjectId, FocusTarget, Point<f64, Logical>)> {
        // The inspector is a scene overlay above every client surface, so the
        // pointer must leave the client under it instead of interacting through
        // the overlay.
        if self.workspace.inspector_contains(x, y) {
            return None;
        }
        let wayland = self.windows.values().filter_map(|object| {
            self.workspace
                .tree
                .object(*object)
                .ok()
                .filter(|window| window.visible())
                .map(|window| (object.get(), window.rect(), window.z()))
        });
        let x11 = self
            .x11_hit_targets()
            .into_iter()
            .filter_map(|(object, _)| {
                self.workspace
                    .tree
                    .object(object)
                    .ok()
                    .filter(|window| window.visible())
                    .map(|window| (object.get(), window.rect(), window.z()))
            });
        let id = topmost_object(wayland.chain(x11), x, y)?;
        let object = ObjectId::from_raw(id);
        let rect = self.workspace.tree.object(object).ok()?.rect();
        let target = self.focus_target_for_object(object)?;
        Some((
            object,
            target,
            Point::new(x - f64::from(rect.x), y - f64::from(rect.y)),
        ))
    }

    fn window_at_point(&self) -> Option<(ObjectId, FocusTarget, Point<f64, Logical>)> {
        self.window_at(self.cursor.0, self.cursor.1)
    }

    /// Scene-space rectangle of a mapped client surface.
    fn surface_geometry(&self, surface: &WlSurface) -> Option<Rectangle<f64, Logical>> {
        let object = *self.windows.get(surface)?;
        let rect = self.workspace.tree.object(object).ok()?.rect();
        Some(Rectangle::new(
            Point::new(f64::from(rect.x), f64::from(rect.y)),
            Size::new(
                f64::from(rect.width.max(0.0)),
                f64::from(rect.height.max(0.0)),
            ),
        ))
    }

    /// Resolves the active constraint on the pointer's current focus and
    /// applies it to a requested scene-space location.
    ///
    /// A popup grab owns pointer input, so constraints are skipped entirely
    /// while one is active: outside-click dismissal and focus restore must not
    /// be confined or frozen by a client.
    fn constrain_motion(
        &mut self,
        requested: Point<f64, Logical>,
        popup_grab_active: bool,
    ) -> PointerMotion {
        let Some(target) = self.pointer.current_focus() else {
            return PointerMotion::Send(requested);
        };
        let Some(surface) = target.wl_surface() else {
            return PointerMotion::Send(requested);
        };
        let Some(geometry) = self.surface_geometry(&surface) else {
            return PointerMotion::Send(requested);
        };
        let Some(record) = self.constraints.get(surface.as_ref()) else {
            return PointerMotion::Send(requested);
        };
        let pointer = record.pointer.clone();
        let frozen = record.locked_at;
        let constraint = if popup_grab_active {
            None
        } else {
            active_constraint(surface.as_ref(), &pointer)
        };
        let (motion, frozen) = constraint_motion(
            popup_grab_active,
            requested,
            geometry.loc,
            geometry.size,
            constraint.as_ref(),
            frozen,
        );
        if let Some(frozen) = frozen
            && let Some(record) = self.constraints.get_mut(surface.as_ref())
        {
            record.locked_at = Some(frozen);
        }
        motion
    }

    /// Activates a constraint once the pointer actually enters its surface and
    /// region. This covers constraints created before the pointer arrived.
    fn activate_constraint_at_cursor(&mut self) {
        let Some((_, target, local)) = self.window_at_point() else {
            return;
        };
        let Some(surface) = target.wl_surface() else {
            return;
        };
        let Some(record) = self.constraints.get(surface.as_ref()) else {
            return;
        };
        let pointer = record.pointer.clone();
        let Some(geometry) = self.surface_geometry(&surface) else {
            return;
        };
        let Some(active) = activate_constraint_if_inside(&surface, &pointer, local, geometry.size)
        else {
            return;
        };
        if active.kind == ConstraintKind::Locked
            && let Some(record) = self.constraints.get_mut(surface.as_ref())
            && record.locked_at.is_none()
        {
            record.locked_at = Some(local);
        }
    }
}

/// Looks up a constraint on `surface` and activates it when the pointer is
/// inside its region. Returns the constraint kind and current region.
fn activate_constraint_if_inside(
    surface: &WlSurface,
    pointer: &PointerHandle<State>,
    local: Point<f64, Logical>,
    size: Size<f64, Logical>,
) -> Option<ActiveConstraint> {
    with_pointer_constraint(surface, pointer, |constraint| {
        let constraint = constraint?;
        let kind = constraint_kind(&constraint);
        let region = constraint.region().cloned();
        if !constraint.is_active() {
            if !constraint_region_contains(region.as_ref(), size, local) {
                return None;
            }
            constraint.activate();
        }
        Some(ActiveConstraint { kind, region })
    })
}

/// Returns the already-active constraint on `surface`, if any.
fn active_constraint(
    surface: &WlSurface,
    pointer: &PointerHandle<State>,
) -> Option<ActiveConstraint> {
    with_pointer_constraint(surface, pointer, |constraint| {
        let constraint = constraint?;
        if !constraint.is_active() {
            return None;
        }
        Some(ActiveConstraint {
            kind: constraint_kind(&constraint),
            region: constraint.region().cloned(),
        })
    })
}

fn constraint_kind(constraint: &PointerConstraint) -> ConstraintKind {
    match constraint {
        PointerConstraint::Locked(_) => ConstraintKind::Locked,
        PointerConstraint::Confined(_) => ConstraintKind::Confined,
    }
}

/// What to do with a motion request under an optional constraint.
///
/// A popup grab takes precedence: the requested location is passed through and
/// a frozen lock position is left untouched.
fn constraint_motion(
    popup_grab_active: bool,
    requested: Point<f64, Logical>,
    origin: Point<f64, Logical>,
    size: Size<f64, Logical>,
    constraint: Option<&ActiveConstraint>,
    frozen: Option<Point<f64, Logical>>,
) -> (PointerMotion, Option<Point<f64, Logical>>) {
    let Some(constraint) = constraint.filter(|_| !popup_grab_active) else {
        return (PointerMotion::Send(requested), frozen);
    };
    let local = requested - origin;
    match constraint.kind {
        ConstraintKind::Locked => {
            let frozen = locked_local(local, frozen);
            (PointerMotion::Frozen, Some(frozen))
        }
        ConstraintKind::Confined => (
            PointerMotion::Send(origin + confine_local(local, size, constraint.region.as_ref())),
            frozen,
        ),
    }
}

/// A locked pointer keeps its first surface-local position.
fn locked_local(
    requested: Point<f64, Logical>,
    frozen: Option<Point<f64, Logical>>,
) -> Point<f64, Logical> {
    frozen.unwrap_or(requested)
}

/// Whether a surface-local point is inside the constraint's region (or the
/// whole surface when the client passed a null region).
fn constraint_region_contains(
    region: Option<&RegionAttributes>,
    size: Size<f64, Logical>,
    point: Point<f64, Logical>,
) -> bool {
    clamp_to_rect(point, Rectangle::from_size(size)) == point
        && region.is_none_or(|region| region_contains(region, point))
}

/// Clamps a surface-local point into the constraint region, or the whole
/// surface when no region was supplied.
fn confine_local(
    point: Point<f64, Logical>,
    size: Size<f64, Logical>,
    region: Option<&RegionAttributes>,
) -> Point<f64, Logical> {
    let point = clamp_to_rect(point, Rectangle::from_size(size));
    let Some(region) = region else {
        return point;
    };
    if region_contains(region, point) {
        return point;
    }
    region
        .rects
        .iter()
        .filter_map(|(kind, rect)| {
            if !matches!(kind, RectangleKind::Add) {
                return None;
            }
            let candidate = clamp_to_rect(point, region_rect(rect));
            region_contains(region, candidate).then_some(candidate)
        })
        .min_by(|a, b| distance_squared(*a, point).total_cmp(&distance_squared(*b, point)))
        .unwrap_or(point)
}

/// Clamps a point into a closed rectangle. Zero or negative extents collapse to
/// the rectangle origin instead of panicking.
fn clamp_to_rect(point: Point<f64, Logical>, rect: Rectangle<f64, Logical>) -> Point<f64, Logical> {
    let right = rect.loc.x + rect.size.w.max(0.0);
    let bottom = rect.loc.y + rect.size.h.max(0.0);
    Point::new(
        point.x.clamp(rect.loc.x, right),
        point.y.clamp(rect.loc.y, bottom),
    )
}

/// Region membership with closed edges. `RegionAttributes::contains` compares
/// integer coordinates with half-open edges; pointer positions are fractional,
/// so closed edges keep a clamped point inside the region it was clamped to.
fn region_contains(region: &RegionAttributes, point: Point<f64, Logical>) -> bool {
    let mut inside = false;
    for (kind, rect) in &region.rects {
        let in_rect = point.x >= f64::from(rect.loc.x)
            && point.x <= f64::from(rect.loc.x + rect.size.w)
            && point.y >= f64::from(rect.loc.y)
            && point.y <= f64::from(rect.loc.y + rect.size.h);
        if in_rect {
            match kind {
                RectangleKind::Add => inside = true,
                RectangleKind::Subtract => inside = false,
            }
        }
    }
    inside
}

fn region_rect(rect: &Rectangle<i32, Logical>) -> Rectangle<f64, Logical> {
    Rectangle::new(
        Point::new(f64::from(rect.loc.x), f64::from(rect.loc.y)),
        Size::new(f64::from(rect.size.w.max(0)), f64::from(rect.size.h.max(0))),
    )
}

fn distance_squared(a: Point<f64, Logical>, b: Point<f64, Logical>) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

/// Places a popup rect relative to its parent surface using the positioner
/// geometry resolved by Smithay.
fn popup_rect(parent: Rect, geometry: &Rectangle<i32, Logical>) -> Rect {
    Rect::new(
        parent.x + geometry.loc.x as f32,
        parent.y + geometry.loc.y as f32,
        geometry.size.w as f32,
        geometry.size.h as f32,
    )
}

/// Converts the scene geometry of an input-method parent surface to the
/// surface-local integer rectangle the IME protocol expects. Unmapped parents
/// report an empty rectangle so IME popups fall back to the origin.
fn ime_parent_geometry(geometry: Option<Rectangle<f64, Logical>>) -> Rectangle<i32, Logical> {
    let Some(geometry) = geometry else {
        return Rectangle::default();
    };
    Rectangle::new(
        Point::from((geometry.loc.x.round() as i32, geometry.loc.y.round() as i32)),
        Size::from((
            geometry.size.w.round() as i32,
            geometry.size.h.round() as i32,
        )),
    )
}

/// Picks the topmost window by `(z, id)` whose half-open rect contains the
/// point.
fn topmost_object(objects: impl Iterator<Item = (u64, Rect, i32)>, x: f64, y: f64) -> Option<u64> {
    objects
        .filter(|(_, rect, _)| rect.contains(ouroboroswm_core::Point::new(x as f32, y as f32)))
        .max_by_key(|(id, _, z)| (*z, *id))
        .map(|(id, _, _)| id)
}

/// Writes an inspector value only when it actually changed.
///
/// Protocol-derived layer attributes use source values (like `window.title`)
/// so they appear in layout snapshots and the inspector without fighting the
/// cascade's computed map.
fn set_inspector_value(
    inspector: &mut Inspector,
    object: ObjectId,
    name: &str,
    value: serde_json::Value,
) -> bool {
    if inspector.get(object, name).ok().as_ref() == Some(&value) {
        return false;
    }
    match inspector.set(object, name, value) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("cannot set layer attribute `{name}`: {error}");
            false
        }
    }
}

/// Mirrors committed layer state into the `layer` schema.
fn apply_layer_attributes(
    workspace: &mut Workspace,
    object: ObjectId,
    namespace: &str,
    output_name: &str,
    state: LayerSurfaceCachedState,
) -> bool {
    let strut = layer_strut(
        state.anchor,
        state.exclusive_zone,
        state.exclusive_edge,
        state.margin,
    );
    let mut changed = false;
    {
        let inspector = workspace.shell.inspector_mut();
        changed |= set_inspector_value(inspector, object, "namespace", json!(namespace));
        changed |= set_inspector_value(inspector, object, "layer", json!(layer_name(state.layer)));
        changed |= set_inspector_value(
            inspector,
            object,
            "anchors",
            json!(anchor_names(state.anchor)),
        );
        changed |= set_inspector_value(inspector, object, "margin_top", json!(state.margin.top));
        changed |=
            set_inspector_value(inspector, object, "margin_right", json!(state.margin.right));
        changed |= set_inspector_value(
            inspector,
            object,
            "margin_bottom",
            json!(state.margin.bottom),
        );
        changed |= set_inspector_value(inspector, object, "margin_left", json!(state.margin.left));
        changed |= set_inspector_value(
            inspector,
            object,
            "exclusive_zone",
            json!(exclusive_zone_value(state.exclusive_zone)),
        );
        changed |= set_inspector_value(
            inspector,
            object,
            "exclusive_edge",
            json!(strut.map_or("", |(edge, _)| edge_name(edge))),
        );
        changed |= set_inspector_value(
            inspector,
            object,
            "exclusive_inset",
            json!(strut.map_or(0, |(_, inset)| inset)),
        );
        changed |= set_inspector_value(
            inspector,
            object,
            "keyboard_interactivity",
            json!(keyboard_interactivity_name(state.keyboard_interactivity)),
        );
        changed |= set_inspector_value(inspector, object, "output", json!(output_name));
    }
    if changed && let Err(error) = workspace.refresh_styles() {
        eprintln!("cannot refresh layer styles: {error}");
    }
    changed
}

/// What the committed `wl_surface` state says about the attached buffer.
///
/// This must run before `capture_buffer`, which removes the buffer from the
/// current surface state.
fn buffer_commit(surface: &WlSurface) -> BufferCommit {
    with_states(surface, |states| {
        match &states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .buffer
        {
            Some(BufferAssignment::NewBuffer(_)) => BufferCommit::Attached,
            Some(BufferAssignment::Removed) => BufferCommit::Removed,
            None => BufferCommit::Unchanged,
        }
    })
}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        // XWayland is inserted with `XWaylandClientData`; every normal client
        // gets `ClientState`. Both expose the compositor client state Smithay
        // expects for surface commits.
        if let Some(data) = client.get_data::<XWaylandClientData>() {
            return &data.compositor_state;
        }
        &client
            .get_data::<ClientState>()
            .expect("clients are inserted with ClientState")
            .compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        self.mark_dirty();
        let object = self.windows.get(surface).copied();
        // `on_commit_buffer_handler` and `capture_buffer` consume the committed
        // buffer, so read the layer mapping transition first.
        let layer_buffer = self
            .layers
            .contains_key(surface)
            .then(|| buffer_commit(surface));
        // `on_commit_buffer_handler` consumes `SurfaceAttributes::buffer`, so
        // the shm copy must happen first.
        if let (true, Some(object)) = (self.copy_shm, object) {
            capture_buffer(self, surface, object);
        }
        on_commit_buffer_handler::<Self>(surface);

        let Some(object) = object else {
            return;
        };
        if let Some(layer_buffer) = layer_buffer {
            self.commit_layer(surface, object, layer_buffer);
            return;
        }
        let (title, app_id) = with_states(surface, |states| {
            let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>() else {
                return (None, None);
            };
            let data = data.lock().expect("toplevel data lock");
            (data.title.clone(), data.app_id.clone())
        });
        if let Some(title) = title {
            let changed = self
                .workspace
                .shell
                .inspector()
                .get(object, "title")
                .is_ok_and(|current| current != json!(title));
            if changed {
                let _ = self
                    .workspace
                    .shell
                    .inspector_mut()
                    .set(object, "title", json!(title));
                if let Err(error) = self.workspace.refresh_styles() {
                    eprintln!("cannot refresh window title style: {error}");
                }
            }
        }
        if let Some(app_id) = app_id {
            let changed = self
                .workspace
                .shell
                .inspector()
                .get(object, "app_id")
                .is_ok_and(|current| current != json!(app_id));
            if changed {
                let _ = self
                    .workspace
                    .shell
                    .inspector_mut()
                    .set(object, "app_id", json!(app_id));
                if app_id.is_empty() {
                    if let Err(error) = self.workspace.refresh_styles() {
                        eprintln!("cannot refresh window app_id style: {error}");
                    }
                } else if let Err(error) = self
                    .workspace
                    .name_object(object, format!("window:{app_id}"))
                {
                    eprintln!("cannot apply window overrides: {error}");
                }
            }
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        // Smithay drops constraint data with the surface; drop our parallel
        // bookkeeping (including the frozen lock position) with it.
        self.constraints.remove(surface);
        // Layer surfaces normally clean up in `layer_destroyed`; a client that
        // destroys the `wl_surface` first must not leave a stale mapping/object.
        if let Some(record) = self.layers.remove(surface) {
            if self
                .popup_grab
                .as_ref()
                .and_then(|grab| grab.parent.as_ref())
                == Some(surface)
                && let Some(grab) = self.popup_grab.take()
            {
                grab.surface.send_popup_done();
            }
            if self
                .keyboard
                .current_focus()
                .as_ref()
                .is_some_and(|focus| focus.is_wl_surface(surface))
            {
                self.set_keyboard_focus(None, Serial::from(0));
            }
            self.windows.remove(surface);
            let _ = self.workspace.tree.remove(record.object);
        }
        // XWayland may destroy the rendering surface while the X11 window is
        // still alive. Drop only the Wayland mapping; the X11 object is
        // removed by `destroyed_window`.
        if let Some(x11) = self.x11_surface_for_wl(surface) {
            self.xwayland.forget_wl(surface);
            self.windows.remove(surface);
            if self
                .keyboard
                .current_focus()
                .as_ref()
                .is_some_and(|focus| focus.is_x11_window(x11.window_id()))
            {
                self.set_keyboard_focus(None, Serial::from(0));
            }
        }
        // A destroyed surface never receives keyboard `leave`, so the
        // text-input focus would otherwise keep pointing at a dead surface.
        // Check keyboard focus as the authority; the mirror must not emit
        // protocol events for a surface that is no longer focused.
        if self
            .keyboard
            .current_focus()
            .as_ref()
            .is_some_and(|focus| focus.is_wl_surface(surface))
        {
            let text_input = self.seat.text_input();
            text_input.leave();
            text_input.set_focus(None);
        }
        self.text_input_focus.blur(surface);
    }
}

fn capture_buffer(state: &mut State, surface: &WlSurface, object: ObjectId) {
    let buffer = with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .buffer
            .take()
    });
    let Some(BufferAssignment::NewBuffer(buffer)) = buffer else {
        return;
    };
    let copied = with_buffer_contents(&buffer, copy_shm);
    // We consume the buffer before `on_commit_buffer_handler`, so Smithay will
    // not release it for us. Without this the client runs out of shm buffers
    // after one or two frames and appears frozen.
    buffer.release();
    match copied {
        Ok(Ok(copied)) => state.pending.push(ShmFrame {
            object,
            width: copied.width,
            height: copied.height,
            format: copied.format,
            pixels: copied.pixels,
        }),
        Ok(Err(error)) => eprintln!("cannot copy shm buffer: {error}"),
        Err(error) => eprintln!("cannot access shm buffer: {error}"),
    }
}

pub(crate) struct ShmFrame {
    pub(crate) object: ObjectId,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: vk::Format,
    pub(crate) pixels: Vec<u8>,
}

struct CopiedShm {
    width: u32,
    height: u32,
    format: vk::Format,
    pixels: Vec<u8>,
}

/// Copies a client shm buffer immediately. The pointer from
/// `with_buffer_contents` is only valid inside that callback.
#[allow(unsafe_code)]
fn copy_shm(pixels: *const u8, len: usize, data: BufferData) -> Result<CopiedShm, String> {
    if data.width <= 0 || data.height <= 0 {
        return Err(format!("invalid shm size {}x{}", data.width, data.height));
    }
    let width = u32::try_from(data.width).map_err(|_| "width overflow".to_owned())?;
    let height = u32::try_from(data.height).map_err(|_| "height overflow".to_owned())?;
    let stride = usize::try_from(data.stride).map_err(|_| "negative stride".to_owned())?;
    let offset = usize::try_from(data.offset).map_err(|_| "negative offset".to_owned())?;
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(4))
        .ok_or_else(|| "row size overflow".to_owned())?;
    if stride < row_bytes {
        return Err(format!("stride {stride} is smaller than row {row_bytes}"));
    }
    let end = offset
        .checked_add(
            stride
                .checked_mul(height.saturating_sub(1) as usize)
                .ok_or_else(|| "buffer size overflow".to_owned())?,
        )
        .and_then(|start| start.checked_add(row_bytes))
        .ok_or_else(|| "buffer size overflow".to_owned())?;
    if end > len {
        return Err(format!("buffer needs {end} bytes, got {len}"));
    }

    let force_opaque = match data.format {
        wl_shm::Format::Argb8888 => false,
        wl_shm::Format::Xrgb8888 => true,
        other => return Err(format!("unsupported shm format {other:?}")),
    };
    // SAFETY: the pointer is valid for `len` bytes for the duration of the
    // callback, and all bounds were checked above. Pixels are copied before
    // returning; no reference escapes.
    let source = unsafe { std::slice::from_raw_parts(pixels, len) };
    let mut output = vec![0u8; row_bytes * height as usize];
    for row in 0..height as usize {
        let source_start = offset + row * stride;
        let destination_start = row * row_bytes;
        output[destination_start..destination_start + row_bytes]
            .copy_from_slice(&source[source_start..source_start + row_bytes]);
        if force_opaque {
            let (pixels, _) =
                output[destination_start..destination_start + row_bytes].as_chunks_mut::<4>();
            for pixel in pixels {
                pixel[3] = 255;
            }
        }
    }

    Ok(CopiedShm {
        width,
        height,
        format: vk::Format::B8G8R8A8_UNORM,
        pixels: output,
    })
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.mark_dirty();
        self.toplevels
            .insert(surface.wl_surface().clone(), surface.clone());
        let rect = Rect::new(100.0, 100.0, 800.0, 600.0);
        let mut final_rect = rect;
        let mut focused = false;
        let workspace = &mut self.workspace;
        match workspace
            .shell
            .spawn_window(&mut workspace.tree, Some(workspace.root), rect)
        {
            Ok(object) => {
                self.windows.insert(surface.wl_surface().clone(), object);
                if let Err(error) = self.workspace.refresh_styles() {
                    eprintln!("cannot refresh window styles: {error}");
                }
                if let Err(error) = self.workspace.dispatch_window_open(object) {
                    eprintln!("lua window_open failed: {error}");
                }
                if let Ok(node) = self.workspace.tree.object(object) {
                    final_rect = node.rect();
                }
                focused = self.workspace.tree.focused() == Some(object);
            }
            Err(error) => {
                eprintln!("failed to create window object: {error}");
            }
        }
        surface.with_pending_state(|state| {
            if focused {
                state.states.set(xdg_toplevel::State::Activated);
            }
            state.size = Some(Size::<i32, Logical>::new(
                final_rect.width.round() as i32,
                final_rect.height.round() as i32,
            ));
        });
        surface.send_configure();

        if focused {
            self.set_keyboard_focus(
                Some(FocusTarget::Wayland(surface.wl_surface().clone())),
                Serial::from(0),
            );
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.mark_dirty();
        let Some(parent_surface) = surface.get_parent_surface() else {
            return;
        };
        self.spawn_popup_under(&parent_surface, &surface, positioner.get_geometry());
        let _ = surface.send_configure();
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let popup = surface.wl_surface().clone();
        let parent = surface.get_parent_surface();
        self.popup_grab = Some(PopupGrab {
            surface,
            parent,
            _seat: seat,
            _serial: serial,
        });
        self.set_keyboard_focus(Some(FocusTarget::Wayland(popup)), serial);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        _token: u32,
    ) {
        let Some(parent_surface) = surface.get_parent_surface() else {
            let _ = surface.send_configure();
            return;
        };
        let Some(parent_object) = self.windows.get(&parent_surface).copied() else {
            let _ = surface.send_configure();
            return;
        };
        let Some(object) = self.windows.get(surface.wl_surface()).copied() else {
            let _ = surface.send_configure();
            return;
        };
        let Ok(parent_rect) = self
            .workspace
            .tree
            .object(parent_object)
            .map(|object| object.rect())
        else {
            let _ = surface.send_configure();
            return;
        };
        let rect = popup_rect(parent_rect, &positioner.get_geometry());
        if let Err(error) = self.workspace.tree.set_rect(object, rect) {
            eprintln!("failed to reposition popup: {error}");
        }
        let _ = surface.send_configure();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.mark_dirty();
        self.toplevels.remove(surface.wl_surface());
        if self
            .keyboard
            .current_focus()
            .as_ref()
            .is_some_and(|focus| focus.is_wl_surface(surface.wl_surface()))
        {
            self.set_keyboard_focus(None, Serial::from(0));
        }
        if let Some(object) = self.windows.remove(surface.wl_surface()) {
            let _ = self.workspace.tree.remove(object);
        }
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        self.mark_dirty();
        if self
            .popup_grab
            .as_ref()
            .is_some_and(|grab| grab.surface.wl_surface() == surface.wl_surface())
            && let Some(grab) = self.popup_grab.take()
        {
            self.set_keyboard_focus(
                grab.parent.clone().map(FocusTarget::Wayland),
                Serial::from(0),
            );
        }
        if let Some(object) = self.windows.remove(surface.wl_surface()) {
            let _ = self.workspace.tree.remove(object);
        }
    }
}

impl WlrLayerShellHandler for State {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        output: Option<WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        self.mark_dirty();
        let output_index = self.layer_output_index(output.as_ref());
        let output_name = self.layer_output_name(output_index);
        let output_rect = self.layer_output_rect(output_index);
        let wl_surface = surface.wl_surface().clone();

        // The initial configure belongs to the first surface commit: clients
        // set anchor/size/margin between `get_layer_surface` and that commit.
        let rect = Rect::new(output_rect.x, output_rect.y, 0.0, 0.0);
        let object = match self.workspace.shell.spawn_layer(
            &mut self.workspace.tree,
            Some(self.workspace.root),
            rect,
        ) {
            Ok(object) => object,
            Err(error) => {
                eprintln!("failed to create layer object: {error}");
                return;
            }
        };
        self.windows.insert(wl_surface.clone(), object);
        if let Some(entry) = self.outputs.get(output_index) {
            entry.output.enter(&wl_surface);
        }
        if let Err(error) = self.workspace.refresh_styles() {
            eprintln!("cannot refresh layer styles: {error}");
        }
        let mut state = surface.with_cached_state(|state| *state);
        state.layer = layer;
        self.set_layer_attributes(object, &namespace, &output_name, state);
        if let Err(error) = self.workspace.tree.set_z(object, layer_z(layer)) {
            eprintln!("cannot stack layer surface: {error}");
        }
        // A layer surface without a buffer has nothing to show and must not
        // steal pointer hits. The first mapped commit makes it visible.
        let _ = self.workspace.tree.set_visible(object, false);
        if !namespace.is_empty()
            && let Err(error) = self
                .workspace
                .name_object(object, format!("layer:{namespace}"))
        {
            eprintln!("cannot apply layer overrides: {error}");
        }
        self.layers.insert(
            wl_surface,
            LayerRecord {
                surface,
                object,
                output: output_index,
                namespace,
                layer,
                keyboard_interactivity: KeyboardInteractivity::None,
                mapped: false,
                configured: None,
            },
        );
    }

    fn new_popup(&mut self, parent: LayerSurface, popup: PopupSurface) {
        self.mark_dirty();
        let parent_surface = parent.wl_surface().clone();
        // `zwlr_layer_surface_v1.get_popup` only links the existing xdg popup
        // to its layer parent, so xdg-shell's early `new_popup` saw no parent.
        // Reuse the ordinary popup path now that the geometry is available.
        let geometry = with_states(popup.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgPopupSurfaceData>()
                .and_then(|data| data.lock().ok())
                .and_then(|data| data.server_pending)
                .map_or_else(Rectangle::<i32, Logical>::default, |state| state.geometry)
        });
        self.spawn_popup_under(&parent_surface, &popup, geometry);
        let _ = popup.send_configure();
    }

    fn ack_configure(&mut self, surface: WlSurface, configure: LayerSurfaceConfigure) {
        self.mark_dirty();
        let Some(record) = self.layers.get(&surface) else {
            return;
        };
        let layer_surface = record.surface.clone();
        let object = record.object;
        let output_index = record.output;
        let namespace = record.namespace.clone();
        let state = layer_surface.with_cached_state(|state| *state);
        let size = configure
            .state
            .size
            .map_or((state.size.w, state.size.h), |size| (size.w, size.h));
        let rect = layer_placement(
            self.layer_output_rect(output_index),
            size,
            state.anchor,
            state.margin,
        );
        if let Err(error) = self.workspace.tree.set_rect(object, rect) {
            eprintln!("cannot place acknowledged layer surface: {error}");
        }
        let output_name = self.layer_output_name(output_index);
        self.set_layer_attributes(object, &namespace, &output_name, state);
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        self.mark_dirty();
        let wl_surface = surface.wl_surface().clone();
        if self
            .popup_grab
            .as_ref()
            .and_then(|grab| grab.parent.as_ref())
            == Some(&wl_surface)
            && let Some(grab) = self.popup_grab.take()
        {
            grab.surface.send_popup_done();
        }
        if self
            .keyboard
            .current_focus()
            .as_ref()
            .is_some_and(|focus| focus.is_wl_surface(&wl_surface))
        {
            self.set_keyboard_focus(None, Serial::from(0));
        }
        self.layers.remove(&wl_surface);
        if let Some(object) = self.windows.remove(&wl_surface) {
            let _ = self.workspace.tree.remove(object);
        }
    }
}

impl SeatHandler for State {
    type KeyboardFocus = FocusTarget;
    type PointerFocus = FocusTarget;
    type TouchFocus = FocusTarget;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, _seat: &Seat<Self>, focused: Option<&FocusTarget>) {
        // Keyboard focus is authoritative; text-input enter/leave are emitted
        // by Smithay inside `KeyboardHandle::set_focus`. Keep the mirror in
        // sync for destruction cleanup and tests.
        let surface = focused
            .and_then(smithay::wayland::seat::WaylandFocus::wl_surface)
            .map(std::borrow::Cow::into_owned);
        self.text_input_focus.sync(surface);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, _image: CursorImageStatus) {}
}

impl TextInputActivation for State {}

impl InputMethodHandler for State {
    fn new_popup(&mut self, _surface: InputMethodPopup) {
        // IME popups are client-provided UI. Text-input routing (enter/leave,
        // committed text, preedit, surrounding text and cursor rectangles)
        // does not depend on the compositor mapping them into the scene.
    }

    fn dismiss_popup(&mut self, _surface: InputMethodPopup) {}

    fn popup_repositioned(&mut self, _surface: InputMethodPopup) {}

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        ime_parent_geometry(self.surface_geometry(parent))
    }
}

impl PointerConstraintsHandler for State {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        self.constraints.insert(
            surface.clone(),
            PointerConstraintRecord {
                pointer: pointer.clone(),
                locked_at: None,
            },
        );

        // Activate immediately when the pointer already focuses the surface and
        // sits inside the requested region. Otherwise motion activates it.
        if pointer
            .current_focus()
            .as_ref()
            .is_some_and(|focus| focus.is_wl_surface(surface))
            && let Some(geometry) = self.surface_geometry(surface)
        {
            let local = Point::new(self.cursor.0, self.cursor.1) - geometry.loc;
            if let Some(active) =
                activate_constraint_if_inside(surface, pointer, local, geometry.size)
                && active.kind == ConstraintKind::Locked
                && let Some(record) = self.constraints.get_mut(surface)
            {
                record.locked_at = Some(local);
            }
        }
    }

    fn remove_constraint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        constraint_remove: ConstraintRemove,
    ) {
        match constraint_remove {
            ConstraintRemove::Destroyed(_) => {
                self.constraints.remove(surface);
            }
            ConstraintRemove::PointerLeave(_) => {
                // Smithay deactivates on leave. Oneshot constraints are gone
                // from the surface data; persistent ones stay registered and
                // reactivate when the pointer re-enters.
                let still_registered =
                    with_pointer_constraint(surface, pointer, |constraint| constraint.is_some());
                if still_registered {
                    if let Some(record) = self.constraints.get_mut(surface) {
                        record.locked_at = None;
                    }
                } else {
                    self.constraints.remove(surface);
                }
            }
        }
    }
}

impl OutputHandler for State {}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

#[derive(Default)]
struct ClientState {
    compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}

    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

smithay::delegate_dispatch2!(State);

#[cfg(test)]
mod tests {
    use super::{
        ActiveConstraint, ConstraintKind, FocusState, OutputInfo, PointerMotion, Protocol,
        RectangleKind, RegionAttributes, apply_layer_attributes, confine_local, constraint_motion,
        copy_shm, global_bounds, ime_parent_geometry, left_to_right_positions, popup_rect,
        topmost_object,
    };
    use crate::workspace::{DesktopConfig, Workspace};
    use ash::vk;
    use ouroboroswm_core::Rect;
    use smithay::reexports::wayland_server::protocol::wl_shm;
    use smithay::utils::{Logical, Point, Rectangle, Size};
    use smithay::wayland::shell::wlr_layer::{
        Anchor, ExclusiveZone, KeyboardInteractivity, Layer, LayerSurfaceCachedState, Margins,
    };
    use smithay::wayland::shm::BufferData;

    fn data(width: i32, height: i32, stride: i32, format: wl_shm::Format) -> BufferData {
        BufferData {
            offset: 0,
            width,
            height,
            stride,
            format,
        }
    }

    #[test]
    fn output_protocols_copy_client_shm_buffers() {
        let desktop = DesktopConfig {
            name: "test".to_owned(),
            width: 640.0,
            height: 480.0,
            panel_height: 32.0,
            background: "#000000".to_owned(),
            panel_background: "#111111".to_owned(),
            panel_foreground: "#ffffff".to_owned(),
            focus_border: "#89b4fa".to_owned(),
            focus_width: 2.0,
        };

        let output = Protocol::new_for_output(&desktop, None).unwrap();
        assert!(output.state.copy_shm);
        assert_eq!(output.outputs().len(), 1);
        assert_eq!(output.outputs()[0].rect, Rect::new(0.0, 0.0, 640.0, 480.0));

        let headless = Protocol::new(&desktop, false).unwrap();
        assert!(!headless.state.copy_shm);
    }

    fn output(name: &str, position: (i32, i32), width: i32, height: i32) -> OutputInfo {
        OutputInfo {
            name: name.to_owned(),
            make: "OuroborosWM".to_owned(),
            model: name.to_owned(),
            physical_size: (0, 0),
            position,
            width,
            height,
            refresh: 60_000,
        }
    }

    #[test]
    fn outputs_are_arranged_left_to_right_into_one_bounding_box() {
        let sizes = [(1920, 1080), (2560, 1600), (1280, 720)];
        let positions = left_to_right_positions(&sizes);
        assert_eq!(positions, vec![(0, 0), (1920, 0), (4480, 0)]);

        let rects = [
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            Rect::new(1920.0, 0.0, 2560.0, 1600.0),
            Rect::new(4480.0, 0.0, 1280.0, 720.0),
        ];
        assert_eq!(global_bounds(&rects), Rect::new(0.0, 0.0, 5760.0, 1600.0));
        assert_eq!(left_to_right_positions(&[]), Vec::<(i32, i32)>::new());
        assert_eq!(global_bounds(&[]), Rect::default());
    }

    #[test]
    fn layer_shell_global_starts_without_surfaces() {
        let desktop = DesktopConfig {
            name: "test".to_owned(),
            width: 640.0,
            height: 480.0,
            panel_height: 32.0,
            background: "#000000".to_owned(),
            panel_background: "#111111".to_owned(),
            panel_foreground: "#ffffff".to_owned(),
            focus_border: "#89b4fa".to_owned(),
            focus_width: 2.0,
        };

        let protocol = Protocol::new(&desktop, false).unwrap();
        assert_eq!(protocol.state.layer_shell_state.layer_surfaces().count(), 0);
        assert!(protocol.state.layers.is_empty());
    }

    #[test]
    fn layer_attributes_expose_protocol_state_to_lua() {
        let desktop = DesktopConfig {
            name: "test".to_owned(),
            width: 640.0,
            height: 480.0,
            panel_height: 32.0,
            background: "#000000".to_owned(),
            panel_background: "#111111".to_owned(),
            panel_foreground: "#ffffff".to_owned(),
            focus_border: "#89b4fa".to_owned(),
            focus_width: 2.0,
        };
        let mut workspace = Workspace::new(&desktop).unwrap();
        let object = workspace
            .shell
            .spawn_layer(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(0.0, 0.0, 640.0, 30.0),
            )
            .unwrap();
        let state = LayerSurfaceCachedState {
            size: Size::<i32, Logical>::new(0, 30),
            anchor: Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: ExclusiveZone::Exclusive(30),
            margin: Margins {
                top: 5,
                ..Margins::default()
            },
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            layer: Layer::Top,
            ..LayerSurfaceCachedState::default()
        };

        assert!(apply_layer_attributes(
            &mut workspace,
            object,
            "bar",
            "eDP-1",
            state
        ));
        let inspector = workspace.shell.inspector();
        for (name, expected) in [
            ("namespace", serde_json::json!("bar")),
            ("layer", serde_json::json!("top")),
            ("anchors", serde_json::json!("top|left|right")),
            ("margin_top", serde_json::json!(5)),
            ("exclusive_zone", serde_json::json!(30)),
            ("exclusive_edge", serde_json::json!("top")),
            ("exclusive_inset", serde_json::json!(35)),
            ("keyboard_interactivity", serde_json::json!("exclusive")),
            ("output", serde_json::json!("eDP-1")),
        ] {
            assert_eq!(
                inspector.get(object, name).unwrap(),
                expected,
                "attribute `{name}`"
            );
        }
        // Re-applying the same state is a no-op.
        assert!(!apply_layer_attributes(
            &mut workspace,
            object,
            "bar",
            "eDP-1",
            state
        ));
    }

    #[test]
    fn multi_output_protocol_registers_every_output_as_a_viewport() {
        let desktop = DesktopConfig {
            name: "test".to_owned(),
            width: 640.0,
            height: 480.0,
            panel_height: 32.0,
            background: "#000000".to_owned(),
            panel_background: "#111111".to_owned(),
            panel_foreground: "#ffffff".to_owned(),
            focus_border: "#89b4fa".to_owned(),
            focus_width: 2.0,
        };
        let outputs = [
            output("eDP-1", (0, 0), 800, 600),
            output("DP-1", (800, 0), 1024, 768),
        ];

        let protocol = Protocol::new_multi_output(&desktop, false, &outputs).unwrap();
        assert_eq!(protocol.outputs().len(), 2);
        assert_eq!(protocol.outputs()[0].info.name, "eDP-1");
        assert_eq!(protocol.outputs()[1].info.name, "DP-1");
        assert_eq!(
            protocol.outputs()[1].rect,
            Rect::new(800.0, 0.0, 1024.0, 768.0)
        );
        // The global desktop is the bounding box of the viewports, not the
        // original single-output config size.
        assert_eq!(protocol.desktop.width, 1824.0);
        assert_eq!(protocol.desktop.height, 768.0);
    }

    #[test]
    fn protocol_is_dirty_until_the_first_frame_and_after_input() {
        let desktop = DesktopConfig {
            name: "test".to_owned(),
            width: 640.0,
            height: 480.0,
            panel_height: 32.0,
            background: "#000000".to_owned(),
            panel_background: "#111111".to_owned(),
            panel_foreground: "#ffffff".to_owned(),
            focus_border: "#89b4fa".to_owned(),
            focus_width: 2.0,
        };
        let mut protocol = Protocol::new(&desktop, false).unwrap();
        assert!(protocol.dirty());
        protocol.clear_dirty();
        assert!(!protocol.dirty());
        protocol.pointer_motion(10.0, 10.0);
        assert!(protocol.dirty());
        protocol.clear_dirty();
        assert!(!protocol.dirty());
    }

    #[test]
    fn pointer_click_on_lua_menu_mutates_its_style() {
        let desktop = DesktopConfig {
            name: "test".to_owned(),
            width: 640.0,
            height: 480.0,
            panel_height: 32.0,
            background: "#000000".to_owned(),
            panel_background: "#111111".to_owned(),
            panel_foreground: "#ffffff".to_owned(),
            focus_border: "#89b4fa".to_owned(),
            focus_width: 2.0,
        };
        let mut protocol = Protocol::new(&desktop, false).unwrap();
        let menu = protocol
            .state
            .workspace
            .tree
            .preorder()
            .into_iter()
            .find(|id| protocol.state.workspace.object_name(*id) == Some("menu"))
            .expect("default UI has a menu button");
        let before = protocol
            .state
            .workspace
            .shell
            .inspector()
            .get_computed(menu, "background")
            .ok();
        let rect = protocol.state.workspace.tree.object(menu).unwrap().rect();
        let x = f64::from(rect.x + rect.width / 2.0);
        let y = f64::from(rect.y + rect.height / 2.0);

        protocol.pointer_motion(x, y);
        protocol.pointer_button(0x110, true);
        protocol.pointer_button(0x110, false);

        let after = protocol
            .state
            .workspace
            .shell
            .inspector()
            .get_computed(menu, "background")
            .ok();
        assert_ne!(before, after);
    }

    #[test]
    fn copies_argb_rows_with_padding() {
        // 2x2, stride 12 (4 bytes of padding per row), BGRA bytes.
        let mut buffer = Vec::new();
        for row in 0..2 {
            buffer.extend_from_slice(&[0, 0, 255, 255]); // red
            buffer.extend_from_slice(&[0, 255, 0, 255]); // green
            buffer.extend_from_slice(&[0xAA; 4]); // padding
            assert_eq!(buffer.len(), (row + 1) * 12);
        }
        let copied = copy_shm(
            buffer.as_ptr(),
            buffer.len(),
            data(2, 2, 12, wl_shm::Format::Argb8888),
        )
        .unwrap();
        assert_eq!(copied.width, 2);
        assert_eq!(copied.height, 2);
        assert_eq!(copied.format, vk::Format::B8G8R8A8_UNORM);
        assert_eq!(
            copied.pixels,
            vec![
                0, 0, 255, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0, 255, 0, 255
            ]
        );
    }

    #[test]
    fn forces_xrgb_alpha_to_opaque() {
        let buffer = [0, 0, 255, 0];
        let copied = copy_shm(
            buffer.as_ptr(),
            buffer.len(),
            data(1, 1, 4, wl_shm::Format::Xrgb8888),
        )
        .unwrap();
        assert_eq!(copied.pixels, vec![0, 0, 255, 255]);
    }

    #[test]
    fn rejects_empty_short_and_unsupported_buffers() {
        let buffer = [0u8; 4];
        assert!(
            copy_shm(
                buffer.as_ptr(),
                buffer.len(),
                data(0, 1, 4, wl_shm::Format::Argb8888)
            )
            .is_err()
        );
        assert!(
            copy_shm(
                buffer.as_ptr(),
                buffer.len(),
                data(2, 1, 8, wl_shm::Format::Argb8888)
            )
            .is_err()
        );
        assert!(
            copy_shm(
                buffer.as_ptr(),
                buffer.len(),
                data(1, 2, 4, wl_shm::Format::Argb8888)
            )
            .is_err()
        );
        assert!(
            copy_shm(
                buffer.as_ptr(),
                buffer.len(),
                data(1, 1, 4, wl_shm::Format::Rgb888)
            )
            .is_err()
        );
    }

    #[test]
    fn render_capture_places_the_shm_texture_inside_the_window() {
        use ouroboroswm_core::Rect;
        use ouroboroswm_renderer::VulkanContext;

        if VulkanContext::new().is_err() {
            eprintln!("skipping render_capture test: no Vulkan device");
            return;
        }

        let desktop = crate::workspace::DesktopConfig {
            name: "test".into(),
            width: 32.0,
            height: 32.0,
            panel_height: 2.0,
            background: "#111111".into(),
            panel_background: "#222222".into(),
            panel_foreground: "#ffffff".into(),
            focus_border: "#89b4fa".into(),
            focus_width: 2.0,
        };
        let source = r#"
            function layout(ctx)
                local result = {}
                for _, object in ipairs(ctx.objects) do
                    if object.type == "root" then
                        result[#result + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = ctx.height,
                        }
                    elseif object.type == "panel" then
                        result[#result + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = 2,
                        }
                    end
                end
                return result
            end
        "#;
        let mut workspace = super::Workspace::with_layout(&desktop, source).unwrap();
        let window = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(8.0, 8.0, 8.0, 8.0),
            )
            .unwrap();
        workspace
            .shell
            .inspector_mut()
            .set(window, "title_height", serde_json::json!(0.0))
            .unwrap();
        workspace.refresh_styles().unwrap();
        let frame = super::ShmFrame {
            object: window,
            width: 2,
            height: 2,
            format: vk::Format::B8G8R8A8_UNORM,
            pixels: [0, 0, 255, 255].repeat(4),
        };
        let rendered = super::render_capture(&desktop, &workspace, frame).unwrap();
        assert_eq!(rendered.pixel_rgba(10, 10), Some([255, 0, 0, 255]));
        assert_eq!(rendered.pixel_rgba(0, 5), Some([0x11, 0x11, 0x11, 255]));
    }

    #[test]
    fn hit_test_prefers_the_topmost_window() {
        use ouroboroswm_core::Rect;

        let windows = [
            (1, Rect::new(0.0, 0.0, 100.0, 100.0), 0),
            (2, Rect::new(50.0, 50.0, 100.0, 100.0), 0),
        ];
        assert_eq!(topmost_object(windows.into_iter(), 75.0, 75.0), Some(2));
        assert_eq!(topmost_object(windows.into_iter(), 10.0, 10.0), Some(1));
        assert_eq!(topmost_object(windows.into_iter(), 500.0, 500.0), None);
        assert_eq!(topmost_object(windows.into_iter(), 200.0, 200.0), None);

        let raised = [
            (1, Rect::new(0.0, 0.0, 100.0, 100.0), 5),
            (2, Rect::new(0.0, 0.0, 100.0, 100.0), 0),
        ];
        assert_eq!(topmost_object(raised.into_iter(), 25.0, 25.0), Some(1));
    }

    #[test]
    fn popup_rect_is_relative_to_the_parent() {
        use ouroboroswm_core::Rect;
        use smithay::utils::{Logical, Point, Rectangle, Size};

        let parent = Rect::new(100.0, 200.0, 800.0, 600.0);
        let geometry = Rectangle::<i32, Logical>::new(Point::from((10, 20)), Size::from((100, 50)));
        assert_eq!(
            popup_rect(parent, &geometry),
            Rect::new(110.0, 220.0, 100.0, 50.0)
        );
    }

    #[test]
    fn text_input_focus_enters_and_leaves_once_per_transition() {
        let mut focus = FocusState::<u32>::default();

        // First focus enters without a leave.
        assert_eq!(focus.transition(Some(1)), (None, Some(1)));
        // Focusing the same surface is not a transition.
        assert_eq!(focus.transition(Some(1)), (None, None));
        // Moving focus leaves the old surface and enters the new one.
        assert_eq!(focus.transition(Some(2)), (Some(1), Some(2)));
        // Losing focus leaves without entering.
        assert_eq!(focus.transition(None), (Some(2), None));
        assert_eq!(focus.transition(None), (None, None));
    }

    #[test]
    fn text_input_focus_only_blurs_the_matching_surface() {
        let mut focus = FocusState::<u32>::default();
        let _ = focus.transition(Some(7));

        // A different surface disappearing must not clear the focus.
        assert!(!focus.blur(&9));
        assert_eq!(focus.transition(Some(7)), (None, None));

        assert!(focus.blur(&7));
        assert!(!focus.blur(&7));
        assert_eq!(focus.transition(Some(7)), (None, Some(7)));
    }

    #[test]
    fn ime_parent_geometry_rounds_mapped_surfaces_and_defaults_when_missing() {
        let mapped =
            Rectangle::<f64, Logical>::new(Point::from((12.4, 20.6)), Size::from((300.7, 200.2)));
        assert_eq!(
            ime_parent_geometry(Some(mapped)),
            Rectangle::<i32, Logical>::new(Point::from((12, 21)), Size::from((301, 200)))
        );
        assert_eq!(
            ime_parent_geometry(None),
            Rectangle::<i32, Logical>::default()
        );
    }

    fn region(rects: &[(RectangleKind, i32, i32, i32, i32)]) -> RegionAttributes {
        RegionAttributes {
            rects: rects
                .iter()
                .map(|(kind, x, y, width, height)| {
                    (
                        *kind,
                        Rectangle::<i32, Logical>::new(
                            Point::from((*x, *y)),
                            Size::from((*width, *height)),
                        ),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn locked_pointer_freezes_at_the_first_surface_local_position() {
        let constraint = ActiveConstraint {
            kind: ConstraintKind::Locked,
            region: None,
        };
        let requested = Point::<f64, Logical>::new(140.0, 120.0);

        // First motion freezes the surface-local part of the requested point
        // and suppresses the event.
        let (motion, frozen) = constraint_motion(
            false,
            requested,
            Point::from((100.0, 100.0)),
            Size::from((200.0, 200.0)),
            Some(&constraint),
            None,
        );
        assert_eq!(motion, PointerMotion::Frozen);
        assert_eq!(frozen, Some(Point::from((40.0, 20.0))));

        // Later motions keep the frozen point even far outside the surface.
        let (motion, frozen) = constraint_motion(
            false,
            Point::from((900.0, 900.0)),
            Point::from((100.0, 100.0)),
            Size::from((200.0, 200.0)),
            Some(&constraint),
            frozen,
        );
        assert_eq!(motion, PointerMotion::Frozen);
        assert_eq!(frozen, Some(Point::from((40.0, 20.0))));
    }

    #[test]
    fn confined_pointer_clamps_to_the_surface_without_a_region() {
        let size = Size::<f64, Logical>::from((100.0, 100.0));
        assert_eq!(
            confine_local(Point::from((-10.0, 150.0)), size, None),
            Point::from((0.0, 100.0))
        );
        assert_eq!(
            confine_local(Point::from((40.0, 60.0)), size, None),
            Point::from((40.0, 60.0))
        );
    }

    #[test]
    fn confined_pointer_clamps_to_region_edges() {
        let size = Size::<f64, Logical>::from((100.0, 100.0));
        let region = region(&[(RectangleKind::Add, 10, 10, 20, 20)]);

        assert_eq!(
            confine_local(Point::from((0.0, 0.0)), size, Some(&region)),
            Point::from((10.0, 10.0))
        );
        assert_eq!(
            confine_local(Point::from((50.0, 50.0)), size, Some(&region)),
            Point::from((30.0, 30.0))
        );
        // Closed edges are inside the region.
        assert_eq!(
            confine_local(Point::from((30.0, 30.0)), size, Some(&region)),
            Point::from((30.0, 30.0))
        );
    }

    #[test]
    fn zero_sized_surfaces_and_regions_are_safe() {
        assert_eq!(
            confine_local(Point::from((50.0, 50.0)), Size::from((0.0, 0.0)), None),
            Point::from((0.0, 0.0))
        );

        let region = region(&[(RectangleKind::Add, 20, 30, 0, 0)]);
        assert_eq!(
            confine_local(
                Point::from((50.0, 50.0)),
                Size::from((100.0, 100.0)),
                Some(&region)
            ),
            Point::from((20.0, 30.0))
        );
    }

    #[test]
    fn popup_grab_takes_precedence_over_pointer_constraints() {
        let constraint = ActiveConstraint {
            kind: ConstraintKind::Locked,
            region: None,
        };
        let frozen = Point::<f64, Logical>::from((12.0, 24.0));
        let requested = Point::<f64, Logical>::from((80.0, 90.0));

        // An active grab passes the requested location through untouched.
        let (motion, frozen_after) = constraint_motion(
            true,
            requested,
            Point::from((100.0, 100.0)),
            Size::from((50.0, 50.0)),
            Some(&constraint),
            Some(frozen),
        );
        assert_eq!(motion, PointerMotion::Send(requested));
        assert_eq!(frozen_after, Some(frozen));

        // Without the grab the lock freezes the pointer.
        let (motion, frozen_after) = constraint_motion(
            false,
            requested,
            Point::from((100.0, 100.0)),
            Size::from((50.0, 50.0)),
            Some(&constraint),
            Some(frozen),
        );
        assert_eq!(motion, PointerMotion::Frozen);
        assert_eq!(frozen_after, Some(frozen));
    }
}
