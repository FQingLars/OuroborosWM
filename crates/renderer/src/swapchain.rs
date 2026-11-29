//! Window presentation: Vulkan surface + swapchain around the shared scene
//! renderer.
//!
//! The swapchain owns the platform surface and all presentation objects. The
//! scene renderer stays backend-independent: it only supplies draw batches.

use std::ffi::c_char;
use std::fmt;

use ash::{Entry, Instance, vk};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use crate::pass::record_scene;
use crate::vulkan::{VulkanContext, VulkanError};
use crate::{Color, Scene, SceneRenderer};

/// Instance extensions required to create a surface for `display`.
pub fn required_instance_extensions(
    display: &impl HasDisplayHandle,
) -> Result<Vec<*const c_char>, VulkanError> {
    let handle = display
        .display_handle()
        .map_err(|_| VulkanError::Surface(vk::Result::ERROR_INITIALIZATION_FAILED))?
        .as_raw();
    ash_window::enumerate_required_extensions(handle)
        .map(<[_]>::to_vec)
        .map_err(VulkanError::Surface)
}

/// Creates a platform surface. The caller transfers ownership to [`Swapchain`].
///
/// # Safety
///
/// `entry` and `instance` must be alive, and the window/display must remain
/// valid until the surface is destroyed.
pub unsafe fn create_surface(
    entry: &Entry,
    instance: &Instance,
    window: &(impl HasDisplayHandle + HasWindowHandle),
) -> Result<vk::SurfaceKHR, VulkanError> {
    let display = window
        .display_handle()
        .map_err(|_| VulkanError::Surface(vk::Result::ERROR_INITIALIZATION_FAILED))?
        .as_raw();
    let handle = window
        .window_handle()
        .map_err(|_| VulkanError::Surface(vk::Result::ERROR_INITIALIZATION_FAILED))?
        .as_raw();
    // SAFETY: guaranteed by the caller.
    unsafe { ash_window::create_surface(entry, instance, display, handle, None) }
        .map_err(VulkanError::Surface)
}

/// A surface-backed swapchain that presents the shared [`Scene`].
pub struct Swapchain<'a> {
    context: &'a VulkanContext,
    surface: vk::SurfaceKHR,
    surface_loader: ash::khr::surface::Instance,
    loader: ash::khr::swapchain::Device,
    handle: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    format: vk::Format,
    extent: vk::Extent2D,
    command_pool: vk::CommandPool,
    command_buffer: vk::CommandBuffer,
    image_available: vk::Semaphore,
    render_finished: vk::Semaphore,
    in_flight: vk::Fence,
}

impl fmt::Debug for Swapchain<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Swapchain")
            .field("format", &self.format)
            .field("extent", &self.extent)
            .field("images", &self.images.len())
            .finish_non_exhaustive()
    }
}

impl<'a> Swapchain<'a> {
    pub fn new(
        context: &'a VulkanContext,
        surface: vk::SurfaceKHR,
        width: u32,
        height: u32,
    ) -> Result<Self, VulkanError> {
        if width == 0 || height == 0 {
            return Err(VulkanError::InvalidExtent { width, height });
        }
        let loader = ash::khr::swapchain::Device::new(context.instance(), context.device());
        let surface_loader = ash::khr::surface::Instance::new(context.entry(), context.instance());
        let (handle, images, format, extent) = create_swapchain(
            context,
            &surface_loader,
            &loader,
            surface,
            vk::SwapchainKHR::null(),
            width,
            height,
        )?;
        let views = match create_views(context, images.as_slice(), format) {
            Ok(views) => views,
            Err(error) => {
                // SAFETY: the swapchain was created by this device.
                unsafe { loader.destroy_swapchain(handle, None) };
                return Err(error);
            }
        };

        let command_pool = match create_command_pool(context) {
            Ok(pool) => pool,
            Err(error) => {
                destroy_views(context, &views);
                // SAFETY: the swapchain was created by this device.
                unsafe { loader.destroy_swapchain(handle, None) };
                return Err(error);
            }
        };
        let command_buffer = match allocate_command_buffer(context, command_pool) {
            Ok(buffer) => buffer,
            Err(error) => {
                // SAFETY: the pool was created by this device.
                unsafe { context.device().destroy_command_pool(command_pool, None) };
                destroy_views(context, &views);
                // SAFETY: the swapchain was created by this device.
                unsafe { loader.destroy_swapchain(handle, None) };
                return Err(error);
            }
        };

        let semaphore_info = vk::SemaphoreCreateInfo::default();
        // SAFETY: plain semaphore creation.
        let image_available =
            match unsafe { context.device().create_semaphore(&semaphore_info, None) } {
                Ok(semaphore) => semaphore,
                Err(error) => {
                    destroy_setup(context, command_pool, &views, &loader, handle);
                    return Err(VulkanError::Semaphore(error));
                }
            };
        // SAFETY: plain semaphore creation.
        let render_finished =
            match unsafe { context.device().create_semaphore(&semaphore_info, None) } {
                Ok(semaphore) => semaphore,
                Err(error) => {
                    // SAFETY: created by this device.
                    unsafe { context.device().destroy_semaphore(image_available, None) };
                    destroy_setup(context, command_pool, &views, &loader, handle);
                    return Err(VulkanError::Semaphore(error));
                }
            };
        let fence_info = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
        // SAFETY: plain fence creation.
        let in_flight = match unsafe { context.device().create_fence(&fence_info, None) } {
            Ok(fence) => fence,
            Err(error) => {
                // SAFETY: created by this device.
                unsafe {
                    context.device().destroy_semaphore(render_finished, None);
                    context.device().destroy_semaphore(image_available, None);
                }
                destroy_setup(context, command_pool, &views, &loader, handle);
                return Err(VulkanError::Fence(error));
            }
        };

        Ok(Self {
            context,
            surface,
            surface_loader,
            loader,
            handle,
            images,
            views,
            format,
            extent,
            command_pool,
            command_buffer,
            image_available,
            render_finished,
            in_flight,
        })
    }

