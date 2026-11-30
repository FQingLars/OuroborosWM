//! Offscreen Vulkan target: renders vertices with the shared pipeline and reads
//! pixels back for tests and headless inspection.
//!
//! The target is deliberately small and synchronous. It is not a swapchain and
//! it does not own policy: callers pass a display list slice, exactly like a
//! backend would.

use std::fmt;

use ash::vk;

use crate::gpu::{HostBuffer, bytes_per_pixel, find_memory_type, validate_extent};
use crate::vulkan::{GraphicsPipeline, VulkanContext, VulkanError};
use crate::{Color, Vertex};

/// One pipeline draw in a [`OffscreenTarget::render_batches`] frame.
///
/// A batch without `indices` is drawn with `vkCmdDraw`; a batch with indices is
/// drawn with `vkCmdDrawIndexed`. Consecutive commands that share the pipeline
/// and descriptor state are appended here, which promotes an existing
/// non-indexed vertex list to explicit indices.
pub(crate) struct DrawBatch<'a> {
    pub(crate) pipeline: crate::vulkan::PipelineBinding<'a>,
    pub(crate) descriptor_set: Option<vk::DescriptorSet>,
    pub(crate) vertices: Vec<Vertex>,
    pub(crate) indices: Option<Vec<u32>>,
    /// Per-object shader parameters appended after the frame clock.
    pub(crate) params: [f32; 8],
    /// Frame clock plus per-object parameters. The first 16 bytes are shared
    /// by every batch; the remaining 32 bytes are eight shader parameters.
    pub(crate) push_constants: Option<[u8; 48]>,
}

impl DrawBatch<'_> {
    /// Number of vertices or indices handed to the draw call.
    pub(crate) fn draw_count(&self) -> usize {
        self.indices.as_ref().map_or(self.vertices.len(), Vec::len)
    }

    /// Appends geometry to this batch, rewriting custom indices to point at the
    /// merged vertex list. Fails before mutating on overflow.
    pub(crate) fn append(
        &mut self,
        vertices: Vec<Vertex>,
        indices: Option<&[u32]>,
    ) -> Result<(), VulkanError> {
        let base =
            u32::try_from(self.vertices.len()).map_err(|_| VulkanError::VertexCountOverflow)?;
        let added = u32::try_from(vertices.len()).map_err(|_| VulkanError::VertexCountOverflow)?;
        let end = base
            .checked_add(added)
            .ok_or(VulkanError::VertexCountOverflow)?;

        let merged = match (self.indices.take(), indices) {
            (None, None) => None,
            (None, Some(indices)) => {
                // Promote the existing implicit-index vertices before adding
                // the indexed geometry.
                let mut merged: Vec<u32> = (0..base).collect();
                merged.extend(offset_indices(indices, base)?);
                Some(merged)
            }
            (Some(mut existing), None) => {
                existing.extend(base..end);
                Some(existing)
            }
            (Some(mut existing), Some(indices)) => {
                existing.extend(offset_indices(indices, base)?);
                Some(existing)
            }
        };

        self.vertices.extend(vertices);
        self.indices = merged;
        Ok(())
    }
}

