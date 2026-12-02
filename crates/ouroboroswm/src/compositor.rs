//! Headless Wayland compositor skeleton.
//!
//! Protocol handling and optional frame capture are implemented here. There is
//! still no output/input backend: `--capture` proves the client-buffer path by
//! rendering one composed frame to a PPM, while `--compositor` stays
//! protocol-only.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ash::vk;
use serde_json::json;

use smithay::backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState, TouchSlot};
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::input::keyboard::{FilterResult, KeyboardHandle, KeyboardSource, Keycode, XkbConfig};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorImageStatus, CursorImageSurfaceData, GestureHoldBeginEvent,
    GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
    GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent,
    PointerHandle,
};
use smithay::input::touch::{
    DownEvent as TouchDownEvent, MotionEvent as TouchMotionEvent, TouchHandle,
    UpEvent as TouchUpEvent,
};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::{
    wl_buffer, wl_output::WlOutput, wl_seat, wl_shm, wl_surface::WlSurface,
};
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, ListeningSocket};
use smithay::utils::{Logical, Physical, Point, Raw, Rectangle, Serial, Size, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, RegionAttributes,
    SurfaceAttributes, TraversalAction, with_states, with_surface_tree_downward,
};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::wayland::dmabuf::{
    DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier, get_dmabuf,
};
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::input_method::{
    InputMethodHandler, InputMethodManagerState, PopupSurface as InputMethodPopup,
};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::pointer_constraints::{
    ConstraintRemove, PointerConstraintsHandler, PointerConstraintsState, with_pointer_constraint,
};
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::ext_data_control::DataControlState as ExtDataControlState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::DataControlState as WlrDataControlState;
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerSurface, LayerSurfaceCachedState, LayerSurfaceConfigure,
    WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
use smithay::wayland::shell::xdg::decoration::{XdgDecorationHandler, XdgDecorationState};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgPopupSurfaceData, XdgShellHandler,
    XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{BufferData, ShmHandler, ShmState, with_buffer_contents};
use smithay::wayland::tablet_manager::TabletManagerState;
use smithay::wayland::text_input::{TextInputActivation, TextInputManagerState, TextInputSeat};
use smithay::wayland::xwayland_shell::XWaylandShellState;
use smithay::xwayland::XWaylandClientData;

