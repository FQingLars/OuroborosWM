//! Lua behavior: event handlers, custom draw commands and SPIR-V materials.
//!
//! Handlers and `draw` functions are declared on a type and optionally
//! overridden per object. Events bubble from the target object toward the root
//! until a handler consumes them; errors are isolated and never abort the
//! compositor.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use chrono::{Datelike, Offset, Timelike};
use mlua::{Function, RegistryKey, Table, Value};
use ouroboroswm_config::{ConfigError, ConfigRuntime};
use ouroboroswm_core::{ObjectId, ObjectTree, Point, Rect};
use ouroboroswm_inspect::{AttributeKind, Inspector};
use ouroboroswm_ui_ir::StableKey;
use serde_json::Value as JsonValue;

use crate::StyleRuntime;
use crate::session::{SessionAction, SessionQueue};

/// Pointer, keyboard and window-lifecycle events dispatched to Lua handlers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EventKind {
    Click,
    PointerDown,
    PointerUp,
    PointerMove,
    TouchDown,
    TouchMove,
    TouchUp,
    TouchCancel,
    KeyDown,
    KeyUp,
    WindowOpen,
    WindowRestore,
    WindowMoveRequest,
    WindowResizeRequest,
    WindowMinimizeRequest,
    WindowCloseRequest,
    Focus,
    Frame,
    Timer,
    Gesture,
}

impl EventKind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::PointerDown => "pointer_down",
            Self::PointerUp => "pointer_up",
            Self::PointerMove => "pointer_move",
            Self::TouchDown => "touch_down",
            Self::TouchMove => "touch_move",
            Self::TouchUp => "touch_up",
            Self::TouchCancel => "touch_cancel",
            Self::KeyDown => "key_down",
            Self::KeyUp => "key_up",
            Self::WindowOpen => "window_open",
            Self::WindowRestore => "window_restore",
            Self::WindowMoveRequest => "window_move_request",
            Self::WindowResizeRequest => "window_resize_request",
            Self::WindowMinimizeRequest => "window_minimize_request",
            Self::WindowCloseRequest => "window_close_request",
            Self::Focus => "focus",
            Self::Frame => "frame",
            Self::Timer => "timer",
            Self::Gesture => "gesture",
        }
    }

    #[must_use]
    pub const fn declaration_key(self) -> &'static str {
        match self {
            Self::Click => "on_click",
            Self::PointerDown => "on_pointer_down",
            Self::PointerUp => "on_pointer_up",
            Self::PointerMove => "on_pointer_move",
            Self::TouchDown => "on_touch_down",
            Self::TouchMove => "on_touch_move",
            Self::TouchUp => "on_touch_up",
            Self::TouchCancel => "on_touch_cancel",
            Self::KeyDown => "on_key_down",
            Self::KeyUp => "on_key_up",
            Self::WindowOpen => "on_window_open",
            Self::WindowRestore => "on_window_restore",
            Self::WindowMoveRequest => "on_window_move_request",
            Self::WindowResizeRequest => "on_window_resize_request",
            Self::WindowMinimizeRequest => "on_window_minimize_request",
            Self::WindowCloseRequest => "on_window_close_request",
            Self::Focus => "on_focus",
            Self::Frame => "on_frame",
            Self::Timer => "on_timer",
            Self::Gesture => "on_gesture",
        }
    }

    /// Pointer handler used when a config predates touch events.
    ///
    /// Touch is a first-class Lua event, but existing shell objects only
    /// declare pointer handlers. Falling back per object keeps old configs
    /// usable on touch screens without duplicating every handler.
    #[must_use]
    pub const fn pointer_fallback(self) -> Option<Self> {
        match self {
            Self::TouchDown => Some(Self::PointerDown),
            Self::TouchMove => Some(Self::PointerMove),
            Self::TouchUp => Some(Self::PointerUp),
            _ => None,
        }
    }
}

/// Default `timer_interval` for `on_timer`, in milliseconds.
pub const DEFAULT_TIMER_INTERVAL_MS: u64 = 1000;

/// Allowlisted commands declared with `wm.command`, keyed by name.
///
/// The same map is shared with the `wm.exec` Lua closure and with
/// [`BehaviorRuntime`], so a handler can run a declared command long after
/// `ui()` returned. It never contains an arbitrary argv from `wm.exec`.
pub type CommandTable = Rc<RefCell<HashMap<String, Vec<String>>>>;

/// Keyboard modifiers visible to Lua key handlers.
///
/// `super_key` is exposed to Lua as `event.super`; the Rust field cannot be
/// called `super` because that is a keyword.
///
/// `text` is the layout-aware character produced by the key press, as resolved
/// by the compositor's xkb state. It is `None` for releases, modifiers,
/// control characters and shortcuts that must not type into Lua text fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyMods {
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub super_key: bool,
    pub text: Option<char>,
}

/// Gesture family reported to `wm.global`'s `on_gesture`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GestureKind {
    Swipe,
    Pinch,
    Hold,
}

impl GestureKind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Swipe => "swipe",
            Self::Pinch => "pinch",
            Self::Hold => "hold",
        }
    }
}

/// Phase of one gesture sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GesturePhase {
    Begin,
    Update,
    End,
}

impl GesturePhase {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Begin => "begin",
            Self::Update => "update",
            Self::End => "end",
        }
    }
}

/// One libinput gesture phase exposed to Lua.
///
/// Only `update` carries movement; `scale` and `rotation` are meaningful for
/// pinch updates. `cancelled` is meaningful on `end` only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GestureInput {
    pub kind: GestureKind,
    pub phase: GesturePhase,
    pub fingers: u32,
    pub dx: f64,
    pub dy: f64,
    pub scale: f64,
    pub rotation: f64,
    pub cancelled: bool,
}

/// A material declared by `wm.material`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiMaterial {
    pub name: String,
    pub vertex_spv: Vec<u8>,
    pub fragment_spv: Vec<u8>,
    pub vertex_entry: String,
    pub fragment_entry: String,
    /// Ordered parameter names exposed to the style cascade as `shader = { ... }`.
    pub parameters: Vec<String>,
}

/// Paths collected from `wm.material` before assets are resolved.
#[derive(Clone, Debug)]
pub(crate) struct UiMaterialSpec {
    pub name: String,
    pub vertex_path: String,
    pub fragment_path: String,
    pub vertex_entry: String,
    pub fragment_entry: String,
    pub parameters: Vec<String>,
}

/// One custom draw command returned by a Lua `draw` function.
///
/// Coordinates are relative to the object's top-left corner.
#[derive(Clone, Debug, PartialEq)]
pub enum UiDrawCommand {
    Rect {
        rect: Rect,
        color: String,
        material: Option<String>,
        /// Optional per-command parameters; style-level `shader` is used when
        /// this is absent. Both fill the same eight shader slots.
        params: Option<[f32; 8]>,
        z: i32,
    },
    Text {
        origin: Point,
        text: String,
        size: f32,
        color: String,
        material: Option<String>,
        z: i32,
    },
    /// The object's own client surface (window/popup texture).
    Surface { rect: Rect, tint: String, z: i32 },
    /// A `wm.image` asset drawn inside the object, tinted by `tint`.
    ///
    /// The name is resolved by the scene builder against the workspace image
    /// map, so an undeclared or failed image is skipped with one log line
    /// instead of failing the whole object's draw.
    Image {
        name: String,
        rect: Rect,
        tint: String,
        z: i32,
    },
}

/// Functions attached to a type or overridden by one object.
#[derive(Default)]
pub struct BehaviorOverride {
    pub draw: Option<RegistryKey>,
    pub handlers: BTreeMap<EventKind, RegistryKey>,
    /// Period of `on_timer` in milliseconds; `None` uses the type default.
    pub timer_interval_ms: Option<u64>,
    /// Minimum period between `on_frame` dispatches; `None` means every tick.
    pub frame_interval_ms: Option<u64>,
}

