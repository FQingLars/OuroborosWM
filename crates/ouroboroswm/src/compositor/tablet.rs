//! Graphic tablet (`zwp_tablet_v2`) tool input.
//!
//! The DRM libinput pump translates tablet tool events into compositor-space
//! positions; this module only maps them to the surface under the tool and
//! forwards them through Smithay's tablet seat. Focus, keyboard-follow and
//! window policy stay Lua-driven exactly like pointer/touch input.
//!
//! Tablet pads are not wired here: Smithay's tablet manager implements
//! `zwp_tablet_seat_v2`, `zwp_tablet_v2` and `zwp_tablet_tool_v2` but has no
//! `zwp_tablet_pad_v2` state, so pad buttons/rings/strips have no protocol path
//! to a client. libinput exposes them, but translating them into a private
//! compositor-only channel would fake support clients cannot observe.

use super::*;
use smithay::backend::input::{ProximityState, TabletToolDescriptor, TabletToolTipState};
use smithay::input::tablet::tool::{
    AxisFrame, ButtonEvent, DownEvent, MotionEvent, ProximityInEvent, ProximityOutEvent,
    TabletToolHandle, TabletToolTarget, UpEvent,
};
use smithay::input::tablet::{
    Tablet, TabletDescriptor, TabletSeat, TabletSeatHandler, TabletSeatTrait,
};

use super::input::press_should_set_keyboard_focus;

impl Protocol {
    fn tablet_seat(&self) -> TabletSeat<State> {
        self.state.seat.tablet_seat()
    }

    /// Returns the seat tablet, creating the `zwp_tablet_v2` object lazily when
    /// the same libinput device was not observed as `DeviceAdded`.
    fn ensure_tablet(&mut self, descriptor: &TabletDescriptor) -> Tablet {
        let tablet_seat = self.tablet_seat();
        if let Some(tablet) = tablet_seat.get_tablet(descriptor) {
            return tablet;
        }
        let display = self.state.display_handle.clone();
        tablet_seat.add_wp_tablet(&display, descriptor)
    }

    /// Returns the tool handle for a libinput tool, registering it on first use.
    fn ensure_tablet_tool(&mut self, descriptor: &TabletToolDescriptor) -> TabletToolHandle<State> {
        let tablet_seat = self.tablet_seat();
        if let Some(tool) = tablet_seat.get_tool(descriptor) {
            return tool;
        }
        let display = self.state.display_handle.clone();
        tablet_seat.add_wp_tool(&mut self.state, &display, descriptor)
    }

