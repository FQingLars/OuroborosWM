//! Shared demo/workspace setup and scene composition used by the binary and the
//! headless compositor capture path.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::json;
use smithay::input::keyboard::keysyms;

use ouroboroswm_config::ConfigRuntime;
use ouroboroswm_core::{ObjectId, ObjectTree, Point, Rect};
use ouroboroswm_inspect::{
    AttributeKind, AttributeView, ObjectPath, ObjectView, PathSegment, RectView, TreeView,
    VIEW_FORMAT_VERSION,
};
use ouroboroswm_layout::{LayoutEngine, LayoutScene};
use ouroboroswm_renderer::{
    Color, DEFAULT_FORMAT, DrawCommand, MaterialId, OffscreenTarget, RenderedFrame, Scene,
    SceneRenderer, TextureId, VulkanContext,
};
use ouroboroswm_shell::{BUTTON_TYPE, ICON_TYPE, PANEL_TYPE, Shell, WINDOW_TYPE};
use ouroboroswm_style::{
    ComputedStyle, Layer, PropertyDefinition, Rule, Selector, StyleEngine, StyleSheet,
};
use ouroboroswm_ui::{
    ActionTarget, BehaviorOutcome, BehaviorRuntime, EffectIntent, EventKind, GestureInput, KeyMods,
    Presentation, SessionAction, StyleMeta, StyleRuntime, UiConfig, UiDrawCommand, UiImage,
    WindowAction,
};
use ouroboroswm_ui_ir::{
    Effect, EffectBatch, GeometryBatch, GeometryProposal, NodeSpec, StableKey, TreeSpec, Validator,
};

use crate::settings::Overrides;

pub const DEMO_WINDOW_BACKGROUND: &str = "#313244";

/// Layout source shipped with the binary. `Workspace::new` builds its layout
/// engine from this file, so the default config really drives root and panel
/// geometry instead of Rust constants.
const DEFAULT_LAYOUT: &str = include_str!("../../../../assets/default.lua");

mod inspector;
mod scene_builder;
mod surface;
#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(crate) use self::inspector::INSPECTOR_LINE_HEIGHT;
use self::inspector::{InspectorChange, InspectorUi};
use self::scene_builder::first_panel;

#[allow(unused_imports)]
pub(crate) use self::inspector::{parse_edit_value, undo_limit_from};
#[allow(unused_imports)]
pub(crate) use self::scene_builder::borders;
#[cfg(test)]
pub(crate) use self::scene_builder::window_title_rect;
pub use self::scene_builder::{ChildDraw, Demo, WindowDraw, quad};
pub(crate) use self::surface::accumulate_offset;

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
    /// Physical pixels per logical workspace unit.
    pub scale: f64,
    /// Optional per-connector scale overrides keyed by output name.
    pub output_scales: BTreeMap<String, f64>,
    /// Optional `wm.image` name drawn below every object as the wallpaper.
    pub wallpaper: Option<String>,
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
            scale: {
                let scale = optional_number(runtime, "config.desktop.scale").unwrap_or(1.0);
                if !scale.is_finite() || scale <= 0.0 {
                    return Err("config.desktop.scale must be finite and positive".into());
                }
                f64::from(scale)
            },
            output_scales: parse_output_scales(runtime)?,
            wallpaper: optional_string(runtime, "config.desktop.wallpaper"),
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
    /// Declaration key from `wm.spawn` to the object created at apply time.
    declarations: HashMap<StableKey, ObjectId>,
    behavior: BehaviorRuntime,
    material_ids: HashMap<String, Option<MaterialId>>,
    /// Ordered shader parameter names per material, used to resolve style maps.
    material_params: HashMap<String, Vec<String>>,
    /// RGBA8 images declared by `wm.image`, decoded at config load time.
    images: Vec<UiImage>,
    /// Uploaded textures keyed by image name; `None` means the upload failed.
    image_ids: HashMap<String, Option<TextureId>>,
    /// Assets already reported as missing, so a fallback logs once per name.
    warned: RefCell<HashSet<String>>,
    layout: LayoutEngine,
    names: HashMap<ObjectId, String>,
    overrides: Overrides,
    overrides_path: Option<PathBuf>,
    inspector: Option<InspectorUi>,
    close_requests: Vec<ObjectId>,
    /// Set while a `window_close_request` handler runs, so a handler cannot
    /// recursively enqueue the same close.
    close_request_active: bool,
    /// Set while focus events are being dispatched, so a handler that changes
    /// focus applies it without starting another event chain.
    focus_events_suppressed: bool,
    resized_windows: Vec<ObjectId>,
    visibility_changes: Vec<VisibilityChange>,
    history: Vec<InspectorChange>,
    redo: Vec<InspectorChange>,
    /// Presentation-only transforms keyed by object; never part of the tree.
    presentations: HashMap<ObjectId, Presentation>,
    frames: FrameClock,
    timers: TimerClock,
}

/// Per-object animation bookkeeping.
///
/// `active` only contains objects that declared `on_frame` and have not asked
/// to stop. `scanned` remembers the last tree size so an object spawned later
/// (a client window, a new UI node) is discovered on the next tick without
/// scanning the whole tree every idle frame.
#[derive(Debug, Default)]
struct FrameClock {
    /// Last dispatch per object, used for `event.dt_ms` with mixed intervals.
    last: HashMap<ObjectId, Instant>,
    active: HashSet<ObjectId>,
    /// Earliest next dispatch per active object.
    next_due: HashMap<ObjectId, Instant>,
    /// Objects whose `on_frame` returned `false`/`stop`; they are not re-armed
    /// until the configuration is rebuilt.
    finished: HashSet<ObjectId>,
    scanned: usize,
}

