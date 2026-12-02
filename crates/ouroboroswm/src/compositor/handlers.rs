use super::*;

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        // XWayland is inserted with `XWaylandClientData`; every normal client
        // gets `ClientState`. Both expose the compositor client state Smithay
        // expects for surface commits.
        if let Some(data) = client.get_data::<XWaylandClientData>() {
            return &data.compositor_state;
        }
        &client
            .get_data::<ClientState>()
            .expect("clients are inserted with ClientState")
            .compositor_state
    }

    fn new_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
        self.mark_dirty();
        self.track_subsurface(surface, parent);
    }

    fn commit(&mut self, surface: &WlSurface) {
        self.mark_dirty();
        // A committed child surface is not a scene object; resolve the owning
        // toplevel/popup/layer through the parent chain so its buffer joins the
        // same window draw list.
        let root = self
            .windows
            .get(surface)
            .copied()
            .or_else(|| self.root_object_for_surface(surface));
        // `on_commit_buffer_handler` and `capture_buffer` consume the committed
        // buffer, so read the layer mapping transition first.
        let layer_buffer = self
            .layers
            .contains_key(surface)
            .then(|| buffer_commit(surface));
        // `on_commit_buffer_handler` consumes `SurfaceAttributes::buffer`, so
        // the shm copy must happen first.
        if let (true, Some(object)) = (self.copy_shm, root) {
            capture_buffer(self, surface, object);
        }
        capture_dnd_icon(self, surface);
        if self.copy_shm {
            let current_cursor = matches!(
                &self.cursor_status,
                CursorImageStatus::Surface(cursor) if cursor == surface
            );
            let roleless = with_states(surface, |states| states.role.is_none());
            if current_cursor || roleless {
                capture_cursor_surface(self, surface, current_cursor);
            }
        }
        on_commit_buffer_handler::<Self>(surface);
        // Smithay invokes this handler only after the surface's cached state
        // was applied: immediately for a desync subsurface, together with the
        // parent commit for a sync one. Recording here therefore selects the
        // protocol-visible position/state for both modes.
        self.apply_subsurface_state(surface);

        let Some(object) = self.windows.get(surface).copied() else {
            return;
        };
        if let Some(layer_buffer) = layer_buffer {
            self.commit_layer(surface, object, layer_buffer);
            return;
        }
        let (title, app_id) = with_states(surface, |states| {
            let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>() else {
                return (None, None);
            };
            let data = data.lock().expect("toplevel data lock");
            (data.title.clone(), data.app_id.clone())
        });
        if let Some(title) = title {
            let changed = self
                .workspace
                .shell
                .inspector()
                .get(object, "title")
                .is_ok_and(|current| current != json!(title));
            if changed {
                let _ = self
                    .workspace
                    .shell
                    .inspector_mut()
                    .set(object, "title", json!(title));
                if let Err(error) = self.workspace.refresh_styles() {
                    eprintln!("cannot refresh window title style: {error}");
                }
            }
        }
        if let Some(app_id) = app_id {
            let changed = self
                .workspace
                .shell
                .inspector()
                .get(object, "app_id")
                .is_ok_and(|current| current != json!(app_id));
            if changed {
                let _ = self
                    .workspace
                    .shell
                    .inspector_mut()
                    .set(object, "app_id", json!(app_id));
                if app_id.is_empty() {
                    if let Err(error) = self.workspace.refresh_styles() {
                        eprintln!("cannot refresh window app_id style: {error}");
                    }
                } else if let Err(error) = self.workspace.assign_window_name(object, &app_id) {
                    eprintln!("cannot apply window overrides: {error}");
                }
            }
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        // Smithay drops constraint data with the surface; drop our parallel
        // bookkeeping (including the frozen lock position) with it.
        self.constraints.remove(surface);
        self.fractional_scales.remove(surface);
        self.cursor_candidates.remove(surface);
        if matches!(&self.cursor_status, CursorImageStatus::Surface(cursor) if cursor == surface) {
            self.cursor_status = CursorImageStatus::default_named();
            self.cursor_surface_frame = None;
        }
        // Subsurface records are keyed by the child surface and must not
        // survive it; descendants of a destroyed parent are dropped too.
        self.forget_subsurface(surface);
        // Layer surfaces normally clean up in `layer_destroyed`; a client that
        // destroys the `wl_surface` first must not leave a stale mapping/object.
        if let Some(record) = self.layers.remove(surface) {
            if self
                .popup_grab
                .as_ref()
                .and_then(|grab| grab.parent.as_ref())
                == Some(surface)
                && let Some(grab) = self.popup_grab.take()
            {
                grab.surface.send_popup_done();
            }
            if self
                .keyboard
                .current_focus()
                .as_ref()
                .is_some_and(|focus| focus.is_wl_surface(surface))
            {
                self.set_keyboard_focus(None, Serial::from(0));
            }
            self.windows.remove(surface);
            let _ = self.workspace.tree.remove(record.object);
        }
        // XWayland may destroy the rendering surface while the X11 window is
        // still alive. Drop only the Wayland mapping; the X11 object is
        // removed by `destroyed_window`.
        if let Some(x11) = self.x11_surface_for_wl(surface) {
            self.xwayland.forget_wl(surface);
            self.windows.remove(surface);
            if self
                .keyboard
                .current_focus()
                .as_ref()
                .is_some_and(|focus| focus.is_x11_window(x11.window_id()))
            {
                self.set_keyboard_focus(None, Serial::from(0));
            }
        }
        // A destroyed surface never receives keyboard `leave`, so the
        // text-input focus would otherwise keep pointing at a dead surface.
        // Check keyboard focus as the authority; the mirror must not emit
        // protocol events for a surface that is no longer focused.
        if self
            .keyboard
            .current_focus()
            .as_ref()
            .is_some_and(|focus| focus.is_wl_surface(surface))
        {
            let text_input = self.seat.text_input();
            text_input.leave();
            text_input.set_focus(None);
        }
        self.text_input_focus.blur(surface);
    }
}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        advertise_server_side_decoration(&toplevel);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        // We always draw the frame, even if a client asks for CSD. Advertising
        // the opposite would give GTK/Firefox a second titlebar inside ours.
        advertise_server_side_decoration(&toplevel);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        advertise_server_side_decoration(&toplevel);
    }

    fn decoration_destroyed(&mut self, _toplevel: ToplevelSurface) {}
}

