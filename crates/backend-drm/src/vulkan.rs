//! `VK_KHR_display` output acquisition.
//!
//! The compositor renders through the existing Vulkan `SceneRenderer` and
//! presents through the existing `Swapchain`. This module only maps a DRM
//! connector to a `VkDisplayKHR`, picks a display mode/plane and creates the
//! display-plane surface. No GLES/EGL/GBM objects are created here.
#![allow(unsafe_code)]

use std::ffi::{CStr, c_char};
use std::os::fd::{AsFd, AsRawFd, IntoRawFd};

use ash::{Entry, Instance, vk};

use crate::error::Error;
use crate::kms::Card;
use crate::output::{ConnectorCandidate, ModeCandidate};

/// Instance extensions required for Vulkan-native DRM scanout.
pub const INSTANCE_EXTENSIONS: [&CStr; 4] = [
    ash::khr::display::NAME,
    ash::ext::acquire_drm_display::NAME,
    ash::ext::direct_mode_display::NAME,
    // VK_KHR_display depends on VK_KHR_surface; the renderer queries
    // presentation support through ash::khr::surface.
    ash::khr::surface::NAME,
];

/// Raw extension pointers for [`ash`]-based instance creation.
#[must_use]
pub fn required_instance_extensions() -> Vec<*const c_char> {
    INSTANCE_EXTENSIONS
        .iter()
        .map(|extension| extension.as_ptr())
        .collect()
}

/// The mode that will actually be scanned out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    /// Refresh in millihertz, matching `VkDisplayModeParametersKHR`.
    pub refresh_mhz: u32,
}

/// An acquired DRM display plus the plane/mode selected for it.
#[derive(Debug)]
pub struct DisplayTarget {
    pub physical_device: vk::PhysicalDevice,
    pub display: vk::DisplayKHR,
    pub connector_id: u32,
    pub connector_name: String,
    pub plane_index: u32,
    pub display_mode: vk::DisplayModeKHR,
    pub mode: DisplayMode,
}

/// One connector/mode pair requested for scanout.
#[derive(Clone, Copy, Debug)]
pub struct AcquireRequest<'a> {
    pub connector: &'a ConnectorCandidate,
    pub mode: &'a ModeCandidate,
}

/// Acquires the DRM display for `connector` and selects a Vulkan display mode.
///
/// Kept for single-output callers; multi-output frontends pass every request to
/// [`acquire_displays`] so all targets are forced onto one physical device.
///
/// `card` must already hold DRM master; that is what makes
/// `vkAcquireDrmDisplayEXT` succeed. If no physical device can acquire the
/// connector, the error carries the last Vulkan result so startup failures are
/// actionable.
pub fn acquire_display(
    entry: &Entry,
    instance: &Instance,
    card: &Card,
    connector: &ConnectorCandidate,
    requested: &ModeCandidate,
) -> Result<DisplayTarget, Error> {
    let requests = [AcquireRequest {
        connector,
        mode: requested,
    }];
    let mut targets = acquire_displays(entry, instance, card, &requests)?;
    Ok(targets.remove(0))
}