    #[must_use]
    pub const fn format(&self) -> vk::Format {
        self.format
    }

    pub const fn extent(&self) -> vk::Extent2D {
        self.extent
    }

    /// Rebuilds swapchain images for a new window size. The surface survives.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), VulkanError> {
        if width == 0 || height == 0 {
            return Err(VulkanError::InvalidExtent { width, height });
        }
        if self.extent.width == width && self.extent.height == height {
            return Ok(());
        }
        // SAFETY: no frame is in flight after this wait.
        unsafe { self.context.device().device_wait_idle() }
            .map_err(|error| VulkanError::vk("wait before swapchain resize", error))?;
        let (handle, images, format, extent) = create_swapchain(
            self.context,
            &self.surface_loader,
            &self.loader,
            self.surface,
            self.handle,
            width,
            height,
        )?;
        let views = match create_views(self.context, images.as_slice(), format) {
            Ok(views) => views,
            Err(error) => {
                // SAFETY: the new swapchain is not used yet.
                unsafe { self.loader.destroy_swapchain(handle, None) };
                return Err(error);
            }
        };
        destroy_views(self.context, &self.views);
        // SAFETY: the old swapchain is no longer used after the idle wait.
        unsafe { self.loader.destroy_swapchain(self.handle, None) };
        self.handle = handle;
        self.images = images;
        self.views = views;
        self.format = format;
        self.extent = extent;
        Ok(())
    }

    /// Draws `scene` into the next swapchain image and presents it.
    pub fn present(
        &self,
        renderer: &SceneRenderer<'_>,
        scene: &Scene,
        clear: Color,
    ) -> Result<(), VulkanError> {
        let device = self.context.device();
        // SAFETY: the fence belongs to the single in-flight frame.
        unsafe {
            device
                .wait_for_fences(std::slice::from_ref(&self.in_flight), true, u64::MAX)
                .map_err(|error| VulkanError::vk("wait for swapchain frame", error))?;
        }

        // SAFETY: the swapchain and semaphore are valid.
        let (image_index, suboptimal) = unsafe {
            self.loader.acquire_next_image(
                self.handle,
                u64::MAX,
                self.image_available,
                vk::Fence::null(),
            )
        }
        .map_err(|error| match error {
            vk::Result::ERROR_OUT_OF_DATE_KHR => VulkanError::SwapchainOutOfDate,
            other => VulkanError::Acquire(other),
        })?;
        let index = image_index as usize;
        let image = *self
            .images
            .get(index)
            .ok_or(VulkanError::SwapchainOutOfDate)?;
        let view = *self
            .views
            .get(index)
            .ok_or(VulkanError::SwapchainOutOfDate)?;

        let batches = renderer.batches(scene, self.extent.width, self.extent.height)?;
        let recorded = self.record(&batches, image, view, clear)?;

        let wait = [self.image_available];
        let stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
        let signal = [self.render_finished];
        let command_buffers = [self.command_buffer];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&wait)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&command_buffers)
            .signal_semaphores(&signal);
        // SAFETY: all handles are valid and the fence is unsignaled.
        unsafe {
            device
                .queue_submit(
                    self.context.queue(),
                    std::slice::from_ref(&submit),
                    self.in_flight,
                )
                .map_err(|error| VulkanError::vk("submit swapchain frame", error))?;
            device
                .wait_for_fences(std::slice::from_ref(&self.in_flight), true, u64::MAX)
                .map_err(|error| VulkanError::vk("wait for swapchain submit", error))?;
        }

        // SAFETY: the submission completed, so the recorded resources are idle.
        drop(recorded);

        let swapchains = [self.handle];
        let image_indices = [image_index];
        let present_info = vk::PresentInfoKHR::default()
            .wait_semaphores(&signal)
            .swapchains(&swapchains)
            .image_indices(&image_indices);
        // SAFETY: the swapchain and semaphore are valid.
        let present = unsafe {
            self.loader
                .queue_present(self.context.queue(), &present_info)
        };
        match present {
            Ok(_) if suboptimal => Err(VulkanError::SwapchainOutOfDate),
            Ok(_) => Ok(()),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Err(VulkanError::SwapchainOutOfDate),
            Err(error) => Err(VulkanError::Present(error)),
        }
    }

    fn record(
        &self,
        batches: &[crate::offscreen::DrawBatch<'_>],
        image: vk::Image,
        view: vk::ImageView,
        clear: Color,
    ) -> Result<crate::pass::RecordedFrame<'a>, VulkanError> {
        let device = self.context.device();
        // SAFETY: the previous frame is fenced off.
        unsafe {
            device
                .reset_command_buffer(self.command_buffer, vk::CommandBufferResetFlags::empty())
                .map_err(|error| VulkanError::vk("reset swapchain command buffer", error))?;
            device
                .reset_fences(std::slice::from_ref(&self.in_flight))
                .map_err(|error| VulkanError::vk("reset swapchain fence", error))?;
            device
                .begin_command_buffer(
                    self.command_buffer,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|error| VulkanError::vk("begin swapchain command buffer", error))?;
        }
        let recorded = record_scene(
            self.context,
            self.command_buffer,
            image,
            view,
            self.extent,
            batches,
            clear,
            vk::ImageLayout::PRESENT_SRC_KHR,
        )?;
        // SAFETY: the command buffer is in the recording state.
        unsafe {
            device
                .end_command_buffer(self.command_buffer)
                .map_err(|error| VulkanError::vk("end swapchain command buffer", error))?;
        }
        Ok(recorded)
    }
}

