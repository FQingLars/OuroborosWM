use super::*;

use std::os::fd::OwnedFd;

use smithay::input::dnd::{DnDGrab, GrabType, Source};
use smithay::input::pointer::{Focus, GrabStartData};
use smithay::input::touch::GrabStartData as TouchGrabStartData;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::selection::data_device::{
    DataDeviceHandler, DataDeviceState, SelectionRequestError as DataSelectionRequestError,
    WaylandDndGrabHandler, clear_data_device_selection, request_data_device_client_selection,
    set_data_device_focus, set_data_device_selection,
};
use smithay::wayland::selection::ext_data_control::{
    DataControlHandler as ExtDataControlHandler, DataControlState as ExtDataControlState,
};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState,
    SelectionRequestError as PrimarySelectionRequestError, clear_primary_selection,
    request_primary_client_selection, set_primary_focus, set_primary_selection,
};
use smithay::wayland::selection::wlr_data_control::{
    DataControlHandler as WlrDataControlHandler, DataControlState as WlrDataControlState,
};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};

use crate::xwayland::pick_source_mime;

impl SelectionHandler for State {
    type SelectionUserData = ();

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        let mime_types = source.map(|source| source.mime_types());
        self.wayland_selection_changed(ty, mime_types);
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        _user_data: &Self::SelectionUserData,
    ) {
        // Only compositor-provided selections reach this callback, and in this
        // compositor those are exactly the ones bridged from an X11 owner.
        self.read_x11_selection(ty, mime_type, fd);
    }
}

impl DataDeviceHandler for State {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data_device_state
    }
}

impl PrimarySelectionHandler for State {
    fn primary_selection_state(&mut self) -> &mut PrimarySelectionState {
        &mut self.primary_selection_state
    }
}

impl WlrDataControlHandler for State {
    fn data_control_state(&mut self) -> &mut WlrDataControlState {
        &mut self.wlr_data_control
    }
}

impl ExtDataControlHandler for State {
    fn data_control_state(&mut self) -> &mut ExtDataControlState {
        &mut self.ext_data_control
    }
}

impl WaylandDndGrabHandler for State {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: GrabType,
    ) {
        self.dnd_from_touch = matches!(type_, GrabType::Touch);
        self.touch_dnd_pos = None;
        match type_ {
            GrabType::Pointer => {
                let Some(pointer) = seat.get_pointer() else {
                    source.cancel();
                    return;
                };
                let location = pointer.current_location();
                let focus = pointer.current_focus().map(|focus| (focus, location));
                let start_data = GrabStartData {
                    focus,
                    button: 0x110,
                    location,
                };
                let grab =
                    DnDGrab::new_pointer(&self.display_handle, start_data, source, seat.clone());
                pointer.set_grab(self, grab, serial, Focus::Keep);
            }
            GrabType::Touch => {
                // A touch drag starts from the touch point that is still down.
                // Smithay exposes the grab's start data (first contact of the
                // gesture) rather than every point's latest down; for a
                // one-finger drag that is the same point.
                let Some(touch) = seat.get_touch() else {
                    source.cancel();
                    return;
                };
                let Some(start) = touch.grab_start_data() else {
                    source.cancel();
                    return;
                };
                let start_data = TouchGrabStartData {
                    focus: start.focus,
                    slot: start.slot,
                    location: start.location,
                };
                let grab =
                    DnDGrab::new_touch(&self.display_handle, start_data, source, seat.clone());
                touch.set_grab(self, grab, serial);
                self.touch_dnd_pos = Some((start.location.x, start.location.y));
            }
        }
        self.dnd_icon = icon;
        self.dnd_icon_frame = None;
        self.mark_dirty();
    }
}

/// Captures the drag icon's shm buffer before Smithay consumes it.
pub(super) fn capture_dnd_icon(state: &mut State, surface: &WlSurface) {
    if state.dnd_icon.as_ref() != Some(surface) {
        return;
    }
    if let Some(frame) = take_shm_frame(surface) {
        state.dnd_icon_frame = Some(frame);
        state.mark_dirty();
    }
}

/// Points clipboard and primary-selection focus at the client that owns the
/// keyboard focus. X11 targets have no Wayland client, so both focuses clear.
pub(super) fn sync_selection_focus(state: &mut State, surface: Option<&WlSurface>) {
    let client = surface.and_then(|surface| surface.client());
    set_data_device_focus(&state.display_handle, &state.seat, client.clone());
    set_primary_focus(&state.display_handle, &state.seat, client);
}

impl State {
    /// Mirrors a Wayland client's selection into the X11 selection owner.
    fn wayland_selection_changed(
        &mut self,
        target: SelectionTarget,
        mime_types: Option<Vec<String>>,
    ) {
        let mime_types = self
            .xwayland
            .selection_mut()
            .set_wayland_source(target, mime_types);
        let mime_types = (!mime_types.is_empty()).then_some(mime_types);
        self.update_x11_selection_owner(target, mime_types);
    }

    fn update_x11_selection_owner(
        &mut self,
        target: SelectionTarget,
        mime_types: Option<Vec<String>>,
    ) {
        let Some(wm) = self.xwayland.wm_mut() else {
            // XWayland is not ready yet; `sync_selection_to_xwm` replays the
            // current selection once it is.
            return;
        };
        if let Err(error) = wm.new_selection(target, mime_types) {
            eprintln!("cannot update the X11 {target:?} selection owner: {error}");
        }
    }

