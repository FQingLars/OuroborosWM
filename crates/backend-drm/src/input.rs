//! libinput event pump for a direct DRM session.
//!
//! The pump translates libinput's evdev events into the small vocabulary the
//! compositor already exposes (`key`, `pointer_motion`, `pointer_button`,
//! `pointer_axis`). It never makes focus or grab decisions itself.

use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::io::OwnedFd;
use std::path::Path;

use input::event::EventTrait;
use input::event::device::DeviceEvent;
use input::event::gesture::{
    GestureEndEvent, GestureEvent, GestureEventCoordinates, GestureEventTrait, GestureHoldEvent,
    GesturePinchEvent, GesturePinchEventTrait, GestureSwipeEvent,
};
use input::event::keyboard::{KeyState, KeyboardEvent, KeyboardEventTrait};
use input::event::pointer::{Axis, ButtonState, PointerEvent, PointerScrollEvent};
use input::event::tablet_tool::{
    TabletToolEvent, TabletToolEventTrait, TabletToolType as LibinputToolType,
};
use input::event::touch::{TouchEvent, TouchEventPosition, TouchEventSlot};
use input::{Device, DeviceCapability, Libinput, LibinputInterface};
use rustix::fs::OFlags;
use smithay::backend::input::{
    ProximityState as SmithayProximityState, TabletToolCapabilities, TabletToolDescriptor,
    TabletToolTipState, TabletToolType,
};
use smithay::input::tablet::TabletDescriptor;
use smithay::input::tablet::tool::AxisFrame;

use crate::error::Error;
use crate::session::SessionBackend;

/// Which libinput gesture produced an [`InputEvent::Gesture`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GestureKind {
    Swipe,
    Pinch,
    Hold,
}

/// One phase of a libinput gesture sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GesturePhase {
    Begin,
    Update,
    End,
}

/// One translated input event in compositor coordinates/evdev codes.
#[derive(Clone, Debug)]
pub enum InputEvent {
    /// Keyboard key. `keycode` is the raw Linux evdev code; `Protocol::key`
    /// applies Smithay's XKB offset.
    Key { keycode: u32, pressed: bool },
    /// Relative pointer motion in logical pixels.
    Motion { dx: f64, dy: f64 },
    /// Absolute pointer position in desktop logical coordinates.
    MotionAbsolute { x: f64, y: f64 },
    /// Linux `BTN_*` code.
    Button { code: u32, pressed: bool },
    /// Scroll values as reported by libinput.
    Axis { horizontal: f64, vertical: f64 },
    /// Touch contact placed at desktop logical coordinates. `slot` is the
    /// libinput slot id, or `-1` for single-touch devices.
    TouchDown { slot: i32, x: f64, y: f64 },
    /// Existing touch contact moved to desktop logical coordinates.
    TouchMotion { slot: i32, x: f64, y: f64 },
    /// Touch contact lifted. `slot` is the libinput slot id, or `-1`.
    TouchUp { slot: i32 },
    /// libinput cancelled the active touch stream (e.g. palm rejection).
    TouchCancel,
    /// End of one libinput touch event batch.
    TouchFrame,
    /// A touchpad gesture (swipe, pinch or hold) from libinput.
    ///
    /// Only `Update` events carry `dx`/`dy`; pinch updates additionally carry
    /// `scale`/`rotation`. `cancelled` is meaningful on `End` only. The
    /// compositor decides whether Lua or the focused client receives the
    /// sequence.
    Gesture {
        kind: GestureKind,
        phase: GesturePhase,
        fingers: u32,
        dx: f64,
        dy: f64,
        scale: f64,
        rotation: f64,
        cancelled: bool,
        time_usec: u64,
    },
    /// A tablet capable of generating tool events was added to the seat.
    TabletDeviceAdded(TabletDescriptor),
    /// A tablet device was removed from the seat.
    TabletDeviceRemoved(TabletDescriptor),
    /// A tool entered or left tablet proximity. `x`/`y` are desktop logical
    /// coordinates, `axes` carries the initial axis snapshot libinput reports
    /// with the proximity event.
    TabletProximity {
        tablet: TabletDescriptor,
        tool: TabletToolDescriptor,
        state: SmithayProximityState,
        x: f64,
        y: f64,
        axes: AxisFrame,
    },
    /// A tool moved above the tablet. libinput includes the current transformed
    /// position with every axis event.
    TabletAxis {
        tool: TabletToolDescriptor,
        x: f64,
        y: f64,
        axes: AxisFrame,
    },
    /// The tool tip touched or left the tablet surface.
    TabletTip {
        tool: TabletToolDescriptor,
        state: TabletToolTipState,
        x: f64,
        y: f64,
    },
    /// A button on the physical tool changed state.
    TabletButton {
        tool: TabletToolDescriptor,
        button: u32,
        pressed: bool,
    },
    /// Ends one tablet tool frame for the given tool. libinput has no explicit
    /// frame event, so the pump emits this after every tool event.
    TabletFrame(TabletToolDescriptor),
}

