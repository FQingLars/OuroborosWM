use std::io;
use std::path::PathBuf;

use ash::vk;
use thiserror::Error;

/// Failure to bring up or drive the DRM/KMS output backend.
#[derive(Debug, Error)]
pub enum Error {
    #[error("no DRM GPU found for seat `{seat}` (udev reported no card device)")]
    NoGpu { seat: String },

    #[error("cannot enumerate DRM devices: {0}")]
    Udev(#[source] io::Error),

    #[error("cannot open DRM device `{path}`: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error(
        "cannot acquire DRM master on `{path}`: {source}. Another compositor or session \
         controller owns this DRM device; stop it or switch to a free VT before running --drm"
    )]
    Master {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("DRM operation `{operation}` failed: {source}")]
    Drm {
        operation: &'static str,
        #[source]
        source: io::Error,
    },

    #[error("no connected DRM connector with display modes is available")]
    NoConnector,

    #[error("connector `{connector}` has no display modes")]
    NoMode { connector: String },

    #[error("failed to restore CRTC {crtc}: {source}")]
    Restore {
        crtc: u32,
        #[source]
        source: io::Error,
    },

    #[error("failed to restore connector {connector} DPMS state: {source}")]
    RestoreConnector {
        connector: u32,
        #[source]
        source: io::Error,
    },

    #[error("libinput seat `{seat}` is unavailable")]
    InputSeat { seat: String },

    #[error("libinput dispatch failed: {0}")]
    InputDispatch(#[source] io::Error),

    #[error("libinput could not resume after the session became active")]
    InputResume,

    #[error("Vulkan operation `{operation}` failed: {result:?}")]
    Vulkan {
        operation: &'static str,
        result: vk::Result,
    },

    #[error(
        "no Vulkan physical device can acquire DRM connector `{connector}` (id \
         {connector_id}): {detail}"
    )]
    NoDisplayDevice {
        connector: String,
        connector_id: u32,
        detail: String,
    },

    #[error(
        "cannot acquire display for connector `{connector}` (id {connector_id}): {result:?}; \
         the process must be DRM master (VK_ERROR_INITIALIZATION_FAILED usually means \
         another compositor owns the device)"
    )]
    AcquireDisplay {
        connector: String,
        connector_id: u32,
        result: vk::Result,
    },

    #[error(
        "connectors {connectors} could not all be acquired on one Vulkan physical device; \
         multi-GPU output is not supported, connect every output to one GPU"
    )]
    MultiGpu { connectors: String },

    #[error(
        "no display plane supports connector `{connector}` for mode {width}x{height} \
         (VK_KHR_display reported no compatible plane)"
    )]
    NoDisplayPlane {
        connector: String,
        width: u32,
        height: u32,
    },

    #[error("Vulkan display mode selection failed for connector `{connector}`: no modes")]
    NoDisplayMode { connector: String },

    #[error("libseat operation `{operation}` failed: {detail}")]
    Session {
        operation: &'static str,
        detail: String,
    },
}

impl Error {
    pub(crate) fn vk(operation: &'static str, result: vk::Result) -> Self {
        Self::Vulkan { operation, result }
    }

    /// OS errno for libinput's `open_restricted`, which must return `i32`.
    #[must_use]
    pub fn raw_os_error(&self) -> Option<i32> {
        match self {
            Self::Open { source, .. } => source.raw_os_error(),
            _ => None,
        }
    }
}
