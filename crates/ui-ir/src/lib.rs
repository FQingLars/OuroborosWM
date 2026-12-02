//! Declarative UI contract for OuroborosWM.
//!
//! This crate is the typed boundary between the Lua configuration and the
//! compositor engine. It deliberately contains no Lua, Vulkan or Wayland code:
//! it describes a candidate tree, style sheet, effects and geometry, and either
//! validates the whole document or rejects it before anything is committed.
//!
//! See `ARCHITECTURE.md` at the repository root for the invariants and the
//! migration plan.

mod draw;
mod effect;
mod error;
mod geometry;
mod key;
mod style;
mod tree;
mod validate;

pub use draw::{DrawList, DrawOp};
pub use effect::{Effect, EffectBatch};
pub use error::IrError;
pub use geometry::{GeometryBatch, GeometryProposal};
pub use key::StableKey;
pub use style::{EventHandlerSpec, StyleRuleSpec, StyleSheetSpec};
pub use tree::{NodeSpec, TreeSpec};
pub use validate::{ChangeSet, ValidatedChangeSet, Validator};