/// Renders `batches` into an existing color image and leaves it in
/// `SHADER_READ_ONLY_OPTIMAL` for a later composite pass.
///
/// Used by the low-resolution material path; the image and view are owned by
/// the texture pool, so this helper only records/submits one transient frame.
pub(crate) fn render_batches_to_image(
    context: &VulkanContext,
    image: vk::Image,
    view: vk::ImageView,
    extent: vk::Extent2D,
    batches: &[DrawBatch<'_>],
) -> Result<(), VulkanError> {
    let device = context.device();
    let pool_info = vk::CommandPoolCreateInfo::default()
        .queue_family_index(context.queue_family_index())
        .flags(vk::CommandPoolCreateFlags::TRANSIENT);
    // SAFETY: queue family index comes from this device.
    let pool = unsafe { device.create_command_pool(&pool_info, None) }
        .map_err(|error| VulkanError::vk("create low-res command pool", error))?;
    let allocate_info = vk::CommandBufferAllocateInfo::default()
        .command_pool(pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    // SAFETY: the pool was created with this queue family.
    let command_buffer = match unsafe { device.allocate_command_buffers(&allocate_info) } {
        Ok(buffers) => buffers[0],
        Err(error) => {
            // SAFETY: the pool belongs to this device.
            unsafe { device.destroy_command_pool(pool, None) };
            return Err(VulkanError::vk("allocate low-res command buffer", error));
        }
    };
    let fence = match unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) } {
        Ok(fence) => fence,
        Err(error) => {
            // SAFETY: the pool belongs to this device.
            unsafe { device.destroy_command_pool(pool, None) };
            return Err(VulkanError::vk("create low-res fence", error));
        }
    };

    let result = (|| -> Result<(), VulkanError> {
        // SAFETY: the command buffer is allocated and idle.
        unsafe {
            device
                .begin_command_buffer(
                    command_buffer,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|error| VulkanError::vk("begin low-res frame", error))?;
        }
        let recorded = crate::pass::record_scene(
            context,
            command_buffer,
            image,
            view,
            extent,
            batches,
            Color::TRANSPARENT,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        )?;
        // SAFETY: all handles are valid for this command buffer.
        unsafe {
            device
                .end_command_buffer(command_buffer)
                .map_err(|error| VulkanError::vk("end low-res frame", error))?;
            let submit =
                vk::SubmitInfo::default().command_buffers(std::slice::from_ref(&command_buffer));
            device
                .queue_submit(context.queue(), std::slice::from_ref(&submit), fence)
                .map_err(|error| VulkanError::vk("submit low-res frame", error))?;
            device
                .wait_for_fences(std::slice::from_ref(&fence), true, u64::MAX)
                .map_err(|error| VulkanError::vk("wait for low-res frame", error))?;
        }
        drop(recorded);
        Ok(())
    })();

    // SAFETY: the fence has been waited on (or was never submitted), and the
    // command pool is no longer in use.
    unsafe {
        device.destroy_fence(fence, None);
        device.destroy_command_pool(pool, None);
    }
    result
}

fn offset_indices(indices: &[u32], base: u32) -> Result<Vec<u32>, VulkanError> {
    indices
        .iter()
        .map(|index| {
            index
                .checked_add(base)
                .ok_or(VulkanError::IndexCountOverflow)
        })
        .collect()
}

/// An RGBA8-like image that can be rendered into and read back.
pub struct OffscreenTarget<'a> {
    context: &'a VulkanContext,
    width: u32,
    height: u32,
    format: vk::Format,
    bytes_per_pixel: u32,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    command_pool: vk::CommandPool,
    command_buffer: vk::CommandBuffer,
    fence: vk::Fence,
}

impl fmt::Debug for OffscreenTarget<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OffscreenTarget")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

/// Pixels read back from [`OffscreenTarget::render`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedFrame {
    width: u32,
    height: u32,
    format: vk::Format,
    pixels: Vec<u8>,
}

impl RenderedFrame {
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub const fn format(&self) -> vk::Format {
        self.format
    }

    /// Raw bytes in the target's native format, top-to-bottom rows.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Returns an RGBA pixel converted from the native format, or `None` when
    /// the coordinates are outside the image.
    #[must_use]
    pub fn pixel_rgba(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let offset = usize::try_from((y * self.width + x) * 4).ok()?;
        let pixel = self.pixels.get(offset..offset + 4)?;
        let rgba = match self.format {
            vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => {
                [pixel[2], pixel[1], pixel[0], pixel[3]]
            }
            _ => [pixel[0], pixel[1], pixel[2], pixel[3]],
        };
        Some(rgba)
    }
}