impl fmt::Debug for BehaviorOverride {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BehaviorOverride")
            .field("has_draw", &self.draw.is_some())
            .field("handlers", &self.handlers.keys().collect::<Vec<_>>())
            .field("timer_interval_ms", &self.timer_interval_ms)
            .field("frame_interval_ms", &self.frame_interval_ms)
            .finish()
    }
}

/// One declarative window-management action returned by a Lua handler.
///
/// A handler can return several of these in `windows = { ... }`, which lets
/// workspace switching, minimize/restore and maximize operate on more than the
/// event target. The engine only applies the requested state; policy stays in
/// Lua.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionTarget {
    /// A runtime object, as exposed by `event.windows`.
    Object(ObjectId),
    /// A declaration key returned by `wm.spawn`.
    Key(StableKey),
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowAction {
    pub id: ActionTarget,
    pub visible: Option<bool>,
    pub rect: Option<Rect>,
    /// Attribute edits that persist this action (workspace, minimized, ...).
    pub set: BTreeMap<String, JsonValue>,
    pub focus: bool,
    pub raise: bool,
    pub close: bool,
    /// Re-arm the object's `on_frame` handler for a Lua-driven transition.
    pub animate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Presentation {
    /// Multiplied into every draw command of the object and its descendants.
    pub opacity: f32,
    /// Scene-space offset applied only while composing the frame.
    pub x: f32,
    pub y: f32,
    /// Visual rectangle overriding the canonical one for this frame.
    pub rect: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EffectIntent {
    SetAttribute {
        target: ActionTarget,
        property: String,
        value: JsonValue,
    },
    Rect {
        target: ActionTarget,
        rect: Rect,
    },
    Focus {
        target: Option<ActionTarget>,
    },
    Raise {
        target: ActionTarget,
    },
    Close {
        target: ActionTarget,
    },
    RequestFrame {
        target: ActionTarget,
    },
    Capture {
        target: ActionTarget,
        capture: bool,
    },
    Window(WindowAction),
}

/// Result of dispatching one event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BehaviorOutcome {
    pub consumed: bool,
    /// Typed effects returned through the `effects = { ... }` grammar.
    pub effects: Vec<EffectIntent>,
    /// Attribute edits requested by `set = { ... }` in a handler result.
    pub mutations: Mutations,
    /// Non-fatal handler errors, already logged by the runtime caller.
    pub errors: Vec<String>,
    /// Requested window policy actions.
    pub focus: bool,
    pub raise: bool,
    pub close: bool,
    /// Keep receiving pointer move/up/click for this object until release.
    pub capture: bool,
    pub rect: Option<Rect>,
    /// Presentation-only transform for this frame; never changes canonical geometry.
    pub presentation: Option<Presentation>,
    /// Multiple window actions for workspace/minimize/focus-stack policy.
    pub windows: Vec<WindowAction>,
    /// Stop running this object's `on_frame` handler after this result.
    pub stop: bool,
    /// Re-arm this object's `on_frame` handler for a Lua-driven transition.
    pub request_frame: bool,
}

/// Per-object behavior metadata.
#[derive(Debug, Default)]
pub struct BehaviorNode {
    pub type_name: String,
    pub overrides: BehaviorOverride,
}

/// Owns the Lua runtime after `ui()` and resolves behavior per object.
pub struct BehaviorRuntime {
    runtime: Option<ConfigRuntime>,
    type_defs: HashMap<String, BehaviorOverride>,
    nodes: HashMap<ObjectId, BehaviorNode>,
    global: BehaviorOverride,
    materials: Vec<UiMaterial>,
    commands: CommandTable,
    session: SessionQueue,
}

impl fmt::Debug for BehaviorRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BehaviorRuntime")
            .field("types", &self.type_defs.keys().collect::<Vec<_>>())
            .field("nodes", &self.nodes.len())
            .field(
                "global_handlers",
                &self.global.handlers.keys().collect::<Vec<_>>(),
            )
            .field(
                "materials",
                &self.materials.iter().map(|m| &m.name).collect::<Vec<_>>(),
            )
            .field(
                "commands",
                &self.commands.borrow().keys().collect::<Vec<_>>(),
            )
            .field("session_actions", &self.session.len())
            .finish()
    }
}