/// Maps an xdg resize edge to the stable string exposed as `event.edges`.
fn resize_edges_name(edges: xdg_toplevel::ResizeEdge) -> &'static str {
    use xdg_toplevel::ResizeEdge;
    match edges {
        ResizeEdge::Top => "top",
        ResizeEdge::Bottom => "bottom",
        ResizeEdge::Left => "left",
        ResizeEdge::Right => "right",
        ResizeEdge::TopLeft => "top_left",
        ResizeEdge::BottomLeft => "bottom_left",
        ResizeEdge::TopRight => "top_right",
        ResizeEdge::BottomRight => "bottom_right",
        ResizeEdge::None => "none",
        _ => "none",
    }
}

fn advertise_server_side_decoration(toplevel: &ToplevelSurface) {
    toplevel.with_pending_state(|state| {
        state.decoration_mode = Some(DecorationMode::ServerSide);
    });
    toplevel.send_configure();
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.mark_dirty();
        self.toplevels
            .insert(surface.wl_surface().clone(), surface.clone());
        let rect = Rect::new(100.0, 100.0, 800.0, 600.0);
        let mut final_rect = rect;
        let mut focused = false;
        let workspace = &mut self.workspace;
        match workspace
            .shell
            .spawn_window(&mut workspace.tree, Some(workspace.root), rect)
        {
            Ok(object) => {
                self.windows.insert(surface.wl_surface().clone(), object);
                if let Err(error) = self.workspace.refresh_styles() {
                    eprintln!("cannot refresh window styles: {error}");
                }
                if let Err(error) = self.workspace.dispatch_window_open(object) {
                    eprintln!("lua window_open failed: {error}");
                }
                if let Ok(node) = self.workspace.tree.object(object) {
                    final_rect = node.rect();
                }
                focused = self.workspace.tree.focused() == Some(object);
            }
            Err(error) => {
                eprintln!("failed to create window object: {error}");
            }
        }
        surface.with_pending_state(|state| {
            if focused {
                state.states.set(xdg_toplevel::State::Activated);
            }
            state.size = Some(Size::<i32, Logical>::new(
                final_rect.width.round() as i32,
                final_rect.height.round() as i32,
            ));
        });
        surface.send_configure();

        self.sync_fractional_scale(surface.wl_surface());
        if focused {
            self.set_keyboard_focus(
                Some(FocusTarget::Wayland(surface.wl_surface().clone())),
                Serial::from(0),
            );
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.mark_dirty();
        let Some(parent_surface) = surface.get_parent_surface() else {
            return;
        };
        self.spawn_popup_under(&parent_surface, &surface, positioner.get_geometry());
        let _ = surface.send_configure();
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, _serial: Serial) {
        let Some(object) = self.windows.get(surface.wl_surface()).copied() else {
            return;
        };
        let (x, y) = self.cursor;
        let focus_before = self.workspace.tree.focused();
        match self.workspace.dispatch_window_move_request(object, x, y) {
            Ok(outcome) if outcome.capture => {
                self.pending_client_drag = Some((object, focus_before));
            }
            Ok(_) => {}
            Err(error) => eprintln!("lua window_move_request failed: {error}"),
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        _serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let Some(object) = self.windows.get(surface.wl_surface()).copied() else {
            return;
        };
        let (x, y) = self.cursor;
        let edges = resize_edges_name(edges);
        let focus_before = self.workspace.tree.focused();
        match self
            .workspace
            .dispatch_window_resize_request(object, x, y, edges)
        {
            Ok(outcome) if outcome.capture => {
                self.pending_client_drag = Some((object, focus_before));
            }
            Ok(_) => {}
            Err(error) => eprintln!("lua window_resize_request failed: {error}"),
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let popup = surface.wl_surface().clone();
        let parent = surface.get_parent_surface();
        self.popup_grab = Some(PopupGrab {
            surface,
            parent,
            _seat: seat,
            _serial: serial,
        });
        self.set_keyboard_focus(Some(FocusTarget::Wayland(popup)), serial);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        _token: u32,
    ) {
        let Some(parent_surface) = surface.get_parent_surface() else {
            let _ = surface.send_configure();
            return;
        };
        let Some(parent_object) = self.windows.get(&parent_surface).copied() else {
            let _ = surface.send_configure();
            return;
        };
        let Some(object) = self.windows.get(surface.wl_surface()).copied() else {
            let _ = surface.send_configure();
            return;
        };
        let Ok(parent_rect) = self
            .workspace
            .tree
            .object(parent_object)
            .map(|object| object.rect())
        else {
            let _ = surface.send_configure();
            return;
        };
        let rect = popup_rect(parent_rect, &positioner.get_geometry());
        if let Err(error) = self.workspace.apply_geometry_proposal(object, rect) {
            eprintln!("failed to reposition popup: {error}");
        }
        let _ = surface.send_configure();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.mark_dirty();
        self.toplevels.remove(surface.wl_surface());
        self.forget_subsurface(surface.wl_surface());
        if self
            .keyboard
            .current_focus()
            .as_ref()
            .is_some_and(|focus| focus.is_wl_surface(surface.wl_surface()))
        {
            self.set_keyboard_focus(None, Serial::from(0));
        }
        if let Some(object) = self.windows.remove(surface.wl_surface()) {
            self.configured_windows.remove(&object);
            let _ = self.workspace.tree.remove(object);
        }
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        self.mark_dirty();
        self.forget_subsurface(surface.wl_surface());
        if self
            .popup_grab
            .as_ref()
            .is_some_and(|grab| grab.surface.wl_surface() == surface.wl_surface())
            && let Some(grab) = self.popup_grab.take()
        {
            self.set_keyboard_focus(
                grab.parent.clone().map(FocusTarget::Wayland),
                Serial::from(0),
            );
        }
        if let Some(object) = self.windows.remove(surface.wl_surface()) {
            let _ = self.workspace.tree.remove(object);
        }
    }
}

impl WlrLayerShellHandler for State {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        output: Option<WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        self.mark_dirty();
        let output_index = self.layer_output_index(output.as_ref());
        let output_name = self.layer_output_name(output_index);
        let output_rect = self.layer_output_rect(output_index);
        let wl_surface = surface.wl_surface().clone();

        // The initial configure belongs to the first surface commit: clients
        // set anchor/size/margin between `get_layer_surface` and that commit.
        let rect = Rect::new(output_rect.x, output_rect.y, 0.0, 0.0);
        let object = match self.workspace.shell.spawn_layer(
            &mut self.workspace.tree,
            Some(self.workspace.root),
            rect,
        ) {
            Ok(object) => object,
            Err(error) => {
                eprintln!("failed to create layer object: {error}");
                return;
            }
        };
        self.windows.insert(wl_surface.clone(), object);
        if let Some(entry) = self.outputs.get(output_index) {
            entry.output.enter(&wl_surface);
        }
        if let Err(error) = self.workspace.refresh_styles() {
            eprintln!("cannot refresh layer styles: {error}");
        }
        let mut state = surface.with_cached_state(|state| *state);
        state.layer = layer;
        self.set_layer_attributes(object, &namespace, &output_name, state);
        if let Err(error) = self.workspace.tree.set_z(object, layer_z(layer)) {
            eprintln!("cannot stack layer surface: {error}");
        }
        // A layer surface without a buffer has nothing to show and must not
        // steal pointer hits. The first mapped commit makes it visible.
        let _ = self.workspace.tree.set_visible(object, false);
        if !namespace.is_empty()
            && let Err(error) = self
                .workspace
                .name_object(object, format!("layer:{namespace}"))
        {
            eprintln!("cannot apply layer overrides: {error}");
        }
        self.layers.insert(
            wl_surface,
            LayerRecord {
                surface,
                object,
                output: output_index,
                namespace,
                layer,
                keyboard_interactivity: KeyboardInteractivity::None,
                mapped: false,
                configured: None,
            },
        );
    }

    fn new_popup(&mut self, parent: LayerSurface, popup: PopupSurface) {
        self.mark_dirty();
        let parent_surface = parent.wl_surface().clone();
        // `zwlr_layer_surface_v1.get_popup` only links the existing xdg popup
        // to its layer parent, so xdg-shell's early `new_popup` saw no parent.
        // Reuse the ordinary popup path now that the geometry is available.
        let geometry = with_states(popup.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgPopupSurfaceData>()
                .and_then(|data| data.lock().ok())
                .and_then(|data| data.server_pending)
                .map_or_else(Rectangle::<i32, Logical>::default, |state| state.geometry)
        });
        self.spawn_popup_under(&parent_surface, &popup, geometry);
        let _ = popup.send_configure();
    }

    fn ack_configure(&mut self, surface: WlSurface, configure: LayerSurfaceConfigure) {
        self.mark_dirty();
        let Some(record) = self.layers.get(&surface) else {
            return;
        };
        let layer_surface = record.surface.clone();
        let object = record.object;
        let output_index = record.output;
        let namespace = record.namespace.clone();
        let state = layer_surface.with_cached_state(|state| *state);
        let size = configure
            .state
            .size
            .map_or((state.size.w, state.size.h), |size| (size.w, size.h));
        let rect = layer_placement(
            self.layer_output_rect(output_index),
            size,
            state.anchor,
            state.margin,
        );
        if let Err(error) = self.workspace.apply_geometry_proposal(object, rect) {
            eprintln!("cannot place acknowledged layer surface: {error}");
        }
        let output_name = self.layer_output_name(output_index);
        self.set_layer_attributes(object, &namespace, &output_name, state);
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        self.mark_dirty();
        let wl_surface = surface.wl_surface().clone();
        self.forget_subsurface(&wl_surface);
        if self
            .popup_grab
            .as_ref()
            .and_then(|grab| grab.parent.as_ref())
            == Some(&wl_surface)
            && let Some(grab) = self.popup_grab.take()
        {
            grab.surface.send_popup_done();
        }
        if self
            .keyboard
            .current_focus()
            .as_ref()
            .is_some_and(|focus| focus.is_wl_surface(&wl_surface))
        {
            self.set_keyboard_focus(None, Serial::from(0));
        }
        self.layers.remove(&wl_surface);
        if let Some(object) = self.windows.remove(&wl_surface) {
            let _ = self.workspace.tree.remove(object);
        }
    }
}

