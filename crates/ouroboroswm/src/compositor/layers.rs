use super::*;

/// A `zwlr_layer_shell_v1` surface mapped into the shared scene.
pub(super) struct LayerRecord {
    /// Protocol handle used to send configures.
    pub(super) surface: LayerSurface,
    pub(super) object: ObjectId,
    /// Index into [`State::outputs`].
    pub(super) output: usize,
    pub(super) namespace: String,
    pub(super) layer: Layer,
    pub(super) keyboard_interactivity: KeyboardInteractivity,
    /// A buffer has been attached and not yet removed.
    pub(super) mapped: bool,
    /// Size last sent in a `zwlr_layer_surface_v1.configure`.
    pub(super) configured: Option<(i32, i32)>,
}

/// What the current commit did to the surface's attached buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BufferCommit {
    Attached,
    Removed,
    Unchanged,
}

impl State {
    pub(super) fn layer_output_index(&self, output: Option<&WlOutput>) -> usize {
        let explicit = output
            .and_then(Output::from_resource)
            .and_then(|output| self.outputs.iter().position(|entry| entry.output == output));
        explicit.unwrap_or_else(|| {
            let rects: Vec<Rect> = self.outputs.iter().map(|entry| entry.rect).collect();
            output_index_for_point(&rects, self.cursor).unwrap_or(0)
        })
    }

    pub(super) fn layer_output_rect(&self, index: usize) -> Rect {
        self.outputs
            .get(index)
            .map_or_else(Rect::default, |entry| entry.rect)
    }

    pub(super) fn layer_output_name(&self, index: usize) -> String {
        self.outputs
            .get(index)
            .map_or_else(String::new, |entry| entry.info.name.clone())
    }

    fn layer_record_for_object(&self, object: ObjectId) -> Option<&LayerRecord> {
        self.layers.values().find(|record| record.object == object)
    }

    /// Whether a clicked object may take keyboard focus.
    ///
    /// Layer surfaces with `KeyboardInteractivity::None` must never be focused
    /// by the compositor. Every other object keeps the existing behavior.
    pub(super) fn accepts_click_focus(&self, object: ObjectId) -> bool {
        match self.layer_record_for_object(object) {
            Some(record) => record.keyboard_interactivity != KeyboardInteractivity::None,
            None => true,
        }
    }

    /// Mirrors the committed layer state into the object schema so Lua layout
    /// can read anchors, margins, exclusive zones and the output name.
    pub(super) fn set_layer_attributes(
        &mut self,
        object: ObjectId,
        namespace: &str,
        output_name: &str,
        state: LayerSurfaceCachedState,
    ) -> bool {
        apply_layer_attributes(&mut self.workspace, object, namespace, output_name, state)
    }

    /// Applies committed layer geometry and sends a configure when the
    /// compositor-chosen size changed.
    pub(super) fn commit_layer(
        &mut self,
        surface: &WlSurface,
        object: ObjectId,
        buffer: BufferCommit,
    ) {
        let Some(record) = self.layers.get(surface) else {
            return;
        };
        let layer_surface = record.surface.clone();
        let output_index = record.output;
        let namespace = record.namespace.clone();
        let was_mapped = record.mapped;
        let previous_interactivity = record.keyboard_interactivity;
        let mut state = layer_surface.with_cached_state(|state| *state);
        let layer = record.layer;
        // The role handler stores the requested layer in pending state before
        // the first commit; keep the object in the requested band meanwhile.
        if !was_mapped && record.configured.is_none() {
            state.layer = layer;
        }
        let output_rect = self.layer_output_rect(output_index);
        let output_name = self.layer_output_name(output_index);
        let rect = layer_placement(
            output_rect,
            (state.size.w, state.size.h),
            state.anchor,
            state.margin,
        );
        self.set_layer_attributes(object, &namespace, &output_name, state);
        if let Err(error) = self.workspace.apply_geometry_proposal(object, rect) {
            eprintln!("cannot place layer surface: {error}");
        }
        if let Err(error) = self.workspace.tree.set_z(object, layer_z(state.layer)) {
            eprintln!("cannot stack layer surface: {error}");
        }

        let desired = (
            rect.width.round().max(0.0) as i32,
            rect.height.round().max(0.0) as i32,
        );
        let needs_configure = self
            .layers
            .get(surface)
            .and_then(|record| record.configured)
            != Some(desired);
        if needs_configure {
            layer_surface.with_pending_state(|pending| {
                pending.size = Some(Size::<i32, Logical>::new(desired.0, desired.1));
            });
            let _ = layer_surface.send_configure();
        }

        let mapped = match buffer {
            BufferCommit::Attached => true,
            BufferCommit::Removed => false,
            BufferCommit::Unchanged => was_mapped,
        };
        if let Some(record) = self.layers.get_mut(surface) {
            record.layer = state.layer;
            record.keyboard_interactivity = state.keyboard_interactivity;
            record.configured = Some(desired);
            record.mapped = mapped;
        }
        if let Err(error) = self.workspace.tree.set_visible(object, mapped) {
            eprintln!("cannot map layer surface: {error}");
        }

        if !self.accepts_click_focus(object)
            && self
                .keyboard
                .current_focus()
                .as_ref()
                .is_some_and(|focus| focus.is_wl_surface(surface))
        {
            self.set_keyboard_focus(None, Serial::from(0));
        }
        let exclusive = state.keyboard_interactivity == KeyboardInteractivity::Exclusive;
        let above_windows = matches!(state.layer, Layer::Top | Layer::Overlay);
        if mapped
            && (!was_mapped || previous_interactivity != KeyboardInteractivity::Exclusive)
            && exclusive
            && above_windows
        {
            // On-demand focus is intentionally left to Lua/pointer policy.
            self.set_keyboard_focus(Some(FocusTarget::Wayland(surface.clone())), Serial::from(0));
        }
        self.sync_fractional_scale(surface);
    }
}

