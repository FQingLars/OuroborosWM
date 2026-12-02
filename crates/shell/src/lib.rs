//! Built-in shell object types: panel, window frame, buttons, icons, text and
//! the inspector overlay.
//!
//! Shell objects are ordinary tree nodes. This crate only declares their type
//! schemas and provides constructors that create a node and bind it to the
//! inspector; rendering and layout stay outside.

mod error;
mod shell;
mod types;

pub use error::ShellError;
pub use shell::Shell;
pub use types::{
    BUTTON_TYPE, FRAME_TYPE, ICON_TYPE, INSPECTOR_TYPE, LAYER_TYPE, PANEL_TYPE, POPUP_TYPE,
    ShellTypes, TEXT_TYPE, WINDOW_TYPE, with_visual_attributes,
};
