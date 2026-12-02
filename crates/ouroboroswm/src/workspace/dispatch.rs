use super::*;

impl Workspace {
    pub fn resolve_target(&self, target: &ActionTarget) -> Option<ObjectId> {
        match target {
            ActionTarget::Object(raw) => self.tree.contains(*raw).then_some(*raw),
            ActionTarget::Key(key) => self
                .declarations
                .get(key)
                .copied()
                .filter(|object| self.tree.contains(*object)),
        }
    }

    /// Cumulative presentation transform for an object and its ancestors.
    ///
    /// This is frame-only: it never touches `ObjectTree::rect` or xdg state.
    pub(crate) fn presentation_for(&self, object: ObjectId) -> Presentation {
        let mut out = Presentation {
            opacity: 1.0,
            x: 0.0,
            y: 0.0,
            rect: self
                .presentations
                .get(&object)
                .and_then(|presentation| presentation.rect),
        };
        let mut current = Some(object);
        while let Some(id) = current {
            if let Some(presentation) = self.presentations.get(&id) {
                out.opacity *= presentation.opacity;
                out.x += presentation.x;
                out.y += presentation.y;
            }
            current = self.tree.object(id).ok().and_then(|node| node.parent());
        }
        out.opacity = out.opacity.clamp(0.0, 1.0);
        out
    }

    /// Topmost visible bound object under a scene point, ordered by `(z, id)`.
    #[must_use]
    pub fn object_at(&self, x: f64, y: f64) -> Option<ObjectId> {
        if self.inspector_contains(x, y) {
            return None;
        }
        let point = Point::new(x as f32, y as f32);
        self.tree
            .preorder()
            .into_iter()
            .filter(|id| *id != self.root)
            .filter(|id| {
                self.tree
                    .object(*id)
                    .is_ok_and(|node| node.visible() && node.rect().contains(point))
            })
            .filter(|id| self.shell.inspector().is_bound(*id))
            .max_by_key(|id| {
                self.tree
                    .object(*id)
                    .map_or((i32::MIN, 0), |node| (node.z(), id.get()))
            })
    }

    /// Dispatches a pointer event to the topmost Lua object (test helper).
    #[cfg(test)]
    pub fn dispatch_pointer(
        &mut self,
        kind: EventKind,
        x: f64,
        y: f64,
        button: Option<u32>,
    ) -> Result<DispatchOutcome, Box<dyn Error>> {
        let Some(target) = self.object_at(x, y) else {
            return Ok(DispatchOutcome::default());
        };
        self.dispatch_pointer_to(kind, target, x, y, button)
    }

    /// Dispatches a pointer event to a specific object. Used to keep
    /// `pointer_up`/`click`/`pointer_move` on the object that received
    /// `pointer_down` and requested capture.
    pub fn dispatch_pointer_to(
        &mut self,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
    ) -> Result<DispatchOutcome, Box<dyn Error>> {
        if !self.shell.inspector().is_bound(target) {
            return Ok(DispatchOutcome::default());
        }
        let outcome = self.behavior.dispatch(
            &self.tree,
            self.shell.inspector(),
            Some(&self.styles),
            &self.names,
            kind,
            target,
            x,
            y,
            button,
            None,
        );
        self.apply_outcome(target, outcome)
    }

    /// Dispatches a touch event to the topmost Lua object.
    ///
    /// Touch uses the same declaration and bubbling rules as pointer events;
    /// `BehaviorRuntime` reuses `on_pointer_*` when an object/config has no
    /// touch-specific handler.
    pub fn dispatch_touch(
        &mut self,
        kind: EventKind,
        x: f64,
        y: f64,
        touch_id: i32,
    ) -> Result<DispatchOutcome, Box<dyn Error>> {
        let Some(target) = self.object_at(x, y) else {
            return Ok(DispatchOutcome::default());
        };
        self.dispatch_touch_to(kind, target, x, y, touch_id)
    }

