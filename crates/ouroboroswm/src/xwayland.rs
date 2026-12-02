//! XWayland integration.
//!
//! X11 clients are ordinary scene objects: every managed X11 window gets a
//! built-in `window` object through the same [`Shell`](ouroboroswm_shell::Shell)
//! and [`Workspace`](crate::workspace::Workspace) APIs as xdg toplevels. Rendering,
//! hit-testing, focus, inspector edits, autosave and hot reload reuse the
//! regular object path; this module only translates X11 lifecycle events and
//! owns the X11 window manager connection.
//!
//! Input uses [`FocusTarget`], a small abstraction over a Wayland surface and
//! an [`X11Surface`]: Smithay sends X11 keyboard/pointer events through
//! `X11Surface`'s `KeyboardTarget`/`PointerTarget` implementations, not through
//! the associated `wl_surface`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::error::Error;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use smithay::input::Seat;
use smithay::input::dnd::{DndFocus, DndGrabHandler, OfferData, Source};
use smithay::input::keyboard::{KeyboardTarget, KeysymHandle, ModifiersState};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
    GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
    GestureSwipeUpdateEvent, MotionEvent, PointerTarget, RelativeMotionEvent,
};
use smithay::input::touch::{
    DownEvent, FrameMarker, MotionEvent as TouchMotionEvent, OrientationEvent, ShapeEvent,
    TouchTarget, UpEvent,
};
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::backend::{DisconnectReason, ObjectId as WlObjectId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Serial, Size};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::SelectionTarget;
use smithay::wayland::selection::data_device::WlOfferData;
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::xwm::{Reorder, WmWindowProperty, X11Window, XwmId, XwmOfferData};
use smithay::xwayland::{X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler};

use ouroboroswm_core::{ObjectId, Rect};

use crate::compositor::State;

mod selection;

pub(crate) use self::selection::pick_source_mime;

use self::selection::SelectionBridge;

/// Keyboard/pointer/touch focus that can address either a Wayland surface or
/// an X11 window.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)] // focus targets are short-lived and cloned per event
pub(crate) enum FocusTarget {
    /// A regular Wayland client surface (xdg toplevel, layer, popup, ...).
    Wayland(WlSurface),
    /// An X11 window managed by XWayland.
    X11(X11Surface),
}

impl FocusTarget {
    fn keyboard_target(&self) -> &dyn KeyboardTarget<State> {
        match self {
            Self::Wayland(surface) => surface,
            Self::X11(surface) => surface,
        }
    }

    fn pointer_target(&self) -> &dyn PointerTarget<State> {
        match self {
            Self::Wayland(surface) => surface,
            Self::X11(surface) => surface,
        }
    }

    fn touch_target(&self) -> &dyn TouchTarget<State> {
        match self {
            Self::Wayland(surface) => surface,
            Self::X11(surface) => surface,
        }
    }

    /// Whether this target is the given Wayland surface.
    pub(crate) fn is_wl_surface(&self, surface: &WlSurface) -> bool {
        matches!(self, Self::Wayland(own) if own == surface)
    }

    /// Whether this target is the given X11 window.
    pub(crate) fn is_x11_window(&self, window: X11Window) -> bool {
        matches!(self, Self::X11(own) if own.window_id() == window)
    }
}

impl IsAlive for FocusTarget {
    fn alive(&self) -> bool {
        match self {
            Self::Wayland(surface) => surface.alive(),
            Self::X11(surface) => surface.alive(),
        }
    }
}

impl WaylandFocus for FocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            Self::Wayland(surface) => Some(Cow::Borrowed(surface)),
            Self::X11(surface) => surface.wl_surface().map(Cow::Owned),
        }
    }

    fn same_client_as(&self, object_id: &WlObjectId) -> bool {
        match self {
            Self::Wayland(surface) => surface.same_client_as(object_id),
            Self::X11(surface) => surface.same_client_as(object_id),
        }
    }
}

impl From<WlSurface> for FocusTarget {
    fn from(surface: WlSurface) -> Self {
        Self::Wayland(surface)
    }
}

impl From<X11Surface> for FocusTarget {
    fn from(surface: X11Surface) -> Self {
        Self::X11(surface)
    }
}

impl KeyboardTarget<State> for FocusTarget {
    fn enter(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
        self.keyboard_target().enter(seat, data, keys, serial);
    }

    fn leave(&self, seat: &Seat<State>, data: &mut State, serial: Serial) {
        self.keyboard_target().leave(seat, data, serial);
    }

    fn key(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        key: KeysymHandle<'_>,
        state: smithay::backend::input::KeyState,
        serial: Serial,
        time: smithay::backend::input::InputTime,
    ) {
        self.keyboard_target()
            .key(seat, data, key, state, serial, time);
    }

    fn modifiers(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        self.keyboard_target()
            .modifiers(seat, data, modifiers, serial);
    }
}

impl PointerTarget<State> for FocusTarget {
    fn enter(&self, seat: &Seat<State>, data: &mut State, event: &MotionEvent) {
        self.pointer_target().enter(seat, data, event);
    }

    fn motion(&self, seat: &Seat<State>, data: &mut State, event: &MotionEvent) {
        self.pointer_target().motion(seat, data, event);
    }