/// Writes an inspector value only when it actually changed.
///
/// Protocol-derived layer attributes use source values (like `window.title`)
/// so they appear in layout snapshots and the inspector without fighting the
/// cascade's computed map.
fn set_inspector_value(
    inspector: &mut Inspector,
    object: ObjectId,
    name: &str,
    value: serde_json::Value,
) -> bool {
    if inspector.get(object, name).ok().as_ref() == Some(&value) {
        return false;
    }
    match inspector.set(object, name, value) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("cannot set layer attribute `{name}`: {error}");
            false
        }
    }
}

/// Mirrors committed layer state into the `layer` schema.
pub(super) fn apply_layer_attributes(
    workspace: &mut Workspace,
    object: ObjectId,
    namespace: &str,
    output_name: &str,
    state: LayerSurfaceCachedState,
) -> bool {
    let strut = layer_strut(
        state.anchor,
        state.exclusive_zone,
        state.exclusive_edge,
        state.margin,
    );
    let mut changed = false;
    {
        let inspector = workspace.shell.inspector_mut();
        changed |= set_inspector_value(inspector, object, "namespace", json!(namespace));
        changed |= set_inspector_value(inspector, object, "layer", json!(layer_name(state.layer)));
        changed |= set_inspector_value(
            inspector,
            object,
            "anchors",
            json!(anchor_names(state.anchor)),
        );
        changed |= set_inspector_value(inspector, object, "margin_top", json!(state.margin.top));
        changed |=
            set_inspector_value(inspector, object, "margin_right", json!(state.margin.right));
        changed |= set_inspector_value(
            inspector,
            object,
            "margin_bottom",
            json!(state.margin.bottom),
        );
        changed |= set_inspector_value(inspector, object, "margin_left", json!(state.margin.left));
        changed |= set_inspector_value(
            inspector,
            object,
            "exclusive_zone",
            json!(exclusive_zone_value(state.exclusive_zone)),
        );
        changed |= set_inspector_value(
            inspector,
            object,
            "exclusive_edge",
            json!(strut.map_or("", |(edge, _)| edge_name(edge))),
        );
        changed |= set_inspector_value(
            inspector,
            object,
            "exclusive_inset",
            json!(strut.map_or(0, |(_, inset)| inset)),
        );
        changed |= set_inspector_value(
            inspector,
            object,
            "keyboard_interactivity",
            json!(keyboard_interactivity_name(state.keyboard_interactivity)),
        );
        changed |= set_inspector_value(inspector, object, "output", json!(output_name));
    }
    if changed && let Err(error) = workspace.refresh_styles() {
        eprintln!("cannot refresh layer styles: {error}");
    }
    changed
}

/// What the committed `wl_surface` state says about the attached buffer.
///
/// This must run before `capture_buffer`, which removes the buffer from the
/// current surface state.
pub(super) fn buffer_commit(surface: &WlSurface) -> BufferCommit {
    with_states(surface, |states| {
        match &states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .buffer
        {
            Some(BufferAssignment::NewBuffer(_)) => BufferCommit::Attached,
            Some(BufferAssignment::Removed) => BufferCommit::Removed,
            None => BufferCommit::Unchanged,
        }
    })
}
