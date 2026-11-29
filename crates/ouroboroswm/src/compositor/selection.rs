use super::*;

use smithay::input::dnd::{DnDGrab, GrabType, Source};
use smithay::input::pointer::{Focus, GrabStartData};
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{
    DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler, set_data_device_focus,
};
use smithay::wayland::selection::ext_data_control::{
    DataControlHandler as ExtDataControlHandler, DataControlState as ExtDataControlState,
};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
};
use smithay::wayland::selection::wlr_data_control::{
    DataControlHandler as WlrDataControlHandler, DataControlState as WlrDataControlState,
};

impl SelectionHandler for State {
    type SelectionUserData = ();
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
        if type_ != GrabType::Pointer {
            // Touch input is not wired into the compositor yet. Cancel instead
            // of starting a pointer grab for a touch drag.
            source.cancel();
            return;
        }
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
        let grab = DnDGrab::new_pointer(&self.display_handle, start_data, source, seat.clone());
        pointer.set_grab(self, grab, serial, Focus::Keep);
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