    fn relative_motion(&self, seat: &Seat<State>, data: &mut State, event: &RelativeMotionEvent) {
        self.pointer_target().relative_motion(seat, data, event);
    }

    fn button(&self, seat: &Seat<State>, data: &mut State, event: &ButtonEvent) {
        self.pointer_target().button(seat, data, event);
    }

    fn axis(&self, seat: &Seat<State>, data: &mut State, frame: AxisFrame) {
        self.pointer_target().axis(seat, data, frame);
    }

    fn frame(&self, seat: &Seat<State>, data: &mut State) {
        self.pointer_target().frame(seat, data);
    }

    fn gesture_swipe_begin(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        event: &GestureSwipeBeginEvent,
    ) {
        self.pointer_target().gesture_swipe_begin(seat, data, event);
    }

    fn gesture_swipe_update(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        event: &GestureSwipeUpdateEvent,
    ) {
        self.pointer_target()
            .gesture_swipe_update(seat, data, event);
    }

    fn gesture_swipe_end(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        event: &GestureSwipeEndEvent,
    ) {
        self.pointer_target().gesture_swipe_end(seat, data, event);
    }

    fn gesture_pinch_begin(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        event: &GesturePinchBeginEvent,
    ) {
        self.pointer_target().gesture_pinch_begin(seat, data, event);
    }

    fn gesture_pinch_update(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        event: &GesturePinchUpdateEvent,
    ) {
        self.pointer_target()
            .gesture_pinch_update(seat, data, event);
    }

    fn gesture_pinch_end(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        event: &GesturePinchEndEvent,
    ) {
        self.pointer_target().gesture_pinch_end(seat, data, event);
    }

    fn gesture_hold_begin(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        event: &GestureHoldBeginEvent,
    ) {
        self.pointer_target().gesture_hold_begin(seat, data, event);
    }

    fn gesture_hold_end(&self, seat: &Seat<State>, data: &mut State, event: &GestureHoldEndEvent) {
        self.pointer_target().gesture_hold_end(seat, data, event);
    }

    fn leave(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        serial: Serial,
        time: smithay::backend::input::InputTime,
    ) {
        self.pointer_target().leave(seat, data, serial, time);
    }
}

impl TouchTarget<State> for FocusTarget {
    fn down(&self, seat: &Seat<State>, data: &mut State, event: &DownEvent) {
        self.touch_target().down(seat, data, event);
    }

    fn up(&self, seat: &Seat<State>, data: &mut State, event: &UpEvent) {
        self.touch_target().up(seat, data, event);
    }

    fn motion(&self, seat: &Seat<State>, data: &mut State, event: &TouchMotionEvent) {
        self.touch_target().motion(seat, data, event);
    }

    fn frame(&self, seat: &Seat<State>, data: &mut State, marker: FrameMarker) {
        self.touch_target().frame(seat, data, marker);
    }

    fn cancel(&self, seat: &Seat<State>, data: &mut State, marker: FrameMarker) {
        self.touch_target().cancel(seat, data, marker);
    }

    fn shape(&self, seat: &Seat<State>, data: &mut State, event: &ShapeEvent) {
        self.touch_target().shape(seat, data, event);
    }

    fn orientation(&self, seat: &Seat<State>, data: &mut State, event: &OrientationEvent) {
        self.touch_target().orientation(seat, data, event);
    }

    fn last_frame(&self, seat: &Seat<State>, data: &mut State) -> Option<FrameMarker> {
        self.touch_target().last_frame(seat, data)
    }
}

/// Drag-and-drop is only implemented for X11 targets. Wayland toplevels in this
/// compositor do not register a `wl_data_device_manager` global, so the
/// `DndFocus` bound required by `X11Wm::start_wm` returns no offer for them.
/// Offer data for either a Wayland `wl_data_offer` or an Xdnd transfer.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SceneOfferData<S: Source> {
    Wayland(WlOfferData<S>),
    X11(XwmOfferData<S>),
}

impl<S: Source> OfferData for SceneOfferData<S> {
    fn disable(&self) {
        match self {
            Self::Wayland(offer) => offer.disable(),
            Self::X11(offer) => offer.disable(),
        }
    }

    fn drop(&self) {
        match self {
            Self::Wayland(offer) => offer.drop(),
            Self::X11(offer) => offer.drop(),
        }
    }

    fn validated(&self) -> bool {
        match self {
            Self::Wayland(offer) => offer.validated(),
            Self::X11(offer) => offer.validated(),
        }
    }
}

/// Drag-and-drop targets: Wayland surfaces use `wl_data_offer`, X11 windows
/// use Xdnd. Both are ordinary scene objects and share the same grab path.
impl DndFocus<State> for FocusTarget {
    type OfferData<S>
        = SceneOfferData<S>
    where
        S: Source;

    fn enter<S: Source>(
        &self,
        data: &mut State,
        dh: &DisplayHandle,
        source: Arc<S>,
        seat: &Seat<State>,
        location: Point<f64, Logical>,
        serial: &Serial,
    ) -> Option<Self::OfferData<S>> {
        match self {
            Self::Wayland(surface) => {
                DndFocus::enter(surface, data, dh, source, seat, location, serial)
                    .map(SceneOfferData::Wayland)
            }
            Self::X11(surface) => {
                DndFocus::enter(surface, data, dh, source, seat, location, serial)
                    .map(SceneOfferData::X11)
            }
        }
    }