impl BehaviorRuntime {
    /// Runtime used when a configuration declares no `ui()`.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            runtime: None,
            type_defs: HashMap::new(),
            nodes: HashMap::new(),
            global: BehaviorOverride::default(),
            materials: Vec::new(),
            commands: CommandTable::default(),
            session: SessionQueue::default(),
        }
    }

    pub(crate) fn new(
        runtime: ConfigRuntime,
        type_defs: HashMap<String, BehaviorOverride>,
        nodes: HashMap<ObjectId, BehaviorNode>,
        global: BehaviorOverride,
        materials: Vec<UiMaterial>,
        commands: CommandTable,
        session: SessionQueue,
    ) -> Self {
        Self {
            runtime: Some(runtime),
            type_defs,
            nodes,
            global,
            materials,
            commands,
            session,
        }
    }

    /// Takes session actions queued by `wm.session` since the last call.
    ///
    /// The compositor drains this once per poll and runs the fixed commands;
    /// Lua handlers only enqueue, so they never block the event loop.
    #[must_use]
    pub fn take_session_actions(&self) -> Vec<SessionAction> {
        self.session.drain()
    }

    /// Runs a command declared with `wm.command`.
    ///
    /// The argv comes from the declaration, never from the caller; unknown
    /// names and empty argv are rejected without touching the process table.
    pub fn exec_command(&self, name: &str) -> Result<u32, String> {
        let table = self.commands.borrow();
        let argv = table
            .get(name)
            .ok_or_else(|| format!("unknown command `{name}`; declare it with wm.command"))?;
        spawn_detached(argv)
    }

    #[must_use]
    pub fn materials(&self) -> &[UiMaterial] {
        &self.materials
    }

    #[must_use]
    pub fn has_behavior(&self, id: ObjectId) -> bool {
        self.nodes.contains_key(&id)
    }

    /// Whether the object or one of its ancestors handles a pointer gesture.
    ///
    /// Such an object owns the whole press/release/click sequence even when it
    /// only declares `on_click`: otherwise the press would leak to the client
    /// underneath and the click could never fire.
    #[must_use]
    pub fn wants_pointer(&self, tree: &ObjectTree, id: ObjectId) -> bool {
        let mut current = Some(id);
        while let Some(id) = current {
            if let Some(node) = self.nodes.get(&id) {
                // Client windows forward presses to the surface unless a
                // handler explicitly consumes them. Focus/raise policy may be
                // declared on `window`, but it must not steal the gesture.
                if node.type_name == "window" {
                    current = tree.parent(id).ok().flatten();
                    continue;
                }
                let handles = |kind| {
                    node.overrides.handlers.contains_key(&kind)
                        || self
                            .type_defs
                            .get(&node.type_name)
                            .is_some_and(|definition| definition.handlers.contains_key(&kind))
                };
                if handles(EventKind::PointerDown)
                    || handles(EventKind::PointerUp)
                    || handles(EventKind::Click)
                {
                    return true;
                }
            }
            current = tree.parent(id).ok().flatten();
        }
        false
    }

    /// Whether any type or object declares an `on_frame` handler.
    ///
    /// The compositor uses this to avoid scanning the tree for animation
    /// targets (and requesting frames) when the configuration has no
    /// animations at all.
    #[must_use]
    pub fn has_frame_handlers(&self) -> bool {
        self.has_handlers(EventKind::Frame)
    }

    /// Whether any type or object declares an `on_timer` handler.
    #[must_use]
    pub fn has_timer_handlers(&self) -> bool {
        self.has_handlers(EventKind::Timer)
    }

    fn has_handlers(&self, kind: EventKind) -> bool {
        self.type_defs
            .values()
            .any(|definition| definition.handlers.contains_key(&kind))
            || self
                .nodes
                .values()
                .any(|node| node.overrides.handlers.contains_key(&kind))
    }

    /// Whether `id` resolves an `on_frame` handler from its object override or
    /// its type. The handler itself is resolved lazily on dispatch.
    #[must_use]
    pub fn is_frame_target(&self, inspector: &Inspector, id: ObjectId) -> bool {
        self.is_handler_target(inspector, id, EventKind::Frame)
    }

    /// Whether `id` resolves an `on_timer` handler from its object override or
    /// its type.
    #[must_use]
    pub fn is_timer_target(&self, inspector: &Inspector, id: ObjectId) -> bool {
        self.is_handler_target(inspector, id, EventKind::Timer)
    }

    fn is_handler_target(&self, inspector: &Inspector, id: ObjectId, kind: EventKind) -> bool {
        let mut type_name = None;
        if let Some(node) = self.nodes.get(&id) {
            if node.overrides.handlers.contains_key(&kind) {
                return true;
            }
            type_name = Some(node.type_name.as_str());
        }
        let type_name = type_name.or_else(|| {
            inspector
                .bound_type(id)
                .ok()
                .and_then(|type_id| inspector.registry().name(type_id).ok())
        });
        type_name.is_some_and(|name| {
            self.type_defs
                .get(name)
                .is_some_and(|definition| definition.handlers.contains_key(&kind))
        })
    }

    /// Resolved `on_timer` interval for `id`: object override, then type
    /// declaration, then [`DEFAULT_TIMER_INTERVAL_MS`].
    #[must_use]
    pub fn timer_interval_ms(&self, inspector: &Inspector, id: ObjectId) -> u64 {
        let mut interval = None;
        let mut type_name = None;
        if let Some(node) = self.nodes.get(&id) {
            interval = node.overrides.timer_interval_ms;
            type_name = Some(node.type_name.as_str());
        }
        let type_name = type_name.or_else(|| {
            inspector
                .bound_type(id)
                .ok()
                .and_then(|type_id| inspector.registry().name(type_id).ok())
        });
        interval
            .or_else(|| type_name.and_then(|name| self.type_defs.get(name)?.timer_interval_ms))
            .unwrap_or(DEFAULT_TIMER_INTERVAL_MS)
    }

    /// Minimum interval between `on_frame` dispatches for `id`.
    ///
    /// Zero means every compositor tick. Object overrides win over the type
    /// declaration, matching handler resolution.
    #[must_use]
    pub fn frame_interval_ms(&self, inspector: &Inspector, id: ObjectId) -> u64 {
        let mut interval = None;
        let mut type_name = None;
        if let Some(node) = self.nodes.get(&id) {
            interval = node.overrides.frame_interval_ms;
            type_name = Some(node.type_name.as_str());
        }
        let type_name = type_name.or_else(|| {
            inspector
                .bound_type(id)
                .ok()
                .and_then(|type_id| inspector.registry().name(type_id).ok())
        });
        interval
            .or_else(|| type_name.and_then(|name| self.type_defs.get(name)?.frame_interval_ms))
            .unwrap_or(0)
    }

    /// Dispatches one `dt_ms` animation tick to the object's `on_frame`
    /// handler.
    ///
    /// Unlike pointer/key events, frame handlers do not bubble: an animation
    /// belongs to the object that declared it. Returns `None` when the object
    /// has no handler. `nil` or `false` asks the caller to stop animating this
    /// object; a table reuses the normal handler outcome (`set`, `rect`,
    /// `windows`, ...) and may add `stop = true`.
    #[must_use]
    pub fn dispatch_frame(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        target: ObjectId,
        dt_ms: f64,
    ) -> Option<BehaviorOutcome> {
        self.dispatch_periodic(
            tree,
            inspector,
            styles,
            names,
            EventKind::Frame,
            target,
            dt_ms,
            true,
        )
    }

    /// Dispatches one `dt_ms` timer tick to the object's `on_timer` handler.
    ///
    /// Unlike `on_frame`, `nil`/`false` is an ordinary no-op: a timer only
    /// stops on `{ stop = true }` or on an error. `dt_ms` is the real time
    /// since the previous tick of this timer (the first tick reports the time
    /// elapsed since the timer was armed, which is normally its interval).
    /// `event.time` carries the local wall clock (`hour`, `minute`, `second`,
    /// `year`, `month`, `day`, `weekday`, `utc_offset_seconds`), so a Lua clock
    /// can format `HH:MM` without the sandboxed `os` library.
    /// Timer handlers do not bubble.
    #[must_use]
    pub fn dispatch_timer(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        target: ObjectId,
        dt_ms: f64,
    ) -> Option<BehaviorOutcome> {
        self.dispatch_periodic(
            tree,
            inspector,
            styles,
            names,
            EventKind::Timer,
            target,
            dt_ms,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_periodic(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        dt_ms: f64,
        nil_stops: bool,
    ) -> Option<BehaviorOutcome> {
        let runtime = self.runtime.as_ref()?;
        let function = self.handler_for(inspector, target, kind)?;
        let mut outcome = BehaviorOutcome::default();
        let self_table = match self.self_table(runtime, tree, inspector, styles, names, target) {
            Ok(table) => table,
            Err(error) => {
                outcome.errors.push(error.to_string());
                return Some(outcome);
            }
        };
        let event = match self.event_table(
            runtime,
            tree,
            inspector,
            names,
            kind,
            target,
            target,
            0.0,
            0.0,
            None,
            None,
            KeyMods::default(),
            None,
            None,
            None,
        ) {
            Ok(table) => table,
            Err(error) => {
                outcome.errors.push(error.to_string());
                return Some(outcome);
            }
        };
        if let Err(error) = event.set("dt_ms", dt_ms) {
            outcome.errors.push(error.to_string());
            return Some(outcome);
        }
        if kind == EventKind::Timer
            && let Err(error) = event_time_table(runtime, &event)
        {
            outcome.errors.push(error.to_string());
            return Some(outcome);
        }

        let value = match runtime.invoke(&function, (self_table, event)) {
            Ok(value) => value,
            Err(error) => {
                outcome.errors.push(error.to_string());
                outcome.stop = true;
                return Some(outcome);
            }
        };
        // For `on_frame`, `nil`/`false` is the cheap cancellation signal: no
        // further frames are requested for this object until the config is
        // rebuilt. Timers keep running because they are periodic by nature.
        let stop = nil_stops && matches!(value, Value::Nil | Value::Boolean(false));
        match parse_handler_result(target, value) {
            Ok(result) => {
                outcome.consumed |= result.consumed;
                outcome.effects.extend(result.effects);
                outcome.mutations.extend(result.mutations);
                outcome.focus |= result.focus;
                outcome.raise |= result.raise;
                outcome.close |= result.close;
                outcome.capture |= result.capture;
                outcome.windows.extend(result.windows);
                if let Some(presentation) = result.presentation {
                    outcome.presentation = Some(presentation);
                }
                outcome.request_frame |= result.request_frame;
                outcome.stop = stop || result.stop;
                if let Some(rect) = result.rect {
                    outcome.rect = Some(rect);
                }
            }
            Err(error) => {
                outcome.errors.push(error.to_string());
                outcome.stop = true;
            }
        }
        Some(outcome)
    }

    /// Dispatches an event to the target object and its ancestors.
    ///
    /// The first handler that returns `true` (or `{ consume = true }`) stops
    /// bubbling. Handler errors are collected in the outcome and do not stop
    /// the chain.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
    ) -> BehaviorOutcome {
        self.dispatch_with_mods(
            tree,
            inspector,
            styles,
            names,
            kind,
            target,
            x,
            y,
            button,
            key,
            KeyMods::default(),
        )
    }

    /// Like [`BehaviorRuntime::dispatch`], but exposes keyboard modifiers to
    /// Lua key handlers.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_with_mods(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
    ) -> BehaviorOutcome {
        self.dispatch_chain(
            tree, inspector, styles, names, kind, target, x, y, button, key, mods, true, None, None,
        )
    }

    /// Dispatches one touch phase to the target object and its ancestors.
    ///
    /// `touch_id` is libinput's slot id (negative when untracked). Handlers
    /// that only declare pointer events are reused as a compatibility fallback;
    /// a config can opt into touch-specific behavior with `on_touch_*`.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_touch(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        touch_id: i32,
    ) -> BehaviorOutcome {
        self.dispatch_chain(
            tree,
            inspector,
            styles,
            names,
            kind,
            target,
            x,
            y,
            None,
            None,
            KeyMods::default(),
            true,
            None,
            Some(touch_id),
        )
    }

    /// Dispatches a client-initiated window request directly to that window.
    ///
    /// `edges` is only meaningful for `window_resize_request` and is exposed as
    /// `event.edges` (`"left"`, `"top_right"`, ...). The event never bubbles.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_window_request(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        edges: Option<&str>,
    ) -> BehaviorOutcome {
        self.dispatch_chain(
            tree,
            inspector,
            styles,
            names,
            kind,
            target,
            x,
            y,
            None,
            None,
            KeyMods::default(),
            false,
            edges,
            None,
        )
    }

    /// Dispatches an event to exactly one object, never to its ancestors.
    ///
    /// Used for client-initiated window protocol requests: the request belongs
    /// to that window, so bubbling it into shell objects would invent policy
    /// the Lua config never declared.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_direct(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
    ) -> BehaviorOutcome {
        self.dispatch_chain(
            tree, inspector, styles, names, kind, target, x, y, button, key, mods, false, None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_chain(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
        bubble: bool,
        edges: Option<&str>,
        touch: Option<i32>,
    ) -> BehaviorOutcome {
        let mut outcome = BehaviorOutcome::default();
        let Some(runtime) = &self.runtime else {
            return outcome;
        };

        let next = |id: ObjectId| {
            if bubble {
                tree.parent(id).ok().flatten()
            } else {
                None
            }
        };

        let mut current = Some(target);
        while let Some(id) = current {
            let function = self.handler_for(inspector, id, kind);
            let Some(function) = function else {
                current = next(id);
                continue;
            };

            let self_table = match self.self_table(runtime, tree, inspector, styles, names, id) {
                Ok(table) => table,
                Err(error) => {
                    outcome.errors.push(error.to_string());
                    return outcome;
                }
            };
            let event = match self.event_table(
                runtime, tree, inspector, names, kind, target, id, x, y, button, key, mods, None,
                edges, touch,
            ) {
                Ok(table) => table,
                Err(error) => {
                    outcome.errors.push(error.to_string());
                    return outcome;
                }
            };

            let value = match runtime.invoke(&function, (self_table, event)) {
                Ok(value) => value,
                Err(error) => {
                    outcome.errors.push(error.to_string());
                    current = next(id);
                    continue;
                }
            };

            match parse_handler_result(id, value) {
                Ok(result) => {
                    outcome.effects.extend(result.effects);
                    outcome.mutations.extend(result.mutations);
                    outcome.focus |= result.focus;
                    outcome.raise |= result.raise;
                    outcome.close |= result.close;
                    outcome.capture |= result.capture;
                    outcome.windows.extend(result.windows);
                    if let Some(presentation) = result.presentation {
                        outcome.presentation = Some(presentation);
                    }
                    outcome.request_frame |= result.request_frame;
                    if let Some(rect) = result.rect {
                        outcome.rect = Some(rect);
                    }
                    if result.consumed {
                        outcome.consumed = true;
                        break;
                    }
                }
                Err(error) => outcome.errors.push(error.to_string()),
            }

            current = next(id);
        }

        outcome
    }

    /// Dispatches an event to the global `wm.global` handler.
    ///
    /// Global handlers are independent of the object under the pointer, so
    /// window-manager shortcuts keep working with no focused client. They run
    /// before per-object handlers and consume the event on `true`.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_global(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
    ) -> BehaviorOutcome {
        let Some(target) = tree.focused().or_else(|| tree.roots().first().copied()) else {
            return BehaviorOutcome::default();
        };
        self.dispatch_global_for(
            tree, inspector, names, target, kind, x, y, button, key, mods, None,
        )
    }

    /// Dispatches one touchpad gesture phase to the global `on_gesture`.
    ///
    /// Gestures are window-manager policy, so they never bubble to an object:
    /// only `wm.global` can declare `on_gesture` (the config loader rejects it
    /// on types and objects). Claiming `begin` keeps the whole sequence in Lua;
    /// an unclaimed sequence is forwarded to the focused client by the
    /// compositor. `target` is the tree target used by window actions.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_gesture(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        names: &HashMap<ObjectId, String>,
        target: ObjectId,
        gesture: &GestureInput,
        x: f64,
        y: f64,
    ) -> BehaviorOutcome {
        self.dispatch_global_for(
            tree,
            inspector,
            names,
            target,
            EventKind::Gesture,
            x,
            y,
            None,
            None,
            KeyMods::default(),
            Some(gesture),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_global_for(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        names: &HashMap<ObjectId, String>,
        target: ObjectId,
        kind: EventKind,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
        gesture: Option<&GestureInput>,
    ) -> BehaviorOutcome {
        let mut outcome = BehaviorOutcome::default();
        let Some(runtime) = &self.runtime else {
            return outcome;
        };
        let Some(handler_key) = self.global.handlers.get(&kind) else {
            return outcome;
        };
        let Ok(function) = runtime.lua().registry_value::<Function>(handler_key) else {
            return outcome;
        };
        let event = match self.event_table(
            runtime, tree, inspector, names, kind, target, target, x, y, button, key, mods,
            gesture, None, None,
        ) {
            Ok(table) => table,
            Err(error) => {
                outcome.errors.push(error.to_string());
                return outcome;
            }
        };
        let value = match runtime.invoke(&function, event) {
            Ok(value) => value,
            Err(error) => {
                outcome.errors.push(error.to_string());
                return outcome;
            }
        };
        match parse_handler_result(target, value) {
            Ok(result) => {
                outcome.effects.extend(result.effects);
                outcome.mutations.extend(result.mutations);
                outcome.focus |= result.focus;
                outcome.raise |= result.raise;
                outcome.close |= result.close;
                outcome.capture |= result.capture;
                outcome.windows.extend(result.windows);
                if let Some(presentation) = result.presentation {
                    outcome.presentation = Some(presentation);
                }
                outcome.request_frame |= result.request_frame;
                if let Some(rect) = result.rect {
                    outcome.rect = Some(rect);
                }
                outcome.consumed = result.consumed;
            }
            Err(error) => outcome.errors.push(error.to_string()),
        }
        outcome
    }

    /// Runs the object's `draw` function, if any.
    ///
    /// Returns `None` when no draw function exists. Malformed commands are
    /// reported through `errors` and the whole object falls back to its default
    /// drawing.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        id: ObjectId,
        width: f32,
        height: f32,
    ) -> Option<Result<Vec<UiDrawCommand>, String>> {
        let runtime = self.runtime.as_ref()?;
        let function = self.draw_for(inspector, id)?;
        let self_table = self
            .self_table(runtime, tree, inspector, styles, names, id)
            .map_err(|error| error.to_string())
            .ok()?;
        let ctx = runtime
            .lua()
            .create_table()
            .and_then(|table| {
                table.set("width", width)?;
                table.set("height", height)?;
                Ok(table)
            })
            .ok()?;
        // `ctx.windows` lists only windows the scene currently shows, so a
        // hidden/minimized client never leaks into decorative chrome.
        // `ctx.all_windows` is the policy view: same rows, but it also
        // includes hidden and minimized windows so a taskbar can offer a
        // restore action. `event.windows` has always exposed the full list.
        let windows = match windows_table(runtime, tree, inspector, names, true) {
            Ok(windows) => windows,
            Err(error) => return Some(Err(error.to_string())),
        };
        if let Err(error) = ctx.set("windows", windows) {
            return Some(Err(error.to_string()));
        }
        let all_windows = match windows_table(runtime, tree, inspector, names, false) {
            Ok(windows) => windows,
            Err(error) => return Some(Err(error.to_string())),
        };
        if let Err(error) = ctx.set("all_windows", all_windows) {
            return Some(Err(error.to_string()));
        }

        match runtime.invoke(&function, (self_table, ctx)) {
            Ok(Value::Nil) => None,
            Ok(value) => Some(parse_draw_commands(&self.materials, value)),
            Err(error) => Some(Err(error.to_string())),
        }
    }

    fn handler_for(
        &self,
        inspector: &Inspector,
        id: ObjectId,
        kind: EventKind,
    ) -> Option<Function> {
        self.handler_for_kind(inspector, id, kind).or_else(|| {
            kind.pointer_fallback()
                .and_then(|fallback| self.handler_for_kind(inspector, id, fallback))
        })
    }

    fn handler_for_kind(
        &self,
        inspector: &Inspector,
        id: ObjectId,
        kind: EventKind,
    ) -> Option<Function> {
        let runtime = self.runtime.as_ref()?;
        let mut key = None;
        let mut type_name = None;
        if let Some(node) = self.nodes.get(&id) {
            key = node.overrides.handlers.get(&kind);
            type_name = Some(node.type_name.as_str());
        }
        if key.is_none() {
            type_name = type_name.or_else(|| {
                inspector
                    .bound_type(id)
                    .ok()
                    .and_then(|type_id| inspector.registry().name(type_id).ok())
            });
        }
        let key = key
            .or_else(|| type_name.and_then(|name| self.type_defs.get(name)?.handlers.get(&kind)))?;
        runtime.lua().registry_value::<Function>(key).ok()
    }

    fn draw_for(&self, inspector: &Inspector, id: ObjectId) -> Option<Function> {
        let runtime = self.runtime.as_ref()?;
        let mut key = None;
        let mut type_name = None;
        if let Some(node) = self.nodes.get(&id) {
            key = node.overrides.draw.as_ref();
            type_name = Some(node.type_name.as_str());
        }
        if key.is_none() {
            type_name = type_name.or_else(|| {
                inspector
                    .bound_type(id)
                    .ok()
                    .and_then(|type_id| inspector.registry().name(type_id).ok())
            });
        }
        let key =
            key.or_else(|| type_name.and_then(|name| self.type_defs.get(name)?.draw.as_ref()))?;
        runtime.lua().registry_value::<Function>(key).ok()
    }

    #[allow(clippy::too_many_arguments)]
    fn self_table(
        &self,
        runtime: &ConfigRuntime,
        tree: &ObjectTree,
        inspector: &Inspector,
        styles: Option<&StyleRuntime>,
        names: &HashMap<ObjectId, String>,
        id: ObjectId,
    ) -> Result<Table, ConfigError> {
        let object = tree
            .object(id)
            .map_err(|error| ConfigError::Lua(mlua::Error::runtime(error.to_string())))?;
        let table = runtime.lua().create_table()?;
        table.set("id", i64::try_from(id.get()).unwrap_or(i64::MAX))?;
        let type_name = inspector
            .bound_type(id)
            .ok()
            .and_then(|type_id| inspector.registry().name(type_id).ok())
            .unwrap_or("object");
        table.set("type", type_name)?;
        table.set("name", names.get(&id).cloned())?;
        table.set("z", object.z())?;
        table.set("visible", object.visible())?;
        table.set("focused", tree.focused() == Some(id))?;

        let rect = object.rect();
        let rect_table = runtime.lua().create_table()?;
        rect_table.set("x", rect.x)?;
        rect_table.set("y", rect.y)?;
        rect_table.set("width", rect.width)?;
        rect_table.set("height", rect.height)?;
        table.set("rect", rect_table)?;

        let attributes = runtime.lua().create_table()?;
        if let Some(style) = styles.and_then(|styles| styles.effective(id)) {
            for (name, value) in style.iter() {
                attributes.set(name, json_to_lua(runtime.lua(), value)?)?;
            }
        } else if let Ok(type_id) = inspector.bound_type(id)
            && let Ok(schema) = inspector.registry().schema(type_id)
        {
            for definition in schema {
                if let Ok(value) = inspector.get_computed(id, &definition.name) {
                    attributes.set(
                        definition.name.as_str(),
                        json_to_lua(runtime.lua(), &value)?,
                    )?;
                }
            }
        }
        table.set("attributes", attributes)?;
        Ok(table)
    }

    #[allow(clippy::too_many_arguments)]
    fn event_table(
        &self,
        runtime: &ConfigRuntime,
        tree: &ObjectTree,
        inspector: &Inspector,
        names: &HashMap<ObjectId, String>,
        kind: EventKind,
        target: ObjectId,
        current: ObjectId,
        x: f64,
        y: f64,
        button: Option<u32>,
        key: Option<u32>,
        mods: KeyMods,
        gesture: Option<&GestureInput>,
        edges: Option<&str>,
        touch: Option<i32>,
    ) -> Result<Table, ConfigError> {
        let table = runtime.lua().create_table()?;
        table.set("kind", kind.name())?;
        table.set("x", x)?;
        table.set("y", y)?;
        table.set("button", button)?;
        table.set("key", key)?;
        table.set("alt", mods.alt)?;
        table.set("ctrl", mods.ctrl)?;
        table.set("shift", mods.shift)?;
        table.set("super", mods.super_key)?;
        table.set("text", mods.text.map(|character| character.to_string()))?;
        if let Some(touch) = touch {
            table.set("touch_id", touch)?;
        }
        if let Some(edges) = edges {
            table.set("edges", edges)?;
        }
        table.set("target", i64::try_from(target.get()).unwrap_or(i64::MAX))?;
        table.set("object", i64::try_from(current.get()).unwrap_or(i64::MAX))?;
        if let Some(gesture) = gesture {
            table.set("gesture", gesture.kind.name())?;
            table.set("phase", gesture.phase.name())?;
            table.set("fingers", gesture.fingers)?;
            table.set("dx", gesture.dx)?;
            table.set("dy", gesture.dy)?;
            table.set("scale", gesture.scale)?;
            table.set("rotation", gesture.rotation)?;
            table.set("cancelled", gesture.cancelled)?;
        }

        let rect = tree
            .object(current)
            .map_err(|error| ConfigError::Lua(mlua::Error::runtime(error.to_string())))?
            .rect();
        let local = runtime.lua().create_table()?;
        local.set("x", x - f64::from(rect.x))?;
        local.set("y", y - f64::from(rect.y))?;
        table.set("local_x", x - f64::from(rect.x))?;
        table.set("local_y", y - f64::from(rect.y))?;
        table.set("local", local)?;

        let screen = tree
            .roots()
            .first()
            .and_then(|root| tree.object(*root).ok())
            .map_or((0.0, 0.0), |root| {
                (f64::from(root.rect().width), f64::from(root.rect().height))
            });
        let screen_table = runtime.lua().create_table()?;
        screen_table.set("width", screen.0)?;
        screen_table.set("height", screen.1)?;
        table.set("screen", screen_table)?;

        table.set(
            "windows",
            windows_table(runtime, tree, inspector, names, false)?,
        )?;
        Ok(table)
    }
}

