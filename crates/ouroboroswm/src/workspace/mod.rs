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
    ActionTarget, BehaviorOutcome, BehaviorRuntime, DrawList, EffectIntent, EventKind,
    GestureInput, KeyMods, Presentation, SessionAction, StyleMeta, StyleRuntime, UiConfig,
    UiDrawCommand, UiImage, WindowAction,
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

mod animation;
mod assets;
mod clocks;
mod config;
mod dispatch;
mod effects;
mod focus;
mod paths;
mod setup;
mod state;

pub(crate) use self::clocks::{FrameClock, MAX_FRAME_DT_MS, TimerClock, TimerEntry};
pub use self::config::{DesktopConfig, ppm_bytes};
pub(crate) use self::config::{content_insets, dimension};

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