/// A libinput context backed by udev and direct `open(2)` calls.
#[derive(Debug)]
pub struct LibinputPump {
    context: Libinput,
}

impl AsFd for LibinputPump {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.context.as_fd()
    }
}

impl LibinputPump {
    /// Creates a libinput context and assigns it to `seat`, opening devices
    /// directly.
    pub fn new(seat: &str) -> Result<Self, Error> {
        Self::new_with_session(seat, SessionBackend::direct())
    }

    /// Creates a libinput context whose device opens go through `session`.
    /// The same session must also own the DRM card so seatd sees one client.
    pub fn new_with_session(seat: &str, session: SessionBackend) -> Result<Self, Error> {
        let mut context = Libinput::new_with_udev(SessionInterface { session });
        context
            .udev_assign_seat(seat)
            .map_err(|()| Error::InputSeat {
                seat: seat.to_owned(),
            })?;
        Ok(Self { context })
    }

    /// Reads all pending events. `width`/`height` are the current desktop
    /// dimensions used to map absolute devices into scene coordinates.
    pub fn dispatch(&mut self, width: u32, height: u32) -> Result<Vec<InputEvent>, Error> {
        self.context.dispatch().map_err(Error::InputDispatch)?;
        let mut events = Vec::new();
        for event in &mut self.context {
            match event {
                input::Event::Keyboard(KeyboardEvent::Key(key)) => {
                    // libinput reports raw Linux evdev codes; Smithay's
                    // `Keycode` adds the XKB offset itself in `Protocol::key`.
                    let keycode = key.key();
                    events.push(InputEvent::Key {
                        keycode,
                        pressed: key.key_state() == KeyState::Pressed,
                    });
                }
                input::Event::Pointer(pointer) => match pointer {
                    PointerEvent::Motion(motion) => events.push(InputEvent::Motion {
                        dx: motion.dx(),
                        dy: motion.dy(),
                    }),
                    PointerEvent::MotionAbsolute(motion) => {
                        events.push(InputEvent::MotionAbsolute {
                            x: motion.absolute_x_transformed(width),
                            y: motion.absolute_y_transformed(height),
                        });
                    }
                    PointerEvent::Button(button) => events.push(InputEvent::Button {
                        code: button.button(),
                        pressed: button.button_state() == ButtonState::Pressed,
                    }),
                    PointerEvent::ScrollWheel(scroll) => {
                        events.push(scroll_event(&scroll));
                    }
                    PointerEvent::ScrollFinger(scroll) => {
                        events.push(scroll_event(&scroll));
                    }
                    PointerEvent::ScrollContinuous(scroll) => {
                        events.push(scroll_event(&scroll));
                    }
                    _ => {}
                },
                input::Event::Touch(touch) => match touch {
                    TouchEvent::Down(down) => events.push(InputEvent::TouchDown {
                        slot: touch_slot_id(down.slot()),
                        x: down.x_transformed(width),
                        y: down.y_transformed(height),
                    }),
                    TouchEvent::Motion(motion) => events.push(InputEvent::TouchMotion {
                        slot: touch_slot_id(motion.slot()),
                        x: motion.x_transformed(width),
                        y: motion.y_transformed(height),
                    }),
                    TouchEvent::Up(up) => events.push(InputEvent::TouchUp {
                        slot: touch_slot_id(up.slot()),
                    }),
                    TouchEvent::Cancel(_) => events.push(InputEvent::TouchCancel),
                    TouchEvent::Frame(_) => events.push(InputEvent::TouchFrame),
                    _ => {}
                },
                input::Event::Gesture(gesture) => {
                    if let Some(event) = gesture_event(gesture) {
                        events.push(event);
                    }
                }
                input::Event::Device(device) => {
                    let added = matches!(device, DeviceEvent::Added(_));
                    let mut device = device.device();
                    if added
                        && device.has_capability(DeviceCapability::Pointer)
                        && device.config_tap_finger_count() > 0
                    {
                        // libinput disables tap-to-click unless the compositor
                        // opts in. One-finger tap is then BTN_LEFT.
                        if let Err(error) = device.config_tap_set_enabled(true) {
                            eprintln!("cannot enable tap-to-click: {error:?}");
                        }
                        if let Err(error) = device.config_dwt_set_enabled(true) {
                            eprintln!("cannot enable disable-while-typing: {error:?}");
                        }
                    }
                    if device.has_capability(DeviceCapability::TabletTool) {
                        let descriptor = tablet_descriptor(&device);
                        events.push(if added {
                            InputEvent::TabletDeviceAdded(descriptor)
                        } else {
                            InputEvent::TabletDeviceRemoved(descriptor)
                        });
                    }
                }
                input::Event::Tablet(tool_event) => {
                    // libinput reports raw evdev button codes and absolute tool
                    // coordinates in device space; transform them into the same
                    // logical desktop the pointer path already uses.
                    match tool_event {
                        TabletToolEvent::Axis(axis) => {
                            let tool = tablet_tool_descriptor(&axis.tool());
                            events.push(InputEvent::TabletAxis {
                                tool: tool.clone(),
                                x: axis.x_transformed(width),
                                y: axis.y_transformed(height),
                                axes: tablet_axes(&axis),
                            });
                            events.push(InputEvent::TabletFrame(tool));
                        }
                        TabletToolEvent::Proximity(proximity) => {
                            let tool = tablet_tool_descriptor(&proximity.tool());
                            events.push(InputEvent::TabletProximity {
                                tablet: tablet_descriptor(&proximity.device()),
                                tool: tool.clone(),
                                state: match proximity.proximity_state() {
                                    input::event::tablet_tool::ProximityState::In => {
                                        SmithayProximityState::In
                                    }
                                    input::event::tablet_tool::ProximityState::Out => {
                                        SmithayProximityState::Out
                                    }
                                },
                                x: proximity.x_transformed(width),
                                y: proximity.y_transformed(height),
                                axes: tablet_axes(&proximity),
                            });
                            events.push(InputEvent::TabletFrame(tool));
                        }
                        TabletToolEvent::Tip(tip) => {
                            let tool = tablet_tool_descriptor(&tip.tool());
                            events.push(InputEvent::TabletTip {
                                tool: tool.clone(),
                                state: match tip.tip_state() {
                                    input::event::tablet_tool::TipState::Down => {
                                        TabletToolTipState::Down
                                    }
                                    input::event::tablet_tool::TipState::Up => {
                                        TabletToolTipState::Up
                                    }
                                },
                                x: tip.x_transformed(width),
                                y: tip.y_transformed(height),
                            });
                            events.push(InputEvent::TabletFrame(tool));
                        }
                        TabletToolEvent::Button(button) => {
                            let tool = tablet_tool_descriptor(&button.tool());
                            events.push(InputEvent::TabletButton {
                                tool: tool.clone(),
                                button: button.button(),
                                pressed: button.button_state() == ButtonState::Pressed,
                            });
                            events.push(InputEvent::TabletFrame(tool));
                        }
                        // TabletPad events are intentionally not translated yet:
                        // Smithay's tablet manager has no `zwp_tablet_pad_v2`
                        // implementation, so buttons/rings/strips have no
                        // protocol path to a client.
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        Ok(events)
    }

    /// Stops reading devices while the session is inactive.
    pub fn suspend(&mut self) {
        self.context.suspend();
    }

    /// Resumes after the session becomes active again.
    pub fn resume(&mut self) -> Result<(), Error> {
        self.context.resume().map_err(|()| Error::InputResume)
    }
}

/// libinput reports `None` for devices without kernel touch slots; the
/// compositor uses `-1` as the single-touch sentinel.
fn touch_slot_id(slot: Option<u32>) -> i32 {
    slot.and_then(|slot| i32::try_from(slot).ok()).unwrap_or(-1)
}

/// Translates one libinput gesture event into the compositor vocabulary.
///
/// Begin/end events carry no movement; libinput only exposes `dx`/`dy` on the
/// update event, and pinch rotation only on its update. Fingers and the
/// timestamp are available on every phase and copied unchanged.
fn gesture_event(event: GestureEvent) -> Option<InputEvent> {
    let time_usec = event.time_usec();
    let fingers = u32::try_from(event.finger_count()).unwrap_or(0);
    let gesture = |kind, phase, dx, dy, scale, rotation, cancelled| InputEvent::Gesture {
        kind,
        phase,
        fingers,
        dx,
        dy,
        scale,
        rotation,
        cancelled,
        time_usec,
    };
    Some(match event {
        GestureEvent::Swipe(swipe) => match swipe {
            GestureSwipeEvent::Begin(_) => gesture(
                GestureKind::Swipe,
                GesturePhase::Begin,
                0.0,
                0.0,
                1.0,
                0.0,
                false,
            ),
            GestureSwipeEvent::Update(update) => gesture(
                GestureKind::Swipe,
                GesturePhase::Update,
                update.dx(),
                update.dy(),
                1.0,
                0.0,
                false,
            ),
            GestureSwipeEvent::End(end) => gesture(
                GestureKind::Swipe,
                GesturePhase::End,
                0.0,
                0.0,
                1.0,
                0.0,
                end.cancelled(),
            ),
            _ => return None,
        },
        GestureEvent::Pinch(pinch) => match pinch {
            GesturePinchEvent::Begin(_) => gesture(
                GestureKind::Pinch,
                GesturePhase::Begin,
                0.0,
                0.0,
                1.0,
                0.0,
                false,
            ),
            GesturePinchEvent::Update(update) => gesture(
                GestureKind::Pinch,
                GesturePhase::Update,
                update.dx(),
                update.dy(),
                update.scale(),
                update.angle_delta(),
                false,
            ),
            GesturePinchEvent::End(end) => gesture(
                GestureKind::Pinch,
                GesturePhase::End,
                0.0,
                0.0,
                end.scale(),
                0.0,
                end.cancelled(),
            ),
            _ => return None,
        },
        GestureEvent::Hold(hold) => match hold {
            GestureHoldEvent::Begin(_) => gesture(
                GestureKind::Hold,
                GesturePhase::Begin,
                0.0,
                0.0,
                1.0,
                0.0,
                false,
            ),
            GestureHoldEvent::End(end) => gesture(
                GestureKind::Hold,
                GesturePhase::End,
                0.0,
                0.0,
                1.0,
                0.0,
                end.cancelled(),
            ),
            _ => return None,
        },
        _ => return None,
    })
}

fn scroll_event(event: &impl PointerScrollEvent) -> InputEvent {
    // libinput treats a query for an axis not present in this event as a
    // client bug and floods the log. Read only the axes the event carries.
    let horizontal = if event.has_axis(Axis::Horizontal) {
        event.scroll_value(Axis::Horizontal)
    } else {
        0.0
    };
    let vertical = if event.has_axis(Axis::Vertical) {
        event.scroll_value(Axis::Vertical)
    } else {
        0.0
    };
    InputEvent::Axis {
        horizontal,
        vertical,
    }
}

/// Maps a libinput tablet device to Smithay's tablet seat descriptor. The
/// `syspath` is left empty because the `input` crate exposes only the kernel
/// device name, not its sysfs path.
fn tablet_descriptor(device: &Device) -> TabletDescriptor {
    let (vendor, product) = (device.id_vendor(), device.id_product());
    TabletDescriptor {
        name: device.name().into_owned(),
        usb_id: (vendor != 0 || product != 0).then_some((vendor, product)),
        syspath: None,
    }
}

/// Maps libinput's tool description to the descriptor Smithay's tablet seat
/// uses as the key for tool handles and the `zwp_tablet_tool_v2` capability
/// list.
fn tablet_tool_descriptor(tool: &input::event::tablet_tool::TabletTool) -> TabletToolDescriptor {
    let mut capabilities = TabletToolCapabilities::empty();
    if tool.has_pressure() {
        capabilities |= TabletToolCapabilities::PRESSURE;
    }
    if tool.has_distance() {
        capabilities |= TabletToolCapabilities::DISTANCE;
    }
    if tool.has_tilt() {
        capabilities |= TabletToolCapabilities::TILT;
    }
    if tool.has_rotation() {
        capabilities |= TabletToolCapabilities::ROTATION;
    }
    if tool.has_slider() {
        capabilities |= TabletToolCapabilities::SLIDER;
    }
    if tool.has_wheel() {
        capabilities |= TabletToolCapabilities::WHEEL;
    }
    TabletToolDescriptor {
        tool_type: tool_type(tool.tool_type()),
        hardware_serial: tool.serial(),
        hardware_id_wacom: tool.tool_id(),
        capabilities,
    }
}

fn tool_type(tool_type: Option<LibinputToolType>) -> TabletToolType {
    match tool_type {
        Some(LibinputToolType::Pen) => TabletToolType::Pen,
        Some(LibinputToolType::Eraser) => TabletToolType::Eraser,
        Some(LibinputToolType::Brush) => TabletToolType::Brush,
        Some(LibinputToolType::Pencil) => TabletToolType::Pencil,
        Some(LibinputToolType::Airbrush) => TabletToolType::Airbrush,
        Some(LibinputToolType::Mouse) => TabletToolType::Mouse,
        Some(LibinputToolType::Lens) => TabletToolType::Lens,
        Some(LibinputToolType::Totem) => TabletToolType::Totem,
        _ => TabletToolType::Unknown,
    }
}

/// Collects only the axes libinput flagged as changed in this event, so the
/// client sees an axis frame matching the hardware report instead of a full
/// snapshot on every motion.
fn tablet_axes(event: &impl TabletToolEventTrait) -> AxisFrame {
    AxisFrame {
        pressure: event.pressure_has_changed().then(|| event.pressure()),
        distance: event.distance_has_changed().then(|| event.distance()),
        tilt: (event.tilt_x_has_changed() || event.tilt_y_has_changed())
            .then(|| (event.tilt_x(), event.tilt_y())),
        rotation: event.rotation_has_changed().then(|| event.rotation()),
        slider: event.slider_has_changed().then(|| event.slider_position()),
        wheel: event
            .wheel_has_changed()
            .then(|| (event.wheel_delta(), event.wheel_delta_discrete() as i32)),
    }
}

struct SessionInterface {
    session: SessionBackend,
}

impl LibinputInterface for SessionInterface {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        let flags = OFlags::from_bits_truncate(flags as u32) | OFlags::CLOEXEC;
        self.session
            .open(path, flags)
            .map_err(|error| error.raw_os_error().unwrap_or(libc::EIO))
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        self.session.close(fd);
    }
}

#[cfg(test)]
mod tests {
    use super::{tool_type, touch_slot_id};
    use input::event::tablet_tool::TabletToolType as LibinputToolType;
    use smithay::backend::input::TabletToolType;

    #[test]
    fn touch_slots_keep_libinput_ids_and_use_minus_one_for_none() {
        assert_eq!(touch_slot_id(None), -1);
        assert_eq!(touch_slot_id(Some(0)), 0);
        assert_eq!(touch_slot_id(Some(7)), 7);
    }

    #[test]
    fn libinput_tool_types_map_to_the_tablet_protocol_types() {
        assert_eq!(tool_type(None), TabletToolType::Unknown);
        assert_eq!(tool_type(Some(LibinputToolType::Pen)), TabletToolType::Pen);
        assert_eq!(
            tool_type(Some(LibinputToolType::Eraser)),
            TabletToolType::Eraser
        );
        assert_eq!(
            tool_type(Some(LibinputToolType::Brush)),
            TabletToolType::Brush
        );
        assert_eq!(
            tool_type(Some(LibinputToolType::Pencil)),
            TabletToolType::Pencil
        );
        assert_eq!(
            tool_type(Some(LibinputToolType::Airbrush)),
            TabletToolType::Airbrush
        );
        assert_eq!(
            tool_type(Some(LibinputToolType::Mouse)),
            TabletToolType::Mouse
        );
        assert_eq!(
            tool_type(Some(LibinputToolType::Lens)),
            TabletToolType::Lens
        );
        assert_eq!(
            tool_type(Some(LibinputToolType::Totem)),
            TabletToolType::Totem
        );
    }
}
