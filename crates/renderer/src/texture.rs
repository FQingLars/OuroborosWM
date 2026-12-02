//! Textured rendering through the same single Vulkan pipeline.
//!
//! Textures are uploaded synchronously into device-local images. The renderer
//! owns the descriptor pool and pipeline; callers only see opaque [`TextureId`]s.
//! No runtime shader compilation happens here.

use std::collections::HashMap;
use std::fmt;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};

use ash::vk;

use crate::gpu::{
    HostBuffer, bytes_per_pixel, find_memory_type, find_memory_type_masked, validate_extent,
};
use crate::vulkan::{GraphicsPipeline, VulkanContext, VulkanError};
use crate::{Color, Material, MaterialId, OffscreenTarget, RenderedFrame, SpirvModule, Vertex};

const INITIAL_TEXTURE_CAPACITY: u32 = 64;
const MAX_TEXTURE_CAPACITY: u32 = 16_384;

/// Opaque handle to a GPU texture owned by a [`TextureRenderer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TextureId(u64);

impl TextureId {
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for TextureId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TextureId({})", self.0)
    }
}

/// One plane of a client dma-buf. The file descriptor is duplicated by the
/// compositor, so the caller may release the `wl_buffer` once the import has
/// copied the contents.
#[derive(Debug)]
pub struct DmabufPlane {
    pub fd: OwnedFd,
    pub offset: u32,
    pub stride: u32,
}

/// A client dma-buf ready for Vulkan external-memory import.
#[derive(Debug)]
pub struct DmabufImage {
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    pub modifier: u64,
    /// XRGB buffers have no meaningful alpha byte; the imported view forces
    /// alpha to one so the client surface is not blended away.
    pub opaque: bool,
    pub planes: Vec<DmabufPlane>,
}

/// Structural validation for a dma-buf before any Vulkan object is created.
///
/// The renderer deliberately accepts one plane only: every format advertised
/// by `zwp_linux_dmabuf_v1` in this compositor is linear ARGB/XRGB. Keeping
/// the check here makes import failures cheap and testable without a GPU.
fn validate_dmabuf_image(image: &DmabufImage) -> Result<(), VulkanError> {
    validate_extent(image.width, image.height)?;
    if image.format != vk::Format::B8G8R8A8_UNORM {
        return Err(VulkanError::InvalidDmabuf(format!(
            "unsupported format {:?}",
            image.format
        )));
    }
    if image.planes.len() != 1 {
        return Err(VulkanError::InvalidDmabuf(format!(
            "expected one plane, got {}",
            image.planes.len()
        )));
    }
    let stride = image.planes[0].stride;
    let row_bytes = image
        .width
        .checked_mul(4)
        .ok_or_else(|| VulkanError::InvalidDmabuf("width overflows a row".to_owned()))?;
    if stride < row_bytes {
        return Err(VulkanError::InvalidDmabuf(format!(
            "stride {stride} is shorter than row {row_bytes}"
        )));
    }
    Ok(())
}

/// Handles for rendering into a texture owned by [`TextureRenderer`].
///
/// The target must not outlive the renderer; it is only valid until the next
/// texture removal or pool rebuild, so it is meant to be used immediately.
pub(crate) struct RenderTarget {
    pub(crate) image: vk::Image,
    pub(crate) view: vk::ImageView,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: vk::Format,
}

impl fmt::Debug for RenderTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenderTarget")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

/// Owns the textured pipeline, its descriptor pool and uploaded textures.
pub struct TextureRenderer<'a> {
    // Field order matters for Drop: textures free their descriptor sets before
    // the pool, and the pipeline is destroyed before its set layout.
    textures: HashMap<TextureId, GpuTexture<'a>>,
    sampler: vk::Sampler,
    /// Smooth filtering for downscaled/upscaled render targets. Text and
    /// client surfaces keep the pixel-exact NEAREST sampler above.
    linear_sampler: vk::Sampler,
    descriptor_pool: vk::DescriptorPool,
    pool_capacity: u32,
    pipeline: GraphicsPipeline<'a>,
    set_layout: vk::DescriptorSetLayout,
    context: &'a VulkanContext,
    next_id: u64,
}

impl fmt::Debug for TextureRenderer<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextureRenderer")
            .field("textures", &self.textures.len())
            .finish_non_exhaustive()
    }
}

impl<'a> TextureRenderer<'a> {
    pub fn new(context: &'a VulkanContext, format: vk::Format) -> Result<Self, VulkanError> {
        let device = context.device();
        let binding = vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT);
        let layout_info =
            vk::DescriptorSetLayoutCreateInfo::default().bindings(std::slice::from_ref(&binding));
        // SAFETY: layout info is valid.
        let set_layout = unsafe { device.create_descriptor_set_layout(&layout_info, None) }
            .map_err(|error| VulkanError::vk("create texture descriptor set layout", error))?;

        let vertex = SpirvModule::from_bytes(include_bytes!("../tests/shaders/textured.vert.spv"))?;
        let fragment =
            SpirvModule::from_bytes(include_bytes!("../tests/shaders/textured.frag.spv"))?;
        let material =
            Material::from_stages(MaterialId::from_raw(0), vertex, fragment, "main", "main")?;
        let pipeline =
            match context.create_pipeline_with_descriptor_layouts(&material, format, &[set_layout])
            {
                Ok(pipeline) => pipeline,
                Err(error) => {
                    // SAFETY: the layout was created by this device.
                    unsafe { device.destroy_descriptor_set_layout(set_layout, None) };
                    return Err(error);
                }
            };