impl<'a> OffscreenTarget<'a> {
    pub fn new(
        context: &'a VulkanContext,
        width: u32,
        height: u32,
        format: vk::Format,
    ) -> Result<Self, VulkanError> {
        validate_extent(width, height)?;
        let bytes_per_pixel = bytes_per_pixel(format)?;
        let device = context.device();

        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(
                vk::ImageUsageFlags::COLOR_ATTACHMENT
                    | vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::TRANSFER_DST,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);

        // SAFETY: the create info is fully initialized and device is valid.
        let image = unsafe { device.create_image(&image_info, None) }
            .map_err(|error| VulkanError::vk("create offscreen image", error))?;
        // SAFETY: `image` was created by `device`.
        let requirements = unsafe { device.get_image_memory_requirements(image) };
        let memory_type =
            match find_memory_type(context, requirements, vk::MemoryPropertyFlags::DEVICE_LOCAL) {
                Ok(index) => index,
                Err(error) => {
                    // SAFETY: `image` was created by `device`.
                    unsafe { device.destroy_image(image, None) };
                    return Err(error);
                }
            };
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type);
        // SAFETY: allocation info is valid for this device.
        let memory = match unsafe { device.allocate_memory(&allocate_info, None) } {
            Ok(memory) => memory,
            Err(error) => {
                // SAFETY: `image` was created by `device`.
                unsafe { device.destroy_image(image, None) };
                return Err(VulkanError::vk("allocate offscreen image memory", error));
            }
        };
        // SAFETY: memory satisfies the image requirements.
        if let Err(error) = unsafe { device.bind_image_memory(image, memory, 0) } {
            // SAFETY: objects are owned by this device.
            unsafe {
                device.free_memory(memory, None);
                device.destroy_image(image, None);
            }
            return Err(VulkanError::vk("bind offscreen image memory", error));
        }

        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        // SAFETY: `image` is a valid 2D color image.
        let view = match unsafe { device.create_image_view(&view_info, None) } {
            Ok(view) => view,
            Err(error) => {
                // SAFETY: objects are owned by this device.
                unsafe {
                    device.free_memory(memory, None);
                    device.destroy_image(image, None);
                }
                return Err(VulkanError::vk("create offscreen image view", error));
            }
        };

        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(context.queue_family_index())
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: queue family index comes from the device.
        let command_pool = match unsafe { device.create_command_pool(&pool_info, None) } {
            Ok(pool) => pool,
            Err(error) => {
                // SAFETY: objects are owned by this device.
                unsafe {
                    device.destroy_image_view(view, None);
                    device.free_memory(memory, None);
                    device.destroy_image(image, None);
                }
                return Err(VulkanError::vk("create offscreen command pool", error));
            }
        };
        let allocate_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(command_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: the pool was created with this queue family.
        let command_buffer = match unsafe { device.allocate_command_buffers(&allocate_info) } {
            Ok(buffers) => buffers[0],
            Err(error) => {
                // SAFETY: objects are owned by this device.
                unsafe {
                    device.destroy_command_pool(command_pool, None);
                    device.destroy_image_view(view, None);
                    device.free_memory(memory, None);
                    device.destroy_image(image, None);
                }
                return Err(VulkanError::vk("allocate offscreen command buffer", error));
            }
        };
        let fence_info = vk::FenceCreateInfo::default();
        // SAFETY: fence info is valid.
        let fence = match unsafe { device.create_fence(&fence_info, None) } {
            Ok(fence) => fence,
            Err(error) => {
                // SAFETY: objects are owned by this device.
                unsafe {
                    device.destroy_command_pool(command_pool, None);
                    device.destroy_image_view(view, None);
                    device.free_memory(memory, None);
                    device.destroy_image(image, None);
                }
                return Err(VulkanError::vk("create offscreen fence", error));
            }
        };

        Ok(Self {
            context,
            width,
            height,
            format,
            bytes_per_pixel,
            image,
            memory,
            view,
            command_pool,
            command_buffer,
            fence,
        })
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub const fn format(&self) -> vk::Format {
        self.format
    }

    /// Clears the target and draws `vertices` with `pipeline`, then reads the
    /// pixels back. An empty vertex list is a valid clear-only frame.
    pub fn render(
        &self,
        pipeline: &GraphicsPipeline<'_>,
        clear: Color,
        vertices: &[Vertex],
    ) -> Result<RenderedFrame, VulkanError> {
        let batch = DrawBatch {
            pipeline: pipeline.binding(),
            descriptor_set: None,
            vertices: vertices.to_vec(),
            indices: None,
            params: [0.0; 8],
            push_constants: None,
        };
        self.render_batches(clear, &[batch])
    }

    /// Same as [`OffscreenTarget::render`], but binds a descriptor set after
    /// the pipeline. Used by textured materials.
    pub(crate) fn render_with_descriptor_set(
        &self,
        pipeline: &GraphicsPipeline<'_>,
        descriptor_set: vk::DescriptorSet,
        clear: Color,
        vertices: &[Vertex],
    ) -> Result<RenderedFrame, VulkanError> {
        let batch = DrawBatch {
            pipeline: pipeline.binding(),
            descriptor_set: Some(descriptor_set),
            vertices: vertices.to_vec(),
            indices: None,
            params: [0.0; 8],
            push_constants: None,
        };
        self.render_batches(clear, &[batch])
    }

    /// Clears once, then draws every batch in order into the same image. This
    /// is how solid and textured pipelines share one frame without clearing
    /// each other.
    pub(crate) fn render_batches(
        &self,
        clear: Color,
        batches: &[DrawBatch<'_>],
    ) -> Result<RenderedFrame, VulkanError> {
        for batch in batches {
            if !std::ptr::eq(self.context, batch.pipeline.context) {
                return Err(VulkanError::ContextMismatch);
            }
            if batch.pipeline.format != self.format {
                return Err(VulkanError::FormatMismatch {
                    pipeline: batch.pipeline.format,
                    target: self.format,
                });
            }
            u32::try_from(batch.vertices.len()).map_err(|_| VulkanError::VertexCountOverflow)?;
            u32::try_from(batch.draw_count()).map_err(|_| VulkanError::IndexCountOverflow)?;
            if let Some(indices) = &batch.indices {
                for &index in indices {
                    let in_bounds =
                        usize::try_from(index).is_ok_and(|index| index < batch.vertices.len());
                    if !in_bounds {
                        return Err(VulkanError::IndexOutOfBounds {
                            index,
                            vertex_count: batch.vertices.len(),
                        });
                    }
                }
            }
        }

        let device = self.context.device();
        let extent = vk::Extent3D {
            width: self.width,
            height: self.height,
            depth: 1,
        };

        let readback_size = u64::from(self.width)
            .checked_mul(u64::from(self.height))
            .and_then(|pixels| pixels.checked_mul(u64::from(self.bytes_per_pixel)))
            .ok_or(VulkanError::FrameTooLarge)?;
        let readback = HostBuffer::new(
            self.context,
            readback_size,
            vk::BufferUsageFlags::TRANSFER_DST,
        )?;

        // SAFETY: the command buffer was allocated from this pool and is not
        // pending after the previous frame's fence wait.
        unsafe {
            device
                .reset_command_buffer(self.command_buffer, vk::CommandBufferResetFlags::empty())
                .map_err(|error| VulkanError::vk("reset offscreen command buffer", error))?;
            device
                .reset_fences(std::slice::from_ref(&self.fence))
                .map_err(|error| VulkanError::vk("reset offscreen fence", error))?;
            device
                .begin_command_buffer(
                    self.command_buffer,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|error| VulkanError::vk("begin offscreen command buffer", error))?;
        }

        let recorded = crate::pass::record_scene(
            self.context,
            self.command_buffer,
            self.image,
            self.view,
            vk::Extent2D {
                width: self.width,
                height: self.height,
            },
            batches,
            clear,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        )?;

        // SAFETY: all handles are valid for this command buffer.
        unsafe {
            let region = vk::BufferImageCopy {
                buffer_offset: 0,
                buffer_row_length: 0,
                buffer_image_height: 0,
                image_subresource: vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                },
                image_offset: vk::Offset3D { x: 0, y: 0, z: 0 },
                image_extent: extent,
            };
            device.cmd_copy_image_to_buffer(
                self.command_buffer,
                self.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                readback.buffer,
                &[region],
            );

            device
                .end_command_buffer(self.command_buffer)
                .map_err(|error| VulkanError::vk("end offscreen command buffer", error))?;

            let submit = vk::SubmitInfo::default()
                .command_buffers(std::slice::from_ref(&self.command_buffer));
            device
                .queue_submit(
                    self.context.queue(),
                    std::slice::from_ref(&submit),
                    self.fence,
                )
                .map_err(|error| VulkanError::vk("submit offscreen frame", error))?;
            device
                .wait_for_fences(std::slice::from_ref(&self.fence), true, u64::MAX)
                .map_err(|error| VulkanError::vk("wait for offscreen frame", error))?;
        }

        drop(recorded);

        let pixels = readback.read()?;
        Ok(RenderedFrame {
            width: self.width,
            height: self.height,
            format: self.format,
            pixels,
        })
    }
}

impl Drop for OffscreenTarget<'_> {
    fn drop(&mut self) {
        // SAFETY: all objects were created by `context` and no submission is
        // pending after `render` returns.
        unsafe {
            self.context
                .device()
                .destroy_command_pool(self.command_pool, None);
            self.context.device().destroy_fence(self.fence, None);
            self.context.device().destroy_image_view(self.view, None);
            self.context.device().free_memory(self.memory, None);
            self.context.device().destroy_image(self.image, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::OffscreenTarget;
    use crate::gpu::{bytes_per_pixel, validate_extent};
    use crate::vulkan::{VulkanContext, VulkanError};
    use crate::{Color, Material, MaterialId, SpirvModule, Vertex};
    use ash::vk;

    const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;

    fn material() -> Material {
        let vertex =
            SpirvModule::from_bytes(include_bytes!("../tests/shaders/basic.vert.spv")).unwrap();
        let fragment =
            SpirvModule::from_bytes(include_bytes!("../tests/shaders/basic.frag.spv")).unwrap();
        Material::from_stages(MaterialId::from_raw(0), vertex, fragment, "main", "main").unwrap()
    }

    fn context() -> Option<VulkanContext> {
        match VulkanContext::new() {
            Ok(context) => Some(context),
            Err(error) => {
                eprintln!("skipping offscreen Vulkan test: {error}");
                None
            }
        }
    }

    fn quad(color: [f32; 4], left: f32, right: f32, bottom: f32, top: f32) -> Vec<Vertex> {
        let corners = [
            ([left, bottom], [0.0, 0.0]),
            ([right, bottom], [1.0, 0.0]),
            ([right, top], [1.0, 1.0]),
            ([left, bottom], [0.0, 0.0]),
            ([right, top], [1.0, 1.0]),
            ([left, top], [0.0, 1.0]),
        ];
        corners
            .into_iter()
            .map(|(position, uv)| Vertex {
                position,
                uv,
                color,
            })
            .collect()
    }

    fn fullscreen(color: [f32; 4]) -> Vec<Vertex> {
        quad(color, -1.0, 1.0, -1.0, 1.0)
    }

    fn assert_rgba(actual: [u8; 4], expected: [u8; 4], tolerance: u8) {
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert!(
                actual.abs_diff(expected) <= tolerance,
                "expected {expected}, got {actual} (tolerance {tolerance})"
            );
        }
    }

    #[test]
    fn validates_extent_and_formats_without_a_device() {
        assert!(matches!(
            validate_extent(0, 10),
            Err(VulkanError::InvalidExtent {
                width: 0,
                height: 10
            })
        ));
        assert!(matches!(
            validate_extent(10, 0),
            Err(VulkanError::InvalidExtent {
                width: 10,
                height: 0
            })
        ));
        assert!(validate_extent(1, 1).is_ok());
        assert_eq!(bytes_per_pixel(FORMAT).unwrap(), 4);
        assert_eq!(bytes_per_pixel(vk::Format::R8G8B8A8_SRGB).unwrap(), 4);
        assert!(matches!(
            bytes_per_pixel(vk::Format::R16G16B16A16_SFLOAT),
            Err(VulkanError::UnsupportedFormat(
                vk::Format::R16G16B16A16_SFLOAT
            ))
        ));
    }

    #[test]
    fn clears_without_geometry() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 32, 16, FORMAT).unwrap();
        let pipeline = context.create_pipeline(&material(), FORMAT).unwrap();
        let clear = Color::from_rgba8(10, 20, 30, 255);
        let frame = target.render(&pipeline, clear, &[]).unwrap();
        assert_eq!(frame.width(), 32);
        assert_eq!(frame.height(), 16);
        assert_eq!(frame.format(), FORMAT);
        assert_eq!(frame.pixels().len(), 32 * 16 * 4);
        assert_eq!(frame.pixel_rgba(0, 0), Some([10, 20, 30, 255]));
        assert_eq!(frame.pixel_rgba(31, 15), Some([10, 20, 30, 255]));
        assert_eq!(frame.pixel_rgba(32, 0), None);
        assert_eq!(frame.pixel_rgba(0, 16), None);
    }