    fn motion<S: Source>(
        &self,
        data: &mut State,
        offer: Option<&mut Self::OfferData<S>>,
        seat: &Seat<State>,
        location: Point<f64, Logical>,
        time: smithay::backend::input::InputTime,
    ) {
        match (self, offer) {
            (Self::Wayland(surface), Some(SceneOfferData::Wayland(offer))) => {
                DndFocus::motion(surface, data, Some(offer), seat, location, time);
            }
            (Self::X11(surface), Some(SceneOfferData::X11(offer))) => {
                DndFocus::motion(surface, data, Some(offer), seat, location, time);
            }
            _ => {}
        }
    }

    fn leave<S: Source>(
        &self,
        data: &mut State,
        offer: Option<&mut Self::OfferData<S>>,
        seat: &Seat<State>,
    ) {
        match (self, offer) {
            (Self::Wayland(surface), Some(SceneOfferData::Wayland(offer))) => {
                DndFocus::leave(surface, data, Some(offer), seat);
            }
            (Self::X11(surface), Some(SceneOfferData::X11(offer))) => {
                DndFocus::leave(surface, data, Some(offer), seat);
            }
            _ => {}
        }
    }

    fn drop<S: Source>(
        &self,
        data: &mut State,
        offer: Option<&mut Self::OfferData<S>>,
        seat: &Seat<State>,
    ) {
        match (self, offer) {
            (Self::Wayland(surface), Some(SceneOfferData::Wayland(offer))) => {
                DndFocus::drop(surface, data, Some(offer), seat);
            }
            (Self::X11(surface), Some(SceneOfferData::X11(offer))) => {
                DndFocus::drop(surface, data, Some(offer), seat);
            }
            _ => {}
        }
    }
}

impl DndGrabHandler for State {
    fn dropped(
        &mut self,
        _target: Option<smithay::input::dnd::DndTarget<'_, Self>>,
        _validated: bool,
        _seat: Seat<Self>,
        _location: Point<f64, Logical>,
    ) {
        self.dnd_icon = None;
        self.dnd_icon_frame = None;
        self.dnd_from_touch = false;
        self.touch_dnd_pos = None;
        self.mark_dirty();
    }

    fn cancelled(&mut self, _seat: Seat<Self>, _location: Point<f64, Logical>) {
        self.dnd_icon = None;
        self.dnd_icon_frame = None;
        self.dnd_from_touch = false;
        self.touch_dnd_pos = None;
        self.mark_dirty();
    }
}

/// Bookkeeping for X11 windows managed by the compositor.
///
/// Only the window manager owns real [`X11Surface`] handles; object IDs are
/// kept separately so map/destroy transitions can be unit tested without an X
/// server.
#[derive(Debug, Default)]
pub(crate) struct XWaylandState {
    wm: Option<X11Wm>,
    surfaces: HashMap<X11Window, X11Surface>,
    objects: HashMap<X11Window, ObjectId>,
    by_wl: HashMap<WlSurface, X11Window>,
    selection: SelectionBridge,
    failed: bool,
}

impl XWaylandState {
    pub(crate) fn is_failed(&self) -> bool {
        self.failed
    }

    pub(crate) fn wm_mut(&mut self) -> Option<&mut X11Wm> {
        self.wm.as_mut()
    }

    /// Clipboard/primary-selection ownership shared by Wayland and X11.
    pub(crate) fn selection(&self) -> &SelectionBridge {
        &self.selection
    }

    pub(crate) fn selection_mut(&mut self) -> &mut SelectionBridge {
        &mut self.selection
    }

    pub(crate) fn object_for_window(&self, window: X11Window) -> Option<ObjectId> {
        self.objects.get(&window).copied()
    }

    pub(crate) fn window_for_object(&self, object: ObjectId) -> Option<X11Window> {
        self.objects
            .iter()
            .find_map(|(window, candidate)| (*candidate == object).then_some(*window))
    }

    pub(crate) fn surface_for_object(&self, object: ObjectId) -> Option<&X11Surface> {
        let window = self.window_for_object(object)?;
        self.surfaces.get(&window)
    }

    pub(crate) fn surface_for_wl(&self, surface: &WlSurface) -> Option<&X11Surface> {
        let window = self.by_wl.get(surface)?;
        self.surfaces.get(window)
    }

