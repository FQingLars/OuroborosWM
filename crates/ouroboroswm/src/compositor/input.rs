use super::*;

impl Protocol {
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
