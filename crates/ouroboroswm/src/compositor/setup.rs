use super::*;
use smithay::backend::allocator::{Format, Fourcc, Modifier};

impl Protocol {
    pub(crate) fn new(desktop: &DesktopConfig, copy_shm: bool) -> Result<Self, Box<dyn Error>> {
        Self::new_with_output(desktop, copy_shm, None)
    }

    /// Output frontends always need client shm frames copied into textures.
    /// Keep this separate from [`Protocol::new`] so a presentation path cannot
    /// accidentally build a protocol frontend that drops every buffer.
    #[allow(dead_code)] // covered by `output_protocols_copy_client_shm_buffers`
    pub(crate) fn new_for_output(
        desktop: &DesktopConfig,
        output_info: Option<OutputInfo>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::new_with_output(desktop, true, output_info)
    }

    /// Creates the protocol frontend with an explicit hardware output. The
    /// headless and windowed modes keep using [`Protocol::new`].
    pub(crate) fn new_with_output(
        desktop: &DesktopConfig,
        copy_shm: bool,
        output_info: Option<OutputInfo>,
    ) -> Result<Self, Box<dyn Error>> {
        let outputs: Vec<OutputInfo> = output_info.into_iter().collect();
        Self::new_multi_output(desktop, copy_shm, &outputs)
    }

    /// Creates the protocol frontend with one `wl_output` global per output.
    ///
    /// `desktop` is normalized to the bounding box of the output viewports, so
    /// the Lua layout and hit-testing see one shared global desktop. An empty
    /// slice keeps the headless single-output default.
    pub(crate) fn new_multi_output(
        desktop: &DesktopConfig,
        copy_shm: bool,
        outputs: &[OutputInfo],
    ) -> Result<Self, Box<dyn Error>> {
        let desktop = normalize_desktop(desktop, outputs);
        let workspace = Workspace::new(&desktop)?;
        Self::new_inner(&desktop, copy_shm, outputs, workspace, None, None)
    }

    /// Creates a frontend driven by a real config file and persisted overrides.
    pub(crate) fn new_configured(
        desktop: &DesktopConfig,
        copy_shm: bool,
        output_info: Option<OutputInfo>,
        source: String,
        paths: &ConfigPaths,
        overrides: Overrides,
    ) -> Result<Self, Box<dyn Error>> {
        let outputs: Vec<OutputInfo> = output_info.into_iter().collect();
        Self::new_configured_multi(desktop, copy_shm, &outputs, source, paths, overrides)
    }

    /// Config-file frontend with one `wl_output` global per output.
    pub(crate) fn new_configured_multi(
        desktop: &DesktopConfig,
        copy_shm: bool,
        outputs: &[OutputInfo],
        source: String,
        paths: &ConfigPaths,
        overrides: Overrides,
    ) -> Result<Self, Box<dyn Error>> {
        let desktop = normalize_desktop(desktop, outputs);
        let asset_root = paths.base.parent().map(Path::to_path_buf);
        let workspace = Workspace::with_source_and_assets(
            &desktop,
            &source,
            overrides,
            Some(paths.overrides.clone()),
            asset_root,
        )?;
        let modified = std::fs::metadata(&paths.base)
            .and_then(|metadata| metadata.modified())
            .ok();
        Self::new_inner(
            &desktop,
            copy_shm,
            outputs,
            workspace,
            Some(paths.base.clone()),
            modified,
        )
    }

