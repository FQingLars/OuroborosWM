use ouroboroswm_config::ConfigError;
use thiserror::Error;

/// Errors produced by the Lua layout bridge.
///
/// A layout error carries no state: [`crate::LayoutEngine::layout`] either
/// returns a complete list of assignments or an error, and
/// [`crate::apply_assignments`] applies every assignment or none. The caller
/// therefore never has to guess how much of a failed layout was committed.
#[derive(Debug, Error)]
pub enum LayoutError {
    /// The sandboxed configuration runtime failed (including budget exhaustion).
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// A Lua value could not be read or written while building the context.
    #[error(transparent)]
    Lua(#[from] mlua::Error),
    /// The configuration does not define the global `layout` function.
    #[error("configuration does not define a global `layout` function")]
    MissingEntryPoint,
    /// The `layout` function returned something other than rectangles.
    #[error("invalid layout result: {0}")]
    InvalidResult(String),
}
