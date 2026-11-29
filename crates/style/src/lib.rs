//! Native CSS-like cascade and computed style engine for OuroborosWM.
//!
//! The engine is pure Rust and free of Lua, Vulkan and WM-specific types.
//! Callers describe an object with [`StyleTarget`], register visual
//! properties in a [`PropertyRegistry`], and ask [`StyleEngine`] for a
//! [`ComputedStyle`]. Rules are organised in three layers with precedence
//! `Default < Theme < User`; within a layer, specificity and then source
//! order decide. Selectors cover only a small CSS subset and are built with
//! [`Selector::parse`] — there is no CSS rule parser.

mod computed;
mod engine;
mod error;
mod property;
mod rule;
mod selector;
mod target;
mod variables;

pub use computed::ComputedStyle;
pub use engine::{Layer, StyleEngine};
pub use error::StyleError;
pub use property::{PropertyDefinition, PropertyRegistry};
pub use rule::{Declaration, Rule, StyleSheet};
pub use selector::{Combinator, Selector, Specificity};
pub use target::StyleTarget;
pub use variables::VariableMap;

pub(crate) use variables::{normalize_name, resolve_value};