    /// Objects currently backed by an X11 window, in insertion order.
    pub(crate) fn object_windows(&self) -> impl Iterator<Item = (ObjectId, X11Window)> + '_ {
        self.objects
            .iter()
            .map(|(window, object)| (*object, *window))
    }

    /// Remembers the X11 surface (cheap clone: the handle is reference counted).
    pub(crate) fn remember_surface(&mut self, surface: X11Surface) {
        self.surfaces.entry(surface.window_id()).or_insert(surface);
    }

    pub(crate) fn bind_object(&mut self, window: X11Window, object: ObjectId) {
        self.objects.insert(window, object);
    }

    pub(crate) fn associate(&mut self, wl_surface: WlSurface, window: X11Window) {
        self.by_wl.insert(wl_surface, window);
    }

    /// Forgets the Wayland association without dropping the X11 window.
    pub(crate) fn forget_wl(&mut self, wl_surface: &WlSurface) {
        self.by_wl.remove(wl_surface);
    }

    /// Drops every piece of bookkeeping for one window and returns its object.
    pub(crate) fn remove_window(&mut self, window: X11Window) -> Option<ObjectId> {
        self.by_wl.retain(|_, candidate| *candidate != window);
        self.surfaces.remove(&window);
        self.objects.remove(&window)
    }

    /// Removes every X11 window, returning the objects that must be dropped.
    pub(crate) fn clear_windows(&mut self) -> Vec<ObjectId> {
        self.by_wl.clear();
        self.surfaces.clear();
        self.objects.drain().map(|(_, object)| object).collect()
    }

    /// Re-points window→object mappings at objects recreated by a hot reload.
    pub(crate) fn sync_objects(&mut self, windows: &HashMap<WlSurface, ObjectId>) {
        let updates: Vec<(X11Window, ObjectId)> = self
            .by_wl
            .iter()
            .filter_map(|(surface, window)| windows.get(surface).map(|object| (*window, *object)))
            .collect();
        for (window, object) in updates {
            self.objects.insert(window, object);
        }
    }

    pub(crate) fn mark_failed(&mut self) {
        // Keep the `X11Wm` handle alive: `XwmHandler::xwm_state` must return a
        // reference while the Wayland client may still flush a final commit.
        // Dropping it during teardown would make that callback panic.
        self.failed = true;
    }
}

/// Owns the XWayland process source and the calloop loop that drives X11
/// protocol events. The loop is separate from the Wayland display loop so X11
/// events never block client dispatch; every frontend polls it each tick.
pub(crate) struct XWaylandHost {
    event_loop: EventLoop<'static, State>,
    started: bool,
}

impl XWaylandHost {
    pub(crate) fn new() -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            event_loop: EventLoop::<'static, State>::try_new()?,
            started: false,
        })
    }

    /// Starts XWayland once and wires its readiness event into the loop.
    pub(crate) fn start(&mut self, display: &DisplayHandle) -> Result<(), Box<dyn Error>> {
        if self.started {
            return Ok(());
        }
        self.started = true;

        let (xwayland, client) = XWayland::spawn(
            display,
            None,
            std::iter::empty::<(String, String)>(),
            std::iter::empty::<String>(),
            true,
            Stdio::null(),
            Stdio::null(),
            |_| (),
        )?;

        let handle = self.event_loop.handle();
        let display = display.clone();
        self.event_loop
            .handle()
            .insert_source(xwayland, move |event, _, state| match event {
                XWaylandEvent::Ready {
                    x11_socket,
                    display_number,
                } => match X11Wm::start_wm(handle.clone(), &display, x11_socket, client.clone()) {
                    Ok(wm) => {
                        state.xwayland.wm = Some(wm);
                        // A Wayland client may have copied before XWayland was
                        // ready; make the X11 selection owner reflect it now.
                        state.sync_selection_to_xwm();
                        println!("OuroborosWM XWayland — DISPLAY=:{display_number}");
                        ouroboroswm_ui::set_child_environment(
                            "DISPLAY",
                            &format!(":{display_number}"),
                        );
                        state.mark_dirty();
                    }
                    Err(error) => {
                        eprintln!("cannot start the X11 window manager: {error}");
                        state.xwayland.mark_failed();
                        display
                            .backend_handle()
                            .kill_client(client.id(), DisconnectReason::ConnectionClosed);
                    }
                },
                XWaylandEvent::Error => {
                    eprintln!("XWayland failed to start");
                    state.xwayland.mark_failed();
                    display
                        .backend_handle()
                        .kill_client(client.id(), DisconnectReason::ConnectionClosed);
                }
            })?;
        Ok(())
    }

    /// File descriptor of the calloop that owns XWayland and X11 sources.
    ///
    /// The direct DRM frontend includes it in its idle `poll(2)` set so an X11
    /// event wakes the compositor instead of waiting for the next timeout.
    pub(crate) fn poll_fd(&self) -> Option<BorrowedFd<'_>> {
        self.started.then(|| self.event_loop.as_fd())
    }

    /// Dispatches queued XWayland/X11 events without blocking the caller.
    pub(crate) fn poll(&mut self, state: &mut State) {
        if !self.started {
            return;
        }
        if let Err(error) = self.event_loop.dispatch(Duration::ZERO, state) {
            eprintln!("XWayland event dispatch failed: {error}");
        }
    }
}

impl XWaylandShellHandler for State {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        let window = surface.window_id();
        self.xwayland.associate(wl_surface.clone(), window);
        if let Some(object) = self.xwayland.object_for_window(window) {
            self.windows.insert(wl_surface, object);
        }
        self.mark_dirty();
    }
}