impl SeatHandler for State {
    type KeyboardFocus = FocusTarget;
    type PointerFocus = FocusTarget;
    type TouchFocus = FocusTarget;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, _seat: &Seat<Self>, focused: Option<&FocusTarget>) {
        // Keyboard focus is authoritative; text-input enter/leave are emitted
        // by Smithay inside `KeyboardHandle::set_focus`. Keep the mirror in
        // sync for destruction cleanup and tests.
        let surface = focused
            .and_then(smithay::wayland::seat::WaylandFocus::wl_surface)
            .map(std::borrow::Cow::into_owned);
        self.text_input_focus.sync(surface);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        if let CursorImageStatus::Surface(surface) = &image {
            let (hotspot_x, hotspot_y) = cursor_hotspot(surface);
            let frame = self
                .cursor_candidates
                .remove(surface)
                .or_else(|| {
                    self.cursor_surface_frame
                        .take()
                        .filter(|frame| &frame.surface == surface)
                })
                .map(|mut frame| {
                    frame.hotspot_x = hotspot_x * frame.scale;
                    frame.hotspot_y = hotspot_y * frame.scale;
                    frame
                });
            self.cursor_surface_frame = frame;
        }
        // Keep the last client-surface frame: clients commonly reuse the same
        // cursor surface and do not recommit its buffer when the pointer
        // switches back to it. It is dropped on surface destruction.
        self.cursor_status = image;
        self.mark_dirty();
    }
}