    #[test]
    fn draws_fullscreen_quad_and_converts_bgra() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let pipeline = context.create_pipeline(&material(), FORMAT).unwrap();
        let frame = target
            .render(&pipeline, Color::WHITE, &fullscreen([1.0, 0.0, 0.0, 1.0]))
            .unwrap();
        assert_rgba(frame.pixel_rgba(4, 4).unwrap(), [255, 0, 0, 255], 1);
        // BGRA storage must still be exposed as RGBA.
        assert_eq!(frame.pixels()[0..4], [0, 0, 255, 255]);
    }

    #[test]
    fn draws_partial_quad() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 16, 16, FORMAT).unwrap();
        let pipeline = context.create_pipeline(&material(), FORMAT).unwrap();
        let clear = Color::from_rgba8(0, 0, 255, 255);
        let frame = target
            .render(
                &pipeline,
                clear,
                &quad([0.0, 1.0, 0.0, 1.0], -1.0, 0.0, -1.0, 1.0),
            )
            .unwrap();
        assert_rgba(frame.pixel_rgba(2, 8).unwrap(), [0, 255, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(13, 8).unwrap(), [0, 0, 255, 255], 1);
    }

    #[test]
    fn blends_alpha_over_clear_color() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, vk::Format::R8G8B8A8_UNORM).unwrap();
        let pipeline = context
            .create_pipeline(&material(), vk::Format::R8G8B8A8_UNORM)
            .unwrap();
        let clear = Color::from_rgba8(0, 0, 255, 255);
        let frame = target
            .render(&pipeline, clear, &fullscreen([1.0, 0.0, 0.0, 0.5]))
            .unwrap();
        assert_rgba(frame.pixel_rgba(4, 4).unwrap(), [128, 0, 128, 128], 2);
    }

    #[test]
    fn reuses_the_target_for_multiple_frames() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let pipeline = context.create_pipeline(&material(), FORMAT).unwrap();
        let red = target
            .render(&pipeline, Color::WHITE, &fullscreen([1.0, 0.0, 0.0, 1.0]))
            .unwrap();
        assert_rgba(red.pixel_rgba(4, 4).unwrap(), [255, 0, 0, 255], 1);

        let clear = Color::from_rgba8(1, 2, 3, 255);
        let cleared = target.render(&pipeline, clear, &[]).unwrap();
        assert_eq!(cleared.pixel_rgba(4, 4), Some([1, 2, 3, 255]));
    }

    #[test]
    fn rejects_pipeline_format_mismatch() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let pipeline = context
            .create_pipeline(&material(), vk::Format::R8G8B8A8_UNORM)
            .unwrap();
        assert!(matches!(
            target.render(&pipeline, Color::WHITE, &[]),
            Err(VulkanError::FormatMismatch {
                pipeline: vk::Format::R8G8B8A8_UNORM,
                target: FORMAT
            })
        ));
    }

    #[test]
    fn partial_render_preserves_pixels_outside_the_damage_region() {
        let Some(context) = context() else {
            return;
        };
        let target = OffscreenTarget::new(&context, 32, 32, FORMAT).unwrap();
        let pipeline = context.create_pipeline(&material(), FORMAT).unwrap();
        let first = target
            .render(&pipeline, Color::BLACK, &fullscreen([1.0, 0.0, 0.0, 1.0]))
            .unwrap();
        assert_rgba(first.pixel_rgba(4, 4).unwrap(), [255, 0, 0, 255], 1);

        let batch = crate::offscreen::DrawBatch {
            pipeline: pipeline.binding(),
            descriptor_set: None,
            // NDC (-0.5..=0, -0.5..=0) maps to the pixel rect (8,8)-(16,16).
            vertices: quad([0.0, 0.0, 1.0, 1.0], -0.5, 0.0, -0.5, 0.0),
            indices: None,
            params: [0.0; 8],
            push_constants: None,
        };
        let extent = vk::Extent3D {
            width: 32,
            height: 32,
            depth: 1,
        };
        let readback =
            crate::gpu::HostBuffer::new(&context, 32 * 32 * 4, vk::BufferUsageFlags::TRANSFER_DST)
                .unwrap();
        let device = context.device();
        unsafe {
            device
                .reset_command_buffer(target.command_buffer, vk::CommandBufferResetFlags::empty())
                .unwrap();
            device
                .reset_fences(std::slice::from_ref(&target.fence))
                .unwrap();
            device
                .begin_command_buffer(
                    target.command_buffer,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .unwrap();
        }
        let recorded = crate::pass::record_scene_partial(
            &context,
            target.command_buffer,
            target.image,
            target.view,
            vk::Extent2D {
                width: 32,
                height: 32,
            },
            &[batch],
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::Rect2D {
                offset: vk::Offset2D { x: 8, y: 8 },
                extent: vk::Extent2D {
                    width: 8,
                    height: 8,
                },
            },
        )
        .unwrap();
        let region = vk::BufferImageCopy {
            buffer_offset: 0,
            buffer_row_length: 0,
            buffer_image_height: 0,
            image_subresource: vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            },
            image_offset: vk::Offset3D { x: 0, y: 0, z: 0 },
            image_extent: extent,
        };
        unsafe {
            device.cmd_copy_image_to_buffer(
                target.command_buffer,
                target.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                readback.buffer,
                &[region],
            );
            device.end_command_buffer(target.command_buffer).unwrap();
            let submit = vk::SubmitInfo::default()
                .command_buffers(std::slice::from_ref(&target.command_buffer));
            device
                .queue_submit(context.queue(), std::slice::from_ref(&submit), target.fence)
                .unwrap();
            device
                .wait_for_fences(std::slice::from_ref(&target.fence), true, u64::MAX)
                .unwrap();
        }
        drop(recorded);
        let pixels = readback.read().unwrap();
        let frame = crate::RenderedFrame {
            width: 32,
            height: 32,
            format: FORMAT,
            pixels,
        };
        assert_rgba(frame.pixel_rgba(4, 4).unwrap(), [255, 0, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(10, 10).unwrap(), [0, 0, 255, 255], 1);
    }

    #[test]
    fn rejects_zero_extent_and_unsupported_format() {
        let Some(context) = context() else {
            return;
        };
        assert!(matches!(
            OffscreenTarget::new(&context, 0, 16, FORMAT),
            Err(VulkanError::InvalidExtent {
                width: 0,
                height: 16
            })
        ));
        assert!(matches!(
            OffscreenTarget::new(&context, 16, 0, FORMAT),
            Err(VulkanError::InvalidExtent {
                width: 16,
                height: 0
            })
        ));
        assert!(matches!(
            OffscreenTarget::new(&context, 16, 16, vk::Format::R16G16B16A16_SFLOAT),
            Err(VulkanError::UnsupportedFormat(_))
        ));
    }
}