        // SAFETY: pool info is valid.
        let descriptor_pool = match create_descriptor_pool(context, INITIAL_TEXTURE_CAPACITY) {
            Ok(pool) => pool,
            Err(error) => {
                // SAFETY: objects belong to this device.
                unsafe { device.destroy_descriptor_set_layout(set_layout, None) };
                return Err(error);
            }
        };

        let sampler = match create_sampler(context, vk::Filter::NEAREST) {
            Ok(sampler) => sampler,
            Err(error) => {
                // SAFETY: objects belong to this device.
                unsafe {
                    device.destroy_descriptor_pool(descriptor_pool, None);
                    device.destroy_descriptor_set_layout(set_layout, None);
                }
                return Err(error);
            }
        };
        let linear_sampler = match create_sampler(context, vk::Filter::LINEAR) {
            Ok(sampler) => sampler,
            Err(error) => {
                // SAFETY: objects belong to this device.
                unsafe {
                    device.destroy_sampler(sampler, None);
                    device.destroy_descriptor_pool(descriptor_pool, None);
                    device.destroy_descriptor_set_layout(set_layout, None);
                }
                return Err(error);
            }
        };

        Ok(Self {
            textures: HashMap::new(),
            sampler,
            linear_sampler,
            descriptor_pool,
            pool_capacity: INITIAL_TEXTURE_CAPACITY,
            pipeline,
            set_layout,
            context,
            next_id: 1,
        })
    }

    /// Uploads tightly packed pixels. `format` must be one of the supported
    /// 4-byte RGBA/BGRA formats.
    pub fn upload(
        &mut self,
        width: u32,
        height: u32,
        format: vk::Format,
        data: &[u8],
    ) -> Result<TextureId, VulkanError> {
        validate_extent(width, height)?;
        let bytes_per_pixel = bytes_per_pixel(format)?;
        let expected = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|pixels| pixels.checked_mul(u64::from(bytes_per_pixel)))
            .ok_or(VulkanError::FrameTooLarge)?;
        if u64::try_from(data.len()) != Ok(expected) {
            return Err(VulkanError::BufferSizeMismatch {
                expected,
                actual: data.len(),
            });
        }
        if self.textures.len() >= self.pool_capacity as usize {
            // Per-surface textures (toplevel + every subsurface) plus images and
            // the cursor reach 64 quickly. Grow the descriptor pool instead of
            // turning a window black.
            self.grow_pool()?;
        }
        let id = TextureId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(VulkanError::TextureIdOverflow)?;
        let texture = self.create_texture(width, height, format, data)?;
        self.textures.insert(id, texture);
        Ok(id)
    }

    fn create_texture(
        &self,
        width: u32,
        height: u32,
        format: vk::Format,
        data: &[u8],
    ) -> Result<GpuTexture<'a>, VulkanError> {
        let texture = self.create_texture_resources(
            width,
            height,
            format,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            self.sampler,
            vk::ComponentMapping::default(),
            "create texture",
        )?;
        self.upload_pixels(texture.image, width, height, data)?;
        Ok(texture)
    }

    /// Creates a device-local image that can be used both as a color attachment
    /// and as a sampled source. It has no initial pixel data; the first render
    /// into it clears it from `UNDEFINED`.
    pub(crate) fn create_render_target(
        &mut self,
        width: u32,
        height: u32,
        format: vk::Format,
    ) -> Result<TextureId, VulkanError> {
        validate_extent(width, height)?;
        bytes_per_pixel(format)?;
        if self.textures.len() >= self.pool_capacity as usize {
            self.grow_pool()?;
        }
        let id = TextureId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(VulkanError::TextureIdOverflow)?;
        let texture = self.create_texture_resources(
            width,
            height,
            format,
            vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
            self.linear_sampler,
            vk::ComponentMapping::default(),
            "create render target",
        )?;
        self.textures.insert(id, texture);
        Ok(id)
    }

    /// Imports a dma-buf backed client image and copies it into an owned
    /// device-local texture.
    ///
    /// The foreign image only lives until the copy fence signals, so the
    /// caller may release the `wl_buffer` immediately after this returns. A
    /// missing extension or a driver that rejects the modifier is reported as
    /// an error; the rest of the scene keeps rendering.
    pub fn import_dmabuf(&mut self, image: DmabufImage) -> Result<TextureId, VulkanError> {
        validate_dmabuf_image(&image)?;
        if !self.context.dmabuf_supported() {
            return Err(VulkanError::UnsupportedDmabuf);
        }
        if self.textures.len() >= self.pool_capacity as usize {
            self.grow_pool()?;
        }
        let id = TextureId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(VulkanError::TextureIdOverflow)?;
        let texture = self.import_dmabuf_texture(&image)?;
        self.textures.insert(id, texture);
        Ok(id)
    }

    fn import_dmabuf_texture(&self, image: &DmabufImage) -> Result<GpuTexture<'a>, VulkanError> {
        let device = self.context.device();
        let plane = &image.planes[0];
        let layouts = [vk::SubresourceLayout::default()
            .offset(u64::from(plane.offset))
            .size(0)
            .row_pitch(u64::from(plane.stride))
            .array_pitch(0)
            .depth_pitch(0)];
        let mut external_info = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut modifier_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(image.modifier)
            .plane_layouts(&layouts);
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(image.format)
            .extent(vk::Extent3D {
                width: image.width,
                height: image.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external_info)
            .push_next(&mut modifier_info);
        // SAFETY: the create info and its pNext chain are fully initialized.
        let external_image = match unsafe { device.create_image(&image_info, None) } {
            Ok(image) => image,
            Err(error) => return Err(VulkanError::vk("create dma-buf image", error)),
        };
        // SAFETY: `external_image` was created by this device.
        let requirements = unsafe { device.get_image_memory_requirements(external_image) };
        let fd: OwnedFd = match plane.fd.try_clone() {
            Ok(fd) => fd,
            Err(error) => {
                // SAFETY: `external_image` was created by this device.
                unsafe { device.destroy_image(external_image, None) };
                return Err(VulkanError::InvalidDmabuf(format!(
                    "clone plane fd: {error}"
                )));
            }
        };
        let raw_fd = fd.into_raw_fd();
        let external_fd = ash::khr::external_memory_fd::Device::new(
            self.context.instance(),
            self.context.device(),
        );
        let mut fd_properties = vk::MemoryFdPropertiesKHR::default();
        // SAFETY: `raw_fd` is an open dma-buf file descriptor.
        if let Err(error) = unsafe {
            external_fd.get_memory_fd_properties(
                vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                raw_fd,
                &mut fd_properties,
            )
        } {
            // SAFETY: the allocation never consumed the fd.
            unsafe { drop(OwnedFd::from_raw_fd(raw_fd)) };
            // SAFETY: `external_image` was created by this device.
            unsafe { device.destroy_image(external_image, None) };
            return Err(VulkanError::vk("query dma-buf memory types", error));
        }
        let memory_type = match find_memory_type_masked(
            self.context,
            requirements,
            fd_properties.memory_type_bits,
            vk::MemoryPropertyFlags::empty(),
        ) {
            Ok(index) => index,
            Err(error) => {
                // SAFETY: the allocation never consumed the fd.
                unsafe { drop(OwnedFd::from_raw_fd(raw_fd)) };
                // SAFETY: `external_image` was created by this device.
                unsafe { device.destroy_image(external_image, None) };
                return Err(error);
            }
        };
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(external_image);
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
            .fd(raw_fd);
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type)
            .push_next(&mut dedicated)
            .push_next(&mut import);
        // SAFETY: the allocation info references a live image and an open fd.
        let memory = match unsafe { device.allocate_memory(&allocate_info, None) } {
            Ok(memory) => memory,
            Err(error) => {
                // SAFETY: allocation failed, so ownership of the fd did not
                // transfer to the driver.
                unsafe { drop(OwnedFd::from_raw_fd(raw_fd)) };
                // SAFETY: `external_image` was created by this device.
                unsafe { device.destroy_image(external_image, None) };
                return Err(VulkanError::vk("import dma-buf memory", error));
            }
        };
        // SAFETY: the memory satisfies the image requirements.
        if let Err(error) = unsafe { device.bind_image_memory(external_image, memory, 0) } {
            // SAFETY: both objects are owned by this device.
            unsafe {
                device.free_memory(memory, None);
                device.destroy_image(external_image, None);
            }
            return Err(VulkanError::vk("bind dma-buf memory", error));
        }
        let source = ExternalImage {
            context: self.context,
            image: external_image,
            memory,
        };

        let components = if image.opaque {
            vk::ComponentMapping {
                r: vk::ComponentSwizzle::IDENTITY,
                g: vk::ComponentSwizzle::IDENTITY,
                b: vk::ComponentSwizzle::IDENTITY,
                a: vk::ComponentSwizzle::ONE,
            }
        } else {
            vk::ComponentMapping::default()
        };
        let texture = self.create_texture_resources(
            image.width,
            image.height,
            image.format,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            self.sampler,
            components,
            "create dma-buf texture",
        )?;

        let range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        self.submit_one_shot("copy dma-buf image", |command_buffer| {
            // SAFETY: the command buffer is recording and both images are
            // valid for the lifetime of the call.
            unsafe {
                let to_source = vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(source.image)
                    .subresource_range(range);
                let to_copy = vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(texture.image)
                    .subresource_range(range);
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_source, to_copy],
                );
                let region = vk::ImageCopy {
                    src_subresource: vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    },
                    src_offset: vk::Offset3D { x: 0, y: 0, z: 0 },
                    dst_subresource: vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    },
                    dst_offset: vk::Offset3D { x: 0, y: 0, z: 0 },
                    extent: vk::Extent3D {
                        width: image.width,
                        height: image.height,
                        depth: 1,
                    },
                };
                device.cmd_copy_image(
                    command_buffer,
                    source.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    texture.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[region],
                );
                let to_shader = vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(texture.image)
                    .subresource_range(range);
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_shader],
                );
            }
            Ok(())
        })?;
        Ok(texture)
    }

    /// Runs one short command buffer and waits for its fence before returning.
    fn submit_one_shot(
        &self,
        operation: &'static str,
        record: impl FnOnce(vk::CommandBuffer) -> Result<(), VulkanError>,
    ) -> Result<(), VulkanError> {
        let device = self.context.device();
        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(self.context.queue_family_index())
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        // SAFETY: queue family index comes from the device.
        let pool = unsafe { device.create_command_pool(&pool_info, None) }
            .map_err(|error| VulkanError::vk(operation, error))?;
        let allocate_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: the pool was created with this queue family.
        let command_buffer = match unsafe { device.allocate_command_buffers(&allocate_info) } {
            Ok(buffers) => buffers[0],
            Err(error) => {
                // SAFETY: the pool was created by this device.
                unsafe { device.destroy_command_pool(pool, None) };
                return Err(VulkanError::vk(operation, error));
            }
        };
        // SAFETY: fence info is valid.
        let fence = match unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) } {
            Ok(fence) => fence,
            Err(error) => {
                // SAFETY: the pool was created by this device.
                unsafe { device.destroy_command_pool(pool, None) };
                return Err(VulkanError::vk(operation, error));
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
                    .map_err(|error| VulkanError::vk(operation, error))?;
            }
            record(command_buffer)?;
            // SAFETY: recording is complete.
            unsafe {
                device
                    .end_command_buffer(command_buffer)
                    .map_err(|error| VulkanError::vk(operation, error))?;
                let submit = vk::SubmitInfo::default()
                    .command_buffers(std::slice::from_ref(&command_buffer));
                device
                    .queue_submit(self.context.queue(), std::slice::from_ref(&submit), fence)
                    .map_err(|error| VulkanError::vk(operation, error))?;
                device
                    .wait_for_fences(std::slice::from_ref(&fence), true, u64::MAX)
                    .map_err(|error| VulkanError::vk(operation, error))?;
            }
            Ok(())
        })();

        // SAFETY: the fence has been waited on (or was never submitted) and the
        // pool is no longer in use.
        unsafe {
            device.destroy_fence(fence, None);
            device.destroy_command_pool(pool, None);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn create_texture_resources(
        &self,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        sampler: vk::Sampler,
        components: vk::ComponentMapping,
        operation: &'static str,
    ) -> Result<GpuTexture<'a>, VulkanError> {
        let device = self.context.device();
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
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: image info is fully initialized.
        let image = unsafe { device.create_image(&image_info, None) }
            .map_err(|error| VulkanError::vk(operation, error))?;
        // SAFETY: `image` was created by this device.
        let requirements = unsafe { device.get_image_memory_requirements(image) };
        let memory_type = match find_memory_type(
            self.context,
            requirements,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        ) {
            Ok(index) => index,
            Err(error) => {
                // SAFETY: `image` was created by this device.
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
                // SAFETY: `image` was created by this device.
                unsafe { device.destroy_image(image, None) };
                return Err(VulkanError::vk("allocate texture memory", error));
            }
        };
        // SAFETY: memory satisfies the image requirements.
        if let Err(error) = unsafe { device.bind_image_memory(image, memory, 0) } {
            // SAFETY: objects are owned by this device.
            unsafe {
                device.free_memory(memory, None);
                device.destroy_image(image, None);
            }
            return Err(VulkanError::vk("bind texture memory", error));
        }

        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .components(components)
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
                return Err(VulkanError::vk("create texture view", error));
            }
        };

        let descriptor_set = match allocate_descriptor_set_from(
            self.context,
            self.descriptor_pool,
            self.set_layout,
            sampler,
            view,
        ) {
            Ok(set) => set,
            Err(error) => {
                // SAFETY: objects are owned by this device.
                unsafe {
                    device.destroy_image_view(view, None);
                    device.free_memory(memory, None);
                    device.destroy_image(image, None);
                }
                return Err(error);
            }
        };

        Ok(GpuTexture {
            context: self.context,
            pool: self.descriptor_pool,
            descriptor_set,
            sampler,
            image,
            memory,
            view,
            width,
            height,
            format,
        })
    }

    fn upload_pixels(
        &self,
        image: vk::Image,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> Result<(), VulkanError> {
        let device = self.context.device();
        let staging = HostBuffer::new(
            self.context,
            u64::try_from(data.len()).map_err(|_| VulkanError::FrameTooLarge)?,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )?;
        staging.write(data)?;

        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(self.context.queue_family_index())
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        // SAFETY: queue family index comes from the device.
        let pool = unsafe { device.create_command_pool(&pool_info, None) }
            .map_err(|error| VulkanError::vk("create texture upload pool", error))?;
        let allocate_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: the pool was created with this queue family.
        let command_buffer = match unsafe { device.allocate_command_buffers(&allocate_info) } {
            Ok(buffers) => buffers[0],
            Err(error) => {
                // SAFETY: the pool was created by this device.
                unsafe { device.destroy_command_pool(pool, None) };
                return Err(VulkanError::vk("allocate texture upload buffer", error));
            }
        };
        // SAFETY: fence info is valid.
        let fence = match unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) } {
            Ok(fence) => fence,
            Err(error) => {
                // SAFETY: the pool was created by this device.
                unsafe { device.destroy_command_pool(pool, None) };
                return Err(VulkanError::vk("create texture upload fence", error));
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
                    .map_err(|error| VulkanError::vk("begin texture upload", error))?;
                let range = vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                };
                let to_transfer = vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(image)
                    .subresource_range(range);
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_transfer],
                );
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
                    image_extent: vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    },
                };
                device.cmd_copy_buffer_to_image(
                    command_buffer,
                    staging.buffer,
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[region],
                );
                let to_shader = vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(image)
                    .subresource_range(range);
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_shader],
                );
                device
                    .end_command_buffer(command_buffer)
                    .map_err(|error| VulkanError::vk("end texture upload", error))?;
                let submit = vk::SubmitInfo::default()
                    .command_buffers(std::slice::from_ref(&command_buffer));
                device
                    .queue_submit(self.context.queue(), std::slice::from_ref(&submit), fence)
                    .map_err(|error| VulkanError::vk("submit texture upload", error))?;
                device
                    .wait_for_fences(std::slice::from_ref(&fence), true, u64::MAX)
                    .map_err(|error| VulkanError::vk("wait for texture upload", error))?;
            }
            Ok(())
        })();

        // SAFETY: the fence has been waited on (or was never submitted) and the
        // pool is no longer in use.
        unsafe {
            device.destroy_fence(fence, None);
            device.destroy_command_pool(pool, None);
        }
        result
    }

    /// Rebuilds the descriptor pool with twice the capacity and re-points every
    /// live texture at a descriptor set from the new pool.
    ///
    /// Allocation happens before any texture is mutated, so a driver failure
    /// leaves the current pool and all handles intact.
    fn grow_pool(&mut self) -> Result<(), VulkanError> {
        if self.pool_capacity >= MAX_TEXTURE_CAPACITY {
            return Err(VulkanError::TextureLimitReached);
        }
        let capacity = self
            .pool_capacity
            .saturating_mul(2)
            .min(MAX_TEXTURE_CAPACITY);
        let new_pool = create_descriptor_pool(self.context, capacity)?;
        let device = self.context.device();

        let ids: Vec<TextureId> = self.textures.keys().copied().collect();
        let mut new_sets = Vec::with_capacity(ids.len());
        for id in &ids {
            let texture = self
                .textures
                .get(id)
                .expect("texture ids were collected from this map");
            match allocate_descriptor_set_from(
                self.context,
                new_pool,
                self.set_layout,
                texture.sampler,
                texture.view,
            ) {
                Ok(set) => new_sets.push(set),
                Err(error) => {
                    // SAFETY: freeing the pool also frees every set allocated
                    // from it; no texture has been re-pointed yet.
                    unsafe { device.destroy_descriptor_pool(new_pool, None) };
                    return Err(error);
                }
            }
        }

        let mut old_sets = Vec::with_capacity(new_sets.len());
        for (id, set) in ids.into_iter().zip(new_sets) {
            let texture = self
                .textures
                .get_mut(&id)
                .expect("texture ids were collected from this map");
            old_sets.push(texture.descriptor_set);
            texture.descriptor_set = set;
            texture.pool = new_pool;
        }
        let old_pool = std::mem::replace(&mut self.descriptor_pool, new_pool);
        self.pool_capacity = capacity;
        // SAFETY: every old set was freed from the old pool before destroying it.
        unsafe {
            device.free_descriptor_sets(old_pool, &old_sets).ok();
            device.destroy_descriptor_pool(old_pool, None);
        }
        Ok(())
    }

    /// Renders one textured quad (or any vertex list) into `target`.
    pub fn render(
        &self,
        target: &OffscreenTarget<'_>,
        clear: Color,
        texture: TextureId,
        vertices: &[Vertex],
    ) -> Result<RenderedFrame, VulkanError> {
        target.render_with_descriptor_set(
            &self.pipeline,
            self.descriptor_set(texture)?,
            clear,
            vertices,
        )
    }

    /// Descriptor set bound to one uploaded texture.
    pub(crate) fn descriptor_set(
        &self,
        texture: TextureId,
    ) -> Result<vk::DescriptorSet, VulkanError> {
        self.textures
            .get(&texture)
            .map(|texture| texture.descriptor_set)
            .ok_or(VulkanError::TextureNotFound(texture))
    }

    pub(crate) const fn pipeline(&self) -> &GraphicsPipeline<'a> {
        &self.pipeline
    }

    /// Descriptor set layout shared by every textured pipeline, including
    /// custom material pipelines that can receive the glyph atlas.
    pub(crate) const fn descriptor_set_layout(&self) -> vk::DescriptorSetLayout {
        self.set_layout
    }

    #[must_use]
    pub fn contains(&self, id: TextureId) -> bool {
        self.textures.contains_key(&id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.textures.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.textures.is_empty()
    }

    #[must_use]
    pub fn texture_size(&self, id: TextureId) -> Option<(u32, u32)> {
        self.textures
            .get(&id)
            .map(|texture| (texture.width, texture.height))
    }

    /// Raw handles for a render target created by [`Self::create_render_target`].
    pub(crate) fn render_target(&self, id: TextureId) -> Option<RenderTarget> {
        self.textures.get(&id).map(|texture| RenderTarget {
            image: texture.image,
            view: texture.view,
            width: texture.width,
            height: texture.height,
            format: texture.format,
        })
    }

    /// Removes and destroys a texture. Returns `false` for unknown ids.
    pub fn remove(&mut self, id: TextureId) -> bool {
        self.textures.remove(&id).is_some()
    }
}

