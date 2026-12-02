use super::*;

impl Workspace {
    pub fn debug_objects(&self) {
        for id in self.tree.preorder() {
            let Ok(node) = self.tree.object(id) else {
                continue;
            };
            eprintln!(
                "object {:?} name={:?} rect=({:.1},{:.1},{:.1},{:.1}) z={} visible={}",
                id,
                self.object_name(id),
                node.rect().x,
                node.rect().y,
                node.rect().width,
                node.rect().height,
                node.z(),
                node.visible()
            );
        }
    }

    /// Rectangle available to a client surface after `content_inset`.
    ///
    /// `content_inset` is a style property: a map `{ top, right, bottom, left }`
    /// or a four-element array in that order. Values are clamped so the content
    /// area is at least 1x1. Objects without the property keep their full rect.
    #[must_use]
    pub fn content_rect(&self, id: ObjectId) -> Option<Rect> {
        let rect = self.tree.object(id).ok()?.rect();
        let Some(style) = self.styles.effective(id) else {
            return Some(rect);
        };
        let Some(value) = style.get("content_inset") else {
            return Some(rect);
        };
        let (top, right, bottom, left) = content_insets(value);
        let horizontal = (rect.width - 1.0).max(0.0);
        let left = left.clamp(0.0, horizontal);
        let right = right.clamp(0.0, (horizontal - left).max(0.0));
        let vertical = (rect.height - 1.0).max(0.0);
        let top = top.clamp(0.0, vertical);
        let bottom = bottom.clamp(0.0, (vertical - top).max(0.0));
        Some(Rect::new(
            rect.x + left,
            rect.y + top,
            (rect.width - left - right).max(1.0),
            (rect.height - top - bottom).max(1.0),
        ))
    }

    /// Whether Lua marked the window as maximized.
    ///
    /// This is read from the computed schema so the xdg configure can mirror
    /// the policy state. The actual maximized geometry still comes from Lua.
    #[must_use]
    pub(crate) fn window_maximized(&self, id: ObjectId) -> bool {
        self.shell
            .inspector()
            .get_computed(id, "maximized")
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
    }

    /// Whether Lua marked the window as fullscreen.
    ///
    /// Geometry remains Lua policy; the engine only mirrors the state into the
    /// xdg configure and lets a fullscreen window stack above the shell.
    #[must_use]
    pub(crate) fn window_fullscreen(&self, id: ObjectId) -> bool {
        self.shell
            .inspector()
            .get_computed(id, "fullscreen")
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
    }

    pub(crate) fn note_resize(&mut self, object: ObjectId) {
        if self.is_window(object) && !self.resized_windows.contains(&object) {
            self.resized_windows.push(object);
        }
    }

    /// Queues a visibility transition for a client window.
    ///
    /// Repeated transitions for one object collapse into the last value, so a
    /// hide-then-show sequence that never reached the client does not send an
    /// obsolete `Suspended` configure.
    pub(crate) fn note_visibility(&mut self, object: ObjectId, visible: bool) {
        if !self.is_window(object) {
            return;
        }
        if let Some(change) = self
            .visibility_changes
            .iter_mut()
            .find(|change| change.object == object)
        {
            change.visible = visible;
            return;
        }
        self.visibility_changes
            .push(VisibilityChange { object, visible });
    }

    /// Client windows whose Lua-driven visibility changed since the last drain.
    ///
    /// The compositor mirrors this into the protocol state: an advisory
    /// `xdg_toplevel` `Suspended` configure for Wayland and
    /// `_NET_WM_STATE_HIDDEN` for X11.
    /// Drops buffered tree events. Protocol state is the source of truth;
    /// the event log is diagnostic and must not grow for the whole session.
    pub(crate) fn drain_events(&mut self) {
        let _ = self.tree.take_events();
    }

    pub(crate) fn take_visibility_changes(&mut self) -> Vec<VisibilityChange> {
        std::mem::take(&mut self.visibility_changes)
    }

    /// Window objects whose Lua handler changed `rect` since the last drain.
    ///
    /// The compositor uses this to send a new `xdg_toplevel.configure`, so the
    /// client redraws at the new size instead of stretching the old texture.
    pub fn take_resized_windows(&mut self) -> Vec<ObjectId> {
        std::mem::take(&mut self.resized_windows)
    }

    /// Object ids that returned `{ close = true }` since the last drain.
    pub fn take_close_requests(&mut self) -> Vec<ObjectId> {
        std::mem::take(&mut self.close_requests)
    }

    /// Session actions queued by Lua `wm.session` since the last drain.
    pub fn take_session_actions(&mut self) -> Vec<SessionAction> {
        self.behavior.take_session_actions()
    }

    pub(crate) fn relayout(&mut self, width: f32, height: f32) -> Result<(), Box<dyn Error>> {
        self.refresh_styles()?;
        let scene = LayoutScene::from_tree(&self.tree, self.shell.inspector(), width, height);
        let assignments = self.layout.layout(&scene)?;
        let mut geometry = GeometryBatch::new();
        for assignment in assignments {
            geometry.push(GeometryProposal {
                target: self.effect_key(assignment.id)?,
                rect: assignment.rect,
            });
        }
        self.apply_geometry(&geometry)
    }
}