/// Local wall-clock fields attached to `on_timer` events.
///
/// The sandbox hides `os`, so the Rust side reads the system clock once per
/// timer tick and hands Lua plain data. Formatting policy (24h/12h, date)
/// stays in the configuration; this function never decides how time is shown.
fn event_time_table(runtime: &ConfigRuntime, event: &Table) -> Result<(), ConfigError> {
    let now = chrono::Local::now();
    let time = runtime.lua().create_table()?;
    time.set("hour", now.hour())?;
    time.set("minute", now.minute())?;
    time.set("second", now.second())?;
    time.set("year", now.year())?;
    time.set("month", now.month())?;
    time.set("day", now.day())?;
    time.set("weekday", now.weekday().number_from_monday())?;
    time.set("utc_offset_seconds", now.offset().fix().local_minus_utc())?;
    event.set("time", time)?;
    Ok(())
}

/// Lua snapshot of client windows.
///
/// `event.windows` sees every window together with `visible`; `draw` sees only
/// windows that are currently visible, so custom chrome never lists a hidden
/// or minimized client.
fn windows_table(
    runtime: &ConfigRuntime,
    tree: &ObjectTree,
    inspector: &Inspector,
    names: &HashMap<ObjectId, String>,
    visible_only: bool,
) -> Result<Table, ConfigError> {
    let windows = runtime.lua().create_table()?;
    for id in tree.preorder() {
        let Ok(node) = tree.object(id) else {
            continue;
        };
        let type_name = inspector
            .bound_type(id)
            .ok()
            .and_then(|type_id| inspector.registry().name(type_id).ok());
        if type_name != Some("window") {
            continue;
        }
        if visible_only && !node.visible() {
            continue;
        }
        let entry = runtime.lua().create_table()?;
        entry.set("id", i64::try_from(id.get()).unwrap_or(i64::MAX))?;
        entry.set("type", "window")?;
        entry.set("name", names.get(&id).cloned())?;
        entry.set("z", node.z())?;
        entry.set("visible", node.visible())?;
        entry.set("focused", tree.focused() == Some(id))?;
        if let Ok(value) = inspector.get_computed(id, "title") {
            entry.set("title", json_to_lua(runtime.lua(), &value)?)?;
        }
        if let Ok(value) = inspector.get_computed(id, "app_id") {
            entry.set("app_id", json_to_lua(runtime.lua(), &value)?)?;
        }
        let rect = node.rect();
        let rect_table = runtime.lua().create_table()?;
        rect_table.set("x", rect.x)?;
        rect_table.set("y", rect.y)?;
        rect_table.set("width", rect.width)?;
        rect_table.set("height", rect.height)?;
        entry.set("rect", rect_table)?;
        let attributes = runtime.lua().create_table()?;
        if let Ok(type_id) = inspector.bound_type(id)
            && let Ok(schema) = inspector.registry().schema(type_id)
        {
            for definition in schema {
                if let Ok(value) = inspector.get_computed(id, &definition.name) {
                    attributes.set(
                        definition.name.as_str(),
                        json_to_lua(runtime.lua(), &value)?,
                    )?;
                }
            }
        }
        entry.set("attributes", attributes)?;
        windows.push(entry)?;
    }
    Ok(windows)
}