fn create_sampler(context: &VulkanContext, filter: vk::Filter) -> Result<vk::Sampler, VulkanError> {
    let sampler_info = vk::SamplerCreateInfo::default()
        .mag_filter(filter)
        .min_filter(filter)
        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .anisotropy_enable(false)
        .max_anisotropy(1.0)
        .compare_enable(false)
        .min_lod(0.0)
        .max_lod(0.0)
        .border_color(vk::BorderColor::FLOAT_TRANSPARENT_BLACK)
        .unnormalized_coordinates(false);
    // SAFETY: sampler info is valid.
    unsafe { context.device().create_sampler(&sampler_info, None) }
        .map_err(|error| VulkanError::vk("create texture sampler", error))
}

fn create_descriptor_pool(
    context: &VulkanContext,
    capacity: u32,
) -> Result<vk::DescriptorPool, VulkanError> {
    let pool_size = vk::DescriptorPoolSize {
        ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
        descriptor_count: capacity,
    };
    let pool_info = vk::DescriptorPoolCreateInfo::default()
        .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
        .max_sets(capacity)
        .pool_sizes(std::slice::from_ref(&pool_size));
    // SAFETY: pool info is valid.
    unsafe { context.device().create_descriptor_pool(&pool_info, None) }
        .map_err(|error| VulkanError::vk("create texture descriptor pool", error))
}

