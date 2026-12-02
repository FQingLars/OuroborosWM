use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EventKind {
    Click,
    DoubleClick,
    PointerDown,
    PointerUp,
    PointerMove,
    PointerLeave,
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
            Self::DoubleClick => "double_click",
            Self::PointerDown => "pointer_down",
            Self::PointerUp => "pointer_up",
            Self::PointerMove => "pointer_move",
            Self::PointerLeave => "pointer_leave",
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
            Self::DoubleClick => "on_double_click",
            Self::PointerDown => "on_pointer_down",
            Self::PointerUp => "on_pointer_up",
            Self::PointerMove => "on_pointer_move",
            Self::PointerLeave => "on_pointer_leave",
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
    /// Non-fatal handler errors, already logged by the runtime caller.
    pub errors: Vec<String>,
    /// Presentation-only transform for this frame; never changes canonical geometry.
    pub presentation: Option<Presentation>,
    /// Stop running this object's `on_frame` handler after this result.
    pub stop: bool,
}

/// Per-object behavior metadata.
#[derive(Debug, Default)]
pub struct BehaviorNode {
    pub type_name: String,
    pub overrides: BehaviorOverride,
}

/// Owns the Lua runtime after `ui()` and resolves behavior per object.
pub struct BehaviorRuntime {
    pub(super) runtime: Option<ConfigRuntime>,
    pub(super) type_defs: HashMap<String, BehaviorOverride>,
    pub(super) nodes: HashMap<ObjectId, BehaviorNode>,
    pub(super) global: BehaviorOverride,
    pub(super) materials: Vec<UiMaterial>,
    pub(super) commands: CommandTable,
    pub(super) session: SessionQueue,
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