/// Spawns an allowlisted argv without a shell and without blocking the
/// compositor.
///
/// A short-lived reaper thread calls `wait`, so finished commands do not stay
/// as zombies while long-running applications keep the compositor loop free.
static CHILD_ENVIRONMENT: OnceLock<Mutex<Vec<(String, String)>>> = OnceLock::new();

/// Sets an environment variable inherited by every `wm.exec` child.
///
/// `std::env::set_var` is unsafe in edition 2024 and would also affect the
/// compositor itself; children only need the compositor's Wayland/X11 endpoints.
pub fn set_child_environment(key: &str, value: &str) {
    let mut environment = CHILD_ENVIRONMENT
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, current)) = environment.iter_mut().find(|(name, _)| name == key) {
        *current = value.to_owned();
    } else {
        environment.push((key.to_owned(), value.to_owned()));
    }
}

pub(crate) fn spawn_detached(argv: &[String]) -> Result<u32, String> {
    let Some((program, args)) = argv.split_first() else {
        return Err("command argv must not be empty".to_owned());
    };
    if program.trim().is_empty() {
        return Err("command program must not be empty".to_owned());
    }
    let mut command = Command::new(program);
    command.args(args);
    command.stdin(Stdio::null());
    if let Some(environment) = CHILD_ENVIRONMENT.get() {
        let environment = environment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        command.envs(environment.iter().map(|(key, value)| (key, value)));
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot run `{program}`: {error}"))?;
    let pid = child.id();
    let name = program.clone();
    let _ = std::thread::Builder::new()
        .name("ouroboroswm-exec".to_owned())
        .spawn(move || {
            let _ = child.wait();
        })
        .map_err(|error| format!("cannot reap `{name}`: {error}"));
    Ok(pid)
}

pub type Mutations = Vec<(ObjectId, String, JsonValue)>;

#[derive(Default)]
struct HandlerResult {
    consumed: bool,
    effects: Vec<EffectIntent>,
    mutations: Mutations,
    focus: bool,
    raise: bool,
    close: bool,
    capture: bool,
    rect: Option<Rect>,
    presentation: Option<Presentation>,
    windows: Vec<WindowAction>,
    stop: bool,
    request_frame: bool,
}

fn parse_handler_result(object: ObjectId, value: Value) -> Result<HandlerResult, ConfigError> {
    match value {
        Value::Nil | Value::Boolean(false) => Ok(HandlerResult::default()),
        Value::Boolean(true) => Ok(HandlerResult {
            consumed: true,
            ..HandlerResult::default()
        }),
        Value::Table(table) => {
            let mut result = HandlerResult {
                consumed: table.get::<Option<bool>>("consume")?.unwrap_or(false),
                focus: table.get::<Option<bool>>("focus")?.unwrap_or(false),
                raise: table.get::<Option<bool>>("raise")?.unwrap_or(false),
                close: table.get::<Option<bool>>("close")?.unwrap_or(false),
                capture: table.get::<Option<bool>>("capture")?.unwrap_or(false),
                stop: table.get::<Option<bool>>("stop")?.unwrap_or(false),
                request_frame: table.get::<Option<bool>>("request_frame")?.unwrap_or(false),
                ..HandlerResult::default()
            };
            if let Some(set) = table.get::<Option<Table>>("set")? {
                for pair in set.pairs::<String, Value>() {
                    let (name, value) = pair?;
                    if name.trim().is_empty() {
                        return Err(ConfigError::Lua(mlua::Error::runtime(
                            "handler `set` keys must not be empty",
                        )));
                    }
                    let value = ConfigRuntime::value_to_json(value)?;
                    result.mutations.push((object, name, value));
                }
            }
            if let Some(rect) = table.get::<Option<Table>>("rect")? {
                let rect = rect_from_table(&rect).map_err(|error| {
                    ConfigError::Lua(mlua::Error::runtime(format!(
                        "handler `rect` is invalid: {error}"
                    )))
                })?;
                result.rect = Some(rect);
            }
            if let Some(effects) = table.get::<Option<Table>>("effects")? {
                result.effects = parse_effects(&effects)?;
            }
            if let Some(windows) = table.get::<Option<Table>>("windows")? {
                result.windows = parse_window_actions(&windows)?;
            }
            if let Some(present) = table.get::<Option<Table>>("present")? {
                let opacity = present.get::<Option<f64>>("opacity")?.unwrap_or(1.0);
                let x = present.get::<Option<f64>>("x")?.unwrap_or(0.0);
                let y = present.get::<Option<f64>>("y")?.unwrap_or(0.0);
                if !opacity.is_finite() || !x.is_finite() || !y.is_finite() {
                    return Err(ConfigError::Lua(mlua::Error::runtime(
                        "handler `present` values must be finite",
                    )));
                }
                let rect = match present.get::<Option<Table>>("rect")? {
                    Some(rect) => {
                        let rect = rect_from_table(&rect).map_err(|error| {
                            ConfigError::Lua(mlua::Error::runtime(format!(
                                "handler `present.rect` is invalid: {error}"
                            )))
                        })?;
                        if rect.width <= 0.0 || rect.height <= 0.0 {
                            return Err(ConfigError::Lua(mlua::Error::runtime(
                                "handler `present.rect` must have positive width and height",
                            )));
                        }
                        Some(rect)
                    }
                    None => None,
                };
                result.presentation = Some(Presentation {
                    opacity: opacity.clamp(0.0, 1.0) as f32,
                    x: x as f32,
                    y: y as f32,
                    rect,
                });
            }
            Ok(result)
        }
        other => Err(ConfigError::Lua(mlua::Error::runtime(format!(
            "handler must return nil, a boolean or a table, got {}",
            other.type_name()
        )))),
    }
}

fn parse_target(value: Value, context: &str) -> Result<ActionTarget, ConfigError> {
    match value {
        Value::Integer(id) => {
            let id = u64::try_from(id).map_err(|_| {
                ConfigError::Lua(mlua::Error::runtime(format!(
                    "{context} `id` must be a non-negative object id"
                )))
            })?;
            Ok(ActionTarget::Object(ObjectId::from_raw(id)))
        }
        Value::String(id) => Ok(ActionTarget::Key(
            StableKey::new(id.to_str()?.as_ref())
                .map_err(|error| ConfigError::Lua(mlua::Error::runtime(error.to_string())))?,
        )),
        other => Err(ConfigError::Lua(mlua::Error::runtime(format!(
            "{context} `id` must be an object id or stable key, got {}",
            other.type_name()
        )))),
    }
}

fn parse_window_action(item: &Table) -> Result<WindowAction, ConfigError> {
    let id = parse_target(item.get::<Value>("id")?, "window action")?;
    let rect = match item.get::<Option<Table>>("rect")? {
        Some(rect) => Some(rect_from_table(&rect).map_err(|error| {
            ConfigError::Lua(mlua::Error::runtime(format!(
                "window action `rect` is invalid: {error}"
            )))
        })?),
        None => None,
    };
    let mut set = BTreeMap::new();
    if let Some(values) = item.get::<Option<Table>>("set")? {
        for pair in values.pairs::<String, Value>() {
            let (name, value) = pair?;
            if name.trim().is_empty() {
                return Err(ConfigError::Lua(mlua::Error::runtime(
                    "window action `set` keys must not be empty",
                )));
            }
            set.insert(name, ConfigRuntime::value_to_json(value)?);
        }
    }
    Ok(WindowAction {
        id,
        visible: item.get::<Option<bool>>("visible")?,
        rect,
        set,
        focus: item.get::<Option<bool>>("focus")?.unwrap_or(false),
        raise: item.get::<Option<bool>>("raise")?.unwrap_or(false),
        close: item.get::<Option<bool>>("close")?.unwrap_or(false),
        animate: item.get::<Option<bool>>("animate")?.unwrap_or(false),
    })
}

fn parse_window_actions(table: &Table) -> Result<Vec<WindowAction>, ConfigError> {
    let mut actions = Vec::new();
    for item in table.sequence_values::<Table>() {
        actions.push(parse_window_action(&item?)?);
    }
    Ok(actions)
}

fn parse_effect_intent(item: &Table) -> Result<EffectIntent, ConfigError> {
    let kind: String = item.get("kind")?;
    match kind.as_str() {
        "set" => {
            let target = parse_target(item.get::<Value>("id")?, "effect")?;
            let property: String = item.get("property")?;
            if property.trim().is_empty() {
                return Err(ConfigError::Lua(mlua::Error::runtime(
                    "effect `set` property must not be empty",
                )));
            }
            let value = ConfigRuntime::value_to_json(item.get::<Value>("value")?)?;
            Ok(EffectIntent::SetAttribute {
                target,
                property,
                value,
            })
        }
        "rect" => {
            let target = parse_target(item.get::<Value>("id")?, "effect")?;
            let table: Table = item.get("rect")?;
            let rect = rect_from_table(&table).map_err(|error| {
                ConfigError::Lua(mlua::Error::runtime(format!(
                    "effect `rect` is invalid: {error}"
                )))
            })?;
            Ok(EffectIntent::Rect { target, rect })
        }
        "focus" => {
            let value = item.get::<Value>("id")?;
            let target = match value {
                Value::Nil => None,
                other => Some(parse_target(other, "effect")?),
            };
            Ok(EffectIntent::Focus { target })
        }
        "raise" => Ok(EffectIntent::Raise {
            target: parse_target(item.get::<Value>("id")?, "effect")?,
        }),
        "close" => Ok(EffectIntent::Close {
            target: parse_target(item.get::<Value>("id")?, "effect")?,
        }),
        "request_frame" => Ok(EffectIntent::RequestFrame {
            target: parse_target(item.get::<Value>("id")?, "effect")?,
        }),
        "capture" => Ok(EffectIntent::Capture {
            target: parse_target(item.get::<Value>("id")?, "effect")?,
            capture: item.get::<Option<bool>>("capture")?.unwrap_or(true),
        }),
        "window" => Ok(EffectIntent::Window(parse_window_action(item)?)),
        other => Err(ConfigError::Lua(mlua::Error::runtime(format!(
            "unknown effect kind `{other}`"
        )))),
    }
}

fn parse_effects(table: &Table) -> Result<Vec<EffectIntent>, ConfigError> {
    let mut effects = Vec::new();
    for item in table.sequence_values::<Table>() {
        effects.push(parse_effect_intent(&item?)?);
    }
    Ok(effects)
}

fn parse_draw_commands(
    materials: &[UiMaterial],
    value: Value,
) -> Result<Vec<UiDrawCommand>, String> {
    let table = match value {
        Value::Table(table) => table,
        other => {
            return Err(format!(
                "draw must return nil or a table of commands, got {}",
                other.type_name()
            ));
        }
    };

    let mut commands = Vec::new();
    if table
        .contains_key("rect")
        .map_err(|error| error.to_string())?
        || table
            .contains_key("text")
            .map_err(|error| error.to_string())?
        || table
            .contains_key("texture")
            .map_err(|error| error.to_string())?
        || table
            .contains_key("image")
            .map_err(|error| error.to_string())?
    {
        commands.push(parse_draw_command(materials, &table)?);
        return Ok(commands);
    }

    for item in table.sequence_values::<Table>() {
        let item = item.map_err(|error| error.to_string())?;
        commands.push(parse_draw_command(materials, &item)?);
    }
    Ok(commands)
}

fn parse_draw_command(materials: &[UiMaterial], table: &Table) -> Result<UiDrawCommand, String> {
    let color = table
        .get::<Option<String>>("color")
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| "#ffffff".to_owned());
    AttributeKind::Color
        .validate(&JsonValue::String(color.clone()))
        .map_err(|error| error.to_string())?;

    let material = table
        .get::<Option<String>>("material")
        .map_err(|error| error.to_string())?;
    if let Some(name) = &material
        && !materials.iter().any(|material| material.name == *name)
    {
        return Err(format!("draw references unknown material `{name}`"));
    }

    let z = table
        .get::<Option<i64>>("z")
        .map_err(|error| error.to_string())?
        .unwrap_or(0);
    let z = i32::try_from(z).map_err(|_| "draw z does not fit in i32".to_owned())?;
    let params = parse_shader_params(table)?;

    if table
        .get::<Option<bool>>("texture")
        .map_err(|error| error.to_string())?
        .unwrap_or(false)
    {
        let rect = match table
            .get::<Option<Table>>("rect")
            .map_err(|error| error.to_string())?
        {
            Some(rect) => rect_from_table(&rect)?,
            None => Rect::new(
                number_or(table, "x", 0.0)? as f32,
                number_or(table, "y", 0.0)? as f32,
                number_or(table, "width", 0.0)? as f32,
                number_or(table, "height", 0.0)? as f32,
            ),
        };
        if !rect.is_finite() || rect.width < 0.0 || rect.height < 0.0 {
            return Err("texture rect must be finite and non-negative".to_owned());
        }
        return Ok(UiDrawCommand::Surface {
            rect,
            tint: color,
            z,
        });
    }

    if let Some(name) = table
        .get::<Option<String>>("image")
        .map_err(|error| error.to_string())?
    {
        if name.trim().is_empty() {
            return Err("draw image name must not be empty".to_owned());
        }
        let rect = match table
            .get::<Option<Table>>("rect")
            .map_err(|error| error.to_string())?
        {
            Some(rect) => rect_from_table(&rect)?,
            None => Rect::new(
                number_or(table, "x", 0.0)? as f32,
                number_or(table, "y", 0.0)? as f32,
                number_or(table, "width", 0.0)? as f32,
                number_or(table, "height", 0.0)? as f32,
            ),
        };
        if !rect.is_finite() || rect.width <= 0.0 || rect.height <= 0.0 {
            return Err("draw image rect must be finite and positive".to_owned());
        }
        let tint = table
            .get::<Option<String>>("tint")
            .map_err(|error| error.to_string())?
            .unwrap_or(color);
        AttributeKind::Color
            .validate(&JsonValue::String(tint.clone()))
            .map_err(|error| error.to_string())?;
        return Ok(UiDrawCommand::Image {
            name,
            rect,
            tint,
            z,
        });
    }

    if let Some(text) = table
        .get::<Option<String>>("text")
        .map_err(|error| error.to_string())?
    {
        let x = number_or(table, "x", 0.0)?;
        let y = number_or(table, "y", 0.0)?;
        let size = number_or(table, "size", 14.0)?;
        if !size.is_finite() || size <= 0.0 {
            return Err("text size must be a positive finite number".to_owned());
        }
        return Ok(UiDrawCommand::Text {
            origin: Point::new(x as f32, y as f32),
            text,
            size: size as f32,
            color,
            material,
            z,
        });
    }

    let rect = match table
        .get::<Option<Table>>("rect")
        .map_err(|error| error.to_string())?
    {
        Some(rect) => rect_from_table(&rect)?,
        None => Rect::new(
            number_or(table, "x", 0.0)? as f32,
            number_or(table, "y", 0.0)? as f32,
            number_or(table, "width", 0.0)? as f32,
            number_or(table, "height", 0.0)? as f32,
        ),
    };

    Ok(UiDrawCommand::Rect {
        rect,
        color,
        material,
        params,
        z,
    })
}