fn allocate_descriptor_set_from(
    context: &VulkanContext,
    pool: vk::DescriptorPool,
    layout: vk::DescriptorSetLayout,
    sampler: vk::Sampler,
    view: vk::ImageView,
) -> Result<vk::DescriptorSet, VulkanError> {
    let device = context.device();
    let layouts = [layout];
    let allocate_info = vk::DescriptorSetAllocateInfo::default()
        .descriptor_pool(pool)
        .set_layouts(&layouts);
    // SAFETY: the pool and layout are owned by the caller.
    let descriptor_set = unsafe { device.allocate_descriptor_sets(&allocate_info) }
        .map_err(|error| VulkanError::vk("allocate texture descriptor set", error))?[0];
    let image_info = [vk::DescriptorImageInfo::default()
        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        .image_view(view)
        .sampler(sampler)];
    let write = vk::WriteDescriptorSet::default()
        .dst_set(descriptor_set)
        .dst_binding(0)
        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
        .image_info(&image_info);
    // SAFETY: `descriptor_set` was allocated from this pool and the view is live.
    unsafe { device.update_descriptor_sets(std::slice::from_ref(&write), &[]) };
    Ok(descriptor_set)
}

struct GpuTexture<'a> {
    context: &'a VulkanContext,
    pool: vk::DescriptorPool,
    descriptor_set: vk::DescriptorSet,
    sampler: vk::Sampler,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    width: u32,
    height: u32,
    format: vk::Format,
}