    /// Surface under the tool plus the surface origin Smithay expects in the
    /// tool focus tuple.
    fn tablet_focus(&self, x: f64, y: f64) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.state
            .tablet_target_at(x, y)
            .map(|(_, target, origin)| (target, origin))
    }

    /// Advertises a libinput tablet device to `zwp_tablet_seat_v2` clients.
    pub(crate) fn tablet_device_added(&mut self, tablet: TabletDescriptor) {
        let _ = self.ensure_tablet(&tablet);
    }

    /// Removes a tablet that disappeared from the seat. Tools stay registered:
    /// their removal policy is compositor-specific and a pen may be reused on
    /// another tablet.
    pub(crate) fn tablet_device_removed(&mut self, tablet: TabletDescriptor) {
        let seat = self.state.seat.clone();
        seat.tablet_seat().remove_tablet(&tablet);
    }

    /// Handles a tool entering or leaving proximity.
    ///
    /// Proximity in maps the tool to the topmost surface and passes the surface
    /// origin, matching touch. Proximity out resets the tool through Smithay so
    /// held buttons and the tip are released before `proximity_out`.
    pub(crate) fn tablet_proximity(
        &mut self,
        tablet: TabletDescriptor,
        tool: TabletToolDescriptor,
        state: ProximityState,
        x: f64,
        y: f64,
        axes: AxisFrame,
    ) {
        self.mark_dirty();
        self.state.cursor = (x, y);
        let time = InputTime::now();
        match state {
            ProximityState::In => {
                let focus = self.tablet_focus(x, y);
                let tablet = self.ensure_tablet(&tablet);
                let tool = self.ensure_tablet_tool(&tool);
                let serial = self.next_serial();
                tool.proximity_in(
                    &mut self.state,
                    focus,
                    tablet,
                    &ProximityInEvent {
                        location: Point::<f64, Logical>::from((x, y)),
                        axis: Some(axes),
                        serial,
                        time,
                    },
                );
            }
            ProximityState::Out => {
                let seat = self.state.seat.clone();
                let Some(tool) = seat.tablet_seat().get_tool(&tool) else {
                    return;
                };
                let serial = self.next_serial();
                tool.proximity_out(&mut self.state, &ProximityOutEvent { serial, time });
            }
        }
    }

    /// Forwards a tool motion/axis frame. The tool focus follows the same
    /// hit-test as touch, without touching keyboard focus or window policy.
    pub(crate) fn tablet_axis(
        &mut self,
        tool: TabletToolDescriptor,
        x: f64,
        y: f64,
        axes: AxisFrame,
    ) {
        self.mark_dirty();
        self.state.cursor = (x, y);
        let seat = self.state.seat.clone();
        let Some(tool) = seat.tablet_seat().get_tool(&tool) else {
            return;
        };
        let focus = self.tablet_focus(x, y);
        let serial = self.next_serial();
        let time = InputTime::now();
        tool.axis(&mut self.state, axes);
        tool.motion(
            &mut self.state,
            focus,
            &MotionEvent {
                location: Point::<f64, Logical>::from((x, y)),
                serial,
                time,
            },
        );
    }

    /// Forwards a tip contact. A tip down mirrors touch: keyboard focus moves
    /// only when the tree already focused that object, never as new policy.
    pub(crate) fn tablet_tip(
        &mut self,
        tool: TabletToolDescriptor,
        state: TabletToolTipState,
        x: f64,
        y: f64,
    ) {
        self.mark_dirty();
        self.state.cursor = (x, y);
        let seat = self.state.seat.clone();
        let Some(tool) = seat.tablet_seat().get_tool(&tool) else {
            return;
        };
        let focus = self.tablet_focus(x, y);
        let time = InputTime::now();
        let motion_serial = self.next_serial();
        // libinput normally emits motion before the tip event; repeating the
        // last position keeps the focus tuple current for clients that only
        // receive the tip.
        tool.motion(
            &mut self.state,
            focus,
            &MotionEvent {
                location: Point::<f64, Logical>::from((x, y)),
                serial: motion_serial,
                time,
            },
        );
        let serial = self.next_serial();
        match state {
            TabletToolTipState::Down => {
                let target = self
                    .state
                    .tablet_target_at(x, y)
                    .filter(|(object, _, _)| press_should_set_keyboard_focus(&self.state, *object))
                    .map(|(_, target, _)| target);
                if let Some(target) = target {
                    self.state.set_keyboard_focus(Some(target), serial);
                }
                tool.down(&mut self.state, &DownEvent { serial, time });
            }
            TabletToolTipState::Up => {
                tool.up(&mut self.state, &UpEvent { serial, time });
            }
        }
    }

    /// Forwards a physical button on the tool (not a tablet-pad button).
    pub(crate) fn tablet_button(&mut self, tool: TabletToolDescriptor, button: u32, pressed: bool) {
        self.mark_dirty();
        let seat = self.state.seat.clone();
        let Some(tool) = seat.tablet_seat().get_tool(&tool) else {
            return;
        };
        let serial = self.next_serial();
        tool.button(
            &mut self.state,
            &ButtonEvent {
                serial,
                button,
                state: if pressed {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                },
                time: InputTime::now(),
            },
        );
    }

    /// Ends the tool frame opened by the preceding libinput event.
    pub(crate) fn tablet_frame(&mut self, tool: &TabletToolDescriptor) {
        let seat = self.state.seat.clone();
        let Some(tool) = seat.tablet_seat().get_tool(tool) else {
            return;
        };
        tool.frame(&mut self.state, InputTime::now());
    }
}

impl TabletSeatHandler for State {
    type ToolFocus = FocusTarget;

    fn tablet_tool_image(&mut self, _tool: &TabletToolDescriptor, _image: CursorImageStatus) {}
}

/// Tablet tools address a Wayland surface. X11 windows have no tablet protocol
/// path (XWayland does not translate `zwp_tablet_tool_v2`), so they simply do
/// not receive tool events; focus returns to a Wayland surface on the next
/// motion.
impl TabletToolTarget<State> for FocusTarget {
    fn proximity_in(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        tool_descriptor: &TabletToolDescriptor,
        tablet: &Tablet,
        serial: Serial,
    ) {
        if let Self::Wayland(surface) = self {
            TabletToolTarget::proximity_in(surface, seat, data, tool_descriptor, tablet, serial);
        }
    }

    fn proximity_out(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        tool_descriptor: &TabletToolDescriptor,
    ) {
        if let Self::Wayland(surface) = self {
            TabletToolTarget::proximity_out(surface, seat, data, tool_descriptor);
        }
    }