impl XwmHandler for State {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwayland
            .wm_mut()
            .expect("X11 event received without an active window manager")
    }

    fn new_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.xwayland.remember_surface(window);
    }

    fn new_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.xwayland.remember_surface(window);
    }

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let existed = self
            .xwayland
            .object_for_window(window.window_id())
            .is_some_and(|object| self.workspace.tree.contains(object));
        let Some(object) = self.ensure_x11_object(&window, true) else {
            return;
        };
        if existed {
            // A client may unmap and remap a toplevel. Keep the object and let
            // Lua's restore policy (workspace/minimized) decide visibility
            // instead of re-running `window_open` and resetting its rect.
            let _ = self.workspace.tree.set_visible(object, true);
            if let Err(error) = self.workspace.dispatch_window_restore(object) {
                eprintln!("lua window_restore failed: {error}");
            }
        }
        if let Err(error) = window.set_mapped(true) {
            eprintln!("cannot map X11 window: {error}");
        }
        if let Ok(node) = self.workspace.tree.object(object) {
            configure_surface(&window, node.rect());
        }
        if self.workspace.tree.focused() == Some(object) {
            let serial = self.focus_serial();
            self.set_keyboard_focus(Some(FocusTarget::X11(window)), serial);
        }
        self.mark_dirty();
    }

    fn map_window_notify(&mut self, _xwm: XwmId, _window: X11Surface) {
        // The tree object already exists; mapping is a notification only.
        self.mark_dirty();
    }

    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        // A client-initiated `WM_CHANGE_STATE` iconify request belongs to this
        // window. Dispatch it to the object without bubbling; Lua decides the
        // resulting visibility/focus (`on_window_minimize_request`), Rust only
        // applies the outcome. Queued window actions drain in `poll_xwayland`.
        let Some(object) = self.xwayland.object_for_window(window.window_id()) else {
            return;
        };
        if !self.workspace.tree.contains(object) {
            return;
        }
        if let Err(error) = self.workspace.dispatch_window_minimize_request(object) {
            eprintln!("lua window_minimize_request failed: {error}");
        }
        self.mark_dirty();
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(object) = self.ensure_x11_object(&window, false) {
            let _ = self.workspace.tree.set_visible(object, true);
        }
        self.mark_dirty();
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if window.is_override_redirect() {
            self.remove_x11_object(&window);
        } else {
            if let Some(object) = self.xwayland.object_for_window(window.window_id()) {
                let _ = self.workspace.tree.set_visible(object, false);
            }
            let _ = window.set_mapped(false);
            self.clear_x11_focus(&window);
        }
        self.mark_dirty();
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.remove_x11_object(&window);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _x: Option<i32>,
        _y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        // Placement stays Lua policy; explicit client sizes are honored so
        // app-controlled windows (terminals, media players) are not stretched.
        let Some(object) = self.xwayland.object_for_window(window.window_id()) else {
            let rect = resize_request_rect(rect_from_x11(window.last_configure()), w, h);
            configure_surface(&window, rect);
            return;
        };
        let Ok(node) = self.workspace.tree.object(object) else {
            return;
        };
        let rect = resize_request_rect(node.rect(), w, h);
        if let Err(error) = self.workspace.apply_geometry_proposal(object, rect) {
            eprintln!("cannot resize X11 window object: {error}");
            return;
        }
        configure_surface(&window, rect);
        self.mark_dirty();
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<X11Window>,
    ) {
        let Some(object) = self.xwayland.object_for_window(window.window_id()) else {
            return;
        };
        let Ok(node) = self.workspace.tree.object(object) else {
            return;
        };
        // Override-redirect windows place themselves; managed windows reflect
        // the geometry the compositor sent, so this stays a no-op loop.
        let target = rect_from_x11(geometry);
        if rects_close(node.rect(), target) {
            return;
        }
        if let Err(error) = self.workspace.apply_geometry_proposal(object, target) {
            eprintln!("cannot sync X11 configure: {error}");
        }
        self.mark_dirty();
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if !matches!(property, WmWindowProperty::Title | WmWindowProperty::Class) {
            return;
        }
        let Some(object) = self.xwayland.object_for_window(window.window_id()) else {
            return;
        };
        self.update_x11_attributes(object, &window);
        if self.workspace.object_name(object).is_none()
            && let Some(name) = persistence_name(&window)
            && let Err(error) = self.workspace.name_object(object, name)
        {
            eprintln!("cannot apply X11 window overrides: {error}");
        }
        self.mark_dirty();
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, selection: SelectionTarget) -> bool {
        self.can_serve_wayland_selection(selection)
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        self.serve_wayland_selection(selection, mime_type, fd);
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        self.x11_selection_changed(selection, mime_types);
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        self.x11_selection_cleared(selection);
    }

    fn disconnected(&mut self, _xwm: XwmId) {
        let focused = self
            .current_focus_target()
            .is_some_and(|target| matches!(target, FocusTarget::X11(_)));
        self.clear_x11_selections();
        let objects = self.xwayland.clear_windows();
        self.xwayland.mark_failed();
        let removed: std::collections::HashSet<ObjectId> = objects.iter().copied().collect();
        self.windows.retain(|_, object| !removed.contains(object));
        for object in objects {
            let _ = self.workspace.tree.remove(object);
        }
        if focused {
            self.set_keyboard_focus(None, Serial::from(0));
        }
        self.mark_dirty();
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _button: u32,
        resize_edge: smithay::xwayland::xwm::ResizeEdge,
    ) {
        let Some(object) = self.xwayland.object_for_window(window.window_id()) else {
            return;
        };
        if !self.workspace.tree.contains(object) {
            return;
        }
        let (x, y) = self.cursor;
        let edges = x11_resize_edges_name(resize_edge);
        let focus_before = self.workspace.tree.focused();
        match self
            .workspace
            .dispatch_window_resize_request(object, x, y, edges)
        {
            Ok(outcome) if outcome.capture => {
                self.pending_client_drag = Some((object, focus_before));
            }
            Ok(_) => {}
            Err(error) => eprintln!("lua window_resize_request failed: {error}"),
        }
        self.mark_dirty();
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        let Some(object) = self.xwayland.object_for_window(window.window_id()) else {
            return;
        };
        if !self.workspace.tree.contains(object) {
            return;
        }
        let (x, y) = self.cursor;
        let focus_before = self.workspace.tree.focused();
        match self.workspace.dispatch_window_move_request(object, x, y) {
            Ok(outcome) if outcome.capture => {
                self.pending_client_drag = Some((object, focus_before));
            }
            Ok(_) => {}
            Err(error) => eprintln!("lua window_move_request failed: {error}"),
        }
        self.mark_dirty();
    }
}

