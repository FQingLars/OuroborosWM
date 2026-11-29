//! Shared demo/workspace setup and scene composition used by the binary and the
//! headless compositor capture path.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::path::PathBuf;
use std::time::Instant;

use serde_json::json;
use smithay::input::keyboard::keysyms;

use ouroboroswm_config::ConfigRuntime;
use ouroboroswm_core::{ObjectId, ObjectTree, Point, Rect};
use ouroboroswm_inspect::AttributeKind;
use ouroboroswm_layout::{LayoutEngine, LayoutScene, apply_assignments};
use ouroboroswm_renderer::{
    Color, DEFAULT_FORMAT, DrawCommand, MaterialId, OffscreenTarget, RenderedFrame, Scene,
    SceneRenderer, TextureId, VulkanContext,
};
use ouroboroswm_shell::{PANEL_TYPE, Shell, WINDOW_TYPE};
use ouroboroswm_style::{
    ComputedStyle, Layer, PropertyDefinition, Rule, Selector, StyleEngine, StyleSheet,
};
use ouroboroswm_ui::{
    BehaviorOutcome, BehaviorRuntime, EventKind, KeyMods, StyleMeta, StyleRuntime, UiConfig,
    UiDrawCommand, WindowAction,
};

use crate::settings::Overrides;

pub const DEMO_WINDOW_BACKGROUND: &str = "#313244";

/// Layout source shipped with the binary. `Workspace::new` builds its layout
/// engine from this file, so the default config really drives root and panel
/// geometry instead of Rust constants.
const DEFAULT_LAYOUT: &str = include_str!("../../../assets/default.lua");

#[derive(Clone, Debug)]
pub struct DesktopConfig {
    pub name: String,
    pub width: f32,
    pub height: f32,
    pub panel_height: f32,
    pub background: String,
    pub panel_background: String,
    pub panel_foreground: String,
    pub focus_border: String,
    pub focus_width: f32,
}

impl DesktopConfig {
    pub fn from_runtime(runtime: &ConfigRuntime) -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            name: string(runtime, "config.name")?,
            width: number(runtime, "config.desktop.width")?,
            height: number(runtime, "config.desktop.height")?,
            panel_height: number(runtime, "config.panel.height")?,
            background: string(runtime, "config.desktop.background")?,
            panel_background: string(runtime, "config.panel.background")?,
            panel_foreground: string(runtime, "config.panel.foreground")?,
            focus_border: optional_string(runtime, "config.focus.border")
                .unwrap_or_else(|| "#89b4fa".to_owned()),
            focus_width: optional_number(runtime, "config.focus.width").unwrap_or(2.0),
        })
    }

    pub fn theme(&self) -> Result<StyleEngine, Box<dyn Error>> {
        let mut engine = StyleEngine::new();
        engine.registry_mut().register(PropertyDefinition::new(
            "background",
            false,
            json!(self.background),
        ))?;
        engine.registry_mut().register(PropertyDefinition::new(
            "foreground",
            true,
            json!("#ffffff"),
        ))?;
        engine.registry_mut().register(PropertyDefinition::new(
            "thickness",
            false,
            json!(self.panel_height),
        ))?;

        let mut sheet = StyleSheet::new();
        sheet.push(Rule::new(
            Selector::parse("panel")?,
            vec![
                ("background".into(), json!(self.panel_background)),
                ("foreground".into(), json!(self.panel_foreground)),
                ("thickness".into(), json!(self.panel_height)),
            ],
        ));
        sheet.push(Rule::new(
            Selector::parse("window")?,
            vec![
                ("focus_border".into(), json!(self.focus_border)),
                ("focus_width".into(), json!(self.focus_width)),
            ],
        ));
        engine.set_sheet(Layer::Theme, sheet);
        Ok(engine)
    }
}

/// Root + UI objects. Client windows are added by the caller.
pub struct Workspace {
    pub tree: ObjectTree,
    pub shell: Shell,
    pub root: ObjectId,
    pub panel: ObjectId,
    pub panel_style: ComputedStyle,
    styles: StyleRuntime,
    behavior: BehaviorRuntime,
    material_ids: HashMap<String, Option<MaterialId>>,
    layout: LayoutEngine,
    names: HashMap<ObjectId, String>,
    overrides: Overrides,
    overrides_path: Option<PathBuf>,
    inspector: Option<InspectorUi>,
    close_requests: Vec<ObjectId>,
    resized_windows: Vec<ObjectId>,
    history: Vec<InspectorChange>,
    redo: Vec<InspectorChange>,
}

/// Result of a Lua pointer dispatch: whether the handler consumed the event and
/// whether it asked to keep receiving the pointer gesture until release.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DispatchOutcome {
    pub consumed: bool,
    pub capture: bool,
}

impl DispatchOutcome {
    #[must_use]
    pub const fn handled(self) -> bool {
        self.consumed || self.capture
    }
}

/// Built-in scene overlay. It is a normal tree subtree, not a privileged UI
/// layer; all text rows use the same inspector type and renderer.
struct InspectorUi {
    object: ObjectId,
    list: ObjectId,
    details: ObjectId,
    objects: Vec<ObjectId>,
    object_index: usize,
    attribute_index: usize,
    /// First visible list row, controlled by wheel/page scrolling.
    list_start: usize,
    /// Inline text/number editor for the selected attribute.
    editing: Option<InspectorEdit>,
    /// Objects whose descendants are hidden in the hierarchy view.
    collapsed: HashSet<ObjectId>,
    /// Show computed values instead of source/default values.
    show_computed: bool,
    /// Case-insensitive object-list filter.
    filter: String,
    /// True while the filter editor owns the keyboard.
    filtering: bool,
}

struct InspectorEdit {
    object: ObjectId,
    attribute: String,
    buffer: String,
    error: Option<String>,
}

/// One inspector edit, kept for undo/redo.
struct InspectorChange {
    object: ObjectId,
    property: String,
    previous: Option<serde_json::Value>,
    next: serde_json::Value,
}