    fn new_inner(
        desktop: &DesktopConfig,
        copy_shm: bool,
        outputs: &[OutputInfo],
        workspace: Workspace,
        config_path: Option<PathBuf>,
        config_modified: Option<SystemTime>,
    ) -> Result<Self, Box<dyn Error>> {
        let display: Display<State> = Display::new()?;
        let dh = display.handle();

        let compositor_state = CompositorState::new::<State>(&dh);
        let layouts: Vec<OutputInfo> = if outputs.is_empty() {
            vec![headless_output(desktop)]
        } else {
            outputs.to_vec()
        };
        let mut output_entries = Vec::with_capacity(layouts.len());
        for info in layouts {
            output_entries.push(create_output_entry(&dh, info));
        }
        let shm_state = ShmState::new::<State>(
            &dh,
            vec![wl_shm::Format::Argb8888, wl_shm::Format::Xrgb8888],
        );
        // Compatibility dmabuf path: advertise only linear ARGB/XRGB, which
        // the renderer imports through Vulkan external memory and copies into
        // an owned texture.
        let mut dmabuf_state = DmabufState::new();
        let dmabuf_global = dmabuf_state.create_global::<State>(
            &dh,
            [
                Format {
                    code: Fourcc::Argb8888,
                    modifier: Modifier::Linear,
                },
                Format {
                    code: Fourcc::Xrgb8888,
                    modifier: Modifier::Linear,
                },
            ],
        );
        let xdg_shell_state = XdgShellState::new::<State>(&dh);
        let decoration_state = XdgDecorationState::new::<State>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<State>(&dh);
        PointerConstraintsState::new::<State>(&dh);
        FractionalScaleManagerState::new::<State>(&dh);
        // Required so XWayland can associate its rendering `wl_surface` with
        // the X11 window the XWM manages.
        let xwayland_shell_state = XWaylandShellState::new::<State>(&dh);
        // Text-input v3 and the matching input-method v2 global. Registering
        // both is what makes the routing protocol-correct: Smithay forwards an
        // input method's commit_string / preedit_string / delete_surrounding_text
        // to the focused text-input client, and the client's surrounding text,
        // content hints, cursor rectangle and text-change cause back to the
        // input method. Keyboard focus drives enter/leave itself.
        TextInputManagerState::new::<State>(&dh);
        InputMethodManagerState::new::<State, _>(&dh, |_client| true);
        let data_device_state = DataDeviceState::new::<State>(&dh);
        let primary_selection_state = PrimarySelectionState::new::<State>(&dh);
        let wlr_data_control =
            WlrDataControlState::new::<State, _>(&dh, Some(&primary_selection_state), |_client| {
                true
            });
        let ext_data_control =
            ExtDataControlState::new::<State, _>(&dh, Some(&primary_selection_state), |_client| {
                true
            });
        let screencopy = ScreencopyState::new::<State>(&dh);
        // `zwp_tablet_manager_v2` advertises tablets and tools on the seat. The
        // `--drm` libinput pump registers devices/tools; focus and forwarding
        // stay compositor-side, like pointer/touch.
        let tablet_manager_state = TabletManagerState::new::<State>(&dh);
        // `zwp_pointer_gestures_v1` is the client path for touchpad gestures.
        // libinput gestures arrive from the DRM backend; the compositor either
        // gives the sequence to Lua's `on_gesture` or forwards it here.
        let pointer_gestures_state = PointerGesturesState::new::<State>(&dh);
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&dh, "seat0");
        let keyboard = seat.add_keyboard(XkbConfig::default(), 200, 25)?;
        let pointer = seat.add_pointer();
        let touch = seat.add_touch();

        let state = State {
            compositor_state,
            xdg_shell_state,
            _decoration_state: decoration_state,
            layer_shell_state,
            shm_state,
            dmabuf_state,
            _dmabuf_global: dmabuf_global,
            screencopy,
            seat_state,
            seat,
            _tablet_manager_state: tablet_manager_state,
            _pointer_gestures_state: pointer_gestures_state,
            keyboard,
            pointer,
            touch,
            workspace,
            outputs: output_entries,
            windows: HashMap::new(),
            subsurfaces: HashMap::new(),
            configured_windows: HashMap::new(),
            pending_client_drag: None,
            layers: HashMap::new(),
            toplevels: HashMap::new(),
            pending: Vec::new(),
            fractional_scales: HashMap::new(),
            pending_removals: HashSet::new(),
            copy_shm,
            cursor: (0.0, 0.0),
            cursor_status: CursorImageStatus::default_named(),
            cursor_surface_frame: None,
            cursor_candidates: HashMap::new(),
            popup_grab: None,
            constraints: HashMap::new(),
            text_input_focus: FocusState::default(),
            display_handle: dh.clone(),
            data_device_state,
            primary_selection_state,
            wlr_data_control,
            ext_data_control,
            dnd_icon: None,
            dnd_icon_frame: None,
            dnd_from_touch: false,
            touch_dnd_pos: None,
            xwayland_shell_state,
            xwayland: XWaylandState::default(),
            dirty: false,
        };
        if std::env::var_os("OUROBOROSWM_INPUT_DEBUG").is_some() {
            state.workspace.debug_objects();
        }
        let listener = ListeningSocket::bind_auto("wayland", 1..33)?;
        if let Some(socket) = listener.socket_name() {
            set_child_environment("WAYLAND_DISPLAY", &socket.to_string_lossy());
        }
        let inspector = if config_path.is_some() {
            match crate::ipc::InspectorServer::new() {
                Ok(Some(server)) => {
                    println!("OuroborosWM inspector IPC — {}", server.path().display());
                    Some(server)
                }
                Ok(None) => None,
                Err(error) => {
                    eprintln!("cannot start inspector IPC: {error}");
                    None
                }
            }
        } else {
            None
        };

        Ok(Self {
            display,
            listener,
            state,
            desktop: desktop.clone(),
            serial: 1,
            start: Instant::now(),
            config_path,
            config_modified,
            reloaded: false,
            consumed_keys: HashSet::new(),
            keyboard_pressed: HashSet::new(),
            repeat_key: None,
            inspector_pressed: false,
            lua_pressed: None,
            last_click: None,
            pointer_capture: None,
            lua_hover: None,
            touch_lua: std::collections::HashMap::new(),
            lua_keys: HashSet::new(),
            alt_pressed: false,
            ctrl_pressed: false,
            shift_pressed: false,
            super_pressed: false,
            gesture_route: GestureRoute::Idle,
            xwayland_host: None,
            inspector,
            dirty: true,
        })
    }
}
