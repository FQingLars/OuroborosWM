//! Lua-authored declarative UI: object types, styles and tree construction.
//!
//! The crate is deliberately a bridge, not an interpreter embedded in the
//! compositor. It executes a configuration source once, collects declarations
//! made through the `wm` table, and applies them to an already existing tree
//! and [`Shell`](ouroboroswm_shell::Shell).
//!
//! Layout stays in `ouroboroswm-layout`: the same source may define `layout(ctx)`
//! and `ui()`, but only the UI loader calls `ui()`.

mod behavior;
mod config;
mod desktop;
mod error;
mod session;
mod style;

pub use behavior::{
    ActionTarget, BehaviorNode, BehaviorOutcome, BehaviorOverride, BehaviorRuntime, CommandTable,
    DEFAULT_TIMER_INTERVAL_MS, EffectIntent, EventKind, GestureInput, GestureKind, GesturePhase,
    KeyMods, Presentation, UiDrawCommand, UiMaterial, WindowAction, set_child_environment,
};
pub use config::{
    AppliedUi, UiConfig, UiImage, UiNode, UiStyleRule, UiVariable, builtin_image_bytes,
};
pub use error::UiError;
pub use session::{SessionAction, SessionQueue, perform_session_action, session_action_argv};
pub use style::{StyleMeta, StyleRuntime};