/// Keep in sync with the inspector's `size` attribute and the row math in
/// `refresh_inspector` (the list fits `height / 15` rows).
const INSPECTOR_LINE_HEIGHT: f32 = 15.0;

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
        let mut by_name = HashMap::new();
        let mut behavior = BehaviorRuntime::empty();
        let mut styles = if ui.is_empty() {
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
                names.insert(id, name.clone());
                by_name.insert(name, id);
            }
            behavior = applied.behavior;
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
                by_name.insert("panel".to_owned(), panel);
                panel
            }
        };

        for (name, properties) in overrides.iter() {
            let Some(id) = by_name.get(name).copied() else {
                continue;
            };
            for (property, value) in properties {
                styles.set_inline(id, property.clone(), value.clone());
            }
        }

        let layout = LayoutEngine::new(layout_source)?;
        let mut workspace = Self {
            tree,
            shell,
            root,
            panel,
            panel_style: ComputedStyle::default(),
            styles,
            behavior,
            material_ids: HashMap::new(),
            layout,
            names,
            overrides,
            overrides_path,
            inspector: None,
            close_requests: Vec::new(),
            resized_windows: Vec::new(),
            history: Vec::new(),
            redo: Vec::new(),
        };
        workspace.refresh_styles()?;
        workspace.relayout(desktop.width, desktop.height)?;
        workspace.ensure_inspector(desktop)?;
        Ok(workspace)
    }

    /// Recomputes geometry for a new desktop size by running the Lua layout.
    ///
    /// Client windows move only if the Lua layout returns new rectangles for
    /// them; the Rust core has no resize policy of its own.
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
        self.tree.set_z(object, top.saturating_add(1).min(999))?;
        Ok(())
    }

    /// Focuses and raises a client window.
    pub fn focus_window(&mut self, object: ObjectId) -> Result<(), Box<dyn Error>> {
        self.tree.set_focus(Some(object))?;
        self.raise_window(object)?;
        Ok(())
    }

    fn is_window(&self, object: ObjectId) -> bool {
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

    fn resize_inspector(&mut self, width: f32, height: f32) -> Result<(), Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_ref() else {
            return Ok(());
        };
        let object = inspector.object;
        let list = inspector.list;
        let details = inspector.details;
        let old = self.tree.object(object)?.rect();
        let inspector_width = old.width.min((width * 0.5).max(220.0));
        let rect = Rect::new(
            (width - inspector_width).max(0.0),
            old.y,
            inspector_width,
            (height - old.y - 4.0).max(120.0),
        );
        self.tree.set_rect(object, rect)?;
        let list_height = ((rect.height - 44.0) * 0.45).max(40.0);
        self.tree.set_rect(
            list,
            Rect::new(rect.x + 8.0, rect.y + 28.0, rect.width - 16.0, list_height),
        )?;
        self.tree.set_rect(
            details,
            Rect::new(
                rect.x + 8.0,
                rect.y + 28.0 + list_height + 8.0,
                rect.width - 16.0,
                (rect.height - list_height - 48.0).max(40.0),
            ),
        )?;
        self.refresh_inspector()
    }

    /// Recomputes the cascade for every bound object and refreshes the cached
    /// panel style used by diagnostics.
    pub fn refresh_styles(&mut self) -> Result<(), Box<dyn Error>> {
        self.styles
            .compute(&self.tree, self.shell.inspector_mut())?;
        if let Some(style) = self.styles.effective(self.panel) {
            self.panel_style = style.clone();
        }
        Ok(())
    }

    /// Registers the SPIR-V materials declared by the Lua UI once per renderer.
    /// A broken material is isolated to the object/type that uses it.
    pub fn ensure_materials(
        &mut self,
        renderer: &mut SceneRenderer<'_>,
    ) -> Result<(), Box<dyn Error>> {
        for material in self.behavior.materials().to_vec() {
            if self.material_ids.contains_key(&material.name) {
                continue;
            }
            match renderer.register_material(
                &material.vertex_spv,
                &material.fragment_spv,
                &material.vertex_entry,
                &material.fragment_entry,
            ) {
                Ok(id) => {
                    self.material_ids.insert(material.name, Some(id));
                }
                Err(error) => {
                    eprintln!("cannot register material '{}': {error}", material.name);
                    self.material_ids.insert(material.name, None);
                }
            }
        }
        Ok(())
    }

    /// Whether a Lua object (or ancestor) owns pointer press/release/click.
    #[must_use]
    pub fn wants_pointer(&self, object: ObjectId) -> bool {
        self.behavior.wants_pointer(&self.tree, object)
    }

    /// Logs the laid-out tree to stderr for pointer-debug sessions.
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

    /// Dispatches a pointer event to the topmost Lua object.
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

    /// Dispatches a key event to the global handler first, then to the focused
    /// object. Returns `true` when either handler consumed it.
    pub fn dispatch_key(
        &mut self,
        kind: EventKind,
        key: u32,
        x: f64,
        y: f64,
        alt: bool,
        shift: bool,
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
            KeyMods { alt, shift },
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
            KeyMods { alt, shift },
        );
        Ok(self.apply_outcome(target, outcome)?.consumed)
    }

    /// Emits `window_open` to the newly created client window.
    ///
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

    fn dispatch_window_event(
        &mut self,
        target: ObjectId,
        kind: EventKind,
    ) -> Result<bool, Box<dyn Error>> {
        let (x, y) = self.tree.object(target).map_or((0.0, 0.0), |node| {
            let rect = node.rect();
            (
                f64::from(rect.x + rect.width / 2.0),
                f64::from(rect.y + rect.height / 2.0),
            )
        });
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
        Ok(self.apply_outcome(target, outcome)?.consumed)
    }

    fn apply_outcome(
        &mut self,
        target: ObjectId,
        outcome: BehaviorOutcome,
    ) -> Result<DispatchOutcome, Box<dyn Error>> {
        let result = DispatchOutcome {
            consumed: outcome.consumed,
            capture: outcome.capture,
        };
        for error in outcome.errors {
            eprintln!("lua handler: {error}");
        }
        for (object, property, value) in outcome.mutations {
            self.set_style_attribute(object, &property, value)?;
        }
        if outcome.focus && outcome.raise {
            self.focus_window(target)?;
        } else {
            if outcome.focus {
                self.tree.set_focus(Some(target))?;
            }
            if outcome.raise {
                self.raise_window(target)?;
            }
        }
        if let Some(rect) = outcome.rect {
            self.tree.set_rect(target, rect)?;
            self.note_resize(target);
        }
        if outcome.close {
            self.close_requests.push(target);
        }
        self.apply_window_actions(outcome.windows)?;
        Ok(result)
    }

    fn apply_window_actions(&mut self, actions: Vec<WindowAction>) -> Result<(), Box<dyn Error>> {
        for action in actions {
            if !self.tree.contains(action.id) {
                continue;
            }
            for (property, value) in action.set {
                self.set_style_attribute(action.id, &property, value)?;
            }
            if let Some(visible) = action.visible {
                self.tree.set_visible(action.id, visible)?;
            }
            if let Some(rect) = action.rect {
                self.tree.set_rect(action.id, rect)?;
                self.note_resize(action.id);
            }
            if action.focus && action.raise && action.id != self.root {
                self.focus_window(action.id)?;
            } else {
                if action.focus {
                    self.tree.set_focus(Some(action.id))?;
                }
                if action.raise {
                    self.raise_window(action.id)?;
                }
            }
            if action.close {
                self.close_requests.push(action.id);
            }
        }
        Ok(())
    }

    fn note_resize(&mut self, object: ObjectId) {
        if self.is_window(object) && !self.resized_windows.contains(&object) {
            self.resized_windows.push(object);
        }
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

    /// Applies an inspector-style inline edit and recomputes computed styles.
    /// Named objects also persist the edit for autosave.
    pub fn set_style_attribute(
        &mut self,
        object: ObjectId,
        property: &str,
        value: serde_json::Value,
    ) -> Result<(), Box<dyn Error>> {
        self.apply_style_value(object, property, Some(value))
    }

    /// Applies an edit initiated by the inspector and records undo history.
    fn set_inspector_attribute(
        &mut self,
        object: ObjectId,
        property: &str,
        value: serde_json::Value,
    ) -> Result<(), Box<dyn Error>> {
        let previous = self
            .styles
            .engine()
            .inline(object.get())
            .and_then(|inline| inline.get(property).cloned());
        if previous.as_ref() == Some(&value) {
            return Ok(());
        }
        self.history.push(InspectorChange {
            object,
            property: property.to_owned(),
            previous,
            next: value.clone(),
        });
        if self.history.len() > 128 {
            self.history.remove(0);
        }
        self.redo.clear();
        self.apply_style_value(object, property, Some(value))
    }

    /// Writes (or removes, for `None`) one inline value and its autosave entry.
    fn apply_style_value(
        &mut self,
        object: ObjectId,
        property: &str,
        value: Option<serde_json::Value>,
    ) -> Result<(), Box<dyn Error>> {
        match value {
            Some(value) => {
                self.styles.set_inline(object, property, value.clone());
                if let Some(name) = self.names.get(&object).cloned() {
                    self.overrides.set(&name, property, value);
                }
            }
            None => {
                self.styles.remove_inline(object, property);
                if let Some(name) = self.names.get(&object).cloned() {
                    self.overrides.remove(&name, property);
                }
            }
        }
        self.refresh_styles()
    }

    fn undo_inspector(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(change) = self.history.pop() else {
            return Ok(false);
        };
        self.apply_style_value(change.object, &change.property, change.previous.clone())?;
        self.redo.push(change);
        self.refresh_inspector()?;
        Ok(true)
    }

    fn redo_inspector(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(change) = self.redo.pop() else {
            return Ok(false);
        };
        self.apply_style_value(change.object, &change.property, Some(change.next.clone()))?;
        self.history.push(change);
        self.refresh_inspector()?;
        Ok(true)
    }

    /// Persistence name of an object, if it has one.
    #[must_use]
    pub fn object_name(&self, object: ObjectId) -> Option<&str> {
        self.names.get(&object).map(String::as_str)
    }

    /// Assigns a stable persistence name to a tree object. Existing overrides
    /// for that name are applied immediately (used for client windows, which
    /// are created outside the Lua UI).
    pub fn name_object(&mut self, object: ObjectId, name: String) -> Result<(), Box<dyn Error>> {
        if self.names.get(&object) == Some(&name) {
            return Ok(());
        }
        self.names.insert(object, name.clone());
        if let Some(properties) = self.overrides.get(&name).cloned() {
            for (property, value) in properties {
                self.styles.set_inline(object, property, value);
            }
        }
        self.refresh_styles()?;
        if self.is_window(object) {
            self.dispatch_window_restore(object)?;
        }
        Ok(())
    }

    /// Flushes pending inspector edits after the autosave debounce.
    pub fn autosave_tick(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(path) = self.overrides_path.as_deref() else {
            return Ok(false);
        };
        Ok(self.overrides.save_if_due(path, Instant::now())?)
    }

    /// Persists pending inspector edits immediately (shutdown/tests).
    pub fn save_overrides_now(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(path) = self.overrides_path.as_deref() else {
            return Ok(());
        };
        self.overrides.save_now(path)?;
        Ok(())
    }

    /// Persisted inspector edits, used when rebuilding the workspace.
    #[must_use]
    pub fn overrides(&self) -> &Overrides {
        &self.overrides
    }

    /// Path of the sidecar autosave file, if persistence is enabled.
    #[must_use]
    pub fn overrides_path(&self) -> Option<&std::path::Path> {
        self.overrides_path.as_deref()
    }

    /// True when the built-in inspector overlay is visible.
    #[must_use]
    pub fn inspector_visible(&self) -> bool {
        self.inspector.as_ref().is_some_and(|inspector| {
            self.tree
                .object(inspector.object)
                .is_ok_and(|object| object.visible())
        })
    }

    /// True when the inspector owns the pointer at a scene-space point.
    #[must_use]
    pub fn inspector_contains(&self, x: f64, y: f64) -> bool {
        let Some(inspector) = self.inspector.as_ref() else {
            return false;
        };
        if !self.inspector_visible() {
            return false;
        }
        self.tree
            .object(inspector.object)
            .is_ok_and(|object| object.rect().contains(Point::new(x as f32, y as f32)))
    }

    /// True while an inline editor has the keyboard.
    #[must_use]
    pub fn inspector_editing(&self) -> bool {
        self.inspector
            .as_ref()
            .is_some_and(|inspector| inspector.editing.is_some())
    }

    /// True while the filter editor has the keyboard.
    #[must_use]
    pub fn inspector_filtering(&self) -> bool {
        self.inspector
            .as_ref()
            .is_some_and(|inspector| inspector.filtering)
    }

    /// True while any inspector text field owns the keyboard.
    #[must_use]
    pub fn inspector_typing(&self) -> bool {
        self.inspector_editing() || self.inspector_filtering()
    }

    /// Selects an inspector row from a scene-space pointer position.
    ///
    /// Any click inside the overlay is consumed, even when it hits empty space,
    /// so inspector clicks never reach the client underneath. Clicking an
    /// already-selected attribute activates it (cycle or begin text edit).
    pub fn handle_inspector_pointer(&mut self, x: f64, y: f64) -> Result<bool, Box<dyn Error>> {
        if !self.inspector_contains(x, y) {
            return Ok(false);
        }
        let Some(inspector) = self.inspector.as_ref() else {
            return Ok(true);
        };
        let list = inspector.list;
        let details = inspector.details;
        let list_rect = self.tree.object(list)?.rect();
        let details_rect = self.tree.object(details)?.rect();
        let point = Point::new(x as f32, y as f32);

        if list_rect.contains(point) {
            let row = ((y as f32 - list_rect.y) / INSPECTOR_LINE_HEIGHT).floor() as isize;
            if row >= 1 {
                let index = inspector.list_start as isize + row - 1;
                if index >= 0 && (index as usize) < inspector.objects.len() {
                    let inspector = self.inspector.as_mut().expect("checked above");
                    inspector.object_index = index as usize;
                    inspector.attribute_index = 0;
                    inspector.editing = None;
                    self.refresh_inspector()?;
                }
            }
            return Ok(true);
        }

        if details_rect.contains(point) {
            let row = ((y as f32 - details_rect.y) / INSPECTOR_LINE_HEIGHT).floor() as isize;
            if row >= 2 {
                let index = (row - 2) as usize;
                let Some(object) = self.selected_object() else {
                    return Ok(true);
                };
                if index < self.attribute_names(object).len() {
                    let already_selected = self
                        .inspector
                        .as_ref()
                        .is_some_and(|inspector| inspector.attribute_index == index);
                    let inspector = self.inspector.as_mut().expect("checked above");
                    inspector.attribute_index = index;
                    if already_selected {
                        self.activate_selected()?;
                    }
                    self.refresh_inspector()?;
                }
            }
            return Ok(true);
        }

        // Empty area inside the overlay still belongs to the inspector.
        if let Some(inspector) = self.inspector.as_mut() {
            inspector.editing = None;
        }
        self.refresh_inspector()?;
        Ok(true)
    }

    /// Handles one key while the inline editor or filter field is active.
    ///
    /// Return `true` for every key the inspector consumed; the caller must not
    /// forward it to the focused client.
    pub fn handle_inspector_edit_sym(
        &mut self,
        sym: smithay::input::keyboard::Keysym,
    ) -> Result<bool, Box<dyn Error>> {
        if self.inspector_editing() {
            match sym.raw() {
                keysyms::KEY_BackSpace => {
                    if let Some(edit) = self
                        .inspector
                        .as_mut()
                        .and_then(|inspector| inspector.editing.as_mut())
                    {
                        edit.buffer.pop();
                        edit.error = None;
                    }
                    self.refresh_inspector()?;
                }
                keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                    self.commit_inspector_edit()?;
                }
                keysyms::KEY_Escape => {
                    if let Some(inspector) = self.inspector.as_mut() {
                        inspector.editing = None;
                    }
                    self.refresh_inspector()?;
                }
                _ => {
                    let code = smithay::input::keyboard::xkb::keysym_to_utf32(sym);
                    if let Some(character) = char::from_u32(code)
                        && !character.is_control()
                    {
                        self.handle_inspector_text(character)?;
                    }
                }
            }
            return Ok(true);
        }
        if !self.inspector_filtering() {
            return Ok(false);
        }
        match sym.raw() {
            keysyms::KEY_BackSpace => {
                if let Some(inspector) = self.inspector.as_mut() {
                    inspector.filter.pop();
                }
                self.refresh_inspector()?;
            }
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                if let Some(inspector) = self.inspector.as_mut() {
                    inspector.filtering = false;
                }
                self.refresh_inspector()?;
            }
            keysyms::KEY_Escape => {
                if let Some(inspector) = self.inspector.as_mut() {
                    inspector.filter.clear();
                    inspector.filtering = false;
                }
                self.refresh_inspector()?;
            }
            _ => {
                let code = smithay::input::keyboard::xkb::keysym_to_utf32(sym);
                if let Some(character) = char::from_u32(code)
                    && !character.is_control()
                {
                    self.handle_inspector_filter_text(character)?;
                }
            }
        }
        Ok(true)
    }

    /// Appends a character to the active object-list filter.
    pub fn handle_inspector_filter_text(
        &mut self,
        character: char,
    ) -> Result<bool, Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        if !inspector.filtering || character.is_control() || inspector.filter.chars().count() >= 64
        {
            return Ok(false);
        }
        inspector.filter.push(character);
        self.refresh_inspector()?;
        Ok(true)
    }

    /// Appends a character to the active inline editor.
    pub fn handle_inspector_text(&mut self, character: char) -> Result<bool, Box<dyn Error>> {
        let Some(edit) = self
            .inspector
            .as_mut()
            .and_then(|inspector| inspector.editing.as_mut())
        else {
            return Ok(false);
        };
        if !character.is_control() && edit.buffer.chars().count() < 256 {
            edit.buffer.push(character);
            edit.error = None;
        }
        self.refresh_inspector()?;
        Ok(true)
    }

    /// Handles inspector hotkeys. Returns `true` when the key was consumed and
    /// must not be forwarded to the focused client.
    pub fn handle_inspector_key(
        &mut self,
        scancode: u32,
        ctrl: bool,
    ) -> Result<bool, Box<dyn Error>> {
        // F12 toggles the overlay from anywhere.
        if scancode == 88 {
            self.toggle_inspector()?;
            return Ok(true);
        }
        if !self.inspector_visible() {
            return Ok(false);
        }
        if self.inspector_typing() {
            return Ok(true);
        }

        let handled = match scancode {
            1 => {
                self.set_inspector_visible(false)?;
                true
            }
            103 => self.move_object_selection(-1)?,
            108 => self.move_object_selection(1)?,
            104 => self.move_object_page(-1)?,
            109 => self.move_object_page(1)?,
            105 => self.move_attribute_selection(-1)?,
            106 => self.move_attribute_selection(1)?,
            12 => self.adjust_selected(-1)?,
            13 => self.adjust_selected(1)?,
            28 => self.activate_selected()?,
            57 => self.toggle_collapsed()?,
            46 => self.toggle_computed()?,
            33 => self.begin_filter()?,
            44 if ctrl => self.undo_inspector()?,
            21 if ctrl => self.redo_inspector()?,
            _ => false,
        };
        if handled {
            self.refresh_inspector()?;
        }
        Ok(handled)
    }

    fn toggle_inspector(&mut self) -> Result<(), Box<dyn Error>> {
        let visible = self.inspector_visible();
        self.set_inspector_visible(!visible)?;
        self.refresh_inspector()
    }

    fn set_inspector_visible(&mut self, visible: bool) -> Result<(), Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_ref() else {
            return Ok(());
        };
        let object = inspector.object;
        for node in [inspector.object, inspector.list, inspector.details] {
            self.tree.set_visible(node, visible)?;
        }
        self.shell
            .inspector_mut()
            .set(object, "visible", json!(visible))?;
        if !visible && let Some(inspector) = self.inspector.as_mut() {
            inspector.editing = None;
            inspector.filtering = false;
        }
        Ok(())
    }

    fn move_object_selection(&mut self, delta: i32) -> Result<bool, Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        if inspector.objects.is_empty() {
            return Ok(false);
        }
        let next = inspector.object_index as i64 + i64::from(delta);
        inspector.object_index = next.clamp(0, inspector.objects.len() as i64 - 1) as usize;
        inspector.attribute_index = 0;
        self.ensure_object_visible();
        Ok(true)
    }

    fn move_object_page(&mut self, direction: i32) -> Result<bool, Box<dyn Error>> {
        let rows = self.inspector_rows().max(1) as i32;
        self.move_object_selection(direction.saturating_mul(rows))
    }

    /// Scrolls the object list by `lines` rows without moving the selection.
    pub fn handle_inspector_scroll(&mut self, lines: f64) -> Result<bool, Box<dyn Error>> {
        if !self.inspector_visible() || !lines.is_finite() {
            return Ok(false);
        }
        let rows = self.inspector_rows().max(1);
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        let max_start = inspector.objects.len().saturating_sub(rows);
        let start = inspector.list_start as f64 + lines;
        inspector.list_start = start.round().clamp(0.0, max_start as f64) as usize;
        self.refresh_inspector()?;
        Ok(true)
    }

    fn inspector_rows(&self) -> usize {
        let Some(inspector) = self.inspector.as_ref() else {
            return 1;
        };
        self.tree.object(inspector.list).map_or(1, |object| {
            ((object.rect().height / INSPECTOR_LINE_HEIGHT).floor() as usize).max(1)
        })
    }

    /// Keeps the selected object inside the visible list window.
    fn ensure_object_visible(&mut self) {
        let rows = self.inspector_rows().max(1);
        let Some(inspector) = self.inspector.as_mut() else {
            return;
        };
        if inspector.object_index < inspector.list_start {
            inspector.list_start = inspector.object_index;
        } else if inspector.object_index >= inspector.list_start.saturating_add(rows) {
            inspector.list_start = inspector
                .object_index
                .saturating_add(1)
                .saturating_sub(rows);
        }
    }

    fn toggle_collapsed(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(object) = self.selected_object() else {
            return Ok(false);
        };
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        if !inspector.collapsed.remove(&object) {
            inspector.collapsed.insert(object);
        }
        Ok(true)
    }

    fn toggle_computed(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_ref() else {
            return Ok(false);
        };
        let show = !inspector.show_computed;
        let object = inspector.object;
        if let Some(inspector) = self.inspector.as_mut() {
            inspector.show_computed = show;
        }
        self.shell
            .inspector_mut()
            .set(object, "show_computed", json!(show))?;
        Ok(true)
    }

    fn begin_filter(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        inspector.filtering = true;
        inspector.editing = None;
        Ok(true)
    }

    fn move_attribute_selection(&mut self, delta: i32) -> Result<bool, Box<dyn Error>> {
        let Some(object) = self.selected_object() else {
            return Ok(false);
        };
        let count = self.attribute_names(object).len();
        if count == 0 {
            return Ok(false);
        }
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        let next = inspector.attribute_index as i64 + i64::from(delta);
        inspector.attribute_index = next.clamp(0, count as i64 - 1) as usize;
        Ok(true)
    }

    fn activate_selected(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(object) = self.selected_object() else {
            return Ok(false);
        };
        let Some(name) = self.selected_attribute(object) else {
            return Ok(false);
        };
        let kind = self
            .attribute_kind(object, &name)
            .ok_or("selected attribute has no type")?;
        let current = self
            .shell
            .inspector()
            .get_computed(object, &name)
            .unwrap_or(serde_json::Value::Null);
        let next = match kind {
            AttributeKind::Bool => json!(!current.as_bool().unwrap_or(false)),
            AttributeKind::Enum(values) => next_enum(&current, &values, 1),
            AttributeKind::Color
            | AttributeKind::String
            | AttributeKind::Int
            | AttributeKind::Float
            | AttributeKind::Asset => {
                return self.begin_inspector_edit(object, &name, &current);
            }
            _ => return Ok(false),
        };
        self.set_inspector_attribute(object, &name, next)?;
        Ok(true)
    }

    fn begin_inspector_edit(
        &mut self,
        object: ObjectId,
        attribute: &str,
        current: &serde_json::Value,
    ) -> Result<bool, Box<dyn Error>> {
        let buffer = match current {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Number(number) => number.to_string(),
            _ => String::new(),
        };
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        inspector.editing = Some(InspectorEdit {
            object,
            attribute: attribute.to_owned(),
            buffer,
            error: None,
        });
        self.refresh_inspector()?;
        Ok(true)
    }

    fn commit_inspector_edit(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(edit) = self
            .inspector
            .as_mut()
            .and_then(|inspector| inspector.editing.take())
        else {
            return Ok(());
        };
        let Some(kind) = self.attribute_kind(edit.object, &edit.attribute) else {
            self.refresh_inspector()?;
            return Ok(());
        };
        match parse_edit_value(&edit.buffer, &kind) {
            Ok(value) => {
                self.set_inspector_attribute(edit.object, &edit.attribute, value)?;
                self.refresh_inspector()?;
            }
            Err(error) => {
                if let Some(inspector) = self.inspector.as_mut() {
                    inspector.editing = Some(InspectorEdit {
                        error: Some(error),
                        ..edit
                    });
                }
                self.refresh_inspector()?;
            }
        }
        Ok(())
    }

    fn adjust_selected(&mut self, delta: i32) -> Result<bool, Box<dyn Error>> {
        let Some(object) = self.selected_object() else {
            return Ok(false);
        };
        let Some(name) = self.selected_attribute(object) else {
            return Ok(false);
        };
        let Some(kind) = self.attribute_kind(object, &name) else {
            return Ok(false);
        };
        let current = self
            .shell
            .inspector()
            .get_computed(object, &name)
            .unwrap_or(serde_json::Value::Null);
        let next = match kind {
            AttributeKind::Bool => json!(!current.as_bool().unwrap_or(false)),
            AttributeKind::Int => {
                json!(current.as_i64().unwrap_or(0) + i64::from(delta))
            }
            AttributeKind::Float => {
                json!(current.as_f64().unwrap_or(0.0) + f64::from(delta) * 0.5)
            }
            AttributeKind::Enum(values) => next_enum(&current, &values, delta),
            _ => return Ok(false),
        };
        self.set_inspector_attribute(object, &name, next)?;
        Ok(true)
    }

    fn selected_object(&self) -> Option<ObjectId> {
        let inspector = self.inspector.as_ref()?;
        inspector.objects.get(inspector.object_index).copied()
    }

    fn selected_attribute(&self, object: ObjectId) -> Option<String> {
        let names = self.attribute_names(object);
        let index = self.inspector.as_ref()?.attribute_index;
        names.get(index).cloned()
    }

    fn attribute_names(&self, object: ObjectId) -> Vec<String> {
        self.shell
            .inspector()
            .bound_type(object)
            .ok()
            .and_then(|type_id| self.shell.inspector().schema(type_id).ok())
            .map(|definitions| {
                definitions
                    .iter()
                    .map(|definition| definition.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn attribute_kind(&self, object: ObjectId, name: &str) -> Option<AttributeKind> {
        let type_id = self.shell.inspector().bound_type(object).ok()?;
        self.shell
            .inspector()
            .schema(type_id)
            .ok()?
            .iter()
            .find(|definition| definition.name == name)
            .map(|definition| definition.kind.clone())
    }

    /// Source view of one attribute: inline inspector edit first, then the
    /// inspector source/default value.
    fn source_attribute_value(&self, object: ObjectId, name: &str) -> serde_json::Value {
        self.styles
            .engine()
            .inline(object.get())
            .and_then(|inline| inline.get(name).cloned())
            .or_else(|| self.shell.inspector().get(object, name).ok())
            .unwrap_or(serde_json::Value::Null)
    }

    fn ensure_inspector(&mut self, desktop: &DesktopConfig) -> Result<(), Box<dyn Error>> {
        if self.inspector.is_some() {
            return Ok(());
        }
        let width = 360.0_f32.min((desktop.width * 0.5).max(220.0));
        let top = desktop.panel_height.max(0.0) + 4.0;
        let height = (desktop.height - top - 4.0).max(120.0);
        let rect = Rect::new((desktop.width - width).max(0.0), top, width, height);

        let object = self
            .shell
            .spawn_inspector(&mut self.tree, Some(self.root), rect)?;
        self.tree.set_z(object, 10_000)?;
        self.tree.set_visible(object, false)?;
        {
            let inspector = self.shell.inspector_mut();
            inspector.set(object, "width", json!(width))?;
            inspector.set(object, "content", json!("INSPECTOR  F12"))?;
            inspector.set(object, "size", json!(13.0))?;
            inspector.set(object, "background", json!("#1e1e2e"))?;
            inspector.set(object, "border_color", json!("#89b4fa"))?;
            inspector.set(object, "border_width", json!(1.0))?;
        }

        let list_height = ((height - 44.0) * 0.45).max(40.0);
        let list = self.shell.spawn_inspector(
            &mut self.tree,
            Some(object),
            Rect::new(rect.x + 8.0, rect.y + 28.0, width - 16.0, list_height),
        )?;
        let details = self.shell.spawn_inspector(
            &mut self.tree,
            Some(object),
            Rect::new(
                rect.x + 8.0,
                rect.y + 28.0 + list_height + 8.0,
                width - 16.0,
                (height - list_height - 48.0).max(40.0),
            ),
        )?;
        for row in [list, details] {
            self.tree.set_z(row, 10_001)?;
            self.tree.set_visible(row, false)?;
            let inspector = self.shell.inspector_mut();
            inspector.set(row, "background", json!("#00000000"))?;
            inspector.set(row, "border_width", json!(0.0))?;
            inspector.set(row, "size", json!(11.0))?;
            inspector.set(row, "content", json!(""))?;
        }

        self.names.insert(object, "inspector".to_owned());
        self.names.insert(list, "inspector-list".to_owned());
        self.names.insert(details, "inspector-details".to_owned());
        self.inspector = Some(InspectorUi {
            object,
            list,
            details,
            objects: Vec::new(),
            object_index: 0,
            attribute_index: 0,
            list_start: 0,
            editing: None,
            collapsed: HashSet::new(),
            show_computed: false,
            filter: String::new(),
            filtering: false,
        });
        self.refresh_inspector()
    }

    fn refresh_inspector(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_ref() else {
            return Ok(());
        };
        let inspector_object = inspector.object;
        let list = inspector.list;
        let details = inspector.details;

        let collapsed = inspector.collapsed.clone();
        let filter = inspector.filter.clone();
        let filter_lower = filter.to_lowercase();
        let show_computed = inspector.show_computed;

        let mut objects = Vec::new();
        for id in self.tree.preorder() {
            if id == inspector_object
                || self
                    .tree
                    .ancestors(id)?
                    .into_iter()
                    .any(|ancestor| ancestor == inspector_object)
            {
                continue;
            }
            if self.shell.inspector().bound_type(id).is_err() {
                continue;
            }
            let ancestors = self.tree.ancestors(id)?;
            if ancestors
                .iter()
                .any(|ancestor| collapsed.contains(ancestor))
            {
                continue;
            }
            if !filter_lower.is_empty() {
                let label = self.inspector_label(id).to_lowercase();
                if !label.contains(&filter_lower) && !id.get().to_string().contains(&filter_lower) {
                    continue;
                }
            }
            objects.push(id);
        }

        let object_index = if objects.is_empty() {
            0
        } else {
            self.inspector
                .as_ref()
                .map_or(0, |ui| ui.object_index)
                .min(objects.len() - 1)
        };
        let selected = objects.get(object_index).copied();
        let attribute_names = selected
            .map(|id| self.attribute_names(id))
            .unwrap_or_default();
        let attribute_index = if attribute_names.is_empty() {
            0
        } else {
            self.inspector
                .as_ref()
                .map_or(0, |ui| ui.attribute_index)
                .min(attribute_names.len() - 1)
        };

        let list_height = self
            .tree
            .object(list)
            .map_or(200.0, |object| object.rect().height);
        let max_list = ((list_height / 15.0).floor() as usize).max(1);
        let max_start = objects.len().saturating_sub(max_list);
        let requested_start = self.inspector.as_ref().map_or(0, |ui| ui.list_start);
        let start = requested_start.min(max_start);
        let list_text = objects
            .iter()
            .enumerate()
            .skip(start)
            .take(max_list)
            .map(|(index, id)| {
                let marker = if index == object_index { ">" } else { " " };
                let ancestors = self.tree.ancestors(*id).unwrap_or_default();
                let indent = "  ".repeat(ancestors.len().saturating_sub(1));
                let has_children = self
                    .tree
                    .children(*id)
                    .unwrap_or(&[])
                    .iter()
                    .any(|child| self.shell.inspector().bound_type(*child).is_ok());
                let branch = if has_children {
                    if collapsed.contains(id) { "+" } else { "-" }
                } else {
                    " "
                };
                format!("{marker} {indent}{branch} {}", self.inspector_label(*id))
            })
            .collect::<Vec<_>>()
            .join("\n");

        let mut detail_lines = Vec::new();
        if let Some(id) = selected {
            detail_lines.push(self.inspector_label(id));
            detail_lines.push(format!(
                "id={} z={} {}",
                id.get(),
                self.tree.object(id)?.z(),
                if show_computed { "COMPUTED" } else { "SOURCE" }
            ));
            let editing = self
                .inspector
                .as_ref()
                .and_then(|inspector| inspector.editing.as_ref());
            for (index, name) in attribute_names.iter().enumerate() {
                let marker = if index == attribute_index { ">" } else { " " };
                let value = if show_computed {
                    self.shell.inspector().get_computed(id, name)
                } else {
                    Ok(self.source_attribute_value(id, name))
                }
                .unwrap_or(serde_json::Value::Null);
                let read_only = self.attribute_kind(id, name).is_some_and(|_| {
                    self.shell
                        .inspector()
                        .bound_type(id)
                        .ok()
                        .and_then(|type_id| self.shell.inspector().schema(type_id).ok())
                        .and_then(|schema| schema.iter().find(|def| def.name == *name))
                        .is_some_and(|def| def.read_only)
                });
                let source_marker = if self
                    .styles
                    .engine()
                    .inline(id.get())
                    .is_some_and(|inline| inline.contains_key(name))
                    || self
                        .shell
                        .inspector()
                        .source(id)
                        .ok()
                        .is_some_and(|source| source.contains_key(name))
                {
                    "*"
                } else {
                    ""
                };
                let suffix = if read_only { " (ro)" } else { "" };
                let value = editing
                    .filter(|edit| edit.object == id && edit.attribute == *name)
                    .map_or_else(
                        || compact_value(&value),
                        |edit| format!("[{}]", edit.buffer),
                    );
                detail_lines.push(format!("{marker} {source_marker}{name}={value}{suffix}"));
            }
            detail_lines.push(String::new());
            if let Some(edit) = editing {
                if let Some(error) = &edit.error {
                    detail_lines.push(format!("invalid: {error}"));
                }
                detail_lines.push("type text  Enter commit  Esc cancel".to_owned());
            } else if self.inspector_filtering() {
                detail_lines.push(format!("filter: /{filter}  Enter apply  Esc clear"));
            } else {
                detail_lines.push("-/= edit  arrows move  Enter cycle/edit".to_owned());
                detail_lines
                    .push("PgUp/PgDn page  wheel scroll  space fold  c computed".to_owned());
                detail_lines.push("f filter  Ctrl+Z undo  Ctrl+Y redo".to_owned());
            }
        } else {
            detail_lines.push("no objects".to_owned());
        }

        let list_text = if filter.is_empty() {
            format!("OBJECTS\n{list_text}")
        } else {
            format!("OBJECTS /{filter}\n{list_text}")
        };
        let detail_text = detail_lines.join("\n");
        {
            let inspector = self.shell.inspector_mut();
            inspector.set(list, "content", json!(list_text))?;
            inspector.set(details, "content", json!(detail_text))?;
            inspector.set(inspector_object, "show_computed", json!(show_computed))?;
            if let Some(id) = selected {
                inspector.set(inspector_object, "target_id", json!(id.get() as i64))?;
            }
        }

        let ui = self
            .inspector
            .as_mut()
            .ok_or("inspector state disappeared")?;
        ui.objects = objects;
        ui.object_index = object_index;
        ui.attribute_index = attribute_index;
        ui.list_start = start;
        self.refresh_styles()
    }

    fn inspector_label(&self, id: ObjectId) -> String {
        let type_name = self
            .shell
            .inspector()
            .bound_type(id)
            .ok()
            .and_then(|type_id| self.shell.inspector().registry().name(type_id).ok())
            .unwrap_or("?");
        let name = self.names.get(&id).map_or("", String::as_str);
        if name.is_empty() {
            format!("{type_name} #{}", id.get())
        } else {
            format!("{name} [{type_name}] #{}", id.get())
        }
    }

    fn relayout(&mut self, width: f32, height: f32) -> Result<(), Box<dyn Error>> {
        self.refresh_styles()?;
        let scene = LayoutScene::from_tree(&self.tree, self.shell.inspector(), width, height);
        let assignments = self.layout.layout(&scene)?;
        apply_assignments(&mut self.tree, &assignments)?;
        Ok(())
    }

    /// Builds the workspace scene: generic UI objects from computed styles,
    /// then client windows with their backdrop, border and texture.
    pub fn scene(
        &self,
        desktop: &DesktopConfig,
        windows: &[WindowDraw],
        material: MaterialId,
    ) -> Result<Scene, Box<dyn Error>> {
        let mut scene = Scene::new();
        scene.push(quad(
            Rect::new(0.0, 0.0, desktop.width, desktop.height),
            Color::from_hex(&desktop.background)?,
            material,
            crate::layer::DESKTOP_BACKGROUND_Z,
        ));

        let textures: HashMap<ObjectId, TextureId> = windows
            .iter()
            .filter_map(|window| window.texture.map(|texture| (window.object, texture)))
            .collect();

        for id in self.tree.preorder() {
            if id == self.root {
                continue;
            }
            let node = self.tree.object(id)?;
            if !node.visible() {
                continue;
            }
            let Some(style) = self.styles.effective(id) else {
                continue;
            };
            let texture = textures.get(&id).copied();
            let drawn = self.behavior.draw(
                &self.tree,
                self.shell.inspector(),
                Some(&self.styles),
                &self.names,
                id,
                desktop.width,
                desktop.height,
            );
            match drawn {
                Some(Ok(commands)) => push_ui_commands(
                    &mut scene,
                    node.rect(),
                    node.z(),
                    &commands,
                    &self.material_ids,
                    material,
                    texture,
                ),
                Some(Err(error)) => {
                    eprintln!("lua draw for #{}: {error}", id.get());
                    push_object(&mut scene, node.rect(), node.z(), style, material)?;
                    push_surface(&mut scene, node.rect(), node.z(), texture);
                }
                None => {
                    push_object(&mut scene, node.rect(), node.z(), style, material)?;
                    push_surface(&mut scene, node.rect(), node.z(), texture);
                }
            }
        }

        Ok(scene)
    }
}

fn first_panel(tree: &ObjectTree, shell: &Shell) -> Result<Option<ObjectId>, Box<dyn Error>> {
    for id in tree.preorder() {
        let Ok(type_id) = shell.inspector().bound_type(id) else {
            continue;
        };
        if shell.inspector().registry().name(type_id)? == PANEL_TYPE {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn push_surface(scene: &mut Scene, rect: Rect, z: i32, texture: Option<TextureId>) {
    let Some(texture) = texture else {
        return;
    };
    let base = 10 + z.saturating_mul(4);
    scene.push(DrawCommand::Texture {
        rect,
        texture,
        tint: Color::WHITE,
        z: base + 1,
    });
}

fn push_ui_commands(
    scene: &mut Scene,
    origin: Rect,
    z: i32,
    commands: &[UiDrawCommand],
    material_ids: &HashMap<String, Option<MaterialId>>,
    basic: MaterialId,
    texture: Option<TextureId>,
) {
    let base = 10 + z.saturating_mul(4);
    for command in commands {
        match command {
            UiDrawCommand::Rect {
                rect,
                color,
                material,
                z,
            } => {
                let Some(material) = resolve_material(material.as_deref(), material_ids, basic)
                else {
                    continue;
                };
                let Ok(color) = Color::from_hex(color) else {
                    eprintln!("lua draw: invalid color '{color}'");
                    continue;
                };
                scene.push(quad(
                    Rect::new(
                        origin.x + rect.x,
                        origin.y + rect.y,
                        rect.width,
                        rect.height,
                    ),
                    color,
                    material,
                    base.saturating_add(*z),
                ));
            }
            UiDrawCommand::Text {
                origin: text_origin,
                text,
                size,
                color,
                material,
                z,
            } => {
                if material.is_some() {
                    eprintln!("lua draw: custom materials on text are not supported");
                }
                let Ok(color) = Color::from_hex(color) else {
                    eprintln!("lua draw: invalid color '{color}'");
                    continue;
                };
                scene.push(DrawCommand::Text {
                    origin: Point::new(origin.x + text_origin.x, origin.y + text_origin.y),
                    text: text.clone(),
                    size: *size,
                    color,
                    material: basic,
                    z: base.saturating_add(*z),
                });
            }
            UiDrawCommand::Surface { rect, tint, z } => {
                let Some(texture) = texture else {
                    continue;
                };
                let Ok(tint) = Color::from_hex(tint) else {
                    eprintln!("lua draw: invalid surface tint '{tint}'");
                    continue;
                };
                scene.push(DrawCommand::Texture {
                    rect: Rect::new(
                        origin.x + rect.x,
                        origin.y + rect.y,
                        rect.width,
                        rect.height,
                    ),
                    texture,
                    tint,
                    z: base.saturating_add(*z),
                });
            }
        }
    }
}

fn resolve_material(
    name: Option<&str>,
    material_ids: &HashMap<String, Option<MaterialId>>,
    basic: MaterialId,
) -> Option<MaterialId> {
    match name {
        None => Some(basic),
        Some(name) => match material_ids.get(name) {
            Some(Some(id)) => Some(*id),
            Some(None) => {
                eprintln!("lua draw: material '{name}' failed to register");
                None
            }
            None => {
                eprintln!("lua draw: unknown material '{name}'");
                None
            }
        },
    }
}

fn push_object(
    scene: &mut Scene,
    rect: Rect,
    z: i32,
    style: &ComputedStyle,
    material: MaterialId,
) -> Result<(), Box<dyn Error>> {
    if rect.is_empty() || !rect.is_finite() {
        return Ok(());
    }

    let base = 10 + z.saturating_mul(4);
    if let Some(color) = style_color(style, "background")?
        && color.a > 0.0
    {
        scene.push(quad(rect, color, material, base));
    }

    if let Some(width) = style_number(style, "border_width")
        && width > 0.0
        && let Some(color) = style_color(style, "border_color")?
    {
        for border in borders(rect, width) {
            scene.push(quad(border, color, material, base + 1));
        }
    }

    if let Some(text) = style_text(style, &["content", "text", "title", "label"]) {
        let size = style_number(style, "size")
            .or_else(|| style_number(style, "font_size"))
            .unwrap_or(14.0);
        let color = style_color(style, "color")?
            .or(style_color(style, "foreground")?)
            .unwrap_or(Color::WHITE);
        scene.push(DrawCommand::Text {
            origin: Point::new(rect.x + 4.0, rect.y + 4.0),
            text: text.to_owned(),
            size,
            color,
            material,
            z: base + 2,
        });
    }

    Ok(())
}

fn style_color(style: &ComputedStyle, name: &str) -> Result<Option<Color>, Box<dyn Error>> {
    let Some(value) = style.get(name) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let hex = value
        .as_str()
        .ok_or_else(|| format!("{name} must be a color string"))?;
    Ok(Some(Color::from_hex(hex)?))
}

fn style_number(style: &ComputedStyle, name: &str) -> Option<f32> {
    style
        .get(name)
        .and_then(serde_json::Value::as_f64)
        .map(|number| number as f32)
}

fn style_text<'a>(style: &'a ComputedStyle, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|name| {
        style
            .get(name)
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.is_empty())
    })
}

#[derive(Clone, Copy, Debug)]
pub struct WindowDraw {
    pub object: ObjectId,
    pub texture: Option<TextureId>,
}

impl WindowDraw {
    #[must_use]
    pub const fn new(object: ObjectId, texture: Option<TextureId>) -> Self {
        Self { object, texture }
    }
}

pub struct Demo {
    pub workspace: Workspace,
    pub window: ObjectId,
}

impl Demo {
    #[allow(dead_code)] // kept for tests and callers that use the embedded source
    pub fn build(desktop: &DesktopConfig) -> Result<Self, Box<dyn Error>> {
        Self::build_with_source(desktop, DEFAULT_LAYOUT)
    }

    pub fn build_with_source(
        desktop: &DesktopConfig,
        source: &str,
    ) -> Result<Self, Box<dyn Error>> {
        let mut workspace = Workspace::with_layout(desktop, source)?;
        let window = workspace.shell.spawn_window(
            &mut workspace.tree,
            Some(workspace.root),
            Rect::new(100.0, 100.0, 800.0, 600.0),
        )?;
        {
            let inspector = workspace.shell.inspector_mut();
            inspector.set(window, "title", json!("Welcome to OuroborosWM"))?;
            inspector.set(window, "background", json!(DEMO_WINDOW_BACKGROUND))?;
            inspector.set(window, "border_width", json!(2.0))?;
        }
        workspace.refresh_styles()?;
        Ok(Self { workspace, window })
    }

    pub fn render(&mut self, desktop: &DesktopConfig) -> Result<RenderedFrame, Box<dyn Error>> {
        let width = dimension(desktop.width, "config.desktop.width")?;
        let height = dimension(desktop.height, "config.desktop.height")?;
        let context = VulkanContext::new()?;
        let target = OffscreenTarget::new(&context, width, height, DEFAULT_FORMAT)?;
        let mut renderer = SceneRenderer::new(&context, DEFAULT_FORMAT)?;
        self.workspace.ensure_materials(&mut renderer)?;
        let scene = self.workspace.scene(
            desktop,
            &[WindowDraw::new(self.window, None)],
            renderer.material(),
        )?;
        Ok(renderer.render(&target, &scene, Color::BLACK)?)
    }
}

pub fn quad(rect: Rect, color: Color, material: MaterialId, z: i32) -> DrawCommand {
    DrawCommand::Quad {
        rect,
        color,
        material,
        z,
    }
}

#[allow(dead_code)]
fn center(rect: Rect) -> (f64, f64) {
    (
        f64::from(rect.x + rect.width / 2.0),
        f64::from(rect.y + rect.height / 2.0),
    )
}

#[cfg(test)]
pub fn window_title_rect(rect: Rect, height: f32) -> Rect {
    Rect::new(rect.x, rect.y, rect.width, height)
}

fn next_enum(current: &serde_json::Value, values: &[String], delta: i32) -> serde_json::Value {
    if values.is_empty() {
        return serde_json::Value::Null;
    }
    let index = current
        .as_str()
        .and_then(|value| values.iter().position(|candidate| candidate == value))
        .unwrap_or(0) as i64;
    let next = (index + i64::from(delta)).rem_euclid(values.len() as i64);
    serde_json::json!(values[next as usize])
}

fn parse_edit_value(buffer: &str, kind: &AttributeKind) -> Result<serde_json::Value, String> {
    match kind {
        AttributeKind::String | AttributeKind::Asset => Ok(json!(buffer)),
        AttributeKind::Color => {
            let text = buffer.trim();
            let digits = text.strip_prefix('#').unwrap_or(text);
            if matches!(digits.len(), 6 | 8) && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                Ok(json!(format!("#{}", digits.to_ascii_lowercase())))
            } else {
                Err("expected #RRGGBB or #RRGGBBAA".to_owned())
            }
        }
        AttributeKind::Int => buffer
            .trim()
            .parse::<i64>()
            .map(|value| json!(value))
            .map_err(|_| "expected an integer".to_owned()),
        AttributeKind::Float => {
            let value = buffer
                .trim()
                .parse::<f64>()
                .map_err(|_| "expected a number".to_owned())?;
            if value.is_finite() {
                Ok(json!(value))
            } else {
                Err("expected a finite number".to_owned())
            }
        }
        _ => Err("this attribute is not text editable".to_owned()),
    }
}

fn compact_value(value: &serde_json::Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 30 {
        let mut shortened: String = text.chars().take(29).collect();
        shortened.push('…');
        shortened
    } else {
        text
    }
}

pub fn borders(rect: Rect, width: f32) -> [Rect; 4] {
    [
        Rect::new(rect.x, rect.y, rect.width, width),
        Rect::new(rect.x, rect.bottom() - width, rect.width, width),
        Rect::new(rect.x, rect.y, width, rect.height),
        Rect::new(rect.right() - width, rect.y, width, rect.height),
    ]
}

pub fn dimension(value: f32, name: &str) -> Result<u32, Box<dyn Error>> {
    if !value.is_finite() || value <= 0.0 || value > u32::MAX as f32 {
        return Err(format!("{name} must be a positive finite dimension").into());
    }
    Ok(value.round() as u32)
}

/// Encodes an RGBA readback as a binary P6 PPM (alpha is dropped).
pub fn ppm_bytes(frame: &RenderedFrame) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(16 + frame.width() as usize * frame.height() as usize * 3);
    bytes.extend_from_slice(format!("P6\n{} {}\n255\n", frame.width(), frame.height()).as_bytes());
    for y in 0..frame.height() {
        for x in 0..frame.width() {
            let [red, green, blue, _] = frame
                .pixel_rgba(x, y)
                .expect("readback dimensions match the frame");
            bytes.extend_from_slice(&[red, green, blue]);
        }
    }
    bytes
}

pub fn string(runtime: &ConfigRuntime, expression: &str) -> Result<String, Box<dyn Error>> {
    runtime
        .eval(expression)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{expression} must be a string").into())
}

pub fn number(runtime: &ConfigRuntime, expression: &str) -> Result<f32, Box<dyn Error>> {
    let value = runtime.eval(expression)?;
    value
        .as_f64()
        .map(|number| number as f32)
        .ok_or_else(|| format!("{expression} must be a number").into())
}

fn optional_string(runtime: &ConfigRuntime, expression: &str) -> Option<String> {
    runtime
        .eval(expression)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
}

fn optional_number(runtime: &ConfigRuntime, expression: &str) -> Option<f32> {
    runtime
        .eval(expression)
        .ok()
        .and_then(|value| value.as_f64())
        .map(|number| number as f32)
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_LAYOUT, DesktopConfig, WindowDraw, Workspace, borders, parse_edit_value,
        window_title_rect,
    };
    use crate::settings::Overrides;
    use ouroboroswm_core::{ObjectId, Rect};
    use ouroboroswm_inspect::AttributeKind;
    use ouroboroswm_ui::EventKind;
    use serde_json::json;

    #[test]
    fn color_text_parsing_accepts_hex_with_or_without_hash() {
        assert_eq!(
            parse_edit_value("#0AFF0A", &AttributeKind::Color),
            Ok(json!("#0aff0a"))
        );
        assert_eq!(
            parse_edit_value("89b4fa", &AttributeKind::Color),
            Ok(json!("#89b4fa"))
        );
        assert_eq!(
            parse_edit_value("#00000000", &AttributeKind::Color),
            Ok(json!("#00000000"))
        );
        assert!(parse_edit_value("#12345", &AttributeKind::Color).is_err());
        assert!(parse_edit_value("#zzzzzz", &AttributeKind::Color).is_err());
    }

    #[test]
    fn default_config_provides_desktop_values() {
        let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
        config
            .load(include_str!("../../../assets/default.lua"))
            .unwrap();
        let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
        assert_eq!(desktop.name, "OuroborosWM");
        assert_eq!(desktop.width, 1920.0);
        assert_eq!(desktop.height, 1080.0);
        assert_eq!(desktop.panel_height, 32.0);
    }

    #[test]
    fn theme_rule_computes_panel_style() {
        let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
        config
            .load(include_str!("../../../assets/default.lua"))
            .unwrap();
        let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
        let styles = desktop.theme().unwrap();
        let style = styles
            .compute(&ouroboroswm_style::StyleTarget::new(1, "panel"), None)
            .unwrap();
        assert_eq!(
            style.get("background").and_then(|value| value.as_str()),
            Some("#1e1e2e")
        );
        assert_eq!(
            style.get("thickness").and_then(|value| value.as_f64()),
            Some(32.0)
        );
    }

    fn desktop() -> DesktopConfig {
        DesktopConfig {
            name: "test".into(),
            width: 1920.0,
            height: 1080.0,
            panel_height: 32.0,
            background: "#111111".into(),
            panel_background: "#222222".into(),
            panel_foreground: "#ffffff".into(),
            focus_border: "#89b4fa".into(),
            focus_width: 2.0,
        }
    }

    #[test]
    fn inline_style_edit_updates_the_panel_computed_style() {
        let workspace = super::Workspace::new(&desktop()).unwrap();
        let original = workspace.panel_style.get("background").cloned();
        let mut workspace = workspace;
        workspace
            .set_style_attribute(workspace.panel, "background", serde_json::json!("#abcdef"))
            .unwrap();
        assert_ne!(workspace.panel_style.get("background").cloned(), original);
        assert_eq!(
            workspace
                .panel_style
                .get("background")
                .and_then(serde_json::Value::as_str),
            Some("#abcdef")
        );
    }

    #[test]
    fn lua_click_mutates_the_object_style() {
        let source = r##"
            function ui()
                local panel = wm.spawn("panel", nil, {
                    name = "panel",
                    rect = { x = 0, y = 0, width = 200, height = 32 },
                    attributes = { thickness = 32 },
                })
                wm.spawn("button", panel, {
                    name = "menu",
                    rect = { x = 4, y = 4, width = 40, height = 24 },
                    attributes = { label = "Menu" },
                    on_click = function(self, event)
                        return { consume = true, set = { background = "#ff0000" } }
                    end,
                })
            end

            function layout(ctx) return {} end
        "##;
        let mut workspace = Workspace::with_layout(&desktop(), source).unwrap();
        let menu = workspace
            .tree
            .preorder()
            .into_iter()
            .find(|id| workspace.object_name(*id) == Some("menu"))
            .unwrap();
        let rect = workspace.tree.object(menu).unwrap().rect();
        assert!(workspace.wants_pointer(menu));
        let consumed = workspace
            .dispatch_pointer(
                ouroboroswm_ui::EventKind::Click,
                f64::from(rect.x + rect.width / 2.0),
                f64::from(rect.y + rect.height / 2.0),
                Some(1),
            )
            .unwrap();
        assert!(consumed.consumed);
        assert_eq!(
            workspace
                .styles
                .effective(menu)
                .unwrap()
                .get("background")
                .and_then(serde_json::Value::as_str),
            Some("#ff0000")
        );
    }

    #[test]
    fn client_window_is_the_pointer_target_and_has_no_lua_handler() {
        let mut demo = super::Demo::build(&desktop()).unwrap();
        assert_eq!(demo.workspace.object_at(500.0, 400.0), Some(demo.window));
        assert!(!demo.workspace.wants_pointer(demo.window));
        let consumed = demo
            .workspace
            .dispatch_pointer(
                ouroboroswm_ui::EventKind::PointerDown,
                500.0,
                400.0,
                Some(0x110),
            )
            .unwrap();
        assert!(!consumed.consumed);
    }

    fn opened_window(workspace: &mut super::Workspace) -> ObjectId {
        let window = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(0.0, 0.0, 100.0, 100.0),
            )
            .unwrap();
        workspace.refresh_styles().unwrap();
        workspace.dispatch_window_open(window).unwrap();
        window
    }

    #[test]
    fn lua_title_drag_moves_and_clamps_the_window() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);
        assert_eq!(
            workspace.tree.object(window).unwrap().rect(),
            Rect::new(100.0, 100.0, 800.0, 600.0)
        );

        let down = workspace
            .dispatch_pointer(EventKind::PointerDown, 200.0, 110.0, Some(0x110))
            .unwrap();
        assert!(down.consumed);
        assert!(down.capture);

        let moved = workspace
            .dispatch_pointer_to(EventKind::PointerMove, window, 250.0, 160.0, None)
            .unwrap();
        assert!(moved.consumed);
        assert_eq!(
            workspace.tree.object(window).unwrap().rect(),
            Rect::new(150.0, 150.0, 800.0, 600.0)
        );

        workspace
            .dispatch_pointer_to(EventKind::PointerMove, window, -10_000.0, -10_000.0, None)
            .unwrap();
        assert_eq!(
            workspace.tree.object(window).unwrap().rect(),
            Rect::new(0.0, 0.0, 800.0, 600.0)
        );

        let up = workspace
            .dispatch_pointer_to(EventKind::PointerUp, window, 0.0, 0.0, Some(0x110))
            .unwrap();
        assert!(up.consumed);
    }

    #[test]
    fn lua_right_edge_resize_respects_the_minimum_size() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);

        let down = workspace
            .dispatch_pointer(EventKind::PointerDown, 897.0, 400.0, Some(0x110))
            .unwrap();
        assert!(down.capture);

        workspace
            .dispatch_pointer_to(EventKind::PointerMove, window, 957.0, 400.0, None)
            .unwrap();
        assert_eq!(
            workspace.tree.object(window).unwrap().rect(),
            Rect::new(100.0, 100.0, 860.0, 600.0)
        );

        workspace
            .dispatch_pointer_to(EventKind::PointerMove, window, -10_000.0, 400.0, None)
            .unwrap();
        assert_eq!(
            workspace.tree.object(window).unwrap().rect(),
            Rect::new(100.0, 100.0, 64.0, 600.0)
        );
    }

    #[test]
    fn lua_body_press_focuses_without_capturing_the_pointer() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);

        let down = workspace
            .dispatch_pointer(EventKind::PointerDown, 400.0, 400.0, Some(0x110))
            .unwrap();
        assert!(!down.consumed);
        assert!(!down.capture);
        assert_eq!(workspace.tree.focused(), Some(window));
        assert_eq!(
            workspace.tree.object(window).unwrap().rect(),
            Rect::new(100.0, 100.0, 800.0, 600.0)
        );
    }

    #[test]
    fn lua_shift_tab_cycles_the_stack_backwards() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let first = opened_window(&mut workspace);
        let _second = opened_window(&mut workspace);
        let third = opened_window(&mut workspace);
        assert_eq!(workspace.tree.focused(), Some(third));

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 15, 0.0, 0.0, true, true)
                .unwrap()
        );
        assert_eq!(workspace.tree.focused(), Some(first));
    }

    #[test]
    fn workspace_bar_click_switches_workspaces() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);
        let bar = workspace
            .tree
            .preorder()
            .into_iter()
            .find(|id| workspace.object_name(*id) == Some("workspaces"))
            .unwrap();
        let rect = workspace.tree.object(bar).unwrap().rect();
        let slot = rect.width / 9.0;
        let center_y = f64::from(rect.y + rect.height / 2.0);

        let switched = workspace
            .dispatch_pointer(
                ouroboroswm_ui::EventKind::Click,
                f64::from(rect.x + slot * 1.5),
                center_y,
                Some(0x110),
            )
            .unwrap();
        assert!(switched.consumed);
        assert!(!workspace.tree.object(window).unwrap().visible());

        let restored = workspace
            .dispatch_pointer(
                ouroboroswm_ui::EventKind::Click,
                f64::from(rect.x + slot * 0.5),
                center_y,
                Some(0x110),
            )
            .unwrap();
        assert!(restored.consumed);
        assert!(workspace.tree.object(window).unwrap().visible());
        assert_eq!(workspace.tree.focused(), Some(window));
    }

    #[test]
    fn lua_maximize_uses_attributes_and_tracks_output_resize() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);
        let original = workspace.tree.object(window).unwrap().rect();

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 68, 0.0, 0.0, true, false)
                .unwrap()
        );
        let inspector = workspace.shell.inspector();
        assert_eq!(
            inspector.get_computed(window, "maximized").unwrap(),
            serde_json::json!(true)
        );
        assert!(
            inspector
                .get_computed(window, "restore_rect")
                .unwrap()
                .as_str()
                .is_some_and(|value| !value.is_empty())
        );

        workspace.resize(1280.0, 720.0).unwrap();
        assert_eq!(
            workspace.tree.object(window).unwrap().rect(),
            Rect::new(0.0, 40.0, 1280.0, 672.0)
        );

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 68, 0.0, 0.0, true, false)
                .unwrap()
        );
        assert_eq!(workspace.tree.object(window).unwrap().rect(), original);
    }

    #[test]
    fn lua_workspaces_hide_and_restore_windows() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let first = opened_window(&mut workspace);
        let second = opened_window(&mut workspace);

        assert!(workspace.tree.object(first).unwrap().visible());
        assert!(workspace.tree.object(second).unwrap().visible());

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 3, 0.0, 0.0, true, false)
                .unwrap()
        );
        assert!(!workspace.tree.object(first).unwrap().visible());
        assert!(!workspace.tree.object(second).unwrap().visible());
        assert_eq!(workspace.tree.focused(), Some(workspace.root));

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 2, 0.0, 0.0, true, false)
                .unwrap()
        );
        assert!(workspace.tree.object(first).unwrap().visible());
        assert!(workspace.tree.object(second).unwrap().visible());
        assert_eq!(workspace.tree.focused(), Some(second));
    }

    #[test]
    fn lua_maximize_toggles_the_window_rect() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);
        let original = workspace.tree.object(window).unwrap().rect();

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 68, 0.0, 0.0, true, false)
                .unwrap()
        );
        let maximized = workspace.tree.object(window).unwrap().rect();
        assert_eq!(maximized.x, 0.0);
        assert_eq!(maximized.y, 32.0 + 8.0);
        assert_eq!(maximized.width, 1920.0);
        assert_eq!(maximized.height, 1080.0 - 40.0 - 8.0);
        assert_eq!(workspace.take_resized_windows(), vec![window]);

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 68, 0.0, 0.0, true, false)
                .unwrap()
        );
        assert_eq!(workspace.tree.object(window).unwrap().rect(), original);
    }

    #[test]
    fn lua_titlebar_close_button_queues_a_close_request() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);
        let down = workspace
            .dispatch_pointer(EventKind::PointerDown, 883.0, 112.0, Some(0x110))
            .unwrap();
        assert!(down.consumed);
        assert_eq!(workspace.take_close_requests(), vec![window]);
    }

    #[test]
    fn lua_titlebar_minimize_button_hides_the_window() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);
        let down = workspace
            .dispatch_pointer(EventKind::PointerDown, 835.0, 112.0, Some(0x110))
            .unwrap();
        assert!(down.consumed);
        assert!(!workspace.tree.object(window).unwrap().visible());
        assert_eq!(workspace.tree.focused(), Some(workspace.root));
    }

    #[test]
    fn lua_titlebar_maximize_button_toggles_the_window_rect() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);
        let original = workspace.tree.object(window).unwrap().rect();

        assert!(
            workspace
                .dispatch_pointer(EventKind::PointerDown, 859.0, 112.0, Some(0x110))
                .unwrap()
                .consumed
        );
        assert_eq!(
            workspace.tree.object(window).unwrap().rect(),
            Rect::new(0.0, 40.0, 1920.0, 1032.0)
        );
        assert_eq!(workspace.take_resized_windows(), vec![window]);

        assert!(
            workspace
                .dispatch_pointer(EventKind::PointerDown, 1879.0, 52.0, Some(0x110))
                .unwrap()
                .consumed
        );
        assert_eq!(workspace.tree.object(window).unwrap().rect(), original);
    }

    #[test]
    fn lua_minimize_and_cycle_restore_the_window() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 67, 0.0, 0.0, true, false)
                .unwrap()
        );
        assert!(!workspace.tree.object(window).unwrap().visible());
        assert_eq!(
            workspace
                .shell
                .inspector()
                .get_computed(window, "minimized")
                .unwrap(),
            serde_json::json!(true)
        );
        assert_eq!(workspace.tree.focused(), Some(workspace.root));

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 15, 0.0, 0.0, true, false)
                .unwrap()
        );
        assert!(workspace.tree.object(window).unwrap().visible());
        assert_eq!(
            workspace
                .shell
                .inspector()
                .get_computed(window, "minimized")
                .unwrap(),
            serde_json::json!(false)
        );
        assert_eq!(workspace.tree.focused(), Some(window));
    }

    #[test]
    fn lua_window_restore_applies_persisted_workspace_and_minimized_state() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);
        workspace
            .name_object(window, "window:test".to_owned())
            .unwrap();

        workspace
            .set_style_attribute(window, "workspace", serde_json::json!(2))
            .unwrap();
        assert!(workspace.tree.object(window).unwrap().visible());
        workspace.dispatch_window_restore(window).unwrap();
        assert!(!workspace.tree.object(window).unwrap().visible());
        assert_eq!(workspace.tree.focused(), Some(workspace.root));

        workspace
            .set_style_attribute(window, "workspace", serde_json::json!(1))
            .unwrap();
        workspace.dispatch_window_restore(window).unwrap();
        assert!(workspace.tree.object(window).unwrap().visible());

        workspace
            .set_style_attribute(window, "minimized", serde_json::json!(true))
            .unwrap();
        workspace.dispatch_window_restore(window).unwrap();
        assert!(!workspace.tree.object(window).unwrap().visible());
    }

    #[test]
    fn lua_alt_f4_queues_a_close_request() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = opened_window(&mut workspace);

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 62, 0.0, 0.0, true, false)
                .unwrap()
        );
        assert_eq!(workspace.take_close_requests(), vec![window]);
    }

    #[test]
    fn focusing_a_window_raises_it_above_the_others() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let first = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(100.0, 100.0, 400.0, 300.0),
            )
            .unwrap();
        let second = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(150.0, 150.0, 300.0, 200.0),
            )
            .unwrap();

        workspace.focus_window(first).unwrap();
        workspace.focus_window(second).unwrap();
        assert_eq!(workspace.tree.focused(), Some(second));
        assert!(
            workspace.tree.object(second).unwrap().z() > workspace.tree.object(first).unwrap().z()
        );

        workspace.focus_window(first).unwrap();
        assert_eq!(workspace.tree.focused(), Some(first));
        assert!(
            workspace.tree.object(first).unwrap().z() > workspace.tree.object(second).unwrap().z()
        );
    }

    #[test]
    fn lua_window_open_places_focuses_and_queues_close() {
        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(0.0, 0.0, 100.0, 100.0),
            )
            .unwrap();
        workspace.refresh_styles().unwrap();

        workspace.dispatch_window_open(window).unwrap();
        assert_eq!(workspace.tree.focused(), Some(window));
        assert_eq!(
            workspace.tree.object(window).unwrap().rect(),
            Rect::new(100.0, 100.0, 800.0, 600.0)
        );

        assert!(
            workspace
                .dispatch_key(EventKind::KeyDown, 62, 0.0, 0.0, true, false)
                .unwrap()
        );
        assert_eq!(workspace.take_close_requests(), vec![window]);
    }

    #[test]
    fn default_layout_computes_root_and_panel_geometry() {
        let workspace = super::Workspace::new(&desktop()).unwrap();
        assert_eq!(
            workspace.tree.object(workspace.root).unwrap().rect(),
            Rect::new(0.0, 0.0, 1920.0, 1080.0)
        );
        assert_eq!(
            workspace.tree.object(workspace.panel).unwrap().rect(),
            Rect::new(0.0, 0.0, 1920.0, 32.0)
        );
    }

    #[test]
    fn resize_runs_the_lua_layout() {
        let source = r#"
            function layout(ctx)
                local rects = {}
                for _, object in ipairs(ctx.objects) do
                    if object.type == "root" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = ctx.height,
                        }
                    elseif object.type == "panel" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = ctx.height - ctx.width / 10,
                            width = ctx.width, height = ctx.width / 10,
                        }
                    end
                end
                return rects
            end
        "#;
        let mut workspace = super::Workspace::with_layout(&desktop(), source).unwrap();
        assert_eq!(
            workspace.tree.object(workspace.panel).unwrap().rect(),
            Rect::new(0.0, 888.0, 1920.0, 192.0)
        );

        workspace.resize(800.0, 600.0).unwrap();

        assert_eq!(
            workspace.tree.object(workspace.root).unwrap().rect(),
            Rect::new(0.0, 0.0, 800.0, 600.0)
        );
        assert_eq!(
            workspace.tree.object(workspace.panel).unwrap().rect(),
            Rect::new(0.0, 520.0, 800.0, 80.0)
        );
    }

    #[test]
    fn failing_layout_leaves_geometry_untouched() {
        let source = r#"
            function layout(ctx)
                if ctx.width < 200 then
                    error("desktop is too narrow")
                end
                local rects = {}
                for _, object in ipairs(ctx.objects) do
                    if object.type == "root" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = ctx.height,
                        }
                    elseif object.type == "panel" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = 32,
                        }
                    end
                end
                return rects
            end
        "#;
        let mut workspace = super::Workspace::with_layout(&desktop(), source).unwrap();
        let root_before = workspace.tree.object(workspace.root).unwrap().rect();
        let panel_before = workspace.tree.object(workspace.panel).unwrap().rect();

        assert!(workspace.resize(100.0, 100.0).is_err());

        assert_eq!(
            workspace.tree.object(workspace.root).unwrap().rect(),
            root_before
        );
        assert_eq!(
            workspace.tree.object(workspace.panel).unwrap().rect(),
            panel_before
        );
    }

    #[test]
    fn lua_layout_can_place_client_windows() {
        let source = r#"
            function layout(ctx)
                local rects = {}
                local windows = {}
                for _, object in ipairs(ctx.objects) do
                    if object.type == "root" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = ctx.height,
                        }
                    elseif object.type == "panel" then
                        rects[#rects + 1] = {
                            id = object.id, x = 0, y = 0,
                            width = ctx.width, height = 32,
                        }
                    elseif object.type == "window" then
                        table.insert(windows, object)
                    end
                end
                for index, object in ipairs(windows) do
                    rects[#rects + 1] = {
                        id = object.id,
                        x = 0,
                        y = 32 + (index - 1) * 100,
                        width = ctx.width,
                        height = 100,
                    }
                end
                return rects
            end
        "#;
        let mut workspace = super::Workspace::with_layout(&desktop(), source).unwrap();
        let first = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(10.0, 10.0, 50.0, 50.0),
            )
            .unwrap();
        let second = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(20.0, 20.0, 50.0, 50.0),
            )
            .unwrap();

        workspace.resize(800.0, 600.0).unwrap();

        assert_eq!(
            workspace.tree.object(first).unwrap().rect(),
            Rect::new(0.0, 32.0, 800.0, 100.0)
        );
        assert_eq!(
            workspace.tree.object(second).unwrap().rect(),
            Rect::new(0.0, 132.0, 800.0, 100.0)
        );
    }

    #[test]
    fn resize_updates_root_and_panel_but_keeps_windows() {
        let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
        config
            .load(include_str!("../../../assets/default.lua"))
            .unwrap();
        let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
        let mut workspace = super::Workspace::new(&desktop).unwrap();
        let window = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(50.0, 60.0, 320.0, 200.0),
            )
            .unwrap();

        workspace.resize(1280.0, 720.0).unwrap();

        assert_eq!(
            workspace.tree.object(workspace.root).unwrap().rect(),
            Rect::new(0.0, 0.0, 1280.0, 720.0)
        );
        let panel = workspace.tree.object(workspace.panel).unwrap().rect();
        assert_eq!(panel.width, 1280.0);
        assert_eq!(panel.height, desktop.panel_height);
        assert_eq!(
            workspace.tree.object(window).unwrap().rect(),
            Rect::new(50.0, 60.0, 320.0, 200.0)
        );
        assert!(workspace.resize(0.0, 720.0).is_err());
    }

    #[test]
    fn borders_surround_the_window_without_gaps() {
        let rect = Rect::new(10.0, 20.0, 100.0, 50.0);
        let borders = borders(rect, 2.0);
        assert_eq!(borders[0], Rect::new(10.0, 20.0, 100.0, 2.0));
        assert_eq!(borders[1], Rect::new(10.0, 68.0, 100.0, 2.0));
        assert_eq!(borders[2], Rect::new(10.0, 20.0, 2.0, 50.0));
        assert_eq!(borders[3], Rect::new(108.0, 20.0, 2.0, 50.0));
    }

    #[test]
    fn title_bar_spans_the_top_of_the_window() {
        let rect = Rect::new(10.0, 20.0, 100.0, 50.0);
        assert_eq!(
            window_title_rect(rect, 24.0),
            Rect::new(10.0, 20.0, 100.0, 24.0)
        );
    }

    #[test]
    fn window_chrome_comes_from_lua_draw_not_a_special_scene_branch() {
        use ouroboroswm_renderer::{DrawCommand, MaterialId};

        let mut workspace = super::Workspace::new(&desktop()).unwrap();
        let window = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(100.0, 100.0, 400.0, 300.0),
            )
            .unwrap();
        workspace
            .shell
            .inspector_mut()
            .set(window, "app_id", json!("kitty"))
            .unwrap();
        workspace.refresh_styles().unwrap();

        let scene = workspace
            .scene(
                &desktop(),
                &[WindowDraw::new(window, None)],
                MaterialId::from_raw(0),
            )
            .unwrap();
        assert!(scene.commands().iter().any(|command| matches!(
            command,
            DrawCommand::Text { text, .. } if text == "kitty"
        )));
        assert!(
            scene
                .commands()
                .iter()
                .filter(|command| matches!(command, DrawCommand::Quad { .. }))
                .count()
                >= 5
        );
    }

    #[test]
    fn persisted_overrides_outrank_the_base_styles() {
        let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
        config.load(DEFAULT_LAYOUT).unwrap();
        let desktop = DesktopConfig::from_runtime(config.current()).unwrap();

        let mut overrides = Overrides::default();
        overrides.set("panel", "background", json!("#123456"));
        let workspace = Workspace::with_source(&desktop, DEFAULT_LAYOUT, overrides, None).unwrap();
        assert_eq!(
            workspace.panel_style.get("background"),
            Some(&json!("#123456"))
        );
    }

    #[test]
    fn inspector_edit_is_recorded_for_autosave() {
        let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
        config.load(DEFAULT_LAYOUT).unwrap();
        let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
        let mut workspace = Workspace::new(&desktop).unwrap();

        workspace
            .set_style_attribute(workspace.panel, "background", json!("#abcdef"))
            .unwrap();
        assert_eq!(
            workspace.panel_style.get("background"),
            Some(&json!("#abcdef"))
        );
        assert_eq!(
            workspace
                .overrides()
                .get("panel")
                .and_then(|properties| properties.get("background")),
            Some(&json!("#abcdef"))
        );
    }

    #[test]
    fn autosave_writes_overrides_to_the_sidecar_file() {
        let dir = std::env::temp_dir().join(format!("ouroboroswm-autosave-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("user.json");

        let mut config = ouroboroswm_config::ReloadableConfig::new().unwrap();
        config.load(DEFAULT_LAYOUT).unwrap();
        let desktop = DesktopConfig::from_runtime(config.current()).unwrap();
        let mut workspace = Workspace::with_source(
            &desktop,
            DEFAULT_LAYOUT,
            Overrides::default(),
            Some(path.clone()),
        )
        .unwrap();
        workspace
            .set_style_attribute(workspace.panel, "background", json!("#0f0f0f"))
            .unwrap();
        workspace.save_overrides_now().unwrap();

        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            saved.get("panel").and_then(|panel| panel.get("background")),
            Some(&json!("#0f0f0f"))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn inspector_toggles_and_lists_every_bound_object() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();

        assert!(!workspace.inspector_visible());
        assert!(workspace.handle_inspector_key(88, false).unwrap());
        assert!(workspace.inspector_visible());

        let inspector = workspace.inspector.as_ref().unwrap();
        assert!(inspector.objects.contains(&workspace.panel));
        assert!(!inspector.objects.contains(&inspector.object));

        assert!(workspace.handle_inspector_key(1, false).unwrap());
        assert!(!workspace.inspector_visible());
    }

    #[test]
    fn inspector_toggle_adds_high_z_scene_commands() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        let material = ouroboroswm_renderer::MaterialId::from_raw(0);
        let hidden = workspace.scene(&desktop, &[], material).unwrap();
        let hidden_count = hidden.commands().len();

        workspace.handle_inspector_key(88, false).unwrap();
        let visible = workspace.scene(&desktop, &[], material).unwrap();

        assert!(visible.commands().len() > hidden_count);
        assert!(
            visible
                .commands()
                .iter()
                .map(ouroboroswm_renderer::DrawCommand::z)
                .max()
                .is_some_and(|z| z >= 40_000)
        );
    }

    #[test]
    fn inspector_renders_over_the_desktop() {
        let desktop = desktop();
        let mut demo = super::Demo::build(&desktop).unwrap();
        demo.workspace.handle_inspector_key(88, false).unwrap();
        let frame = match demo.render(&desktop) {
            Ok(frame) => frame,
            Err(error) => {
                eprintln!("skipping Vulkan inspector render: {error}");
                return;
            }
        };
        let pixel = frame.pixel_rgba(1900, 100).expect("in-bounds pixel");
        assert_ne!(pixel, [0x11, 0x11, 0x11, 255]);
    }

    #[test]
    fn inspector_pointer_selects_object_and_attribute_rows() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        workspace.handle_inspector_key(88, false).unwrap();

        let panel_index = workspace
            .inspector
            .as_ref()
            .unwrap()
            .objects
            .iter()
            .position(|id| *id == workspace.panel)
            .unwrap();
        let list = workspace.inspector.as_ref().unwrap().list;
        let list_rect = workspace.tree.object(list).unwrap().rect();
        let row_y = list_rect.y + ((panel_index + 1) as f32 + 0.5) * super::INSPECTOR_LINE_HEIGHT;
        assert!(
            workspace
                .handle_inspector_pointer(f64::from(list_rect.x) + 8.0, f64::from(row_y))
                .unwrap()
        );
        assert_eq!(
            workspace.inspector.as_ref().unwrap().object_index,
            panel_index
        );

        let details = workspace.inspector.as_ref().unwrap().details;
        let details_rect = workspace.tree.object(details).unwrap().rect();
        let names = workspace.attribute_names(workspace.panel);
        let background = names.iter().position(|name| name == "background").unwrap();
        let attribute_y = details_rect.y + (background as f32 + 2.5) * super::INSPECTOR_LINE_HEIGHT;
        workspace
            .handle_inspector_pointer(f64::from(details_rect.x) + 8.0, f64::from(attribute_y))
            .unwrap();
        assert_eq!(
            workspace.inspector.as_ref().unwrap().attribute_index,
            background
        );

        // Clicks outside the overlay are not consumed.
        assert!(!workspace.handle_inspector_pointer(1.0, 1000.0).unwrap());
    }

    #[test]
    fn inspector_text_editor_commits_string_attributes() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        let window = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(10.0, 10.0, 200.0, 150.0),
            )
            .unwrap();
        workspace
            .name_object(window, "window:test".to_owned())
            .unwrap();
        workspace.refresh_inspector().unwrap();
        workspace.handle_inspector_key(88, false).unwrap();

        let window_index = workspace
            .inspector
            .as_ref()
            .unwrap()
            .objects
            .iter()
            .position(|id| *id == window)
            .unwrap();
        let title_index = workspace
            .attribute_names(window)
            .iter()
            .position(|name| name == "title")
            .unwrap();
        {
            let inspector = workspace.inspector.as_mut().unwrap();
            inspector.object_index = window_index;
            inspector.attribute_index = title_index;
        }

        assert!(workspace.handle_inspector_key(28, false).unwrap());
        assert!(workspace.inspector_editing());
        workspace
            .inspector
            .as_mut()
            .unwrap()
            .editing
            .as_mut()
            .unwrap()
            .buffer
            .clear();
        workspace.handle_inspector_text('h').unwrap();
        workspace.handle_inspector_text('i').unwrap();
        assert!(
            workspace
                .handle_inspector_edit_sym(smithay::input::keyboard::keysyms::KEY_Return.into())
                .unwrap()
        );

        assert!(!workspace.inspector_editing());
        assert_eq!(
            workspace
                .shell
                .inspector()
                .get_computed(window, "title")
                .unwrap(),
            json!("hi")
        );
        assert_eq!(
            workspace
                .overrides()
                .get("window:test")
                .and_then(|properties| properties.get("title")),
            Some(&json!("hi"))
        );
    }

    #[test]
    fn inspector_number_editor_rejects_invalid_input() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        let window = workspace
            .shell
            .spawn_window(
                &mut workspace.tree,
                Some(workspace.root),
                Rect::new(10.0, 10.0, 200.0, 150.0),
            )
            .unwrap();
        workspace.refresh_inspector().unwrap();
        workspace.handle_inspector_key(88, false).unwrap();

        let window_index = workspace
            .inspector
            .as_ref()
            .unwrap()
            .objects
            .iter()
            .position(|id| *id == window)
            .unwrap();
        let width_index = workspace
            .attribute_names(window)
            .iter()
            .position(|name| name == "border_width")
            .unwrap();
        {
            let inspector = workspace.inspector.as_mut().unwrap();
            inspector.object_index = window_index;
            inspector.attribute_index = width_index;
        }

        assert!(workspace.handle_inspector_key(28, false).unwrap());
        {
            let edit = workspace
                .inspector
                .as_mut()
                .unwrap()
                .editing
                .as_mut()
                .unwrap();
            edit.buffer.clear();
            edit.buffer.push_str("not-a-number");
        }
        workspace
            .handle_inspector_edit_sym(smithay::input::keyboard::keysyms::KEY_Return.into())
            .unwrap();
        assert!(workspace.inspector_editing());
        assert!(
            workspace
                .inspector
                .as_ref()
                .unwrap()
                .editing
                .as_ref()
                .unwrap()
                .error
                .is_some()
        );

        {
            let edit = workspace
                .inspector
                .as_mut()
                .unwrap()
                .editing
                .as_mut()
                .unwrap();
            edit.buffer.clear();
            edit.buffer.push_str("6.5");
        }
        workspace
            .handle_inspector_edit_sym(smithay::input::keyboard::keysyms::KEY_Return.into())
            .unwrap();
        assert!(!workspace.inspector_editing());
        assert_eq!(
            workspace
                .shell
                .inspector()
                .get_computed(window, "border_width")
                .unwrap(),
            json!(6.5)
        );
    }

    #[test]
    fn inspector_color_editor_commits_hex_and_persists_it() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        workspace.handle_inspector_key(88, false).unwrap();

        let panel_index = workspace
            .inspector
            .as_ref()
            .unwrap()
            .objects
            .iter()
            .position(|id| *id == workspace.panel)
            .unwrap();
        let names = workspace.attribute_names(workspace.panel);
        let background = names.iter().position(|name| name == "background").unwrap();
        {
            let inspector = workspace.inspector.as_mut().unwrap();
            inspector.object_index = panel_index;
            inspector.attribute_index = background;
        }

        // Enter opens a text editor for colors instead of cycling a palette.
        assert!(workspace.handle_inspector_key(28, false).unwrap());
        assert!(workspace.inspector_editing());

        {
            let edit = workspace
                .inspector
                .as_mut()
                .unwrap()
                .editing
                .as_mut()
                .unwrap();
            edit.buffer.clear();
            edit.buffer.push_str("zzz");
        }
        workspace
            .handle_inspector_edit_sym(smithay::input::keyboard::keysyms::KEY_Return.into())
            .unwrap();
        assert!(workspace.inspector_editing());
        assert!(
            workspace
                .inspector
                .as_ref()
                .unwrap()
                .editing
                .as_ref()
                .unwrap()
                .error
                .is_some()
        );

        {
            let edit = workspace
                .inspector
                .as_mut()
                .unwrap()
                .editing
                .as_mut()
                .unwrap();
            edit.buffer.clear();
            edit.buffer.push_str("0AFF0A");
        }
        workspace
            .handle_inspector_edit_sym(smithay::input::keyboard::keysyms::KEY_Return.into())
            .unwrap();
        assert!(!workspace.inspector_editing());
        assert_eq!(
            workspace
                .shell
                .inspector()
                .get_computed(workspace.panel, "background")
                .unwrap(),
            json!("#0aff0a")
        );
        assert_eq!(
            workspace
                .overrides()
                .get("panel")
                .and_then(|properties| properties.get("background")),
            Some(&json!("#0aff0a"))
        );
    }

    #[test]
    fn inspector_hierarchy_collapses_and_expands_descendants() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        workspace.handle_inspector_key(88, false).unwrap();

        let child = *workspace
            .tree
            .children(workspace.panel)
            .unwrap()
            .first()
            .unwrap();
        let panel_index = workspace
            .inspector
            .as_ref()
            .unwrap()
            .objects
            .iter()
            .position(|id| *id == workspace.panel)
            .unwrap();
        workspace.inspector.as_mut().unwrap().object_index = panel_index;

        assert!(workspace.handle_inspector_key(57, false).unwrap());
        assert!(
            workspace
                .inspector
                .as_ref()
                .unwrap()
                .collapsed
                .contains(&workspace.panel)
        );
        assert!(
            !workspace
                .inspector
                .as_ref()
                .unwrap()
                .objects
                .contains(&child)
        );

        assert!(workspace.handle_inspector_key(57, false).unwrap());
        assert!(
            workspace
                .inspector
                .as_ref()
                .unwrap()
                .objects
                .contains(&child)
        );
    }

    #[test]
    fn inspector_toggles_source_and_computed_details() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        workspace.handle_inspector_key(88, false).unwrap();
        let details = workspace.inspector.as_ref().unwrap().details;

        let source = workspace
            .shell
            .inspector()
            .get(details, "content")
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned();
        assert!(source.contains("SOURCE"));

        assert!(workspace.handle_inspector_key(46, false).unwrap());
        let computed = workspace
            .shell
            .inspector()
            .get(details, "content")
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned();
        assert!(computed.contains("COMPUTED"));
        assert!(
            workspace
                .shell
                .inspector()
                .get(
                    workspace.inspector.as_ref().unwrap().object,
                    "show_computed"
                )
                .unwrap()
                .as_bool()
                .unwrap()
        );

        assert!(workspace.handle_inspector_key(46, false).unwrap());
        let source_again = workspace.shell.inspector().get(details, "content").unwrap();
        assert!(source_again.as_str().unwrap().contains("SOURCE"));
    }

    #[test]
    fn inspector_undo_and_redo_restore_the_previous_source_value() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        workspace.handle_inspector_key(88, false).unwrap();

        workspace
            .set_inspector_attribute(workspace.panel, "background", json!("#abcdef"))
            .unwrap();
        assert_eq!(
            workspace
                .shell
                .inspector()
                .get_computed(workspace.panel, "background")
                .unwrap(),
            json!("#abcdef")
        );
        assert_eq!(
            workspace
                .overrides()
                .get("panel")
                .and_then(|properties| properties.get("background")),
            Some(&json!("#abcdef"))
        );

        assert!(workspace.handle_inspector_key(44, true).unwrap());
        assert_eq!(
            workspace
                .shell
                .inspector()
                .get_computed(workspace.panel, "background")
                .unwrap(),
            json!("#1e1e2e")
        );
        assert!(
            workspace
                .overrides()
                .get("panel")
                .and_then(|properties| properties.get("background"))
                .is_none()
        );

        assert!(workspace.handle_inspector_key(21, true).unwrap());
        assert_eq!(
            workspace
                .shell
                .inspector()
                .get_computed(workspace.panel, "background")
                .unwrap(),
            json!("#abcdef")
        );
        assert_eq!(
            workspace
                .overrides()
                .get("panel")
                .and_then(|properties| properties.get("background")),
            Some(&json!("#abcdef"))
        );
    }

    #[test]
    fn inspector_filter_limits_the_object_list_and_accepts_text() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        workspace.handle_inspector_key(88, false).unwrap();
        let badge = workspace
            .names
            .iter()
            .find_map(|(id, name)| (name == "badge").then_some(*id))
            .unwrap();

        assert!(workspace.begin_filter().unwrap());
        for character in "badge".chars() {
            workspace.handle_inspector_filter_text(character).unwrap();
        }
        assert_eq!(workspace.inspector.as_ref().unwrap().filter, "badge");
        assert_eq!(workspace.inspector.as_ref().unwrap().objects, vec![badge]);

        workspace.inspector.as_mut().unwrap().filter.clear();
        workspace.refresh_inspector().unwrap();
        assert!(workspace.inspector.as_ref().unwrap().objects.len() > 1);
    }

    #[test]
    fn hiding_the_inspector_stops_filter_typing() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        workspace.handle_inspector_key(88, false).unwrap();
        assert!(workspace.begin_filter().unwrap());
        assert!(workspace.inspector_filtering());

        workspace.handle_inspector_key(88, false).unwrap();
        assert!(!workspace.inspector_visible());
        assert!(!workspace.inspector_filtering());
        assert!(!workspace.inspector_typing());
    }

    #[test]
    fn inspector_wheel_scroll_moves_the_visible_window() {
        let desktop = desktop();
        let mut workspace = Workspace::new(&desktop).unwrap();
        for index in 0..60 {
            workspace
                .shell
                .spawn_text(
                    &mut workspace.tree,
                    Some(workspace.root),
                    Rect::new(0.0, 40.0 + index as f32, 100.0, 20.0),
                )
                .unwrap();
        }
        workspace.refresh_inspector().unwrap();
        workspace.handle_inspector_key(88, false).unwrap();
        assert_eq!(workspace.inspector.as_ref().unwrap().list_start, 0);

        assert!(workspace.handle_inspector_scroll(5.0).unwrap());
        assert_eq!(workspace.inspector.as_ref().unwrap().list_start, 5);
        assert!(workspace.handle_inspector_scroll(-100.0).unwrap());
        assert_eq!(workspace.inspector.as_ref().unwrap().list_start, 0);
    }
}