impl FrameClock {
    /// Re-arms an object that previously finished its `on_frame` animation.
    ///
    /// Lua uses this for event-driven transitions (open/close/minimize): the
    /// handler starts an animation and asks the engine for frames, then the
    /// animation stops itself when it reaches the final value.
    fn request(&mut self, object: ObjectId) {
        self.finished.remove(&object);
        self.active.insert(object);
        self.next_due.insert(object, Instant::now());
        self.last.remove(&object);
    }
}

/// Longest delta handed to Lua after a pause, sleep or debugger stop. It keeps
/// a one-shot animation from jumping to its end after the compositor resumes.
const MAX_FRAME_DT_MS: f64 = 100.0;

/// Per-object `on_timer` bookkeeping.
///
/// Timers are armed lazily on the first tick that sees the object, so the first
/// check after a spawn only asks for one frame. From then on `next_due` gates
/// both frame requests and dispatch: a one-second timer costs one frame per
/// second, not one per compositor poll.
#[derive(Debug, Default)]
struct TimerClock {
    entries: BTreeMap<ObjectId, TimerEntry>,
    /// Objects whose timer returned `stop`/errored (or disappeared); they stay
    /// quiet until the configuration is rebuilt.
    stopped: HashSet<ObjectId>,
    scanned: usize,
}

#[derive(Debug, Clone, Copy)]
struct TimerEntry {
    interval: Duration,
    next_due: Instant,
    /// Last dispatch (or arming) time; drives `event.dt_ms`.
    last_tick: Instant,
}

/// Result of a Lua pointer dispatch: whether the handler consumed the event and
/// whether it asked to keep receiving the pointer gesture until release.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DispatchOutcome {
    pub consumed: bool,
    pub capture: bool,
}

/// One Lua-driven visibility transition for a client window.
///
/// The compositor turns it into an advisory `xdg_toplevel` configure
/// (`Suspended`) or an X11 `_NET_WM_STATE_HIDDEN` update. Intermediary values
/// are not queued: only the last visibility per object is kept until drain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VisibilityChange {
    pub object: ObjectId,
    pub visible: bool,
}