/// Acquires every requested connector on one shared physical device.
///
/// Each connector's display is acquired on the same Vulkan physical device,
/// which is what lets the compositor build one leaked context and one
/// `SceneRenderer` for all outputs. A connector that only another GPU can
/// acquire fails the whole call: multi-GPU scanout is out of scope and silently
/// splitting the desktop across devices would break the single-context render
/// invariant.
pub fn acquire_displays(
    entry: &Entry,
    instance: &Instance,
    card: &Card,
    requests: &[AcquireRequest<'_>],
) -> Result<Vec<DisplayTarget>, Error> {
    if requests.is_empty() {
        return Err(Error::NoConnector);
    }

    let devices = graphics_devices(instance)?;
    let mut detail = String::from("no graphics-capable physical device reported the connectors");
    let mut partial_connectors: Vec<String> = Vec::new();

    for physical_device in devices {
        let mut targets = Vec::with_capacity(requests.len());
        let mut failure = None;
        for request in requests {
            match acquire_on_device(
                entry,
                instance,
                card,
                physical_device,
                request.connector,
                request.mode,
            ) {
                Ok(target) => targets.push(target),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }

        let Some(failure) = failure else {
            debug_assert!(same_physical_device(&targets));
            return Ok(targets);
        };

        // A device usually reports the connector even when it cannot program
        // the mode. Release anything acquired on it before trying the next
        // physical device.
        for target in &targets {
            let _ = target.release_display(entry, instance);
        }
        if !targets.is_empty() {
            partial_connectors.extend(
                requests
                    .iter()
                    .map(|request| request.connector.name.clone()),
            );
        }
        if matches!(failure, Error::AcquireDisplay { .. }) {
            return Err(failure);
        }
        detail = failure.to_string();
    }

    if partial_connectors.is_empty() {
        let first = requests[0].connector;
        Err(Error::NoDisplayDevice {
            connector: first.name.clone(),
            connector_id: first.connector_id,
            detail,
        })
    } else {
        Err(Error::MultiGpu {
            connectors: partial_connectors.join(", "),
        })
    }
}

fn acquire_on_device(
    entry: &Entry,
    instance: &Instance,
    card: &Card,
    physical_device: vk::PhysicalDevice,
    connector: &ConnectorCandidate,
    requested: &ModeCandidate,
) -> Result<DisplayTarget, Error> {
    let display_loader = ash::khr::display::Instance::new(entry, instance);
    let acquire_loader = ash::ext::acquire_drm_display::Instance::new(entry, instance);
    // RADV closes the DRM fd passed to VK_EXT_acquire_drm_display when the
    // display is released. Give every acquisition its own duplicate so the KMS
    // fd in `Card` stays valid and one output cannot invalidate another.
    let drm_fd = rustix::io::dup(card.as_fd()).map_err(|source| Error::Drm {
        operation: "duplicate DRM fd for Vulkan display",
        source: source.into(),
    })?;
    let drm_fd_raw = drm_fd.as_raw_fd();

    let display = match unsafe {
        acquire_loader.get_drm_display(physical_device, drm_fd_raw, connector.connector_id)
    } {
        Ok(display) => display,
        Err(result) => {
            return Err(Error::NoDisplayDevice {
                connector: connector.name.clone(),
                connector_id: connector.connector_id,
                detail: format!("vkGetDrmDisplayEXT returned {result:?}"),
            });
        }
    };

    let (display_mode, mode) =
        choose_display_mode(&display_loader, physical_device, display, requested)?;
    let plane_index =
        choose_display_plane(&display_loader, physical_device, display, display_mode)?.ok_or_else(
            || Error::NoDisplayPlane {
                connector: connector.name.clone(),
                width: mode.width,
                height: mode.height,
            },
        )?;

    if let Err(result) =
        unsafe { acquire_loader.acquire_drm_display(physical_device, drm_fd_raw, display) }
    {
        return Err(Error::AcquireDisplay {
            connector: connector.name.clone(),
            connector_id: connector.connector_id,
            result,
        });
    }
    // Ownership of the duplicate passes to the Vulkan driver, which closes it
    // on vkReleaseDisplayEXT. Leaking it here avoids a double close.
    let _driver_owned_fd = drm_fd.into_raw_fd();

    Ok(DisplayTarget {
        physical_device,
        display,
        connector_id: connector.connector_id,
        connector_name: connector.name.clone(),
        plane_index,
        display_mode,
        mode,
    })
}

/// Whether every target was acquired from the same Vulkan physical device.
#[must_use]
pub fn same_physical_device(targets: &[DisplayTarget]) -> bool {
    targets
        .windows(2)
        .all(|pair| pair[0].physical_device == pair[1].physical_device)
}

fn graphics_devices(instance: &Instance) -> Result<Vec<vk::PhysicalDevice>, Error> {
    let devices = unsafe { instance.enumerate_physical_devices() }
        .map_err(|result| Error::vk("enumerate physical devices", result))?;
    Ok(devices
        .into_iter()
        .filter(|device| has_graphics_queue(instance, *device))
        .collect())
}

impl DisplayTarget {
    /// Creates the display-plane surface. Ownership transfers to the caller
    /// (normally `Swapchain`), which destroys it on drop.
    pub fn create_surface(
        &self,
        entry: &Entry,
        instance: &Instance,
    ) -> Result<vk::SurfaceKHR, Error> {
        let display_loader = ash::khr::display::Instance::new(entry, instance);
        let create_info = vk::DisplaySurfaceCreateInfoKHR::default()
            .display_mode(self.display_mode)
            .plane_index(self.plane_index)
            .plane_stack_index(0)
            .transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
            .global_alpha(1.0)
            .alpha_mode(vk::DisplayPlaneAlphaFlagsKHR::OPAQUE)
            .image_extent(vk::Extent2D {
                width: self.mode.width,
                height: self.mode.height,
            });
        unsafe { display_loader.create_display_plane_surface(&create_info, None) }
            .map_err(|result| Error::vk("create display plane surface", result))
    }

    /// Releases the display acquired through `VK_EXT_direct_mode_display`.
    pub fn release_display(&self, entry: &Entry, instance: &Instance) -> Result<(), Error> {
        let direct = ash::ext::direct_mode_display::Instance::new(entry, instance);
        let release = direct.fp().release_display_ext;
        let result = unsafe { release(self.physical_device, self.display) };
        if result == vk::Result::SUCCESS {
            Ok(())
        } else {
            Err(Error::vk("release display", result))
        }
    }
}

/// Destroys a display-plane surface that was not handed to a `Swapchain`.
///
/// The caller must ensure no swapchain still references the surface.
pub fn destroy_surface(entry: &Entry, instance: &Instance, surface: vk::SurfaceKHR) {
    let surface_loader = ash::khr::surface::Instance::new(entry, instance);
    unsafe { surface_loader.destroy_surface(surface, None) };
}

fn has_graphics_queue(instance: &Instance, physical_device: vk::PhysicalDevice) -> bool {
    let families = unsafe { instance.get_physical_device_queue_family_properties(physical_device) };
    families
        .iter()
        .any(|family| family.queue_flags.contains(vk::QueueFlags::GRAPHICS))
}

fn choose_display_mode(
    display_loader: &ash::khr::display::Instance,
    physical_device: vk::PhysicalDevice,
    display: vk::DisplayKHR,
    requested: &ModeCandidate,
) -> Result<(vk::DisplayModeKHR, DisplayMode), Error> {
    let properties =
        unsafe { display_loader.get_display_mode_properties(physical_device, display) }
            .map_err(|result| Error::vk("get display mode properties", result))?;
    let modes: Vec<DisplayMode> = properties
        .iter()
        .map(|property| DisplayMode {
            width: property.parameters.visible_region.width,
            height: property.parameters.visible_region.height,
            refresh_mhz: property.parameters.refresh_rate,
        })
        .collect();

    if let Some(index) = choose_display_mode_index(&modes, requested) {
        return Ok((properties[index].display_mode, modes[index]));
    }

    let refresh_mhz = requested.refresh.saturating_mul(1000);
    let parameters = vk::DisplayModeParametersKHR {
        visible_region: vk::Extent2D {
            width: u32::from(requested.width),
            height: u32::from(requested.height),
        },
        refresh_rate: refresh_mhz,
    };
    let create_info = vk::DisplayModeCreateInfoKHR::default().parameters(parameters);
    let display_mode =
        unsafe { display_loader.create_display_mode(physical_device, display, &create_info, None) }
            .map_err(|result| Error::vk("create display mode", result))?;
    Ok((
        display_mode,
        DisplayMode {
            width: u32::from(requested.width),
            height: u32::from(requested.height),
            refresh_mhz,
        },
    ))
}

/// Picks the Vulkan mode that best matches the DRM mode: same resolution and
/// closest refresh; otherwise the largest available mode.
fn choose_display_mode_index(modes: &[DisplayMode], requested: &ModeCandidate) -> Option<usize> {
    let width = u32::from(requested.width);
    let height = u32::from(requested.height);
    let refresh_mhz = requested.refresh.saturating_mul(1000);
    modes
        .iter()
        .enumerate()
        .filter(|(_, mode)| mode.width == width && mode.height == height)
        .min_by_key(|(_, mode)| mode.refresh_mhz.abs_diff(refresh_mhz))
        .map(|(index, _)| index)
        .or_else(|| {
            modes
                .iter()
                .enumerate()
                .max_by_key(|(_, mode)| {
                    (
                        u64::from(mode.width) * u64::from(mode.height),
                        mode.refresh_mhz,
                    )
                })
                .map(|(index, _)| index)
        })
}

fn choose_display_plane(
    display_loader: &ash::khr::display::Instance,
    physical_device: vk::PhysicalDevice,
    display: vk::DisplayKHR,
    mode: vk::DisplayModeKHR,
) -> Result<Option<u32>, Error> {
    let planes =
        unsafe { display_loader.get_physical_device_display_plane_properties(physical_device) }
            .map_err(|result| Error::vk("get display plane properties", result))?;
    for (index, _) in planes.iter().enumerate() {
        let Ok(index) = u32::try_from(index) else {
            continue;
        };
        let Ok(supported) = (unsafe {
            display_loader.get_display_plane_supported_displays(physical_device, index)
        }) else {
            continue;
        };
        if !supported.contains(&display) {
            continue;
        }
        let Ok(capabilities) = (unsafe {
            display_loader.get_display_plane_capabilities(physical_device, mode, index)
        }) else {
            continue;
        };
        if capabilities
            .supported_alpha
            .contains(vk::DisplayPlaneAlphaFlagsKHR::OPAQUE)
        {
            return Ok(Some(index));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::{
        DisplayMode, DisplayTarget, INSTANCE_EXTENSIONS, choose_display_mode_index,
        same_physical_device,
    };
    use crate::output::ModeCandidate;
    use ash::vk;
    use ash::vk::Handle;
    use std::ffi::CStr;

    fn mode(width: u32, height: u32, refresh_mhz: u32) -> DisplayMode {
        DisplayMode {
            width,
            height,
            refresh_mhz,
        }
    }

    fn target(device: u64, connector_id: u32, name: &str) -> DisplayTarget {
        DisplayTarget {
            physical_device: vk::PhysicalDevice::from_raw(device),
            display: vk::DisplayKHR::null(),
            connector_id,
            connector_name: name.into(),
            plane_index: 0,
            display_mode: vk::DisplayModeKHR::null(),
            mode: mode(1920, 1080, 60_000),
        }
    }

    fn requested(width: u16, height: u16, refresh: u32) -> ModeCandidate {
        ModeCandidate {
            width,
            height,
            refresh,
            preferred: true,
        }
    }

    #[test]
    fn required_extensions_are_the_vulkan_display_stack() {
        let names: Vec<&CStr> = INSTANCE_EXTENSIONS.to_vec();
        assert_eq!(names[0], c"VK_KHR_display");
        assert_eq!(names[1], c"VK_EXT_acquire_drm_display");
        assert_eq!(names[2], c"VK_EXT_direct_mode_display");
        assert_eq!(names[3], c"VK_KHR_surface");
    }

    #[test]
    fn matches_resolution_and_closest_refresh() {
        let modes = [
            mode(2560, 1600, 60_002),
            mode(2560, 1600, 120_002),
            mode(1920, 1200, 60_002),
        ];
        assert_eq!(
            choose_display_mode_index(&modes, &requested(2560, 1600, 120)),
            Some(1)
        );
        assert_eq!(
            choose_display_mode_index(&modes, &requested(2560, 1600, 60)),
            Some(0)
        );
    }

    #[test]
    fn falls_back_to_the_largest_mode() {
        let modes = [mode(1280, 720, 60_000), mode(1920, 1080, 60_000)];
        assert_eq!(
            choose_display_mode_index(&modes, &requested(800, 600, 60)),
            Some(1)
        );
        assert_eq!(
            choose_display_mode_index(&[], &requested(800, 600, 60)),
            None
        );
    }

    #[test]
    fn multi_output_targets_must_share_one_physical_device() {
        assert!(same_physical_device(&[]));
        assert!(same_physical_device(&[target(1, 10, "eDP-1")]));

        let same = [target(7, 10, "eDP-1"), target(7, 11, "DP-1")];
        assert!(same_physical_device(&same));

        let split = [target(7, 10, "eDP-1"), target(8, 11, "DP-1")];
        assert!(!same_physical_device(&split));
    }
}
