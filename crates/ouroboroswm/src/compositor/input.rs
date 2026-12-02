use super::geometry::surface_origin;
use super::*;

const KEY_REPEAT_DELAY: Duration = Duration::from_millis(200);
const KEY_REPEAT_INTERVAL: Duration = Duration::from_millis(40);
const DOUBLE_CLICK_DELAY: Duration = Duration::from_millis(400);
const DOUBLE_CLICK_DISTANCE: f64 = 6.0;

impl Protocol {
    /// Forwards a physical key (Linux evdev scancode) to the focused client.
    pub(crate) fn key(&mut self, scancode: u32, pressed: bool) {
        self.mark_dirty();
        if !pressed
            && self
                .repeat_key
                .is_some_and(|repeat| repeat.scancode == scancode)
        {
            self.repeat_key = None;
        }
        if pressed {
            // A new press always replaces the previous repeat target; only a
            // key that reaches the client is re-armed below.
            self.repeat_key = None;
        }
        if scancode == 56 || scancode == 100 {
            self.alt_pressed = pressed;
        }
        if scancode == 29 || scancode == 97 {
            self.ctrl_pressed = pressed;
        }
        if scancode == 42 || scancode == 54 {
            self.shift_pressed = pressed;
        }
        if scancode == 125 || scancode == 126 {
            self.super_pressed = pressed;
        }
        let released_consumed = !pressed && self.consumed_keys.remove(&scancode);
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
        // Inspector/F12 keys are consumed before xkb sees them, so their
        // releases must not be forwarded as orphan releases.
        if released_consumed && !self.keyboard_pressed.contains(&scancode) {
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
        // Run xkb once for every key that reaches the WM so layout-aware text
        // is available to Lua, then forward it manually when Lua declines it.
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let allow_text = pressed && !self.ctrl_pressed && !self.alt_pressed && !self.super_pressed;
        let keyboard = self.state.keyboard.clone();
        let Some((text, _mods_changed)) = keyboard.input_intercept(
            KeyboardSource::MAIN,
            &mut self.state,
            Keycode::new(scancode + 8),
            state,
            |_, _, sym| {
                if !allow_text {
                    return None;
                }
                let code = smithay::input::keyboard::xkb::keysym_to_utf32(sym.modified_sym());
                char::from_u32(code).filter(|character| !character.is_control())
            },
        ) else {
            return;
        };
        if pressed {
            self.keyboard_pressed.insert(scancode);
        } else {
            self.keyboard_pressed.remove(&scancode);
        }
        if released_consumed {
            return;
        }
        let (cursor_x, cursor_y) = self.state.cursor;
        if !self.state.workspace.inspector_contains(cursor_x, cursor_y) {
            let kind = if pressed {
                EventKind::KeyDown
            } else {
                EventKind::KeyUp
            };
            let focus_before = self.state.workspace.tree.focused();
            match self.state.workspace.dispatch_key_with_mods(
                kind,
                scancode,
                cursor_x,
                cursor_y,
                KeyMods {
                    alt: self.alt_pressed,
                    ctrl: self.ctrl_pressed,
                    shift: self.shift_pressed,
                    super_key: self.super_pressed,
                    text,
                },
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
        let serial = self.next_serial();
        // `true` keeps client modifier state in sync even when a modifier press
        // itself was consumed by Lua and never forwarded.
        keyboard.input_forward(
            &mut self.state,
            Keycode::new(scancode + 8),
            state,
            serial,
            InputTime::now(),
            true,
        );
        if pressed {
            self.repeat_key = Some(KeyRepeat {
                scancode,
                next_at: Instant::now() + KEY_REPEAT_DELAY,
                interval: KEY_REPEAT_INTERVAL,
            });
        }
    }

    /// Emits the next auto-repeat for a held key, if one is due.
    ///
    /// Repeats bypass Lua/inspector dispatch: only clients that received the
    /// original press see them, matching `wl_keyboard.repeat_info`.
    pub(crate) fn tick_key_repeat(&mut self, now: Instant) {
        let Some(repeat) = self.repeat_key.as_mut() else {
            return;
        };
        if now < repeat.next_at {
            return;
        }
        repeat.next_at = now + repeat.interval;
        let scancode = repeat.scancode;
        self.mark_dirty();
        let serial = self.next_serial();
        let keyboard = self.state.keyboard.clone();
        let _: Option<()> = keyboard.input(
            &mut self.state,
            Keycode::new(scancode + 8),
            KeyState::Pressed,
            serial,
            InputTime::now(),
            |_, _, _| FilterResult::Forward,
        );
    }

    /// Records a completed Lua click and reports whether it completes a
    /// double click on the same object and button.
    fn note_click(&mut self, target: ObjectId, x: f64, y: f64, button: u32) -> bool {
        let now = Instant::now();
        if let Some(previous) = self.last_click
            && previous.target == target
            && previous.button == button
            && now.duration_since(previous.at) <= DOUBLE_CLICK_DELAY
            && (x - previous.x).abs() <= DOUBLE_CLICK_DISTANCE
            && (y - previous.y).abs() <= DOUBLE_CLICK_DISTANCE
        {
            self.last_click = None;
            return true;
        }
        self.last_click = Some(ClickRecord {
            at: now,
            target,
            x,
            y,
            button,
        });
        false
    }

    /// Updates the object that owns hover. Leaving the previous object fires
    /// `pointer_leave` once, so Lua can clear hover visuals without waiting for
    /// the pointer to move onto another widget.
    fn set_lua_hover(&mut self, target: Option<ObjectId>) {
        if self.lua_hover == target {
            return;
        }
        if let Some(previous) = self.lua_hover.take()
            && self.state.workspace.tree.contains(previous)
        {
            let (x, y) = self.state.cursor;
            if let Err(error) = self.state.workspace.dispatch_pointer_to(
                EventKind::PointerLeave,
                previous,
                x,
                y,
                None,
            ) {
                eprintln!("lua pointer_leave failed: {error}");
            }
        }
        self.lua_hover = target;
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
                self.set_lua_hover(Some(target));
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
        let hover_target = if popup_grab_active
            || self
                .state
                .workspace
                .inspector_contains(location.x, location.y)
        {
            None
        } else {
            self.state.workspace.object_at(location.x, location.y)
        };
        self.set_lua_hover(hover_target);
        let lua_handled = match hover_target {
            Some(target) => match self.state.workspace.dispatch_pointer_to(
                EventKind::PointerMove,
                target,
                location.x,
                location.y,
                None,
            ) {
                Ok(outcome) => outcome.handled(),
                Err(error) => {
                    eprintln!("lua pointer_move failed: {error}");
                    false
                }
            },
            None => false,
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
                .map(|(_, surface, local)| (surface, surface_origin(location, local)))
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

    /// Applies close, resize and visibility requests returned by Lua handlers.
    ///
    /// Visibility is drained before geometry because a restore can request a
    /// re-sync without changing the tree; dropping the cached configure for the
    /// object forces that configure through. A resize of the same object then
    /// dedupes against the freshly sent state instead of sending twice.
    pub(crate) fn drain_window_requests(&mut self) {
        for object in self.state.workspace.take_close_requests() {
            self.close_window(object);
        }
        for change in self.state.workspace.take_visibility_changes() {
            self.state.configured_windows.remove(&change.object);
            self.configure_window(change.object);
        }
        for object in self.state.workspace.take_resized_windows() {
            self.configure_window(object);
        }
        self.state.sync_all_fractional_scales();
    }

    /// Mirrors a Lua-driven tree focus change to the Smithay keyboard.
    ///
    /// `Activated` is derived from tree focus, so the window that lost and the
    /// window that gained focus both get a configure if they are client
    /// windows. The per-object cache keeps this from resending identical state.
    pub(crate) fn sync_keyboard_focus_if_changed(&mut self, before: Option<ObjectId>) {
        let after = self.state.workspace.tree.focused();
        if after == before {
            return;
        }
        let serial = self.next_serial();
        let target = after.and_then(|object| self.state.focus_target_for_object(object));
        self.state.set_keyboard_focus(target, serial);
        for object in [before, after].into_iter().flatten() {
            if self.state.workspace.is_window_object(object) {
                self.configure_window(object);
            }
        }
    }

    /// Starts a Lua-owned pointer capture for a client-requested move/resize.
    ///
    /// The client already owns the pressed button, so there is no synthetic
    /// `pointer_down`; the next release ends the capture through the normal
    /// `pointer_up` path.
    /// Installs a client-requested move/resize queued by a protocol handler.
    pub(crate) fn drain_pending_client_drag(&mut self) {
        let Some((object, focus_before)) = self.state.pending_client_drag.take() else {
            return;
        };
        if !self.state.workspace.tree.contains(object) {
            return;
        }
        self.begin_client_drag(object);
        self.sync_keyboard_focus_if_changed(focus_before);
    }

    pub(crate) fn begin_client_drag(&mut self, object: ObjectId) {
        self.pointer_capture = Some(object);
        self.lua_pressed = None;
        self.state.configured_windows.remove(&object);
        self.dismiss_popup_grab();
        self.drain_window_requests();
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
                        // Force the first drag configure even if the size is
                        // unchanged; the next identical configure dedupes.
                        self.state.configured_windows.remove(&target);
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
            self.state.configured_windows.remove(&target);
            if self.lua_hover == Some(target)
                && self.state.workspace.object_at(cursor_x, cursor_y) != Some(target)
            {
                self.set_lua_hover(None);
            }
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
            if self.state.workspace.object_at(cursor_x, cursor_y) == Some(target) {
                match self.state.workspace.dispatch_pointer_to(
                    EventKind::Click,
                    target,
                    cursor_x,
                    cursor_y,
                    Some(button),
                ) {
                    Ok(_) if self.note_click(target, cursor_x, cursor_y, button) => {
                        if let Err(error) = self.state.workspace.dispatch_pointer_to(
                            EventKind::DoubleClick,
                            target,
                            cursor_x,
                            cursor_y,
                            Some(button),
                        ) {
                            eprintln!("lua double_click failed: {error}");
                        }
                    }
                    Ok(_) => {}
                    Err(error) => eprintln!("lua click failed: {error}"),
                }
            }
            if self.lua_hover == Some(target)
                && self.state.workspace.object_at(cursor_x, cursor_y) != Some(target)
            {
                self.set_lua_hover(None);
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

    /// Places a touch point on the topmost client surface under `(x, y)`.
    ///
    /// Focus is derived exactly like the pointer path, but keyboard focus only
    /// follows an object Lua already focused: touch does not move window policy
    /// into Rust. A touch down outside every client surface still reaches the
    /// touch handle, so an active drag-and-drop grab keeps tracking it.
    pub(crate) fn touch_down(&mut self, slot: i32, x: f64, y: f64) {
        self.mark_dirty();
        if self.state.dnd_from_touch {
            self.state.touch_dnd_pos = Some((x, y));
        }
        if self.state.workspace.inspector_contains(x, y) {
            match self.state.workspace.handle_inspector_pointer(x, y) {
                Ok(true) => {
                    self.dismiss_popup_grab();
                    self.touch_lua.insert(
                        slot,
                        TouchLua {
                            target: self.state.workspace.root,
                            capture: true,
                            last: (x, y),
                            inspector: true,
                        },
                    );
                }
                Ok(false) => {}
                Err(error) => eprintln!("inspector touch handling failed: {error}"),
            }
            return;
        }
        let focus_before = self.state.workspace.tree.focused();
        let target = self.state.workspace.object_at(x, y);
        if let Some(target) = target {
            let is_window = self.state.workspace.is_window_object(target);
            match self
                .state
                .workspace
                .dispatch_touch(EventKind::TouchDown, x, y, slot)
            {
                Ok(outcome) if outcome.handled() || !is_window => {
                    self.touch_lua.insert(
                        slot,
                        TouchLua {
                            target,
                            capture: outcome.capture,
                            last: (x, y),
                            inspector: false,
                        },
                    );
                    self.dismiss_popup_grab();
                    self.drain_window_requests();
                    self.sync_keyboard_focus_if_changed(focus_before);
                    return;
                }
                Ok(_) => {}
                Err(error) => eprintln!("lua touch_down failed: {error}"),
            }
        }
        let hit = self.state.touch_target_at(x, y);
        let serial = self.next_serial();
        if let Some((object, target, _)) = &hit
            && press_should_set_keyboard_focus(&self.state, *object)
        {
            self.state.set_keyboard_focus(Some(target.clone()), serial);
        }
        let event = TouchDownEvent {
            slot: touch_slot(slot),
            location: Point::<f64, Logical>::from((x, y)),
            serial,
            time: InputTime::now(),
        };
        let focus = hit.map(|(_, target, origin)| (target, origin));
        let touch = self.state.touch.clone();
        touch.down(&mut self.state, focus, &event);
    }

    /// Moves an active touch point.
    ///
    /// Smithay only updates the point's focused surface on `down`; the focus
    /// passed here is what a drag-and-drop grab uses to find drop targets, so it
    /// is forwarded even when no client surface is under the point.
    pub(crate) fn touch_motion(&mut self, slot: i32, x: f64, y: f64) {
        self.mark_dirty();
        if self.state.dnd_from_touch {
            self.state.touch_dnd_pos = Some((x, y));
        }
        if let Some(mut state) = self.touch_lua.get(&slot).copied() {
            state.last = (x, y);
            self.touch_lua.insert(slot, state);
            if state.inspector {
                return;
            }
            if !self.state.workspace.tree.contains(state.target) {
                self.touch_lua.remove(&slot);
            } else {
                if let Err(error) = self.state.workspace.dispatch_touch_to(
                    EventKind::TouchMove,
                    state.target,
                    x,
                    y,
                    slot,
                ) {
                    eprintln!("lua touch_move failed: {error}");
                }
                if self.state.workspace.is_window_object(state.target) {
                    self.configure_window(state.target);
                }
                self.drain_window_requests();
                return;
            }
        }
        let focus = self
            .state
            .touch_target_at(x, y)
            .map(|(_, target, origin)| (target, origin));
        let event = TouchMotionEvent {
            slot: touch_slot(slot),
            location: Point::<f64, Logical>::from((x, y)),
            time: InputTime::now(),
        };
        let touch = self.state.touch.clone();
        touch.motion(&mut self.state, focus, &event);
    }

    /// Lifts a touch point.
    pub(crate) fn touch_up(&mut self, slot: i32) {
        self.mark_dirty();
        if self.state.dnd_from_touch {
            self.state.dnd_from_touch = false;
            self.state.touch_dnd_pos = None;
        }
        if let Some(state) = self.touch_lua.remove(&slot) {
            if state.inspector {
                return;
            }
            if !self.state.workspace.tree.contains(state.target) {
                return;
            }
            let focus_before = self.state.workspace.tree.focused();
            if let Err(error) = self.state.workspace.dispatch_touch_to(
                EventKind::TouchUp,
                state.target,
                state.last.0,
                state.last.1,
                slot,
            ) {
                eprintln!("lua touch_up failed: {error}");
            }
            if !state.capture
                && self.state.workspace.object_at(state.last.0, state.last.1) == Some(state.target)
                && let Err(error) = self.state.workspace.dispatch_touch_to(
                    EventKind::Click,
                    state.target,
                    state.last.0,
                    state.last.1,
                    slot,
                )
            {
                eprintln!("lua touch click failed: {error}");
            }
            if self.state.workspace.is_window_object(state.target) {
                self.configure_window(state.target);
            }
            self.drain_window_requests();
            self.sync_keyboard_focus_if_changed(focus_before);
            return;
        }
        let event = TouchUpEvent {
            slot: touch_slot(slot),
            serial: self.next_serial(),
            time: InputTime::now(),
        };
        let touch = self.state.touch.clone();
        touch.up(&mut self.state, &event);
    }

    /// Cancels every active touch point.
    pub(crate) fn touch_cancel(&mut self) {
        self.mark_dirty();
        self.state.dnd_from_touch = false;
        self.state.touch_dnd_pos = None;
        let slots: Vec<(i32, TouchLua)> = self.touch_lua.drain().collect();
        for (slot, state) in slots {
            if state.inspector || !self.state.workspace.tree.contains(state.target) {
                continue;
            }
            if let Err(error) = self.state.workspace.dispatch_touch_to(
                EventKind::TouchCancel,
                state.target,
                state.last.0,
                state.last.1,
                slot,
            ) {
                eprintln!("lua touch_cancel failed: {error}");
            }
        }
        let touch = self.state.touch.clone();
        touch.cancel(&mut self.state);
    }

    /// Ends one libinput touch event batch.
    pub(crate) fn touch_frame(&mut self) {
        self.mark_dirty();
        let touch = self.state.touch.clone();
        touch.frame(&mut self.state);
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

    /// Routes one touchpad gesture phase to Lua policy or the focused client.
    ///
    /// A global `on_gesture` sees every phase. If it consumes the `begin`, the
    /// whole sequence stays in Lua and no client event is sent; otherwise the
    /// sequence is forwarded to `zwp_pointer_gestures_v1`. The route is fixed
    /// for the duration of one gesture, so an unclaimed begin cannot turn into
    /// a Lua-owned update halfway through.
    pub(crate) fn pointer_gesture(&mut self, gesture: GestureInput, time_usec: u64) {
        self.mark_dirty();
        let time = InputTime::from_micros(time_usec);
        match gesture.phase {
            GesturePhase::Begin => {
                // A fresh begin always supersedes any stale route.
                self.gesture_route = GestureRoute::Idle;
                let focus_before = self.state.workspace.tree.focused();
                let (x, y) = self.state.cursor;
                let consumed = match self.state.workspace.dispatch_gesture(gesture, x, y) {
                    Ok(outcome) => outcome.consumed,
                    Err(error) => {
                        eprintln!("lua gesture handler failed: {error}");
                        false
                    }
                };
                if consumed {
                    self.gesture_route = GestureRoute::Lua;
                } else {
                    self.gesture_route = GestureRoute::Smithay;
                    self.forward_gesture(&gesture, time);
                }
                self.drain_window_requests();
                self.sync_keyboard_focus_if_changed(focus_before);
            }
            GesturePhase::Update | GesturePhase::End => {
                let end = gesture.phase == GesturePhase::End;
                match self.gesture_route {
                    GestureRoute::Idle => return,
                    GestureRoute::Lua => {
                        let focus_before = self.state.workspace.tree.focused();
                        let (x, y) = self.state.cursor;
                        if let Err(error) = self.state.workspace.dispatch_gesture(gesture, x, y) {
                            eprintln!("lua gesture handler failed: {error}");
                        }
                        self.drain_window_requests();
                        self.sync_keyboard_focus_if_changed(focus_before);
                    }
                    GestureRoute::Smithay => self.forward_gesture(&gesture, time),
                }
                if end {
                    self.gesture_route = GestureRoute::Idle;
                }
            }
        }
    }

    /// Sends one gesture phase to Smithay's focused pointer target.
    ///
    /// Smithay applies focus, scale and protocol bookkeeping; the compositor
    /// only supplies translated libinput data.
    fn forward_gesture(&mut self, gesture: &GestureInput, time: InputTime) {
        let serial = self.next_serial();
        let pointer = self.state.pointer.clone();
        match (gesture.kind, gesture.phase) {
            (GestureKind::Swipe, GesturePhase::Begin) => {
                pointer.gesture_swipe_begin(
                    &mut self.state,
                    &GestureSwipeBeginEvent {
                        serial,
                        time,
                        fingers: gesture.fingers,
                    },
                );
            }
            (GestureKind::Swipe, GesturePhase::Update) => {
                pointer.gesture_swipe_update(
                    &mut self.state,
                    &GestureSwipeUpdateEvent {
                        time,
                        delta: Point::from((gesture.dx, gesture.dy)),
                    },
                );
            }
            (GestureKind::Swipe, GesturePhase::End) => {
                pointer.gesture_swipe_end(
                    &mut self.state,
                    &GestureSwipeEndEvent {
                        serial,
                        time,
                        cancelled: gesture.cancelled,
                    },
                );
            }
            (GestureKind::Pinch, GesturePhase::Begin) => {
                pointer.gesture_pinch_begin(
                    &mut self.state,
                    &GesturePinchBeginEvent {
                        serial,
                        time,
                        fingers: gesture.fingers,
                    },
                );
            }
            (GestureKind::Pinch, GesturePhase::Update) => {
                pointer.gesture_pinch_update(
                    &mut self.state,
                    &GesturePinchUpdateEvent {
                        time,
                        delta: Point::from((gesture.dx, gesture.dy)),
                        scale: gesture.scale,
                        rotation: gesture.rotation,
                    },
                );
            }
            (GestureKind::Pinch, GesturePhase::End) => {
                pointer.gesture_pinch_end(
                    &mut self.state,
                    &GesturePinchEndEvent {
                        serial,
                        time,
                        cancelled: gesture.cancelled,
                    },
                );
            }
            (GestureKind::Hold, GesturePhase::Begin) => {
                pointer.gesture_hold_begin(
                    &mut self.state,
                    &GestureHoldBeginEvent {
                        serial,
                        time,
                        fingers: gesture.fingers,
                    },
                );
            }
            (GestureKind::Hold, GesturePhase::End) => {
                pointer.gesture_hold_end(
                    &mut self.state,
                    &GestureHoldEndEvent {
                        serial,
                        time,
                        cancelled: gesture.cancelled,
                    },
                );
            }
            // Hold has no update phase; ignore any malformed combination.
            (GestureKind::Hold, GesturePhase::Update) => {}
        }
    }
}

/// Whether a touch or tablet tip contact on `object` may move keyboard focus.
///
/// Client windows follow only an existing tree focus (Lua owns focus/raise);
/// layer surfaces keep their existing click-focus policy.
pub(super) fn press_should_set_keyboard_focus(state: &State, object: ObjectId) -> bool {
    if state.workspace.is_window_object(object) {
        state.workspace.tree.focused() == Some(object)
    } else {
        state.accepts_click_focus(object)
    }
}

/// Converts the backend's `-1` single-touch sentinel into Smithay's slot.
fn touch_slot(slot: i32) -> TouchSlot {
    TouchSlot::from(u32::try_from(slot).ok())
}

#[cfg(test)]
mod tests {
    use super::{press_should_set_keyboard_focus, touch_slot};
    use crate::compositor::{Protocol, State};
    use ouroboroswm_core::{ObjectId, Rect};
    use smithay::backend::input::TouchSlot;

    pub(super) fn test_protocol() -> Protocol {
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

    #[test]
    fn note_click_detects_the_same_target_only() {
        let mut protocol = test_protocol();
        let target = ObjectId::from_raw(2);
        assert!(!protocol.note_click(target, 10.0, 10.0, 0x110));
        assert!(protocol.note_click(target, 12.0, 11.0, 0x110));
        // The successful double click consumed the record.
        assert!(!protocol.note_click(target, 10.0, 10.0, 0x110));
        assert!(!protocol.note_click(ObjectId::from_raw(3), 10.0, 10.0, 0x110));
    }

    #[test]
    fn touch_slots_map_minus_one_to_smithays_untracked_slot() {
        assert_eq!(touch_slot(3), TouchSlot::from(Some(3)));
        assert_eq!(touch_slot(0), TouchSlot::from(Some(0)));
        assert_eq!(touch_slot(-1), TouchSlot::from(None));
    }

    #[test]
    fn touch_keyboard_focus_follows_the_existing_tree_focus() {
        let mut protocol = test_protocol();
        let state: &mut State = &mut protocol.state;
        let window = state
            .workspace
            .shell
            .spawn_window(
                &mut state.workspace.tree,
                Some(state.workspace.root),
                Rect::new(16.0, 16.0, 120.0, 80.0),
            )
            .unwrap();
        assert!(state.workspace.is_window_object(window));

        state.workspace.tree.set_focus(None).unwrap();
        assert!(!press_should_set_keyboard_focus(state, window));

        state.workspace.tree.set_focus(Some(window)).unwrap();
        assert!(press_should_set_keyboard_focus(state, window));
    }
}

#[cfg(test)]
mod gesture_routing_tests {
    use super::tests::test_protocol;
    use crate::compositor::GestureRoute;
    use ouroboroswm_ui::{GestureInput, GestureKind, GesturePhase};

    fn gesture(kind: GestureKind, phase: GesturePhase, fingers: u32) -> GestureInput {
        GestureInput {
            kind,
            phase,
            fingers,
            dx: 0.0,
            dy: 0.0,
            scale: 1.0,
            rotation: 0.0,
            cancelled: false,
        }
    }

    #[test]
    fn claimed_swipe_stays_in_lua_and_resets_after_end() {
        let mut protocol = test_protocol();
        protocol.pointer_gesture(gesture(GestureKind::Swipe, GesturePhase::Begin, 3), 1_000);
        assert_eq!(protocol.gesture_route, GestureRoute::Lua);

        protocol.pointer_gesture(gesture(GestureKind::Swipe, GesturePhase::Update, 3), 2_000);
        assert_eq!(protocol.gesture_route, GestureRoute::Lua);

        protocol.pointer_gesture(gesture(GestureKind::Swipe, GesturePhase::End, 3), 3_000);
        assert_eq!(protocol.gesture_route, GestureRoute::Idle);
    }

    #[test]
    fn unclaimed_pinch_and_two_finger_swipe_go_to_smithay() {
        let mut protocol = test_protocol();
        protocol.pointer_gesture(gesture(GestureKind::Pinch, GesturePhase::Begin, 2), 1_000);
        assert_eq!(protocol.gesture_route, GestureRoute::Smithay);
        protocol.pointer_gesture(gesture(GestureKind::Pinch, GesturePhase::Update, 2), 2_000);
        assert_eq!(protocol.gesture_route, GestureRoute::Smithay);
        protocol.pointer_gesture(gesture(GestureKind::Pinch, GesturePhase::End, 2), 3_000);
        assert_eq!(protocol.gesture_route, GestureRoute::Idle);

        protocol.pointer_gesture(gesture(GestureKind::Swipe, GesturePhase::Begin, 2), 4_000);
        assert_eq!(protocol.gesture_route, GestureRoute::Smithay);
        protocol.pointer_gesture(gesture(GestureKind::Swipe, GesturePhase::End, 2), 5_000);
        assert_eq!(protocol.gesture_route, GestureRoute::Idle);
    }
}