fn parse_shader_params(table: &Table) -> Result<Option<[f32; 8]>, String> {
    let Some(values) = table
        .get::<Option<Table>>("params")
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let mut params = [0.0f32; 8];
    for (index, value) in values.sequence_values::<f64>().enumerate() {
        let value = value.map_err(|error| error.to_string())?;
        if !value.is_finite() {
            return Err("draw params must be finite".to_owned());
        }
        if index >= params.len() {
            return Err("draw params accepts at most eight values".to_owned());
        }
        params[index] = value as f32;
    }
    Ok(Some(params))
}

fn rect_from_table(table: &Table) -> Result<Rect, String> {
    let rect = Rect::new(
        number_or(table, "x", 0.0)? as f32,
        number_or(table, "y", 0.0)? as f32,
        number_or(table, "width", 0.0)? as f32,
        number_or(table, "height", 0.0)? as f32,
    );
    if !rect.is_finite() {
        return Err("draw rect must be finite".to_owned());
    }
    Ok(rect)
}

fn number_or(table: &Table, name: &str, default: f64) -> Result<f64, String> {
    let value = table
        .get::<Option<f64>>(name)
        .map_err(|error| error.to_string())?
        .unwrap_or(default);
    if !value.is_finite() {
        return Err(format!("draw `{name}` must be finite"));
    }
    Ok(value)
}