impl State {
    /// Focus target for an object, preferring the X11 handle so input reaches
    /// X11 clients through their X11 connection.
    pub(crate) fn focus_target_for_object(&self, object: ObjectId) -> Option<FocusTarget> {
        if let Some(window) = self.xwayland.surface_for_object(object) {
            return Some(FocusTarget::X11(window.clone()));
        }
        self.windows.iter().find_map(|(surface, candidate)| {
            (*candidate == object).then(|| FocusTarget::Wayland(surface.clone()))
        })
    }

    /// X11 input targets for pointer hit-testing.
    pub(crate) fn x11_hit_targets(&self) -> Vec<(ObjectId, X11Window)> {
        self.xwayland.object_windows().collect()
    }

    pub(crate) fn x11_surface_for_wl(&self, surface: &WlSurface) -> Option<X11Surface> {
        self.xwayland.surface_for_wl(surface).cloned()
    }

    fn ensure_x11_object(&mut self, window: &X11Surface, notify_open: bool) -> Option<ObjectId> {
        let key = window.window_id();
        if let Some(object) = self.xwayland.object_for_window(key)
            && self.workspace.tree.contains(object)
        {
            return Some(object);
        }

        let geometry = window.geometry();
        let rect = if window.is_override_redirect() {
            size_rect(geometry)
        } else {
            initial_rect(geometry)
        };
        let object = match self.workspace.shell.spawn_window(
            &mut self.workspace.tree,
            Some(self.workspace.root),
            rect,
        ) {
            Ok(object) => object,
            Err(error) => {
                eprintln!("failed to create an X11 window object: {error}");
                return None;
            }
        };
        self.xwayland.remember_surface(window.clone());
        self.xwayland.bind_object(key, object);
        if let Some(wl_surface) = window.wl_surface() {
            self.xwayland.associate(wl_surface.clone(), key);
            self.windows.insert(wl_surface, object);
        }

        if !window.is_override_redirect() {
            self.update_x11_attributes(object, window);
            if let Err(error) = self.workspace.refresh_styles() {
                eprintln!("cannot refresh X11 window styles: {error}");
            }
            if notify_open && let Err(error) = self.workspace.dispatch_window_open(object) {
                eprintln!("lua window_open failed: {error}");
            }
            if self.workspace.object_name(object).is_none()
                && let Some(name) = persistence_name(window)
                && let Err(error) = self.workspace.name_object(object, name)
            {
                eprintln!("cannot apply X11 window overrides: {error}");
            }
        }
        self.mark_dirty();
        Some(object)
    }

    fn update_x11_attributes(&mut self, object: ObjectId, window: &X11Surface) {
        let title = window.title();
        let app_id = app_id_for(window);
        let mut changed = false;
        {
            let inspector = self.workspace.shell.inspector_mut();
            if !title.is_empty()
                && inspector.get(object, "title").ok().as_ref() != Some(&json_value(&title))
            {
                let _ = inspector.set(object, "title", json_value(&title));
                changed = true;
            }
            if let Some(app_id) = &app_id
                && inspector.get(object, "app_id").ok().as_ref() != Some(&json_value(app_id))
            {
                let _ = inspector.set(object, "app_id", json_value(app_id));
                changed = true;
            }
        }
        if changed && let Err(error) = self.workspace.refresh_styles() {
            eprintln!("cannot refresh X11 window attributes: {error}");
        }
    }

    fn remove_x11_object(&mut self, window: &X11Surface) -> Option<ObjectId> {
        let key = window.window_id();
        let object = self.xwayland.remove_window(key);
        let wl_surfaces: Vec<WlSurface> = self
            .windows
            .iter()
            .filter(|(_, candidate)| Some(**candidate) == object)
            .map(|(surface, _)| surface.clone())
            .collect();
        for surface in wl_surfaces {
            self.windows.remove(&surface);
        }
        self.clear_x11_focus(window);
        if let Some(object) = object {
            self.configured_windows.remove(&object);
            let _ = self.workspace.tree.remove(object);
        }
        self.mark_dirty();
        object
    }