    /// Re-announces the current Wayland selections after XWayland became ready.
    pub(crate) fn sync_selection_to_xwm(&mut self) {
        for target in [SelectionTarget::Clipboard, SelectionTarget::Primary] {
            let mime_types = self.xwayland.selection().wayland_x11_mime_types(target);
            self.update_x11_selection_owner(target, mime_types);
        }
    }

    /// An X11 client became the selection owner: expose its text targets to
    /// Wayland clients. A non-text selection clears the Wayland peer instead of
    /// advertising data that cannot be bridged.
    pub(crate) fn x11_selection_changed(
        &mut self,
        target: SelectionTarget,
        mime_types: Vec<String>,
    ) {
        let advertised = self
            .xwayland
            .selection_mut()
            .set_x11_source(target, &mime_types);
        if advertised.is_empty() {
            let dh = self.display_handle.clone();
            clear_wayland_selection(&dh, &self.seat, target);
            return;
        }
        let dh = self.display_handle.clone();
        match target {
            SelectionTarget::Clipboard => {
                set_data_device_selection(&dh, &self.seat, advertised, ());
            }
            SelectionTarget::Primary => {
                set_primary_selection(&dh, &self.seat, advertised, ());
            }
        }
    }

    /// The X11 owner went away; clear the mirrored Wayland selection.
    pub(crate) fn x11_selection_cleared(&mut self, target: SelectionTarget) {
        self.xwayland.selection_mut().clear_x11_source(target);
        let dh = self.display_handle.clone();
        clear_wayland_selection(&dh, &self.seat, target);
    }

    /// Whether an X11 selection request can be answered from a Wayland source.
    pub(crate) fn can_serve_wayland_selection(&self, target: SelectionTarget) -> bool {
        self.xwayland.selection().has_wayland_source(target)
    }

    /// X11 is reading the Wayland-owned selection; hand the fd to the source.
    pub(crate) fn serve_wayland_selection(
        &mut self,
        target: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        let Some(offered) = self.xwayland.selection().wayland_mime_types(target) else {
            eprintln!("X11 requested a {target:?} selection with no Wayland owner");
            return;
        };
        let Some(source_mime) = pick_source_mime(&mime_type, offered) else {
            eprintln!("X11 requested unsupported {target:?} text target {mime_type:?}");
            return;
        };
        match target {
            SelectionTarget::Clipboard => {
                match request_data_device_client_selection(&self.seat, source_mime, fd) {
                    Ok(()) => {}
                    Err(DataSelectionRequestError::NoSelection) => {
                        self.clear_lost_wayland_selection(target);
                    }
                    Err(error) => {
                        eprintln!("cannot read the Wayland {target:?} selection: {error}");
                    }
                }
            }
            SelectionTarget::Primary => {
                match request_primary_client_selection(&self.seat, source_mime, fd) {
                    Ok(()) => {}
                    Err(PrimarySelectionRequestError::NoSelection) => {
                        self.clear_lost_wayland_selection(target);
                    }
                    Err(error) => {
                        eprintln!("cannot read the Wayland {target:?} selection: {error}");
                    }
                }
            }
        }
    }

    /// The Wayland source vanished without an explicit clear: Smithay drops the
    /// seat selection but does not call `SelectionHandler::new_selection`, so
    /// release the X11 proxy ownership on the next actual read.
    fn clear_lost_wayland_selection(&mut self, target: SelectionTarget) {
        eprintln!("Wayland {target:?} selection owner disappeared; clearing the X11 owner");
        self.xwayland
            .selection_mut()
            .set_wayland_source(target, None);
        if let Some(wm) = self.xwayland.wm_mut()
            && let Err(error) = wm.new_selection(target, None)
        {
            eprintln!("cannot clear the X11 {target:?} selection owner: {error}");
        }
    }

    /// A Wayland client is reading the X11-owned selection; `X11Wm` pumps the
    /// X11 property into `fd` from its own calloop without blocking here.
    pub(crate) fn read_x11_selection(
        &mut self,
        target: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        let Some(offered) = self.xwayland.selection().x11_owner_mime_types(target) else {
            eprintln!("Wayland requested a {target:?} selection that is not bridged from X11");
            return;
        };
        // A Wayland client may pick a standard alias the X11 owner did not
        // name; request the closest text target it did offer.
        let Some(x11_mime) = pick_source_mime(&mime_type, offered) else {
            eprintln!("Wayland requested unsupported {target:?} text target {mime_type:?}");
            return;
        };
        let Some(wm) = self.xwayland.wm_mut() else {
            return;
        };
        if let Err(error) = wm.send_selection(target, x11_mime, fd) {
            eprintln!("cannot read the X11 {target:?} selection: {error}");
        }
    }

    /// XWayland is gone: drop every selection it owned without touching a
    /// Wayland client's own selection.
    pub(crate) fn clear_x11_selections(&mut self) {
        let [clipboard, primary] = self.xwayland.selection_mut().clear_x11_ownership();
        let dh = self.display_handle.clone();
        if clipboard {
            clear_wayland_selection(&dh, &self.seat, SelectionTarget::Clipboard);
        }
        if primary {
            clear_wayland_selection(&dh, &self.seat, SelectionTarget::Primary);
        }
    }
}

fn clear_wayland_selection(dh: &DisplayHandle, seat: &Seat<State>, target: SelectionTarget) {
    match target {
        SelectionTarget::Clipboard => clear_data_device_selection(dh, seat),
        SelectionTarget::Primary => clear_primary_selection(dh, seat),
    }
}
