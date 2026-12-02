//! Failure classification for the compositor runtime.
//!
//! Load-time errors fail fast in `ui-ir`; runtime failures are either isolated
//! to one object/client/subsystem or terminate the session with the normal DRM
//! restore path. Keeping the decision in one place prevents protocol handlers
//! from silently swallowing a GPU/device failure or treating a broken client as
//! fatal.

use ouroboroswm_renderer::VulkanError;

/// What the caller should do after a runtime failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Disposition {
    /// Log, isolate the failing scope and keep the compositor running.
    Recover,
    /// Stop the session through the frontend's shutdown/restore path.
    Shutdown,
}

/// Broad scope of a recoverable failure, used for diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailureScope {
    WaylandClient,
    Renderer,
}

/// One classified runtime failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub scope: FailureScope,
    pub message: String,
}

impl Failure {
    pub(crate) fn new(scope: FailureScope, message: impl Into<String>) -> Self {
        Self {
            scope,
            message: message.into(),
        }
    }
}

/// Classifies a Wayland dispatch error as a client-scoped failure.
#[must_use]
pub(crate) fn wayland_dispatch(message: impl Into<String>) -> Failure {
    Failure::new(FailureScope::WaylandClient, message)
}

/// Classifies a renderer failure for logging. The caller separately chooses
/// [`Disposition`] with [`vulkan_disposition`].
#[must_use]
pub(crate) fn vulkan_failure(error: &VulkanError) -> Failure {
    Failure::new(FailureScope::Renderer, error.to_string())
}

/// `VK_ERROR_DEVICE_LOST` and failed device creation cannot be repaired in the
/// running process; everything else (out-of-date swapchains, transient acquire
/// failures) is recoverable by recreating presentation state.
#[must_use]
pub(crate) fn vulkan_disposition(error: &VulkanError) -> Disposition {
    if device_lost(error) {
        Disposition::Shutdown
    } else {
        Disposition::Recover
    }
}

fn device_lost(error: &VulkanError) -> bool {
    use ash::vk::Result as VkResult;

    let result = match error {
        VulkanError::Vk { result, .. }
        | VulkanError::Instance(result)
        | VulkanError::EnumerateDevices(result)
        | VulkanError::Device(result)
        | VulkanError::EnumerateInstanceExtensions(result)
        | VulkanError::EnumerateDeviceExtensions(result)
        | VulkanError::Surface(result)
        | VulkanError::Swapchain(result)
        | VulkanError::Acquire(result)
        | VulkanError::Present(result)
        | VulkanError::Framebuffer(result)
        | VulkanError::Semaphore(result)
        | VulkanError::Fence(result)
        | VulkanError::CommandPool(result) => *result,
        _ => return false,
    };
    result == VkResult::ERROR_DEVICE_LOST
}

#[cfg(test)]
mod tests {
    use super::{Disposition, FailureScope, device_lost, vulkan_disposition};
    use ash::vk;
    use ouroboroswm_renderer::VulkanError;

    #[test]
    fn device_lost_is_fatal_and_other_runtime_errors_recover() {
        assert_eq!(
            vulkan_disposition(&VulkanError::Vk {
                operation: "vkQueueSubmit",
                result: vk::Result::ERROR_DEVICE_LOST,
            }),
            Disposition::Shutdown
        );
        assert_eq!(
            vulkan_disposition(&VulkanError::SwapchainOutOfDate),
            Disposition::Recover
        );
        assert!(device_lost(&VulkanError::Present(
            vk::Result::ERROR_DEVICE_LOST
        )));
        assert!(!device_lost(&VulkanError::Present(
            vk::Result::ERROR_OUT_OF_DATE_KHR
        )));
    }

    #[test]
    fn client_failures_are_scoped() {
        let failure = super::wayland_dispatch("broken client");
        assert_eq!(failure.scope, FailureScope::WaylandClient);
        assert_eq!(failure.message, "broken client");
    }
}