    fn down(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        tool_descriptor: &TabletToolDescriptor,
        event: &DownEvent,
    ) {
        if let Self::Wayland(surface) = self {
            TabletToolTarget::down(surface, seat, data, tool_descriptor, event);
        }
    }

    fn up(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        tool_descriptor: &TabletToolDescriptor,
        event: &UpEvent,
    ) {
        if let Self::Wayland(surface) = self {
            TabletToolTarget::up(surface, seat, data, tool_descriptor, event);
        }
    }

    fn motion(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        tool_descriptor: &TabletToolDescriptor,
        event: &MotionEvent,
    ) {
        if let Self::Wayland(surface) = self {
            TabletToolTarget::motion(surface, seat, data, tool_descriptor, event);
        }
    }

    fn axis(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        tool_descriptor: &TabletToolDescriptor,
        frame: AxisFrame,
    ) {
        if let Self::Wayland(surface) = self {
            TabletToolTarget::axis(surface, seat, data, tool_descriptor, frame);
        }
    }

    fn button(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        tool_descriptor: &TabletToolDescriptor,
        event: &ButtonEvent,
    ) {
        if let Self::Wayland(surface) = self {
            TabletToolTarget::button(surface, seat, data, tool_descriptor, event);
        }
    }

    fn frame(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        tool_descriptor: &TabletToolDescriptor,
        time: InputTime,
    ) {
        if let Self::Wayland(surface) = self {
            TabletToolTarget::frame(surface, seat, data, tool_descriptor, time);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::input::{TabletToolCapabilities, TabletToolType};
    use smithay::input::tablet::TabletDescriptor;

    fn test_protocol() -> Protocol {
        let desktop = crate::workspace::DesktopConfig {
            name: "test".to_owned(),
            width: 320.0,
            height: 240.0,
            panel_height: 24.0,
            background: "#000000".to_owned(),
            panel_background: "#111111".to_owned(),
            panel_foreground: "#ffffff".to_owned(),
            focus_border: "#89b4fa".to_owned(),
            focus_width: 2.0,
            scale: 1.0,
            output_scales: std::collections::BTreeMap::new(),
            wallpaper: None,
        };
        Protocol::new(&desktop, false).unwrap()
    }

    fn tool() -> TabletToolDescriptor {
        TabletToolDescriptor {
            tool_type: TabletToolType::Pen,
            hardware_serial: 42,
            hardware_id_wacom: 7,
            capabilities: TabletToolCapabilities::PRESSURE | TabletToolCapabilities::TILT,
        }
    }

    fn device() -> TabletDescriptor {
        TabletDescriptor {
            name: "test tablet".to_owned(),
            usb_id: Some((0x056a, 0x0374)),
            syspath: None,
        }
    }

    #[test]
    fn tablet_axis_without_a_registered_tool_is_ignored() {
        let mut protocol = test_protocol();
        protocol.tablet_axis(tool(), 12.0, 34.0, AxisFrame::new());
        assert_eq!(protocol.state.cursor, (12.0, 34.0));
        assert!(
            protocol.tablet_seat().get_tool(&tool()).is_none(),
            "axis events never create a tool on their own"
        );
    }

    #[test]
    fn tablet_devices_register_and_unregister_on_the_seat() {
        let mut protocol = test_protocol();
        let tablet = device();
        protocol.tablet_device_added(tablet.clone());
        assert!(protocol.tablet_seat().get_tablet(&tablet).is_some());
        protocol.tablet_device_removed(tablet.clone());
        assert!(protocol.tablet_seat().get_tablet(&tablet).is_none());
    }

    #[test]
    fn proximity_in_tracks_tool_location_and_proximity_out_clears_it() {
        let mut protocol = test_protocol();
        let tool_descriptor = tool();
        protocol.tablet_proximity(
            device(),
            tool_descriptor.clone(),
            ProximityState::In,
            40.0,
            30.0,
            AxisFrame::new(),
        );
        let handle = protocol
            .tablet_seat()
            .get_tool(&tool_descriptor)
            .expect("proximity in registers the tool");
        assert_eq!(
            handle.current_location(),
            Some(Point::<f64, Logical>::from((40.0, 30.0)))
        );

        protocol.tablet_proximity(
            device(),
            tool_descriptor.clone(),
            ProximityState::Out,
            0.0,
            0.0,
            AxisFrame::new(),
        );
        protocol.tablet_frame(&tool_descriptor);
        assert_eq!(handle.current_location(), None);
    }
}