impl TextInputActivation for State {}

impl InputMethodHandler for State {
    fn new_popup(&mut self, _surface: InputMethodPopup) {
        // IME popups are client-provided UI. Text-input routing (enter/leave,
        // committed text, preedit, surrounding text and cursor rectangles)
        // does not depend on the compositor mapping them into the scene.
    }

    fn dismiss_popup(&mut self, _surface: InputMethodPopup) {}

    fn popup_repositioned(&mut self, _surface: InputMethodPopup) {}

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        ime_parent_geometry(self.surface_geometry(parent))
    }
}

impl PointerConstraintsHandler for State {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        self.constraints.insert(
            surface.clone(),
            PointerConstraintRecord {
                pointer: pointer.clone(),
                locked_at: None,
            },
        );

        // Activate immediately when the pointer already focuses the surface and
        // sits inside the requested region. Otherwise motion activates it.
        if pointer
            .current_focus()
            .as_ref()
            .is_some_and(|focus| focus.is_wl_surface(surface))
            && let Some(geometry) = self.surface_geometry(surface)
        {
            let local = Point::new(self.cursor.0, self.cursor.1) - geometry.loc;
            if let Some(active) =
                activate_constraint_if_inside(surface, pointer, local, geometry.size)
                && active.kind == ConstraintKind::Locked
                && let Some(record) = self.constraints.get_mut(surface)
            {
                record.locked_at = Some(local);
            }
        }
    }

    fn remove_constraint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        constraint_remove: ConstraintRemove,
    ) {
        match constraint_remove {
            ConstraintRemove::Destroyed(_) => {
                self.constraints.remove(surface);
            }
            ConstraintRemove::PointerLeave(_) => {
                // Smithay deactivates on leave. Oneshot constraints are gone
                // from the surface data; persistent ones stay registered and
                // reactivate when the pointer re-enters.
                let still_registered =
                    with_pointer_constraint(surface, pointer, |constraint| constraint.is_some());
                if still_registered {
                    if let Some(record) = self.constraints.get_mut(surface) {
                        record.locked_at = None;
                    }
                } else {
                    self.constraints.remove(surface);
                }
            }
        }
    }
}

impl OutputHandler for State {}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        if dmabuf_supported(&dmabuf) {
            let _ = notifier.successful::<State>();
        } else {
            notifier.failed();
        }
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}
