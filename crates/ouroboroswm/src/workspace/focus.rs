use super::*;

impl Workspace {
    pub fn resize(&mut self, width: f32, height: f32) -> Result<(), Box<dyn Error>> {
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err("workspace size must be positive and finite".into());
        }
        self.relayout(width, height)?;
        self.resize_inspector(width, height)
    }

    /// Raises a client window above the other client windows.
    pub fn raise_window(&mut self, object: ObjectId) -> Result<(), Box<dyn Error>> {
        let mut top = 0;
        for id in self.tree.preorder() {
            if self.is_window(id)
                && let Ok(node) = self.tree.object(id)
            {
                top = top.max(node.z());
            }
        }
        // Fullscreen windows must cover the panel but stay below the inspector
        // (10000) and cursor (i32::MAX). Ordinary windows stay below the shell.
        let z = if self.window_fullscreen(object) {
            // Jump above the panel (1000) and layer-top (2000) even when no
            // other fullscreen window is open, but stay below overlay (9000)
            // and the inspector (10000).
            top.saturating_add(1).clamp(8_000, 8_999)
        } else {
            top.saturating_add(1).min(999)
        };
        self.tree.set_z(object, z)?;
        Ok(())
    }

    /// Test helper: focus and raise in one step.
    #[cfg(test)]
    pub fn focus_window(&mut self, object: ObjectId) -> Result<(), Box<dyn Error>> {
        self.set_focus(Some(object))?;
        self.raise_window(object)?;
        Ok(())
    }

    /// Changes tree focus and dispatches `on_focus` to the old and new objects.
    ///
    /// Focus events are direct (no bubbling): they describe one object's state
    /// transition. A handler may request another focus change; while focus
    /// events are being dispatched that change is applied without recursively
    /// starting a second event chain.
    pub fn set_focus(&mut self, next: Option<ObjectId>) -> Result<bool, Box<dyn Error>> {
        let old = self.tree.focused();
        if old == next {
            return Ok(false);
        }
        self.tree.set_focus(next)?;
        if self.focus_events_suppressed {
            return Ok(true);
        }
        self.focus_events_suppressed = true;
        let result = self.dispatch_focus_events(old, next);
        self.focus_events_suppressed = false;
        result?;
        Ok(true)
    }

    pub(crate) fn dispatch_focus_events(
        &mut self,
        old: Option<ObjectId>,
        new: Option<ObjectId>,
    ) -> Result<(), Box<dyn Error>> {
        for object in [old, new].into_iter().flatten() {
            if !self.tree.contains(object) {
                continue;
            }
            let (x, y) = self.window_event_point(object);
            let outcome = self.behavior.dispatch_direct(
                &self.tree,
                self.shell.inspector(),
                Some(&self.styles),
                &self.names,
                EventKind::Focus,
                object,
                x,
                y,
                None,
                None,
                KeyMods::default(),
            );
            self.apply_outcome(object, outcome)?;
        }
        Ok(())
    }

    /// Sends `window_close_request` to one window, then queues the close unless
    /// Lua consumed the request.
    ///
    /// Close actions from pointer/key handlers and `windows` actions all pass
    /// through here, so `on_window_close_request` can veto a close or replace
    /// it with its own outcome. A `close` returned by the request handler
    /// itself is ignored to avoid recursion.
    pub fn request_close(&mut self, object: ObjectId) -> Result<(), Box<dyn Error>> {
        if self.close_request_active {
            self.close_requests.push(object);
            return Ok(());
        }
        self.close_request_active = true;
        let (x, y) = self.window_event_point(object);
        let outcome = self.behavior.dispatch_direct(
            &self.tree,
            self.shell.inspector(),
            Some(&self.styles),
            &self.names,
            EventKind::WindowCloseRequest,
            object,
            x,
            y,
            None,
            None,
            KeyMods::default(),
        );
        let result = self.apply_outcome(object, outcome);
        self.close_request_active = false;
        let consumed = result?.consumed;
        if !consumed {
            self.close_requests.push(object);
        }
        Ok(())
    }

    pub(crate) fn is_window(&self, object: ObjectId) -> bool {
        let Ok(type_id) = self.shell.inspector().bound_type(object) else {
            return false;
        };
        self.shell
            .inspector()
            .registry()
            .name(type_id)
            .is_ok_and(|name| name == WINDOW_TYPE)
    }

    /// Whether `object` is a client window (not a popup or shell object).
    #[must_use]
    pub fn is_window_object(&self, object: ObjectId) -> bool {
        self.is_window(object)
    }
}
