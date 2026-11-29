//! libinput event pump for a direct DRM session.
//!
//! The pump translates libinput's evdev events into the small vocabulary the
//! compositor already exposes (`key`, `pointer_motion`, `pointer_button`,
//! `pointer_axis`). It never makes focus or grab decisions itself.

use std::os::unix::io::OwnedFd;
use std::path::Path;

use input::event::keyboard::{KeyState, KeyboardEvent, KeyboardEventTrait};
use input::event::pointer::{Axis, ButtonState, PointerEvent, PointerScrollEvent};
use input::{Libinput, LibinputInterface};
use rustix::fs::OFlags;

use crate::error::Error;
use crate::session::SessionBackend;

/// One translated input event in compositor coordinates/evdev codes.
#[derive(Clone, Copy, Debug, PartialEq)]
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
}

/// A libinput context backed by udev and direct `open(2)` calls.
#[derive(Debug)]
pub struct LibinputPump {
    context: Libinput,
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

fn scroll_event(event: &impl PointerScrollEvent) -> InputEvent {
    InputEvent::Axis {
        horizontal: event.scroll_value(Axis::Horizontal),
        vertical: event.scroll_value(Axis::Vertical),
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
