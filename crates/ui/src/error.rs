use thiserror::Error;

/// Errors raised while loading or applying Lua-authored UI declarations.
#[derive(Debug, Error)]
pub enum UiError {
    #[error(transparent)]
    Config(#[from] ouroboroswm_config::ConfigError),
    #[error(transparent)]
    Style(#[from] ouroboroswm_style::StyleError),
    #[error(transparent)]
    Inspect(#[from] ouroboroswm_inspect::InspectError),
    #[error(transparent)]
    Shell(#[from] ouroboroswm_shell::ShellError),
    #[error(transparent)]
    Tree(#[from] ouroboroswm_core::TreeError),
    #[error(transparent)]
    Ir(#[from] ouroboroswm_ui_ir::IrError),
    #[error("Lua error: {0}")]
    Lua(#[from] mlua::Error),
    #[error("{0}")]
    Invalid(String),
}