use ouroboroswm_core::{ObjectId, Rect};
use ouroboroswm_inspect::Inspector;
use ouroboroswm_renderer::{
    Color, DEFAULT_FORMAT, DmabufImage, DmabufPlane, OffscreenTarget, SceneRenderer, VulkanContext,
};
use ouroboroswm_ui::{
    EventKind, GestureInput, GestureKind, GesturePhase, KeyMods, perform_session_action,
    set_child_environment,
};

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
        if let Err(error) = protocol.poll() {
            // One misbehaving client (bad object id, invalid buffer) must not
            // terminate the compositor; the other clients keep running.
            eprintln!("Wayland dispatch failed: {error}");
        }
        protocol.poll_xwayland();

        if let Some(path) = capture {
            // Prefer a root-window commit: a child-only frame carries the
            // subsurface buffer and would be stretched into the window rect by
            // the single-surface debug path. Fall back to whatever is queued.
            let root_index = {
                let state = &protocol.state;
                let windows = &state.windows;
                state.pending.iter().rposition(|frame| {
                    frame
                        .surface()
                        .is_some_and(|surface| windows.contains_key(surface))
                })
            };
            let frame = root_index
                .map(|index| protocol.state.pending.remove(index))
                .or_else(|| protocol.state.pending.pop());
            if let Some(frame) = frame {
                captured = Some(frame);
                capture_deadline.get_or_insert_with(|| Instant::now() + Duration::from_millis(400));
            }

            if capture_deadline.is_some_and(|deadline| Instant::now() >= deadline)
                && let Some(frame) = captured.take()
            {
                let rendered = render_capture(desktop, &mut protocol.state.workspace, frame)?;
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
                // There is no presentation loop here to drain damage regions.
                // Any change observed before a queued capture therefore makes
                // that capture report the full output region; once it is
                // served, later idle captures report no damage.
                if protocol.state.screencopy.has_ready() && protocol.dirty() {
                    protocol.state.screencopy.invalidate_all();
                    protocol.clear_dirty();
                }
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

/// Where the active touchpad gesture sequence is being routed.
///
/// The route is chosen once on `begin`: a Lua `on_gesture` that consumes the
/// offer owns every update/end, otherwise the sequence belongs to the focused
/// client through `zwp_pointer_gestures_v1`. The route is reset on `end` and on
/// hot reload so a mid-gesture config swap cannot leak a partial sequence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GestureRoute {
    #[default]
    Idle,
    Lua,
    Smithay,
}

/// Auto-repeat state for the last key forwarded to a client.
#[derive(Clone, Copy, Debug)]
struct KeyRepeat {
    scancode: u32,
    next_at: Instant,
    interval: Duration,
}

/// Last completed Lua click, used to detect a double click.
#[derive(Clone, Copy, Debug)]
struct ClickRecord {
    at: Instant,
    target: ObjectId,
    x: f64,
    y: f64,
    button: u32,
}

/// Lua-owned touch gesture state for one libinput slot.
#[derive(Clone, Copy, Debug)]
struct TouchLua {
    target: ObjectId,
    capture: bool,
    last: (f64, f64),
    /// The touch was claimed by the inspector overlay, so it must not be
    /// replayed as scene events or forwarded to a client underneath.
    inspector: bool,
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
    /// Keys that entered xkb and therefore need a matching intercepted release.
    keyboard_pressed: HashSet<u32>,
    /// A press was consumed by the inspector and its release must be swallowed.
    inspector_pressed: bool,
    /// Object that received a Lua `pointer_down` and must get the release/click.
    lua_pressed: Option<ObjectId>,
    /// Last completed Lua click, used for double-click detection.
    last_click: Option<ClickRecord>,
    /// Object that requested `capture` and must get move/up until release.
    pointer_capture: Option<ObjectId>,
    /// Last object that received `pointer_move`; leaving it fires `pointer_leave`.
    lua_hover: Option<ObjectId>,
    /// Touch slots whose gesture is owned by Lua instead of a client.
    touch_lua: HashMap<i32, TouchLua>,
    /// Keys whose `key_down` was consumed by Lua; their release stays local.
    lua_keys: HashSet<u32>,
    /// Last forwarded key that should auto-repeat while held.
    repeat_key: Option<KeyRepeat>,
    /// Alt modifier state, used for compositor-level shortcuts (Alt+F4).
    alt_pressed: bool,
    /// Control modifier state, used for inspector undo/redo.
    ctrl_pressed: bool,
    /// Shift modifier state, used for reverse window cycling.
    shift_pressed: bool,
    /// Super/logo modifier state, exposed to Lua as `event.super`.
    super_pressed: bool,
    /// Active touchpad gesture owner; reset on end/hot reload.
    gesture_route: GestureRoute,
    /// External inspector JSON socket, absent in tests/one-shot dumps.
    inspector: Option<crate::ipc::InspectorServer>,
    /// Set by input/config/protocol changes; consumed by the presenter.
    dirty: bool,
}

mod support;
pub(crate) use self::support::*;

impl Protocol {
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
        let scale = self
            .state
            .outputs
            .first()
            .map_or(1.0, |entry| entry.info.scale)
            .max(f64::EPSILON);
        let width_i = (f64::from(width) * scale).round().max(1.0) as i32;
        let height_i = (f64::from(height) * scale).round().max(1.0) as i32;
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
        // Screencopy damage is output-local, so a resize/move invalidates it.
        self.state.screencopy.sync_outputs(&self.state.outputs);
        self.state.sync_all_fractional_scales();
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
        self.state.sync_all_fractional_scales();
        self.mark_dirty();
    }

    /// Changes the scale of the single windowed output without touching the
    /// logical desktop. The physical mode is derived from the logical size so
    /// the swapchain and `wl_output` mode stay in sync with the host window.
    pub(crate) fn set_output_scale(&mut self, scale: f64) {
        if !scale.is_finite() || scale <= 0.0 || self.state.outputs.len() != 1 {
            return;
        }
        let Some(entry) = self.state.outputs.first_mut() else {
            return;
        };
        let (width, height) = entry.info.logical_size();
        entry.info.scale = scale;
        entry.info.width = (f64::from(width) * scale).round().max(1.0) as i32;
        entry.info.height = (f64::from(height) * scale).round().max(1.0) as i32;
        entry.output.change_current_state(
            Some(Mode {
                size: Size::<i32, Physical>::new(entry.info.width, entry.info.height),
                refresh: entry.info.refresh.max(1),
            }),
            None,
            Some(Scale::Fractional(scale)),
            None,
        );
        // The scale changed, so buffered screencopy damage no longer maps.
        self.state.screencopy.sync_outputs(&self.state.outputs);
        self.state.sync_all_fractional_scales();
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
            if seen.insert((frame.object(), frame.surface().cloned())) {
                kept.push(frame);
            }
        }
        kept.reverse();
        self.state.pending = kept;
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Executes session actions requested by Lua with `wm.session`.
    ///
    /// `logout` asks the session manager to terminate the login session (or
    /// falls back to a self SIGTERM), so the compositor leaves through the
    /// regular signal/drop path and restores DRM/KMS state. Failures are
    /// logged by the action runner; a missing `systemctl` never panics.
    fn drain_session_actions(&mut self) {
        for action in self.state.workspace.take_session_actions() {
            perform_session_action(action);
        }
    }

    /// Accepts at most one waiting client, then dispatches and flushes.
    pub(crate) fn poll(&mut self) -> Result<(), Box<dyn Error>> {
        if let Some(stream) = self.listener.accept()? {
            self.display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))?;
        }
        if let Err(error) = self.display.dispatch_clients(&mut self.state) {
            // A protocol error belongs to one client; keep the compositor and
            // the other clients alive.
            let failure = crate::recovery::wayland_dispatch(error.to_string());
            eprintln!(
                "Wayland client failure ({:?}): {}",
                failure.scope, failure.message
            );
        }
        self.drain_pending_client_drag();
        self.state.screencopy.prune();
        // Lua handlers only enqueue `wm.session`; run the fixed command here on
        // the compositor thread so a handler never forks mid-dispatch.
        self.drain_session_actions();
        // Window creation, app-id renames and `window_restore` run from protocol
        // handlers, not only from input dispatch; apply their queued configures
        // before the flush so a hidden workspace window gets `Suspended` now.
        self.drain_window_requests();
        self.state.workspace.drain_events();
        self.display.flush_clients()?;
        if let Some(inspector) = &mut self.inspector
            && inspector.poll(&mut self.state.workspace)
        {
            self.mark_dirty();
        }
        Ok(())
    }

    /// Starts XWayland once. Frontends call this after construction so unit
    /// tests and one-shot frame dumps never spawn an X server.
    ///
    /// A missing `Xwayland` binary is reported to the caller rather than
    /// failing the compositor: X11 support is additive to the Wayland session.
    /// Seconds since this protocol instance started. Custom SPIR-V materials
    /// receive it as a frame push constant for wallpapers and effects.
    pub(crate) fn elapsed_seconds(&self) -> f32 {
        self.start.elapsed().as_secs_f32()
    }

    /// Earliest scheduled animation/timer/key-repeat wakeup.
    pub(crate) fn next_wakeup(&self) -> Option<Instant> {
        let repeat = self.repeat_key.map(|repeat| repeat.next_at);
        self.state
            .workspace
            .next_wakeup()
            .into_iter()
            .chain(repeat)
            .min()
    }

    /// Wayland server socket, for the DRM frontend's idle `poll(2)`.
    pub(crate) fn poll_fd(&self) -> BorrowedFd<'_> {
        self.display.as_fd()
    }

    /// XWayland calloop fd, once XWayland has started.
    pub(crate) fn xwayland_poll_fd(&self) -> Option<BorrowedFd<'_>> {
        self.xwayland_host.as_ref().and_then(|host| host.poll_fd())
    }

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
    ///
    /// X11 `map_window_request` runs `window_restore`, which may hide the window
    /// object; draining here applies the queued configure before the next frame.
    pub(crate) fn poll_xwayland(&mut self) {
        if let Some(host) = self.xwayland_host.as_mut() {
            host.poll(&mut self.state);
        }
        self.drain_pending_client_drag();
        self.drain_window_requests();
        self.state.workspace.drain_events();
    }

    /// True once after a hot reload; frontends clear stale texture ids.
    /// Sends frame callbacks only to windows visible on one of `outputs`.
    pub(crate) fn send_frame_callbacks_for(&mut self, outputs: &[usize]) {
        let time = self.start.elapsed().as_millis() as u32;
        let surfaces: Vec<WlSurface> = self
            .state
            .windows
            .iter()
            .filter(|(_, object)| {
                let Ok(node) = self.state.workspace.tree.object(**object) else {
                    return false;
                };
                if !node.visible() {
                    return false;
                }
                let rect = node.rect();
                outputs.iter().any(|index| {
                    self.state
                        .outputs
                        .get(*index)
                        .is_some_and(|entry| entry.rect.intersection(rect).is_some())
                })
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
}

pub(crate) mod capture;
mod configure;
mod constraints;
mod focus;
mod geometry;
mod input;
mod layers;
mod popup;
mod reload;
mod scale;
mod selection;
mod setup;
mod subsurface;
mod tablet;

use self::capture::*;
use self::constraints::*;
use self::focus::*;
use self::layers::*;
use self::popup::*;
use self::selection::{capture_dnd_icon, sync_selection_focus};
use self::subsurface::*;

pub(crate) struct State {
    compositor_state: CompositorState,
    xdg_shell_state: XdgShellState,
    /// `zxdg_decoration_manager_v1`; clients are told to use server-side
    /// decorations so they do not paint a second titlebar inside our chrome.
    _decoration_state: XdgDecorationState,
    layer_shell_state: WlrLayerShellState,
    shm_state: ShmState,
    /// `zwp_linux_dmabuf_v1`; only linear ARGB/XRGB buffers are advertised.
    dmabuf_state: DmabufState,
    _dmabuf_global: DmabufGlobal,
    /// `zwlr_screencopy_unstable_v1` global and its pending frame objects.
    pub(crate) screencopy: ScreencopyState,
    seat_state: SeatState<State>,
    seat: Seat<State>,
    /// `zwp_tablet_manager_v2` global. Holding the state keeps the global alive
    /// for the lifetime of the display.
    _tablet_manager_state: TabletManagerState,
    /// `zwp_pointer_gestures_v1` global. Holding the state keeps the global
    /// alive for the lifetime of the display; the events themselves are sent
    /// through the pointer handle.
    _pointer_gestures_state: PointerGesturesState,
    keyboard: KeyboardHandle<State>,
    pointer: PointerHandle<State>,
    touch: TouchHandle<State>,
    pub(crate) workspace: Workspace,
    /// Physical outputs as viewports into the shared global desktop.
    pub(crate) outputs: Vec<OutputEntry>,
    pub(crate) windows: HashMap<WlSurface, ObjectId>,
    /// `wl_subsurface` children that are not scene objects.
    pub(crate) subsurfaces: HashMap<WlSurface, SubsurfaceRecord>,
    /// Last configure sent to each client window. `Activated`/`Suspended`
    /// differences are included so a same-size show/hide still sends one.
    pub(crate) configured_windows: HashMap<ObjectId, configure::WindowConfigure>,
    /// Client-requested move/resize waiting for the next protocol poll to
    /// install the Lua pointer capture in `Protocol`.
    pub(crate) pending_client_drag: Option<(ObjectId, Option<ObjectId>)>,
    /// Layer surfaces keyed by their `wl_surface`.
    layers: HashMap<WlSurface, LayerRecord>,
    /// Toplevel protocol handles for buttons the compositor sends itself.
    toplevels: HashMap<WlSurface, ToplevelSurface>,
    pub(crate) pending: Vec<PendingFrame>,
    /// Last fractional scale advertised per surface; dedupes protocol events.
    fractional_scales: HashMap<WlSurface, f64>,
    /// Surfaces that committed a null buffer and must drop their texture.
    pub(crate) pending_removals: HashSet<WlSurface>,
    copy_shm: bool,
    pub(crate) cursor: (f64, f64),
    /// Latest cursor requested by the focused client through
    /// `wl_pointer.set_cursor` / `wp_cursor_shape_v1`.
    pub(crate) cursor_status: CursorImageStatus,
    /// Latest copied buffer for the currently selected cursor surface.
    pub(crate) cursor_surface_frame: Option<CursorFrame>,
    /// Buffers committed by roleless surfaces. Clients usually commit the
    /// cursor image before calling `set_cursor`, so the frame is kept here
    /// until Smithay assigns the cursor role.
    cursor_candidates: HashMap<WlSurface, CursorFrame>,
    popup_grab: Option<PopupGrab>,
    constraints: HashMap<WlSurface, PointerConstraintRecord>,
    text_input_focus: FocusState<WlSurface>,
    display_handle: DisplayHandle,
    data_device_state: DataDeviceState,
    primary_selection_state: PrimarySelectionState,
    wlr_data_control: WlrDataControlState,
    ext_data_control: ExtDataControlState,
    pub(crate) dnd_icon: Option<WlSurface>,
    pub(crate) dnd_icon_frame: Option<CopiedShm>,
    pub(crate) dnd_from_touch: bool,
    pub(crate) touch_dnd_pos: Option<(f64, f64)>,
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
        let _ = self.text_input_focus.transition(wl_surface.clone());
        sync_selection_focus(self, wl_surface.as_ref());
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(self, focus, serial);
    }

    /// Current keyboard focus, used by XWayland teardown to avoid clearing a
    /// Wayland client's focus.
    pub(crate) fn current_focus_target(&self) -> Option<FocusTarget> {
        self.keyboard.current_focus()
    }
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

mod handlers;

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
mod tests;