    /// Dispatches a touch event to one object, keeping the gesture pinned to
    /// the target that received `touch_down` for move/up/cancel.
    pub fn dispatch_touch_to(
        &mut self,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        touch_id: i32,
    ) -> Result<DispatchOutcome, Box<dyn Error>> {
        if !self.shell.inspector().is_bound(target) {
            return Ok(DispatchOutcome::default());
        }
        let outcome = self.behavior.dispatch_touch(
            &self.tree,
            self.shell.inspector(),
            Some(&self.styles),
            &self.names,
            kind,
            target,
            x,
            y,
            touch_id,
        );
        self.apply_outcome(target, outcome)
    }

    /// Dispatches a key event to the global handler first, then to the focused
    /// object. Returns `true` when either handler consumed it.
    #[allow(dead_code)] // Compatibility wrapper; callers pass all modifiers via `dispatch_key_with_mods`.
    pub fn dispatch_key(
        &mut self,
        kind: EventKind,
        key: u32,
        x: f64,
        y: f64,
        alt: bool,
        shift: bool,
    ) -> Result<bool, Box<dyn Error>> {
        self.dispatch_key_with_mods(
            kind,
            key,
            x,
            y,
            KeyMods {
                alt,
                shift,
                ..KeyMods::default()
            },
        )
    }

    /// Like [`Workspace::dispatch_key`], but forwards every modifier to Lua.
    pub fn dispatch_key_with_mods(
        &mut self,
        kind: EventKind,
        key: u32,
        x: f64,
        y: f64,
        mods: KeyMods,
    ) -> Result<bool, Box<dyn Error>> {
        let target = self
            .tree
            .focused()
            .or_else(|| self.object_at(x, y))
            .unwrap_or(self.root);
        let global = self.behavior.dispatch_global(
            &self.tree,
            self.shell.inspector(),
            &self.names,
            kind,
            x,
            y,
            None,
            Some(key),
            mods,
        );
        if self.apply_outcome(target, global)?.consumed {
            return Ok(true);
        }
        if target == self.root {
            return Ok(false);
        }
        let (x, y) = center(
            self.tree
                .object(target)
                .map_or(Rect::new(0.0, 0.0, 0.0, 0.0), |node| node.rect()),
        );
        let outcome = self.behavior.dispatch_with_mods(
            &self.tree,
            self.shell.inspector(),
            Some(&self.styles),
            &self.names,
            kind,
            target,
            x,
            y,
            None,
            Some(key),
            mods,
        );
        Ok(self.apply_outcome(target, outcome)?.consumed)
    }

    /// Dispatches one touchpad gesture phase to the global `on_gesture`.
    ///
    /// Gestures are global policy, so the target only supplies window-action
    /// context: focused object first, then the topmost object under the
    /// pointer, then the root. Returned `windows`/`set`/`focus` actions are
    /// applied through the normal outcome path, exactly like key handlers.
    pub fn dispatch_gesture(
        &mut self,
        gesture: GestureInput,
        x: f64,
        y: f64,
    ) -> Result<DispatchOutcome, Box<dyn Error>> {
        let target = self
            .tree
            .focused()
            .or_else(|| self.object_at(x, y))
            .unwrap_or(self.root);
        let outcome = self.behavior.dispatch_gesture(
            &self.tree,
            self.shell.inspector(),
            &self.names,
            target,
            &gesture,
            x,
            y,
        );
        self.apply_outcome(target, outcome)
    }

    /// Emits `window_open` to the newly created client window.
    /// Placement, focus and raise are Lua policy; the engine only applies the
    /// returned outcome.
    pub fn dispatch_window_open(&mut self, target: ObjectId) -> Result<bool, Box<dyn Error>> {
        self.dispatch_window_event(target, EventKind::WindowOpen)
    }

