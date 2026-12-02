use super::*;

impl Workspace {
    /// Builds the default workspace, with geometry driven by the shipped
    /// `assets/default.lua` layout function.
    pub fn new(desktop: &DesktopConfig) -> Result<Self, Box<dyn Error>> {
        Self::with_layout(desktop, DEFAULT_LAYOUT)
    }

    /// Builds a workspace from the UI declarations and layout engine compiled
    /// from `layout_source`.
    ///
    /// Sources without `ui()` keep the Rust fallback panel/theme so existing
    /// custom layout-only configs continue to work.
    pub fn with_layout(
        desktop: &DesktopConfig,
        layout_source: &str,
    ) -> Result<Self, Box<dyn Error>> {
        Self::with_source(
            desktop,
            layout_source,
            Overrides::default(),
            None::<PathBuf>,
        )
    }

    /// Builds a workspace from a config source plus persisted inspector edits.
    pub fn with_source(
        desktop: &DesktopConfig,
        layout_source: &str,
        overrides: Overrides,
        overrides_path: Option<PathBuf>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::with_source_and_assets(
            desktop,
            layout_source,
            overrides,
            overrides_path,
            None::<PathBuf>,
        )
    }

    /// Like [`Workspace::with_source`], with an asset root for `wm.material`.
    pub fn with_source_and_assets(
        desktop: &DesktopConfig,
        layout_source: &str,
        overrides: Overrides,
        overrides_path: Option<PathBuf>,
        asset_root: Option<PathBuf>,
    ) -> Result<Self, Box<dyn Error>> {
        let mut tree = ObjectTree::new();
        let root = tree.create(None, Rect::new(0.0, 0.0, desktop.width, desktop.height))?;

        let mut shell = Shell::new()?;
        let ui = UiConfig::load_with_assets(layout_source, asset_root)?;
        let mut names = HashMap::new();
        let mut declarations = HashMap::new();
        let mut behavior = BehaviorRuntime::empty();
        let mut images = Vec::new();
        let styles = if ui.is_empty() {
            let panel = shell.spawn_panel(
                &mut tree,
                Some(root),
                Rect::new(0.0, 0.0, desktop.width, desktop.panel_height),
            )?;
            shell
                .inspector_mut()
                .set(panel, "thickness", json!(desktop.panel_height))?;
            tree.set_z(panel, 1000)?;
            let mut meta = std::collections::HashMap::new();
            meta.insert(panel, StyleMeta::default());
            StyleRuntime::from_engine(desktop.theme()?, meta)
        } else {
            let applied = ui.apply(&mut tree, &mut shell, root)?;
            for (name, id) in applied.by_name {
                names.insert(id, name);
            }
            declarations = applied.declarations;
            behavior = applied.behavior;
            images = applied.images;
            applied.styles
        };

        let panel = match first_panel(&tree, &shell)? {
            Some(panel) => panel,
            None => {
                let panel = shell.spawn_panel(
                    &mut tree,
                    Some(root),
                    Rect::new(0.0, 0.0, desktop.width, desktop.panel_height),
                )?;
                let inspector = shell.inspector_mut();
                inspector.set(panel, "thickness", json!(desktop.panel_height))?;
                inspector.set(panel, "background", json!(desktop.panel_background))?;
                inspector.set(panel, "foreground", json!(desktop.panel_foreground))?;
                tree.set_z(panel, 1000)?;
                names.insert(panel, "panel".to_owned());
                panel
            }
        };

        let layout = LayoutEngine::new(layout_source)?;
        let mut workspace = Self {
            tree,
            shell,
            root,
            panel,
            panel_style: ComputedStyle::default(),
            styles,
            declarations,
            behavior,
            material_ids: HashMap::new(),
            material_params: HashMap::new(),
            images,
            image_ids: HashMap::new(),
            warned: RefCell::new(HashSet::new()),
            layout,
            names,
            overrides,
            overrides_path,
            inspector: None,
            close_requests: Vec::new(),
            close_request_active: false,
            focus_events_suppressed: false,
            resized_windows: Vec::new(),
            visibility_changes: Vec::new(),
            history: Vec::new(),
            redo: Vec::new(),
            presentations: HashMap::new(),
            frames: FrameClock::default(),
            timers: TimerClock::default(),
        };
        workspace.apply_persisted_overrides()?;
        workspace.refresh_styles()?;
        workspace.relayout(desktop.width, desktop.height)?;
        workspace.ensure_inspector(desktop)?;
        Ok(workspace)
    }
}