impl DispatchOutcome {
    #[must_use]
    pub const fn handled(self) -> bool {
        self.consumed || self.capture
    }
}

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

    fn dispatch_focus_events(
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
            self.material_params
                .insert(material.name.clone(), material.parameters.clone());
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

    /// Uploads the PNG images declared by `wm.image` once per renderer.
    ///
    /// The renderer owns the textures; the workspace only keeps the name ->
    /// [`TextureId`] mapping used by `background_image`, `icon`/`source` and
    /// `config.desktop.wallpaper`. A failed upload is remembered as `None`, so
    /// the object falls back without retrying every frame.
    pub fn ensure_images(
        &mut self,
        renderer: &mut SceneRenderer<'_>,
    ) -> Result<(), Box<dyn Error>> {
        for image in &self.images {
            if self.image_ids.contains_key(&image.name) {
                continue;
            }
            let texture = renderer.textures_mut().upload(
                image.width,
                image.height,
                ash::vk::Format::R8G8B8A8_UNORM,
                &image.pixels,
            );
            match texture {
                Ok(texture) => {
                    self.image_ids.insert(image.name.clone(), Some(texture));
                }
                Err(error) => {
                    eprintln!("cannot upload image '{}': {error}", image.name);
                    self.image_ids.insert(image.name.clone(), None);
                }
            }
        }
        Ok(())
    }

    /// Drops image handles after the renderer was recreated.
    ///
    /// [`TextureId`]s are owned by one `SceneRenderer`, so the next
    /// [`Workspace::ensure_images`] re-uploads every declared image. Client
    /// frames are cleared separately by the presenter.
    pub fn reset_images(&mut self) {
        self.image_ids.clear();
        self.warned.borrow_mut().clear();
    }

    /// Drops `MaterialId` handles owned by the previous renderer.
    ///
    /// `TextureId` and `MaterialId` are renderer-local, so a renderer rebuilt
    /// after hotplug or VT resume must not keep the old ids. The next
    /// [`Workspace::ensure_materials`] re-registers every declared material.
    pub fn reset_materials(&mut self) {
        self.material_ids.clear();
        self.material_params.clear();
    }

    /// GPU texture of a declared image, if it uploaded successfully.
    #[must_use]
    pub fn image_texture(&self, name: &str) -> Option<TextureId> {
        self.image_ids.get(name).copied().flatten()
    }

    /// Whether an image name is declared by `wm.image`.
    #[must_use]
    pub fn has_image(&self, name: &str) -> bool {
        self.images.iter().any(|image| image.name == name)
    }

    /// Whether a Lua object (or ancestor) owns pointer press/release/click.
    #[must_use]
    pub fn wants_pointer(&self, object: ObjectId) -> bool {
        self.behavior.wants_pointer(&self.tree, object)
    }

    /// Whether at least one `on_frame` handler is still running or an object
    /// appeared since the last scan.
    ///
    /// The frontends use this together with [`Workspace::tick_frame`] to
    /// request frames only while an animation needs them. When every handler
    /// returned `false`/`stop` the next idle frame is preserved.
    #[must_use]
    pub fn animations_active(&self, now: Instant) -> bool {
        self.behavior.has_frame_handlers()
            && (self.frames.scanned != self.tree.len()
                || self.frames.active.iter().any(|object| {
                    self.frames
                        .next_due
                        .get(object)
                        .is_none_or(|due| *due <= now)
                }))
    }

    /// Runs every active `on_frame` handler with the real time since the
    /// previous animation frame.
    ///
    /// Returns `true` when at least one handler ran, so the caller can mark the
    /// output dirty. Handler errors and malformed results are logged and the
    /// object is removed from the animation set (per-object isolation).
    pub fn tick_frame(&mut self, now: Instant) -> bool {
        if !self.behavior.has_frame_handlers() {
            self.frames = FrameClock::default();
            return false;
        }

        if self.frames.scanned != self.tree.len() {
            self.frames.scanned = self.tree.len();
            self.frames
                .finished
                .retain(|object| self.tree.contains(*object));
            let ids = self.tree.preorder();
            for id in ids {
                if !self.frames.finished.contains(&id)
                    && !self.frames.active.contains(&id)
                    && self.behavior.is_frame_target(self.shell.inspector(), id)
                {
                    self.frames.active.insert(id);
                    self.frames.next_due.insert(id, now);
                }
            }
        }

        if self.frames.active.is_empty() {
            self.frames.last.clear();
            self.frames.next_due.clear();
            return false;
        }

        let targets: Vec<ObjectId> = self
            .frames
            .active
            .iter()
            .copied()
            .filter(|id| self.frames.next_due.get(id).is_none_or(|due| *due <= now))
            .collect();
        if targets.is_empty() {
            return false;
        }

        let mut ran = false;
        for id in targets {
            if !self.tree.contains(id) {
                self.frames.active.remove(&id);
                self.frames.next_due.remove(&id);
                self.frames.last.remove(&id);
                self.frames.finished.insert(id);
                continue;
            }
            // The first frame after idle uses `dt = 0`: there is no meaningful
            // elapsed time and a large jump would finish one-shot animations
            // instantly.
            let dt_ms = self.frames.last.get(&id).map_or(0.0, |last| {
                now.saturating_duration_since(*last).as_secs_f64() * 1000.0
            });
            let dt_ms = dt_ms.clamp(0.0, MAX_FRAME_DT_MS);
            let Some(outcome) = self.behavior.dispatch_frame(
                &self.tree,
                self.shell.inspector(),
                Some(&self.styles),
                &self.names,
                id,
                dt_ms,
            ) else {
                self.frames.active.remove(&id);
                self.frames.next_due.remove(&id);
                self.frames.last.remove(&id);
                self.frames.finished.insert(id);
                self.presentations.remove(&id);
                continue;
            };
            ran = true;
            self.frames.last.insert(id, now);
            let interval = self.behavior.frame_interval_ms(self.shell.inspector(), id);
            self.frames
                .next_due
                .insert(id, now + std::time::Duration::from_millis(interval));
            let has_presentation = outcome.presentation.is_some();
            let stop = outcome.stop || !outcome.errors.is_empty();
            let failed = self.apply_outcome(id, outcome).is_err();
            if !has_presentation || stop || failed {
                self.presentations.remove(&id);
            }
            if stop || failed {
                self.frames.active.remove(&id);
                self.frames.next_due.remove(&id);
                self.frames.last.remove(&id);
                self.frames.finished.insert(id);
            }
        }
        ran
    }

    /// Runs any pending `on_frame` transitions to completion.
    ///
    /// Offscreen frontends (`--dump-frame`, `--capture`) have no presentation
    /// loop, so a freshly opened window would otherwise render its first
    /// animation frame (often fully transparent). This is intentionally a
    /// fixed number of simulated ticks, not a real sleep.
    pub fn finish_animations(&mut self) {
        let start = Instant::now();
        for step in 0..90 {
            self.tick_frame(start + std::time::Duration::from_millis(step * 20));
        }
    }

    /// Whether a timer wants a frame right now.
    ///
    /// An unscanned tree reports `true` once so newly spawned timer objects are
    /// armed on the next frame; after that only a due timer does. Idle output
    /// therefore neither renders animation frames nor dispatches timers.
    #[must_use]
    pub fn timers_active(&self, now: Instant) -> bool {
        self.behavior.has_timer_handlers()
            && (self.timers.scanned != self.tree.len()
                || self
                    .timers
                    .entries
                    .values()
                    .any(|entry| entry.next_due <= now))
    }

    /// Earliest frame/timer deadline, if any.
    ///
    /// Idle frontends pass this to `poll(2)` so a 30 fps wallpaper wakes at
    /// ~33 ms instead of busy-looping, while a 1 s clock wakes exactly once a
    /// second. `None` means no scheduled work and the frontend may use its
    /// periodic config/autosave bound.
    #[must_use]
    pub fn next_wakeup(&self) -> Option<Instant> {
        let frames = self
            .frames
            .active
            .iter()
            .filter_map(|object| self.frames.next_due.get(object).copied());
        let timers = self.timers.entries.values().map(|entry| entry.next_due);
        frames.chain(timers).min()
    }

    /// Arms newly seen `on_timer` targets and dispatches every timer that is
    /// due at `now`.
    ///
    /// Returns `true` when at least one handler ran. `event.dt_ms` is the real
    /// elapsed time since the previous tick of that timer (the arm time for the
    /// first tick, which is normally the interval). A timer is re-armed from
    /// `now`, so a delayed tick does not cause a burst of catch-up ticks.
    /// Handler errors and `{ stop = true }` isolate to that object and stop its
    /// timer until the configuration is rebuilt.
    pub fn tick_timers(&mut self, now: Instant) -> bool {
        if !self.behavior.has_timer_handlers() {
            self.timers = TimerClock::default();
            return false;
        }
        self.sync_timers(now);
        if self.timers.entries.is_empty() {
            return false;
        }

        let due: Vec<ObjectId> = self
            .timers
            .entries
            .iter()
            .filter(|(_, entry)| entry.next_due <= now)
            .map(|(id, _)| *id)
            .collect();
        let mut ran = false;
        for id in due {
            if !self.tree.contains(id) {
                self.stop_timer(id);
                continue;
            }
            let Some(entry) = self.timers.entries.get(&id).copied() else {
                continue;
            };
            let dt_ms = now.saturating_duration_since(entry.last_tick).as_secs_f64() * 1000.0;
            let Some(outcome) = self.behavior.dispatch_timer(
                &self.tree,
                self.shell.inspector(),
                Some(&self.styles),
                &self.names,
                id,
                dt_ms,
            ) else {
                self.stop_timer(id);
                continue;
            };
            ran = true;
            let stop = outcome.stop || !outcome.errors.is_empty();
            let failed = self.apply_outcome(id, outcome).is_err();
            if stop || failed {
                self.stop_timer(id);
            } else {
                match now.checked_add(entry.interval) {
                    Some(next_due) => {
                        if let Some(entry) = self.timers.entries.get_mut(&id) {
                            entry.last_tick = now;
                            entry.next_due = next_due;
                        }
                    }
                    None => self.stop_timer(id),
                }
            }
        }
        ran
    }

    /// Arms `on_timer` objects that appeared since the last scan.
    fn sync_timers(&mut self, now: Instant) {
        if self.timers.scanned == self.tree.len() {
            return;
        }
        self.timers.scanned = self.tree.len();
        self.timers.entries.retain(|id, _| self.tree.contains(*id));
        self.timers.stopped.retain(|id| self.tree.contains(*id));
        for id in self.tree.preorder() {
            if self.timers.entries.contains_key(&id) || self.timers.stopped.contains(&id) {
                continue;
            }
            if !self.behavior.is_timer_target(self.shell.inspector(), id) {
                continue;
            }
            let interval = Duration::from_millis(
                self.behavior
                    .timer_interval_ms(self.shell.inspector(), id)
                    .max(1),
            );
            let Some(next_due) = now.checked_add(interval) else {
                self.timers.stopped.insert(id);
                continue;
            };
            self.timers.entries.insert(
                id,
                TimerEntry {
                    interval,
                    next_due,
                    last_tick: now,
                },
            );
        }
    }

    fn stop_timer(&mut self, id: ObjectId) {
        self.timers.entries.remove(&id);
        self.timers.stopped.insert(id);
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

    /// Resolves a Lua-supplied target: stable declaration key or runtime object.
    ///
    /// `wm.spawn` returns a stable key, while `event.windows` exposes real
    /// `ObjectId`s. Both are accepted so overlay ids from `ui()` and window
    /// actions from handlers can use the same grammar.
    #[must_use]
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
    fn presentation_for(&self, object: ObjectId) -> Presentation {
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

    fn window_event_point(&self, target: ObjectId) -> (f64, f64) {
        self.tree.object(target).map_or((0.0, 0.0), |node| {
            let rect = node.rect();
            (
                f64::from(rect.x + rect.width / 2.0),
                f64::from(rect.y + rect.height / 2.0),
            )
        })
    }

    fn dispatch_window_event(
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

    fn apply_outcome(
        &mut self,
        target: ObjectId,
        outcome: BehaviorOutcome,
    ) -> Result<DispatchOutcome, Box<dyn Error>> {
        for error in &outcome.errors {
            eprintln!("lua handler: {error}");
        }

        // Handlers express intent; the adapter converts it into the typed
        // effect/geometry contract and validates the whole batch before any
        // state is touched.
        let (effects, geometry) = self.effects_for_outcome(target, &outcome)?;
        let tree = self.effect_tree()?;
        let validator = Validator::new(self.shell.inspector().registry().clone())?;
        if let Err(error) = validator
            .validate_effects(&tree, &effects)
            .and_then(|()| validator.validate_geometry(&tree, &geometry))
        {
            eprintln!("lua handler: {error}");
            return Ok(DispatchOutcome {
                consumed: outcome.consumed,
                capture: false,
            });
        }

        let relayout = !outcome.windows.is_empty();
        let mut capture = false;
        for effect in effects.effects() {
            match effect {
                Effect::SetAttribute {
                    target,
                    property,
                    value,
                } => {
                    let object = self.object_for_effect(target)?;
                    self.set_style_attribute(object, property, value.clone())?;
                    if property == "maximized" || property == "fullscreen" {
                        // The state must reach the client even when Lua kept
                        // the same geometry (for example a screen-sized app).
                        self.note_resize(object);
                    }
                }
                Effect::SetVisible { target, visible } => {
                    let object = self.object_for_effect(target)?;
                    let changed = self
                        .tree
                        .object(object)
                        .is_ok_and(|node| node.visible() != *visible);
                    self.tree.set_visible(object, *visible)?;
                    if changed {
                        self.note_visibility(object, *visible);
                    }
                }
                Effect::Focus { target } => {
                    let next = target
                        .as_ref()
                        .map(|key| self.object_for_effect(key))
                        .transpose()?;
                    self.set_focus(next)?;
                }
                Effect::Raise { target } => {
                    let object = self.object_for_effect(target)?;
                    if object != self.root {
                        self.raise_window(object)?;
                    }
                }
                Effect::Close { target } => {
                    let object = self.object_for_effect(target)?;
                    if !self.close_request_active {
                        self.request_close(object)?;
                    }
                }
                Effect::RequestFrame { target } => {
                    self.frames.request(self.object_for_effect(target)?);
                }
                Effect::CapturePointer { capture: value, .. } => capture = *value,
            }
        }
        self.write_geometry(&geometry)?;
        if let Some(presentation) = outcome.presentation {
            self.presentations.insert(target, presentation);
        }

        if relayout
            && let Some(root) = self.tree.object(self.root).ok().map(|node| node.rect())
            && root.width > 0.0
            && root.height > 0.0
        {
            self.relayout(root.width, root.height)?;
        }
        Ok(DispatchOutcome {
            consumed: outcome.consumed,
            capture,
        })
    }

    /// Validates and applies one geometry change through the same contract as
    /// handler effects. Used by protocol adapters (layer-shell, X11) that
    /// receive geometry outside Lua.
    pub fn apply_geometry_proposal(
        &mut self,
        object: ObjectId,
        rect: Rect,
    ) -> Result<(), Box<dyn Error>> {
        let mut geometry = GeometryBatch::new();
        geometry.push(GeometryProposal {
            target: self.effect_key(object)?,
            rect,
        });
        self.apply_geometry(&geometry)
    }

    fn apply_geometry(&mut self, geometry: &GeometryBatch) -> Result<(), Box<dyn Error>> {
        let tree = self.effect_tree()?;
        let validator = Validator::new(self.shell.inspector().registry().clone())?;
        validator.validate_geometry(&tree, geometry)?;
        self.write_geometry(geometry)
    }

    fn write_geometry(&mut self, geometry: &GeometryBatch) -> Result<(), Box<dyn Error>> {
        for proposal in geometry.proposals() {
            let object = self.object_for_effect(&proposal.target)?;
            if self.tree.object(object)?.rect() == proposal.rect {
                continue;
            }
            self.tree.set_rect(object, proposal.rect)?;
            self.note_resize(object);
        }
        Ok(())
    }

    fn effects_for_outcome(
        &self,
        target: ObjectId,
        outcome: &BehaviorOutcome,
    ) -> Result<(EffectBatch, GeometryBatch), Box<dyn Error>> {
        let mut effects = EffectBatch::new();
        let mut geometry = GeometryBatch::new();
        let target_key = self.effect_key(target)?;

        for intent in &outcome.effects {
            match intent {
                EffectIntent::SetAttribute {
                    target,
                    property,
                    value,
                } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    effects.push(Effect::SetAttribute {
                        target: self.effect_key(object)?,
                        property: property.clone(),
                        value: value.clone(),
                    });
                }
                EffectIntent::Rect { target, rect } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    geometry.push(GeometryProposal {
                        target: self.effect_key(object)?,
                        rect: *rect,
                    });
                }
                EffectIntent::Focus { target } => {
                    let target = target
                        .as_ref()
                        .map(|target| {
                            self.resolve_target(target)
                                .map(|object| self.effect_key(object))
                                .transpose()
                        })
                        .transpose()?
                        .flatten();
                    effects.push(Effect::Focus { target });
                }
                EffectIntent::Raise { target } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    effects.push(Effect::Raise {
                        target: self.effect_key(object)?,
                    });
                }
                EffectIntent::Close { target } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    effects.push(Effect::Close {
                        target: self.effect_key(object)?,
                    });
                }
                EffectIntent::RequestFrame { target } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    effects.push(Effect::RequestFrame {
                        target: self.effect_key(object)?,
                    });
                }
                EffectIntent::Capture { target, capture } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    effects.push(Effect::CapturePointer {
                        target: self.effect_key(object)?,
                        capture: *capture,
                    });
                }
                EffectIntent::Window(action) => {
                    self.push_window_action(action, &mut effects, &mut geometry)?;
                }
            }
        }

        for (object, property, value) in &outcome.mutations {
            effects.push(Effect::SetAttribute {
                target: self.effect_key(*object)?,
                property: property.clone(),
                value: value.clone(),
            });
        }
        if outcome.focus {
            effects.push(Effect::Focus {
                target: Some(target_key.clone()),
            });
        }
        if outcome.raise {
            effects.push(Effect::Raise {
                target: target_key.clone(),
            });
        }
        if outcome.close {
            effects.push(Effect::Close {
                target: target_key.clone(),
            });
        }
        if outcome.request_frame {
            effects.push(Effect::RequestFrame {
                target: target_key.clone(),
            });
        }
        if outcome.capture {
            effects.push(Effect::CapturePointer {
                target: target_key.clone(),
                capture: true,
            });
        }
        if let Some(rect) = outcome.rect {
            geometry.push(GeometryProposal {
                target: target_key.clone(),
                rect,
            });
        }

        for action in &outcome.windows {
            self.push_window_action(action, &mut effects, &mut geometry)?;
        }
        Ok((effects, geometry))
    }

    fn push_window_action(
        &self,
        action: &WindowAction,
        effects: &mut EffectBatch,
        geometry: &mut GeometryBatch,
    ) -> Result<(), Box<dyn Error>> {
        let Some(object) = self.resolve_target(&action.id) else {
            return Ok(());
        };
        let key = self.effect_key(object)?;
        if action.animate {
            effects.push(Effect::RequestFrame {
                target: key.clone(),
            });
        }
        for (property, value) in &action.set {
            effects.push(Effect::SetAttribute {
                target: key.clone(),
                property: property.clone(),
                value: value.clone(),
            });
        }
        if let Some(visible) = action.visible {
            effects.push(Effect::SetVisible {
                target: key.clone(),
                visible,
            });
        }
        if let Some(rect) = action.rect {
            geometry.push(GeometryProposal {
                target: key.clone(),
                rect,
            });
        }
        if action.focus {
            effects.push(Effect::Focus {
                target: Some(key.clone()),
            });
        }
        if action.raise {
            effects.push(Effect::Raise {
                target: key.clone(),
            });
        }
        if action.close {
            effects.push(Effect::Close { target: key });
        }
        Ok(())
    }

    fn effect_key(&self, object: ObjectId) -> Result<StableKey, Box<dyn Error>> {
        if object == self.root {
            return Ok(StableKey::new("root")?);
        }
        Ok(StableKey::new(self.object_path_key(object)?)?)
    }

    fn object_for_effect(&self, key: &StableKey) -> Result<ObjectId, Box<dyn Error>> {
        if key.as_str() == "root" {
            return Ok(self.root);
        }
        // Top-level names may contain a colon (`window:kitty`). ObjectPath's
        // canonical key keeps that name verbatim, but parsing it as
        // `type:name` would split it and look for the wrong child. Resolve the
        // explicit name first, then fall back to the structured path.
        if let Some((object, _)) = self
            .names
            .iter()
            .find(|(_, name)| name.as_str() == key.as_str())
            && self.tree.contains(*object)
        {
            return Ok(*object);
        }
        let path = ObjectPath::parse(key.as_str())
            .ok_or_else(|| format!("invalid object path: {}", key.as_str()))?;
        self.object_by_path(&path)
    }

    fn effect_tree(&self) -> Result<TreeSpec, Box<dyn Error>> {
        let mut tree = TreeSpec::new();
        let root = self.tree.object(self.root)?;
        tree.push(NodeSpec {
            key: StableKey::new("root")?,
            type_name: "root".to_owned(),
            parent: None,
            rect: Some(root.rect()),
            attributes: BTreeMap::new(),
            classes: Vec::new(),
            states: Vec::new(),
            z: root.z(),
            visible: root.visible(),
        });
        for object in self.tree.preorder() {
            if object == self.root {
                continue;
            }
            let node = self.tree.object(object)?;
            let parent = node
                .parent()
                .map(|parent| self.effect_key(parent))
                .transpose()?;
            tree.push(NodeSpec {
                key: self.effect_key(object)?,
                type_name: self.object_type_name(object),
                parent,
                rect: Some(node.rect()),
                attributes: BTreeMap::new(),
                classes: Vec::new(),
                states: Vec::new(),
                z: node.z(),
                visible: node.visible(),
            });
        }
        Ok(tree)
    }

    fn note_resize(&mut self, object: ObjectId) {
        if self.is_window(object) && !self.resized_windows.contains(&object) {
            self.resized_windows.push(object);
        }
    }

    /// Queues a visibility transition for a client window.
    ///
    /// Repeated transitions for one object collapse into the last value, so a
    /// hide-then-show sequence that never reached the client does not send an
    /// obsolete `Suspended` configure.
    fn note_visibility(&mut self, object: ObjectId, visible: bool) {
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
    ///
    /// The compositor executes them from its poll loop, never inside a Lua
    /// handler, so the panel menu can close before the machine goes down.
    pub fn take_session_actions(&mut self) -> Vec<SessionAction> {
        self.behavior.take_session_actions()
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

    /// Explicit display/persistence name of an object, if it has one.
    #[must_use]
    pub fn object_name(&self, object: ObjectId) -> Option<&str> {
        self.names.get(&object).map(String::as_str)
    }

    /// Stable path from the root, built from type/name/sibling index.
    ///
    /// `ObjectId` is intentionally not part of this identity: ids change when
    /// the workspace is rebuilt from a hot-reloaded config.
    pub fn object_path(&self, object: ObjectId) -> Result<ObjectPath, Box<dyn Error>> {
        let mut segments = Vec::new();
        let mut current = Some(object);
        while let Some(id) = current {
            if id == self.root {
                break;
            }
            let node = self.tree.object(id)?;
            let type_name = self.object_type_name(id);
            let name = self.names.get(&id).cloned().unwrap_or_default();
            let index = self.sibling_index(id, &type_name)?;
            segments.push(PathSegment::new(type_name, name, index));
            current = node.parent();
        }
        segments.reverse();
        Ok(ObjectPath::new(segments))
    }

    /// Canonical override/IPC key for an object.
    pub fn object_path_key(&self, object: ObjectId) -> Result<String, Box<dyn Error>> {
        Ok(self.object_path(object)?.key())
    }

    /// Resolves an [`ObjectPath`] back to the current runtime handle.
    ///
    /// Segments with a type only match that type; named segments match the
    /// explicit name. This is the IPC/override counterpart of [`Self::object_path`].
    pub fn object_by_path(&self, path: &ObjectPath) -> Result<ObjectId, Box<dyn Error>> {
        let mut current = self.root;
        for segment in path.segments() {
            let children = self.tree.children(current)?;
            let mut index = 0;
            let mut found = None;
            for child in children {
                if !segment.type_name.is_empty()
                    && self.object_type_name(*child) != segment.type_name
                {
                    continue;
                }
                if segment.name.is_empty() {
                    if index == segment.index {
                        found = Some(*child);
                        break;
                    }
                    index += 1;
                } else if self
                    .names
                    .get(child)
                    .is_some_and(|name| name == &segment.name)
                {
                    found = Some(*child);
                    break;
                }
            }
            current = found.ok_or_else(|| format!("object path not found: {}", path.key()))?;
        }
        Ok(current)
    }

    /// Serializable snapshot of one object, addressed by `ObjectPath`.
    pub fn object_view(&self, object: ObjectId) -> Result<ObjectView, Box<dyn Error>> {
        let paths = self.path_map()?;
        self.object_view_with_paths(object, &paths)
    }

    /// Serializable preorder snapshot used by the external inspector.
    pub fn tree_view(&self) -> Result<TreeView, Box<dyn Error>> {
        let paths = self.path_map()?;
        let objects = self
            .tree
            .preorder()
            .into_iter()
            .map(|id| self.object_view_with_paths(id, &paths))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(TreeView {
            format_version: VIEW_FORMAT_VERSION,
            root: String::new(),
            objects,
        })
    }

    fn path_map(&self) -> Result<HashMap<ObjectId, String>, Box<dyn Error>> {
        let mut paths = HashMap::new();
        for id in self.tree.preorder() {
            paths.insert(id, self.object_path_key(id)?);
        }
        Ok(paths)
    }

    fn object_view_with_paths(
        &self,
        object: ObjectId,
        paths: &HashMap<ObjectId, String>,
    ) -> Result<ObjectView, Box<dyn Error>> {
        let node = self.tree.object(object)?;
        let path = paths
            .get(&object)
            .cloned()
            .ok_or_else(|| format!("missing path for {object}"))?;
        let type_name = if object == self.root {
            "root".to_owned()
        } else {
            self.object_type_name(object)
        };
        let attributes = self
            .shell
            .inspector()
            .bound_type(object)
            .ok()
            .and_then(|type_id| self.shell.inspector().schema(type_id).ok())
            .map(|definitions| {
                definitions
                    .iter()
                    .map(|definition| {
                        let overridden = self
                            .styles
                            .engine()
                            .inline(object.get())
                            .is_some_and(|inline| inline.contains_key(&definition.name));
                        let source = self.source_attribute_value(object, &definition.name);
                        let computed = self
                            .styles
                            .effective(object)
                            .and_then(|style| style.get(&definition.name))
                            .cloned()
                            .or_else(|| {
                                self.shell
                                    .inspector()
                                    .get_computed(object, &definition.name)
                                    .ok()
                            })
                            .unwrap_or_else(|| definition.default.clone());
                        AttributeView::from_definition(definition, source, computed, overridden)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let children = node
            .children()
            .iter()
            .filter_map(|child| paths.get(child).cloned())
            .collect();
        let parent = node.parent().and_then(|parent| paths.get(&parent).cloned());
        Ok(ObjectView {
            path,
            type_name,
            name: self.names.get(&object).cloned(),
            parent,
            rect: RectView::from(node.rect()),
            z: node.z(),
            visible: node.visible(),
            focused: self.tree.focused() == Some(object),
            children,
            attributes,
        })
    }

    /// Applies persisted overrides by path, with a legacy-name fallback for
    /// sidecars written before `ObjectPath` existed.
    fn apply_persisted_overrides(&mut self) -> Result<(), Box<dyn Error>> {
        let entries: Vec<(
            String,
            std::collections::BTreeMap<String, serde_json::Value>,
        )> = self
            .overrides
            .iter()
            .map(|(key, properties)| (key.clone(), properties.clone()))
            .collect();
        let mut by_path = HashMap::new();
        let mut by_name = HashMap::new();
        for id in self.tree.preorder() {
            if id == self.root {
                continue;
            }
            if let Ok(key) = self.object_path_key(id) {
                by_path.insert(key, id);
            }
            if let Some(name) = self.names.get(&id) {
                by_name.entry(name.clone()).or_insert(id);
            }
        }
        for (key, properties) in entries {
            let Some(id) = by_path
                .get(&key)
                .copied()
                .or_else(|| by_name.get(&key).copied())
            else {
                continue;
            };
            for (property, value) in properties {
                self.styles.set_inline(id, property, value);
            }
        }
        Ok(())
    }

    fn apply_overrides_for_object(
        &mut self,
        object: ObjectId,
        skip_minimized: bool,
    ) -> Result<(), Box<dyn Error>> {
        let path = self.object_path(object)?;
        let key = path.key();
        let mut keys = Vec::new();
        if let Some(legacy) = path.legacy_name()
            && legacy != key
        {
            keys.push(legacy.to_owned());
        }
        keys.push(key);
        for key in keys {
            if let Some(properties) = self.overrides.get(&key).cloned() {
                for (property, value) in properties {
                    // A fresh launch should show its window even if an older
                    // session persisted `minimized=true` for the same app.
                    if skip_minimized && property == "minimized" {
                        continue;
                    }
                    self.styles.set_inline(object, property, value);
                }
            }
        }
        Ok(())
    }

    /// Persists (or removes) one inline value under the object's stable path.
    pub(super) fn persist_style_value(
        &mut self,
        object: ObjectId,
        property: &str,
        value: Option<serde_json::Value>,
    ) -> Result<(), Box<dyn Error>> {
        let path = self.object_path(object)?;
        let key = path.key();
        match &value {
            Some(value) => self.overrides.set(&key, property, value.clone()),
            None => self.overrides.remove(&key, property),
        }
        if let Some(legacy) = path.legacy_name()
            && legacy != key
        {
            self.overrides.remove(legacy, property);
        }
        Ok(())
    }

    fn object_type_name(&self, object: ObjectId) -> String {
        self.shell
            .inspector()
            .bound_type(object)
            .ok()
            .and_then(|type_id| {
                self.shell
                    .inspector()
                    .registry()
                    .name(type_id)
                    .ok()
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "object".to_owned())
    }

    fn sibling_index(&self, object: ObjectId, type_name: &str) -> Result<usize, Box<dyn Error>> {
        let node = self.tree.object(object)?;
        let Some(parent) = node.parent() else {
            return Ok(0);
        };
        let mut index = 0;
        for sibling in self.tree.children(parent)? {
            if *sibling == object {
                break;
            }
            if self.object_type_name(*sibling) == type_name {
                index += 1;
            }
        }
        Ok(index)
    }

    /// Assigns a stable persistence name to a tree object. Existing overrides
    /// for its path (or legacy name) are applied immediately.
    pub fn name_object(&mut self, object: ObjectId, name: String) -> Result<(), Box<dyn Error>> {
        self.name_object_impl(object, name, false)
    }

    fn name_object_impl(
        &mut self,
        object: ObjectId,
        name: String,
        skip_minimized: bool,
    ) -> Result<(), Box<dyn Error>> {
        if self.names.get(&object) == Some(&name) {
            return Ok(());
        }
        self.names.insert(object, name);
        self.apply_overrides_for_object(object, skip_minimized)?;
        self.refresh_styles()?;
        if self.is_window(object) {
            self.dispatch_window_restore(object)?;
        }
        Ok(())
    }

    /// Assigns a collision-free name to a client window and applies overrides
    /// for the resulting path. Auto names use `window:<app_id>` with `#N`
    /// suffixes, so several windows of one application do not share edits.
    pub(crate) fn assign_window_name(
        &mut self,
        object: ObjectId,
        app_id: &str,
    ) -> Result<(), Box<dyn Error>> {
        let current = self.names.get(&object).cloned();
        if current
            .as_deref()
            .is_some_and(|name| !name.starts_with("window:"))
        {
            return Ok(());
        }
        let base = format!(
            "window:{}",
            if app_id.is_empty() { "window" } else { app_id }
        );
        let mut candidate = base.clone();
        let mut suffix = 2;
        while self
            .names
            .iter()
            .any(|(id, name)| *id != object && name == &candidate)
        {
            candidate = format!("{base}#{suffix}");
            suffix += 1;
        }
        if current.as_deref() == Some(candidate.as_str()) {
            return Ok(());
        }
        self.name_object_impl(object, candidate, true)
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

    fn relayout(&mut self, width: f32, height: f32) -> Result<(), Box<dyn Error>> {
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

#[allow(dead_code)]
fn center(rect: Rect) -> (f64, f64) {
    (
        f64::from(rect.x + rect.width / 2.0),
        f64::from(rect.y + rect.height / 2.0),
    )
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

fn content_insets(value: &serde_json::Value) -> (f32, f32, f32, f32) {
    let number = |value: Option<&serde_json::Value>| {
        value
            .and_then(serde_json::Value::as_f64)
            .filter(|value| value.is_finite())
            .map_or(0.0, |value| value as f32)
    };
    if let Some(values) = value.as_array()
        && values.len() >= 4
    {
        return (
            number(values.first()),
            number(values.get(1)),
            number(values.get(2)),
            number(values.get(3)),
        );
    }
    if let Some(values) = value.as_object() {
        return (
            number(values.get("top")),
            number(values.get("right")),
            number(values.get("bottom")),
            number(values.get("left")),
        );
    }
    (0.0, 0.0, 0.0, 0.0)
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

fn parse_output_scales(runtime: &ConfigRuntime) -> Result<BTreeMap<String, f64>, Box<dyn Error>> {
    let Ok(value) = runtime.eval("config.outputs") else {
        return Ok(BTreeMap::new());
    };
    if value.is_null() {
        return Ok(BTreeMap::new());
    }
    let Some(outputs) = value.as_object() else {
        return Err("config.outputs must be a table keyed by output name".into());
    };
    let mut scales = BTreeMap::new();
    for (name, entry) in outputs {
        let Some(entry) = entry.as_object() else {
            return Err(format!("config.outputs.{name} must be a table").into());
        };
        let Some(value) = entry.get("scale") else {
            continue;
        };
        let Some(scale) = value.as_f64() else {
            return Err(format!("config.outputs.{name}.scale must be a number").into());
        };
        if !scale.is_finite() || scale <= 0.0 {
            return Err(format!("config.outputs.{name}.scale must be finite and positive").into());
        }
        scales.insert(name.clone(), scale);
    }
    Ok(scales)
}

pub(crate) fn dimension(value: f32, name: &str) -> Result<u32, Box<dyn Error>> {
    if !value.is_finite() || value <= 0.0 || value > u32::MAX as f32 {
        return Err(format!("{name} must be a positive finite dimension").into());
    }
    Ok(value.round() as u32)
}