    /// Emits `window_restore` after persisted attributes are applied, so Lua can
    /// sync visibility and focus with workspace/minimized state on restart.
    pub fn dispatch_window_restore(&mut self, target: ObjectId) -> Result<bool, Box<dyn Error>> {
        self.dispatch_window_event(target, EventKind::WindowRestore)
    }

    /// Emits `window_minimize_request` to the target window only.
    ///
    /// An X11 client's `WM_CHANGE_STATE` request belongs to that window, so it
    /// does not bubble to shell objects. Minimize policy stays in Lua: the
    /// returned outcome (`windows`, `set`, `visible`, `rect`, `focus`, ...) is
    /// applied through the normal outcome path.
    pub fn dispatch_window_minimize_request(
        &mut self,
        target: ObjectId,
    ) -> Result<bool, Box<dyn Error>> {
        let (x, y) = self.window_event_point(target);
        let outcome = self.behavior.dispatch_direct(
            &self.tree,
            self.shell.inspector(),
            Some(&self.styles),
            &self.names,
            EventKind::WindowMinimizeRequest,
            target,
            x,
            y,
            None,
            None,
            KeyMods::default(),
        );
        Ok(self.apply_outcome(target, outcome)?.consumed)
    }

    /// Dispatches a client-requested interactive move to the window's Lua
    /// handler, using the current pointer position as the drag anchor.
    pub fn dispatch_window_move_request(
        &mut self,
        target: ObjectId,
        x: f64,
        y: f64,
    ) -> Result<DispatchOutcome, Box<dyn Error>> {
        let outcome = self.behavior.dispatch_window_request(
            &self.tree,
            self.shell.inspector(),
            Some(&self.styles),
            &self.names,
            EventKind::WindowMoveRequest,
            target,
            x,
            y,
            None,
        );
        self.apply_outcome(target, outcome)
    }

    /// Dispatches a client-requested interactive resize. `edges` is a
    /// `xdg_toplevel.ResizeEdge` name (`"left"`, `"top_right"`, ...).
    pub fn dispatch_window_resize_request(
        &mut self,
        target: ObjectId,
        x: f64,
        y: f64,
        edges: &str,
    ) -> Result<DispatchOutcome, Box<dyn Error>> {
        let outcome = self.behavior.dispatch_window_request(
            &self.tree,
            self.shell.inspector(),
            Some(&self.styles),
            &self.names,
            EventKind::WindowResizeRequest,
            target,
            x,
            y,
            Some(edges),
        );
        self.apply_outcome(target, outcome)
    }

    pub(crate) fn window_event_point(&self, target: ObjectId) -> (f64, f64) {
        self.tree.object(target).map_or((0.0, 0.0), |node| {
            let rect = node.rect();
            (
                f64::from(rect.x + rect.width / 2.0),
                f64::from(rect.y + rect.height / 2.0),
            )
        })
    }

    pub(crate) fn dispatch_window_event(
        &mut self,
        target: ObjectId,
        kind: EventKind,
    ) -> Result<bool, Box<dyn Error>> {
        let (x, y) = self.window_event_point(target);
        let outcome = self.behavior.dispatch(
            &self.tree,
            self.shell.inspector(),
            Some(&self.styles),
            &self.names,
            kind,
            target,
            x,
            y,
            None,
            None,
        );
        let consumed = self.apply_outcome(target, outcome)?.consumed;
        if kind == EventKind::WindowRestore
            && let Ok(node) = self.tree.object(target)
        {
            // Restore reconciles the surface with the persisted state, which
            // may already match the tree (e.g. an X11 remap after the object
            // stayed hidden). Queue the current value unconditionally so the
            // compositor re-syncs and a stale `Suspended`/hidden state clears.
            let visible = node.visible();
            self.note_visibility(target, visible);
        }
        Ok(consumed)
    }
}

#[allow(dead_code)]
fn center(rect: Rect) -> (f64, f64) {
    (
        f64::from(rect.x + rect.width / 2.0),
        f64::from(rect.y + rect.height / 2.0),
    )
}
