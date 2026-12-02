use super::*;

impl Protocol {
    pub(crate) fn take_reloaded(&mut self) -> bool {
        std::mem::take(&mut self.reloaded)
    }

    /// Re-reads the Lua file when its mtime changes. Failures keep the current
    /// workspace, so a broken edit never kills a live session.
    pub(crate) fn poll_config(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(path) = self.config_path.as_deref() else {
            return Ok(());
        };
        let modified = match std::fs::metadata(path).and_then(|metadata| metadata.modified()) {
            Ok(modified) => modified,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if self.config_modified.take().is_some() {
                    eprintln!(
                        "config {} disappeared; keeping the current workspace",
                        path.display()
                    );
                }
                return Ok(());
            }
            Err(error) => {
                eprintln!("cannot stat config {}: {error}", path.display());
                return Ok(());
            }
        };
        if self.config_modified == Some(modified) {
            return Ok(());
        }

        let source = match std::fs::read_to_string(path) {
            Ok(source) => source,
            Err(error) => {
                eprintln!("cannot reload config {}: {error}", path.display());
                return Ok(());
            }
        };
        let overrides = self.state.workspace.overrides().clone();
        let overrides_path = self
            .state
            .workspace
            .overrides_path()
            .map(std::path::Path::to_path_buf);
        let asset_root = self
            .config_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let mut workspace = Workspace::with_source_and_assets(
            &self.desktop,
            &source,
            overrides,
            overrides_path,
            asset_root,
        )?;

        let snapshots = self.window_snapshots();
        // Build the new mapping off to the side: any failure below must leave
        // the live session's windows untouched.
        let mut new_windows = HashMap::new();
        let mut new_x11 = Vec::new();
        for snapshot in snapshots {
            let type_id = match workspace
                .shell
                .inspector()
                .registry()
                .id_by_name(&snapshot.type_name)
            {
                Ok(type_id) => type_id,
                Err(error) => {
                    eprintln!(
                        "cannot restore surface as `{}` after reload: {error}",
                        snapshot.type_name
                    );
                    continue;
                }
            };
            let id = workspace.shell.spawn(
                &mut workspace.tree,
                type_id,
                Some(workspace.root),
                snapshot.rect,
            )?;
            {
                let inspector = workspace.shell.inspector_mut();
                for (name, value) in snapshot.attributes {
                    inspector.set(id, &name, value)?;
                }
            }
            workspace.tree.set_z(id, snapshot.z)?;
            workspace.tree.set_visible(id, snapshot.visible)?;
            if let Some(name) = snapshot.name {
                workspace.name_object(id, name)?;
            }
            match snapshot.surface {
                SnapshotSurface::Wayland(surface) => {
                    new_windows.insert(surface, id);
                }
                SnapshotSurface::X11(window) => {
                    new_x11.push((window, id));
                }
            }
        }
        // Style and layout can still fail; only commit protocol mappings after
        // the candidate workspace is fully valid, otherwise the old tree would
        // keep IDs from a workspace that never became active.
        workspace.refresh_styles()?;
        workspace.resize(self.desktop.width, self.desktop.height)?;
        self.state.windows = new_windows;
        for (window, id) in &new_x11 {
            self.state.xwayland.bind_object(*window, *id);
        }
        // Layer surfaces keep their protocol records across a reload; only the
        // scene object IDs are recreated by the restore above.
        for (surface, record) in &mut self.state.layers {
            if let Some(object) = self.state.windows.get(surface) {
                record.object = *object;
            }
        }
        // X11 windows that are already associated with a `wl_surface` also
        // appear in `windows`; keep the XWM bookkeeping pointing at the new
        // object so configure/close routing survives the reload.
        self.state.xwayland.sync_objects(&self.state.windows);

        println!("reloaded config {}", path.display());
        self.state.workspace = workspace;
        self.state.pending.clear();
        // A gesture sequence cannot survive a new behavior runtime: its Lua
        // closure is gone, and forwarding the rest to Smithay would inject a
        // begin-less sequence. Drop the route; the next begin starts clean.
        self.gesture_route = GestureRoute::Idle;
        // Touch slots point at old ObjectIds; a new tree cannot resume them.
        self.touch_lua.clear();
        // Hover state belongs to the old tree as well.
        self.lua_hover = None;
        self.last_click = None;
        self.config_modified = Some(modified);
        self.reloaded = true;
        // Restored windows get fresh object ids and the persisted `visible`
        // value is applied directly, without Lua window actions. Reconfigure
        // every client so a window that is now visible drops a stale
        // `Suspended`/`_NET_WM_STATE_HIDDEN` from before the reload.
        self.resync_window_configures();
        self.mark_dirty();
        Ok(())
    }

    fn window_snapshots(&self) -> Vec<WindowSnapshot> {
        let workspace = &self.state.workspace;
        let inspector = workspace.shell.inspector();
        let registry = inspector.registry();
        let mut snapshots = Vec::new();
        let mut push = |surface: SnapshotSurface, object: ObjectId| {
            let Ok(type_id) = inspector.bound_type(object) else {
                return;
            };
            let Ok(type_name) = registry.name(type_id) else {
                return;
            };
            let Ok(node) = workspace.tree.object(object) else {
                return;
            };
            let Ok(attributes) = inspector.source(object) else {
                return;
            };
            snapshots.push(WindowSnapshot {
                surface,
                type_name: type_name.to_owned(),
                name: workspace.object_name(object).map(str::to_owned),
                rect: node.rect(),
                z: node.z(),
                visible: node.visible(),
                attributes: attributes.clone(),
            });
        };
        let mut covered: HashSet<ObjectId> = HashSet::new();
        for (surface, object) in &self.state.windows {
            covered.insert(*object);
            push(SnapshotSurface::Wayland(surface.clone()), *object);
        }
        // X11 windows that have not received a `wl_surface` yet are not in the
        // Wayland map but still own objects and must survive a reload.
        for (object, window) in self.state.x11_hit_targets() {
            if covered.insert(object) {
                push(SnapshotSurface::X11(window), object);
            }
        }
        snapshots
    }

    /// Flushes pending inspector edits (called on clean shutdown).
    pub(crate) fn flush_autosave(&mut self) {
        if !self.state.workspace.overrides().is_dirty() {
            return;
        }
        if let Err(error) = self.state.workspace.save_overrides_now() {
            eprintln!("cannot save inspector overrides: {error}");
        }
    }
}