/// Reads behavior functions from a `wm.type`/`wm.spawn` table.
///
/// `allow_gesture` is true only for `wm.global`: `on_gesture` is window-manager
/// policy, so a type or object declaration is a load-time error rather than a
/// silently ignored handler.
pub(crate) fn parse_behavior(
    lua: &mlua::Lua,
    table: &Table,
    allow_gesture: bool,
) -> mlua::Result<BehaviorOverride> {
    let mut behavior = BehaviorOverride::default();
    if let Some(function) = table.get::<Option<Function>>("draw")? {
        behavior.draw = Some(lua.create_registry_value(function)?);
    }
    if let Some(interval) = table.get::<Option<i64>>("timer_interval")? {
        let interval = u64::try_from(interval)
            .ok()
            .filter(|interval| *interval > 0);
        behavior.timer_interval_ms = Some(interval.ok_or_else(|| {
            mlua::Error::runtime("timer_interval must be a positive integer (milliseconds)")
        })?);
    }
    if let Some(interval) = table.get::<Option<i64>>("frame_interval")? {
        let interval = u64::try_from(interval)
            .ok()
            .filter(|interval| *interval > 0);
        behavior.frame_interval_ms = Some(interval.ok_or_else(|| {
            mlua::Error::runtime("frame_interval must be a positive integer (milliseconds)")
        })?);
    }
    for kind in [
        EventKind::Click,
        EventKind::PointerDown,
        EventKind::PointerUp,
        EventKind::PointerMove,
        EventKind::TouchDown,
        EventKind::TouchMove,
        EventKind::TouchUp,
        EventKind::TouchCancel,
        EventKind::KeyDown,
        EventKind::KeyUp,
        EventKind::WindowOpen,
        EventKind::WindowRestore,
        EventKind::WindowMoveRequest,
        EventKind::WindowResizeRequest,
        EventKind::WindowMinimizeRequest,
        EventKind::WindowCloseRequest,
        EventKind::Focus,
        EventKind::Frame,
        EventKind::Timer,
    ] {
        if let Some(function) = table.get::<Option<Function>>(kind.declaration_key())? {
            behavior
                .handlers
                .insert(kind, lua.create_registry_value(function)?);
        }
    }
    if let Some(function) = table.get::<Option<Function>>("on_gesture")? {
        if !allow_gesture {
            return Err(mlua::Error::runtime(
                "on_gesture is global-only; declare it with wm.global",
            ));
        }
        behavior
            .handlers
            .insert(EventKind::Gesture, lua.create_registry_value(function)?);
    }
    Ok(behavior)
}