/// Owns an imported external image until the copy into the internal texture
/// has completed.
struct ExternalImage<'a> {
    context: &'a VulkanContext,
    image: vk::Image,
    memory: vk::DeviceMemory,
}

impl Drop for ExternalImage<'_> {
    fn drop(&mut self) {
        // SAFETY: both handles were created by this context and are no longer
        // referenced after the one-shot copy has been waited on.
        unsafe {
            self.context.device().destroy_image(self.image, None);
            self.context.device().free_memory(self.memory, None);
        }
    }
}

impl fmt::Debug for GpuTexture<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuTexture")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl Drop for GpuTexture<'_> {
    fn drop(&mut self) {
        // SAFETY: this texture's resources belong to `context`; the renderer's
        // field order guarantees the descriptor pool outlives this value.
        unsafe {
            self.context
                .device()
                .free_descriptor_sets(self.pool, &[self.descriptor_set])
                .ok();
            self.context.device().destroy_image_view(self.view, None);
            self.context.device().free_memory(self.memory, None);
            self.context.device().destroy_image(self.image, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{TextureId, TextureRenderer};
    use crate::vulkan::{VulkanContext, VulkanError};
    use crate::{Color, Vertex};
    use ash::vk;

    const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;

    fn context() -> Option<VulkanContext> {
        match VulkanContext::new() {
            Ok(context) => Some(context),
            Err(error) => {
                eprintln!("skipping textured Vulkan test: {error}");
                None
            }
        }
    }

    fn textured_quad(color: [f32; 4]) -> Vec<Vertex> {
        // Vulkan viewport maps NDC y=-1 to the top framebuffer row, so UV v=0
        // (top of a Wayland shm buffer) must be attached to y=-1.
        let corners = [
            ([-1.0, -1.0], [0.0, 0.0]),
            ([1.0, -1.0], [1.0, 0.0]),
            ([1.0, 1.0], [1.0, 1.0]),
            ([-1.0, -1.0], [0.0, 0.0]),
            ([1.0, 1.0], [1.0, 1.0]),
            ([-1.0, 1.0], [0.0, 1.0]),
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

    fn assert_rgba(actual: [u8; 4], expected: [u8; 4], tolerance: u8) {
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert!(
                actual.abs_diff(expected) <= tolerance,
                "expected {expected}, got {actual} (tolerance {tolerance})"
            );
        }
    }

    fn pixels_2x2() -> Vec<u8> {
        vec![
            255, 0, 0, 255, // red
            0, 255, 0, 255, // green
            0, 0, 255, 255, // blue
            255, 255, 255, 255, // white
        ]
    }

    #[test]
    fn texture_ids_are_typed_raw_values() {
        let id = TextureId::from_raw(42);
        assert_eq!(id.get(), 42);
        assert_eq!(id.to_string(), "TextureId(42)");
    }

    #[test]
    fn uploads_rgba_and_samples_in_top_left_order() {
        let Some(context) = context() else {
            return;
        };
        let target = crate::OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let mut renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        let texture = renderer
            .upload(2, 2, vk::Format::R8G8B8A8_UNORM, &pixels_2x2())
            .unwrap();
        assert_eq!(renderer.texture_size(texture), Some((2, 2)));
        let frame = renderer
            .render(&target, Color::WHITE, texture, &textured_quad([1.0; 4]))
            .unwrap();
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [255, 0, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(5, 2).unwrap(), [0, 255, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(2, 5).unwrap(), [0, 0, 255, 255], 1);
        assert_rgba(frame.pixel_rgba(5, 5).unwrap(), [255, 255, 255, 255], 1);
    }

    #[test]
    fn uploads_bgra_and_converts_to_rgba_readback() {
        let Some(context) = context() else {
            return;
        };
        let target = crate::OffscreenTarget::new(&context, 4, 4, FORMAT).unwrap();
        let mut renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        let texture = renderer
            .upload(1, 1, vk::Format::B8G8R8A8_UNORM, &[0, 0, 255, 255])
            .unwrap();
        let frame = renderer
            .render(&target, Color::WHITE, texture, &textured_quad([1.0; 4]))
            .unwrap();
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [255, 0, 0, 255], 1);
    }

    #[test]
    fn multiplies_texture_by_vertex_tint() {
        let Some(context) = context() else {
            return;
        };
        let target = crate::OffscreenTarget::new(&context, 4, 4, FORMAT).unwrap();
        let mut renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        let texture = renderer
            .upload(1, 1, vk::Format::R8G8B8A8_UNORM, &[255, 255, 255, 255])
            .unwrap();
        let frame = renderer
            .render(
                &target,
                Color::WHITE,
                texture,
                &textured_quad([0.0, 1.0, 0.0, 1.0]),
            )
            .unwrap();
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [0, 255, 0, 255], 1);
    }

    #[test]
    fn blends_texture_alpha_over_clear_color() {
        let Some(context) = context() else {
            return;
        };
        let target =
            crate::OffscreenTarget::new(&context, 4, 4, vk::Format::R8G8B8A8_UNORM).unwrap();
        let mut renderer = TextureRenderer::new(&context, vk::Format::R8G8B8A8_UNORM).unwrap();
        let texture = renderer
            .upload(1, 1, vk::Format::R8G8B8A8_UNORM, &[255, 0, 0, 128])
            .unwrap();
        let frame = renderer
            .render(
                &target,
                Color::from_rgba8(0, 0, 255, 255),
                texture,
                &textured_quad([1.0; 4]),
            )
            .unwrap();
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [128, 0, 127, 128], 2);
    }

    #[test]
    fn rejects_wrong_pixel_buffer_size() {
        let Some(context) = context() else {
            return;
        };
        let mut renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        assert!(matches!(
            renderer.upload(2, 2, vk::Format::R8G8B8A8_UNORM, &[0; 15]),
            Err(VulkanError::BufferSizeMismatch {
                expected: 16,
                actual: 15
            })
        ));
        assert!(renderer.is_empty());
    }

    #[test]
    fn rejects_zero_extent_and_unsupported_format() {
        let Some(context) = context() else {
            return;
        };
        let mut renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        assert!(matches!(
            renderer.upload(0, 1, vk::Format::R8G8B8A8_UNORM, &[]),
            Err(VulkanError::InvalidExtent {
                width: 0,
                height: 1
            })
        ));
        assert!(matches!(
            renderer.upload(1, 0, vk::Format::R8G8B8A8_UNORM, &[]),
            Err(VulkanError::InvalidExtent {
                width: 1,
                height: 0
            })
        ));
        assert!(matches!(
            renderer.upload(1, 1, vk::Format::R16G16B16A16_SFLOAT, &[0; 8]),
            Err(VulkanError::UnsupportedFormat(_))
        ));
    }

    #[test]
    fn unknown_texture_cannot_render() {
        let Some(context) = context() else {
            return;
        };
        let target = crate::OffscreenTarget::new(&context, 4, 4, FORMAT).unwrap();
        let renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        let missing = TextureId::from_raw(999);
        assert!(matches!(
            renderer.render(&target, Color::WHITE, missing, &textured_quad([1.0; 4])),
            Err(VulkanError::TextureNotFound(id)) if id == missing
        ));
    }

    #[test]
    fn removes_textures_and_reuses_the_pool() {
        let Some(context) = context() else {
            return;
        };
        let target = crate::OffscreenTarget::new(&context, 4, 4, FORMAT).unwrap();
        let mut renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        let first = renderer
            .upload(1, 1, vk::Format::R8G8B8A8_UNORM, &[255, 0, 0, 255])
            .unwrap();
        assert!(renderer.remove(first));
        assert!(!renderer.remove(first));
        assert!(renderer.is_empty());
        assert!(matches!(
            renderer.render(&target, Color::WHITE, first, &textured_quad([1.0; 4])),
            Err(VulkanError::TextureNotFound(id)) if id == first
        ));

        let second = renderer
            .upload(1, 1, vk::Format::R8G8B8A8_UNORM, &[0, 255, 0, 255])
            .unwrap();
        let frame = renderer
            .render(&target, Color::WHITE, second, &textured_quad([1.0; 4]))
            .unwrap();
        assert_rgba(frame.pixel_rgba(2, 2).unwrap(), [0, 255, 0, 255], 1);
    }

    #[test]
    fn independent_textures_keep_their_own_descriptors() {
        let Some(context) = context() else {
            return;
        };
        let target = crate::OffscreenTarget::new(&context, 4, 4, FORMAT).unwrap();
        let mut renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        let red = renderer
            .upload(1, 1, vk::Format::R8G8B8A8_UNORM, &[255, 0, 0, 255])
            .unwrap();
        let green = renderer
            .upload(1, 1, vk::Format::R8G8B8A8_UNORM, &[0, 255, 0, 255])
            .unwrap();
        assert_eq!(renderer.len(), 2);
        let red_frame = renderer
            .render(&target, Color::WHITE, red, &textured_quad([1.0; 4]))
            .unwrap();
        let green_frame = renderer
            .render(&target, Color::WHITE, green, &textured_quad([1.0; 4]))
            .unwrap();
        assert_rgba(red_frame.pixel_rgba(2, 2).unwrap(), [255, 0, 0, 255], 1);
        assert_rgba(green_frame.pixel_rgba(2, 2).unwrap(), [0, 255, 0, 255], 1);
    }

    #[test]
    fn empty_vertex_list_still_clears() {
        let Some(context) = context() else {
            return;
        };
        let target = crate::OffscreenTarget::new(&context, 4, 4, FORMAT).unwrap();
        let mut renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        let texture = renderer
            .upload(1, 1, vk::Format::R8G8B8A8_UNORM, &[255, 0, 0, 255])
            .unwrap();
        let clear = Color::from_rgba8(1, 2, 3, 255);
        let frame = renderer.render(&target, clear, texture, &[]).unwrap();
        assert_eq!(frame.pixel_rgba(2, 2), Some([1, 2, 3, 255]));
    }

    #[test]
    fn clamps_uvs_outside_the_texture() {
        let Some(context) = context() else {
            return;
        };
        let target = crate::OffscreenTarget::new(&context, 8, 8, FORMAT).unwrap();
        let mut renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        let texture = renderer
            .upload(2, 2, vk::Format::R8G8B8A8_UNORM, &pixels_2x2())
            .unwrap();
        let corners = [
            ([-1.0, -1.0], [-1.0, -1.0]),
            ([1.0, -1.0], [2.0, -1.0]),
            ([1.0, 1.0], [2.0, 2.0]),
            ([-1.0, -1.0], [-1.0, -1.0]),
            ([1.0, 1.0], [2.0, 2.0]),
            ([-1.0, 1.0], [-1.0, 2.0]),
        ];
        let vertices = corners
            .into_iter()
            .map(|(position, uv)| Vertex {
                position,
                uv,
                color: [1.0; 4],
            })
            .collect::<Vec<_>>();
        let frame = renderer
            .render(&target, Color::WHITE, texture, &vertices)
            .unwrap();
        assert_rgba(frame.pixel_rgba(0, 0).unwrap(), [255, 0, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(7, 0).unwrap(), [0, 255, 0, 255], 1);
        assert_rgba(frame.pixel_rgba(0, 7).unwrap(), [0, 0, 255, 255], 1);
        assert_rgba(frame.pixel_rgba(7, 7).unwrap(), [255, 255, 255, 255], 1);
    }

    #[test]
    fn grows_the_texture_pool_beyond_the_initial_capacity() {
        let Some(context) = context() else {
            return;
        };
        let mut renderer = TextureRenderer::new(&context, FORMAT).unwrap();
        let pixel = [255, 255, 255, 255];
        let mut ids = Vec::new();
        for _ in 0..super::INITIAL_TEXTURE_CAPACITY + 2 {
            ids.push(
                renderer
                    .upload(1, 1, vk::Format::R8G8B8A8_UNORM, &pixel)
                    .unwrap(),
            );
        }
        assert_eq!(renderer.len(), ids.len());
        assert!(renderer.remove(ids[0]));
        assert!(
            renderer
                .upload(1, 1, vk::Format::R8G8B8A8_UNORM, &pixel)
                .is_ok()
        );
    }

    fn dmabuf(width: u32, height: u32, format: vk::Format, strides: &[u32]) -> super::DmabufImage {
        super::DmabufImage {
            width,
            height,
            format,
            modifier: 0,
            opaque: false,
            planes: strides
                .iter()
                .map(|&stride| super::DmabufPlane {
                    fd: std::fs::File::open("/dev/null").unwrap().into(),
                    offset: 0,
                    stride,
                })
                .collect(),
        }
    }

    #[test]
    fn accepts_a_single_plane_linear_dmabuf() {
        let image = dmabuf(8, 8, FORMAT, &[64]);
        assert!(super::validate_dmabuf_image(&image).is_ok());
    }

    #[test]
    fn rejects_a_dmabuf_with_an_unsupported_format() {
        let image = dmabuf(8, 8, vk::Format::R8G8B8A8_UNORM, &[32]);
        assert!(matches!(
            super::validate_dmabuf_image(&image),
            Err(VulkanError::InvalidDmabuf(message)) if message.contains("unsupported format")
        ));
    }

    #[test]
    fn rejects_a_dmabuf_with_more_than_one_plane() {
        let image = dmabuf(8, 8, FORMAT, &[32, 32]);
        assert!(matches!(
            super::validate_dmabuf_image(&image),
            Err(VulkanError::InvalidDmabuf(message)) if message.contains("one plane")
        ));
    }

    #[test]
    fn rejects_a_dmabuf_with_a_short_row_stride() {
        let image = dmabuf(8, 8, FORMAT, &[31]);
        assert!(matches!(
            super::validate_dmabuf_image(&image),
            Err(VulkanError::InvalidDmabuf(message)) if message.contains("stride")
        ));
    }

    #[test]
    fn rejects_a_dmabuf_with_an_empty_extent() {
        let image = dmabuf(0, 8, FORMAT, &[32]);
        assert!(matches!(
            super::validate_dmabuf_image(&image),
            Err(VulkanError::InvalidExtent { .. })
        ));
    }
}