    fn clear_x11_focus(&mut self, window: &X11Surface) {
        if self
            .current_focus_target()
            .is_some_and(|target| target.is_x11_window(window.window_id()))
        {
            self.set_keyboard_focus(None, Serial::from(0));
        }
    }

    fn focus_serial(&self) -> Serial {
        // X11 focus has no Wayland serial; the tree never validates this value.
        Serial::from(0)
    }
}

/// `serde_json::Value` helper kept local to avoid importing `json!` everywhere.
fn json_value(value: &str) -> serde_json::Value {
    serde_json::Value::String(value.to_owned())
}

/// App id shown in the inspector: ICCCM class, falling back to instance.
pub(crate) fn app_id_for(window: &X11Surface) -> Option<String> {
    app_id_from(&window.class(), &window.instance())
}

fn app_id_from(class: &str, instance: &str) -> Option<String> {
    [class, instance]
        .into_iter()
        .map(|value| value.trim().to_owned())
        .find(|value| !value.is_empty())
}

/// Stable persistence name for an X11 window, mirroring `window:<app_id>` for
/// xdg toplevels. Class wins over instance, title is the last resort.
pub(crate) fn persistence_name(window: &X11Surface) -> Option<String> {
    persistence_name_from(&window.class(), &window.instance(), &window.title())
}

fn persistence_name_from(class: &str, instance: &str, title: &str) -> Option<String> {
    let id = [class, instance, title]
        .into_iter()
        .map(str::trim)
        .find(|value| !value.is_empty())?;
    let slug: String = id
        .chars()
        .map(|ch| if ch.is_whitespace() { '-' } else { ch })
        .collect();
    Some(format!("window:{slug}"))
}

/// Initial tree rectangle for a managed X11 window: Lua policy repositions it
/// on `window_open`, but a sane client-provided size avoids resizing content.
pub(crate) fn initial_rect(geometry: Rectangle<i32, Logical>) -> Rect {
    let width = if geometry.size.w > 0 {
        geometry.size.w as f32
    } else {
        800.0
    };
    let height = if geometry.size.h > 0 {
        geometry.size.h as f32
    } else {
        600.0
    };
    Rect::new(100.0, 100.0, width.max(1.0), height.max(1.0))
}

/// Override-redirect windows position themselves; keep their own origin.
pub(crate) fn size_rect(geometry: Rectangle<i32, Logical>) -> Rect {
    Rect::new(
        geometry.loc.x as f32,
        geometry.loc.y as f32,
        (geometry.size.w.max(1)) as f32,
        (geometry.size.h.max(1)) as f32,
    )
}

/// Applies an explicit client size request while the compositor keeps
/// placement (`x`/`y` from the client are deliberately ignored).
pub(crate) fn resize_request_rect(current: Rect, width: Option<u32>, height: Option<u32>) -> Rect {
    Rect::new(
        current.x,
        current.y,
        width.map_or(current.width, |value| value.max(1) as f32),
        height.map_or(current.height, |value| value.max(1) as f32),
    )
}

fn x11_resize_edges_name(edges: smithay::xwayland::xwm::ResizeEdge) -> &'static str {
    use smithay::xwayland::xwm::ResizeEdge;
    match edges {
        ResizeEdge::Top => "top",
        ResizeEdge::Bottom => "bottom",
        ResizeEdge::Left => "left",
        ResizeEdge::TopLeft => "top_left",
        ResizeEdge::BottomLeft => "bottom_left",
        ResizeEdge::Right => "right",
        ResizeEdge::TopRight => "top_right",
        ResizeEdge::BottomRight => "bottom_right",
    }
}

pub(crate) fn rect_from_x11(geometry: Rectangle<i32, Logical>) -> Rect {
    Rect::new(
        geometry.loc.x as f32,
        geometry.loc.y as f32,
        geometry.size.w.max(1) as f32,
        geometry.size.h.max(1) as f32,
    )
}

fn rects_close(left: Rect, right: Rect) -> bool {
    const EPSILON: f32 = 0.5;
    (left.x - right.x).abs() < EPSILON
        && (left.y - right.y).abs() < EPSILON
        && (left.width - right.width).abs() < EPSILON
        && (left.height - right.height).abs() < EPSILON
}