impl Drop for Swapchain<'_> {
    fn drop(&mut self) {
        // SAFETY: the caller must not keep the swapchain while frames are in
        // flight; waiting here makes destruction safe.
        unsafe {
            let _ = self.context.device().device_wait_idle();
            self.context.device().destroy_fence(self.in_flight, None);
            self.context
                .device()
                .destroy_semaphore(self.render_finished, None);
            self.context
                .device()
                .destroy_semaphore(self.image_available, None);
            self.context
                .device()
                .destroy_command_pool(self.command_pool, None);
        }
        destroy_views(self.context, &self.views);
        // SAFETY: created by this device.
        unsafe {
            self.loader.destroy_swapchain(self.handle, None);
            self.surface_loader.destroy_surface(self.surface, None);
        }
    }
}

fn create_swapchain(
    context: &VulkanContext,
    surface_loader: &ash::khr::surface::Instance,
    loader: &ash::khr::swapchain::Device,
    surface: vk::SurfaceKHR,
    old_swapchain: vk::SwapchainKHR,
    width: u32,
    height: u32,
) -> Result<(vk::SwapchainKHR, Vec<vk::Image>, vk::Format, vk::Extent2D), VulkanError> {
    // SAFETY: the physical device and surface are valid.
    let capabilities = unsafe {
        surface_loader.get_physical_device_surface_capabilities(context.physical_device(), surface)
    }
    .map_err(|error| VulkanError::vk("query surface capabilities", error))?;
    // SAFETY: same as above.
    let formats = unsafe {
        surface_loader.get_physical_device_surface_formats(context.physical_device(), surface)
    }
    .map_err(|error| VulkanError::vk("query surface formats", error))?;
    // SAFETY: same as above.
    let modes = unsafe {
        surface_loader.get_physical_device_surface_present_modes(context.physical_device(), surface)
    }
    .map_err(|error| VulkanError::vk("query present modes", error))?;

    let format = choose_format(&formats).ok_or(VulkanError::NoSurfaceFormat)?;
    if !modes.contains(&vk::PresentModeKHR::FIFO) {
        return Err(VulkanError::NoPresentMode);
    }

    let requested = vk::Extent2D { width, height };
    let extent = vk::Extent2D {
        width: requested.width.clamp(
            capabilities.min_image_extent.width,
            capabilities.max_image_extent.width,
        ),
        height: requested.height.clamp(
            capabilities.min_image_extent.height,
            capabilities.max_image_extent.height,
        ),
    };
    if extent.width == 0 || extent.height == 0 {
        return Err(VulkanError::InvalidExtent {
            width: extent.width,
            height: extent.height,
        });
    }

    let mut image_count = capabilities.min_image_count.saturating_add(1);
    if capabilities.max_image_count > 0 {
        image_count = image_count.min(capabilities.max_image_count);
    }
    let composite_alpha = [
        vk::CompositeAlphaFlagsKHR::OPAQUE,
        vk::CompositeAlphaFlagsKHR::INHERIT,
        vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
        vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
    ]
    .into_iter()
    .find(|flag| capabilities.supported_composite_alpha.contains(*flag))
    .ok_or(VulkanError::NoSurfaceFormat)?;

    let info = vk::SwapchainCreateInfoKHR::default()
        .surface(surface)
        .min_image_count(image_count)
        .image_format(format.format)
        .image_color_space(format.color_space)
        .image_extent(extent)
        .image_array_layers(1)
        .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST)
        .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
        .pre_transform(capabilities.current_transform)
        .composite_alpha(composite_alpha)
        .present_mode(vk::PresentModeKHR::FIFO)
        .clipped(true)
        .old_swapchain(old_swapchain);

    // SAFETY: all descriptions reference live values.
    let handle = unsafe { loader.create_swapchain(&info, None) }.map_err(VulkanError::Swapchain)?;
    // SAFETY: `handle` is valid.
    let images = match unsafe { loader.get_swapchain_images(handle) } {
        Ok(images) => images,
        Err(error) => {
            // SAFETY: created by this device.
            unsafe { loader.destroy_swapchain(handle, None) };
            return Err(VulkanError::vk("get swapchain images", error));
        }
    };
    Ok((handle, images, format.format, extent))
}

