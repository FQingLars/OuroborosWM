//! Real DRM/KMS output backend primitives.
//!
//! This crate owns the parts of a hardware compositor that are independent of
//! the window-management policy: selecting a udev seat/GPU, taking DRM master,
//! snapshotting and restoring KMS state, acquiring a `VK_KHR_display` surface,
//! and pumping libinput events.
//!
//! Presentation itself stays Vulkan-native. There is intentionally no
//! GLES/EGL/GBM fallback here: if `VK_KHR_display` and
//! `VK_EXT_acquire_drm_display` are unavailable, [`Error::Vulkan`] reports a
//! precise startup failure instead of switching render paths.

pub mod error;
pub mod input;
pub mod kms;
pub mod login;
pub mod output;
pub mod session;
pub mod vulkan;

pub use error::Error;
pub use input::{GestureKind, GesturePhase, InputEvent, LibinputPump};
pub use kms::{Card, DrmSession, SavedState};
pub use output::{ConnectorCandidate, ModeCandidate, SelectedOutput};
pub use session::SessionBackend;
pub use vulkan::{DisplayMode, DisplayTarget};