/// Whether a behavior declares at least one function or a timer interval.
#[must_use]
pub fn has_functions(behavior: &BehaviorOverride) -> bool {
    behavior.draw.is_some() || !behavior.handlers.is_empty() || behavior.timer_interval_ms.is_some()
}

/// Converts JSON attribute data back into a Lua table for `self.attributes`.
fn json_to_lua(lua: &mlua::Lua, value: &JsonValue) -> Result<Value, ConfigError> {
    Ok(match value {
        JsonValue::Null => Value::Nil,
        JsonValue::Bool(value) => Value::Boolean(*value),
        JsonValue::Number(value) => {
            if let Some(integer) = value.as_i64() {
                Value::Integer(integer)
            } else if let Some(number) = value.as_f64() {
                Value::Number(number)
            } else {
                return Err(ConfigError::NonFiniteNumber);
            }
        }
        JsonValue::String(value) => Value::String(lua.create_string(value)?),
        JsonValue::Array(values) => {
            let table = lua.create_table_with_capacity(values.len(), 0)?;
            for (index, value) in values.iter().enumerate() {
                table.set(index + 1, json_to_lua(lua, value)?)?;
            }
            Value::Table(table)
        }
        JsonValue::Object(values) => {
            let table = lua.create_table_with_capacity(0, values.len())?;
            for (name, value) in values {
                table.set(name.as_str(), json_to_lua(lua, value)?)?;
            }
            Value::Table(table)
        }
    })
}

pub(crate) type BehaviorMap = HashMap<String, BehaviorOverride>;