fn choose_format(formats: &[vk::SurfaceFormatKHR]) -> Option<vk::SurfaceFormatKHR> {
    const PREFERRED: [vk::Format; 4] = [
        vk::Format::B8G8R8A8_UNORM,
        vk::Format::B8G8R8A8_SRGB,
        vk::Format::R8G8B8A8_UNORM,
        vk::Format::R8G8B8A8_SRGB,
    ];
    if formats.len() == 1 && formats[0].format == vk::Format::UNDEFINED {
        return Some(vk::SurfaceFormatKHR {
            format: vk::Format::B8G8R8A8_UNORM,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        });
    }
    PREFERRED.iter().find_map(|format| {
        formats
            .iter()
            .copied()
            .find(|candidate| candidate.format == *format)
    })
}

fn create_views(
    context: &VulkanContext,
    images: &[vk::Image],
    format: vk::Format,
) -> Result<Vec<vk::ImageView>, VulkanError> {
    let mut views = Vec::with_capacity(images.len());
    for image in images {
        let info = vk::ImageViewCreateInfo::default()
            .image(*image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        // SAFETY: the image belongs to this device and matches the format.
        match unsafe { context.device().create_image_view(&info, None) } {
            Ok(view) => views.push(view),
            Err(error) => {
                destroy_views(context, &views);
                return Err(VulkanError::vk("create swapchain image view", error));
            }
        }
    }
    Ok(views)
}

fn destroy_views(context: &VulkanContext, views: &[vk::ImageView]) {
    for view in views {
        // SAFETY: views were created by this device.
        unsafe { context.device().destroy_image_view(*view, None) };
    }
}

fn create_command_pool(context: &VulkanContext) -> Result<vk::CommandPool, VulkanError> {
    let info = vk::CommandPoolCreateInfo::default()
        .queue_family_index(context.queue_family_index())
        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
    // SAFETY: the queue family belongs to this device.
    unsafe { context.device().create_command_pool(&info, None) }.map_err(VulkanError::CommandPool)
}

fn allocate_command_buffer(
    context: &VulkanContext,
    pool: vk::CommandPool,
) -> Result<vk::CommandBuffer, VulkanError> {
    let info = vk::CommandBufferAllocateInfo::default()
        .command_pool(pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    // SAFETY: the pool is valid.
    let buffers = unsafe { context.device().allocate_command_buffers(&info) }
        .map_err(|error| VulkanError::vk("allocate swapchain command buffer", error))?;
    buffers.into_iter().next().ok_or_else(|| {
        VulkanError::vk(
            "allocate swapchain command buffer",
            vk::Result::ERROR_UNKNOWN,
        )
    })
}

fn destroy_setup(
    context: &VulkanContext,
    command_pool: vk::CommandPool,
    views: &[vk::ImageView],
    loader: &ash::khr::swapchain::Device,
    swapchain: vk::SwapchainKHR,
) {
    // SAFETY: all handles were created by this device.
    unsafe {
        context.device().destroy_command_pool(command_pool, None);
        loader.destroy_swapchain(swapchain, None);
    }
    destroy_views(context, views);
}