/// Sends the tree geometry to the X11 client.
pub(crate) fn configure_surface(window: &X11Surface, rect: Rect) {
    // Override-redirect windows own their geometry; `X11Surface::configure`
    // rejects a rect for them and `configure_notify` mirrors their state.
    if window.is_override_redirect() {
        return;
    }
    let geometry = Rectangle::new(
        Point::<i32, Logical>::from((rect.x.round() as i32, rect.y.round() as i32)),
        Size::<i32, Logical>::from((
            rect.width.round().max(1.0) as i32,
            rect.height.round().max(1.0) as i32,
        )),
    );
    if let Err(error) = window.configure(geometry) {
        eprintln!("cannot configure X11 window: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::{
        XWaylandState, app_id_from, initial_rect, persistence_name_from, rect_from_x11,
        resize_request_rect, size_rect, x11_resize_edges_name,
    };
    use ouroboroswm_core::{ObjectId, Rect};
    use smithay::utils::{Logical, Point, Rectangle, Size};

    #[test]
    fn class_wins_for_app_id_and_persistence() {
        assert_eq!(app_id_from("XTerm", "xterm"), Some("XTerm".to_owned()));
        assert_eq!(app_id_from("", "xterm"), Some("xterm".to_owned()));
        assert_eq!(app_id_from("  ", "  "), None);
        assert_eq!(
            persistence_name_from("XTerm", "xterm", "user@host: ~"),
            Some("window:XTerm".to_owned())
        );
        assert_eq!(
            persistence_name_from("", "xterm", "user@host: ~"),
            Some("window:xterm".to_owned())
        );
        assert_eq!(
            persistence_name_from("  ", "", "My Window"),
            Some("window:My-Window".to_owned())
        );
        assert_eq!(persistence_name_from("", "", "   "), None);
    }

    #[test]
    fn initial_rect_keeps_client_size_and_normalizes_missing_geometry() {
        let geometry =
            Rectangle::<i32, Logical>::new(Point::from((40, 60)), Size::from((640, 480)));
        assert_eq!(
            initial_rect(geometry),
            Rect::new(100.0, 100.0, 640.0, 480.0)
        );

        let empty = Rectangle::<i32, Logical>::new(Point::from((0, 0)), Size::from((0, 0)));
        assert_eq!(initial_rect(empty), Rect::new(100.0, 100.0, 800.0, 600.0));
    }

    #[test]
    fn override_redirect_rect_keeps_client_origin() {
        let geometry =
            Rectangle::<i32, Logical>::new(Point::from((12, 34)), Size::from((300, 200)));
        assert_eq!(size_rect(geometry), Rect::new(12.0, 34.0, 300.0, 200.0));
        assert_eq!(rect_from_x11(geometry), Rect::new(12.0, 34.0, 300.0, 200.0));
    }

    #[test]
    fn configure_request_honors_explicit_size_only() {
        let current = Rect::new(10.0, 20.0, 800.0, 600.0);
        assert_eq!(
            resize_request_rect(current, Some(1024), Some(768)),
            Rect::new(10.0, 20.0, 1024.0, 768.0)
        );
        assert_eq!(
            resize_request_rect(current, None, Some(500)),
            Rect::new(10.0, 20.0, 800.0, 500.0)
        );
        // Zero-sized requests must not produce an invisible object.
        assert_eq!(
            resize_request_rect(current, Some(0), Some(0)),
            Rect::new(10.0, 20.0, 1.0, 1.0)
        );
    }

    #[test]
    fn xwayland_bookkeeping_tracks_map_and_destroy_transitions() {
        let mut state = XWaylandState::default();
        let object = ObjectId::from_raw(7);
        let window = 0x1400003;
        assert!(state.object_for_window(window).is_none());
        assert!(state.window_for_object(object).is_none());

        state.bind_object(window, object);
        assert_eq!(state.object_for_window(window), Some(object));
        assert_eq!(state.window_for_object(object), Some(window));
        assert!(state.object_windows().any(|(id, _)| id == object));

        assert_eq!(state.remove_window(window), Some(object));
        assert!(state.object_for_window(window).is_none());
        assert!(state.window_for_object(object).is_none());
    }

    #[test]
    fn close_routing_resolves_objects_to_x11_windows() {
        let mut state = XWaylandState::default();
        let first_object = ObjectId::from_raw(21);
        let second_object = ObjectId::from_raw(22);
        state.bind_object(101, first_object);
        state.bind_object(102, second_object);

        // `close_window`/`configure_window` route by object ID before falling
        // back to an xdg toplevel lookup.
        assert_eq!(state.window_for_object(first_object), Some(101));
        assert_eq!(state.window_for_object(second_object), Some(102));
        assert_eq!(state.window_for_object(ObjectId::from_raw(99)), None);
    }

    #[test]
    fn disconnect_returns_every_object_for_cleanup() {
        let mut state = XWaylandState::default();
        let first = ObjectId::from_raw(1);
        let second = ObjectId::from_raw(2);
        state.bind_object(11, first);
        state.bind_object(12, second);

        let mut removed = state.clear_windows();
        removed.sort_by_key(|object| object.get());
        assert_eq!(removed, vec![first, second]);
        assert!(!state.object_windows().any(|(_, window)| window == 11));
        state.mark_failed();
        assert!(state.is_failed());
    }

    #[test]
    fn x11_resize_edges_use_the_same_lua_names_as_xdg() {
        use smithay::xwayland::xwm::ResizeEdge;
        assert_eq!(x11_resize_edges_name(ResizeEdge::Top), "top");
        assert_eq!(x11_resize_edges_name(ResizeEdge::Bottom), "bottom");
        assert_eq!(x11_resize_edges_name(ResizeEdge::Left), "left");
        assert_eq!(x11_resize_edges_name(ResizeEdge::Right), "right");
        assert_eq!(x11_resize_edges_name(ResizeEdge::TopLeft), "top_left");
        assert_eq!(x11_resize_edges_name(ResizeEdge::TopRight), "top_right");
        assert_eq!(x11_resize_edges_name(ResizeEdge::BottomLeft), "bottom_left");
        assert_eq!(
            x11_resize_edges_name(ResizeEdge::BottomRight),
            "bottom_right"
        );
    }
}
