//! Minimal Vulkan/ash bootstrap for the single SPIR-V pipeline.
//!
//! This layer creates an instance, a graphics device and a render pass, then
//! turns a validated [`Material`] into a real `VkPipeline`. It deliberately has
//! no swapchain or surface: those belong to the backend, not to the renderer
//! core. Tests skip cleanly when no Vulkan device is available.

use std::ffi::{CStr, CString};
use std::fmt;
use std::mem::size_of;

use ash::{Entry, Instance, vk};
use thiserror::Error;

use crate::{Material, MaterialError, MaterialId, SpirvError, SpirvModule, Topology, Vertex};

/// A Vulkan instance + logical device selected for graphics work.
pub struct VulkanContext {
    // The loader must outlive the instance/device: dropping it unloads the
    // Vulkan library and leaves the handle function pointers dangling.
    _entry: Entry,
    instance: Instance,
    physical_device: vk::PhysicalDevice,
    device: ash::Device,
    queue: vk::Queue,
    queue_family_index: u32,
    /// Whether the device exposes every extension needed to import client
    /// dma-bufs as Vulkan images.
    dmabuf_supported: bool,
}

impl fmt::Debug for VulkanContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanContext")
            .field("physical_device", &self.physical_device)
            .field("queue_family_index", &self.queue_family_index)
            .finish_non_exhaustive()
    }
}

impl VulkanContext {
    /// Creates a headless instance, picks the first physical device with a
    /// graphics queue, and creates a logical device with that one queue.
    pub fn new() -> Result<Self, VulkanError> {
        let (entry, instance) = Self::create_instance(&[])?;
        Self::from_instance(entry, instance, None)
    }

    /// Creates a Vulkan instance with extra instance extensions, without a
    /// logical device. Use this when a surface must be created between instance
    /// and device creation (for example a window swapchain).
    pub fn create_instance(
        extensions: &[*const std::ffi::c_char],
    ) -> Result<(Entry, Instance), VulkanError> {
        // SAFETY: loading the system Vulkan loader is sound; failures are
        // reported as `VulkanError::Loader`.
        let entry =
            unsafe { Entry::load() }.map_err(|error| VulkanError::Loader(error.to_string()))?;

        // SAFETY: `entry` is a valid loader.
        let available = unsafe { entry.enumerate_instance_extension_properties(None) }
            .map_err(VulkanError::EnumerateInstanceExtensions)?;
        for extension in extensions {
            // SAFETY: the loader returns null-terminated names.
            let extension = unsafe { CStr::from_ptr(*extension) };
            let found = available.iter().any(|properties| {
                // SAFETY: the loader returns null-terminated names.
                (unsafe { CStr::from_ptr(properties.extension_name.as_ptr()) }) == extension
            });
            if !found {
                return Err(VulkanError::MissingInstanceExtension(
                    extension.to_string_lossy().into_owned(),
                ));
            }
        }

        let application_name = c"OuroborosWM";
        let engine_name = c"OuroborosWM";
        let application_info = vk::ApplicationInfo::default()
            .application_name(application_name)
            .engine_name(engine_name)
            .api_version(vk::API_VERSION_1_1);
        let instance_info = vk::InstanceCreateInfo::default()
            .application_info(&application_info)
            .enabled_extension_names(extensions);

        // SAFETY: the create info and all referenced strings outlive the call.
        let instance = unsafe { entry.create_instance(&instance_info, None) }
            .map_err(VulkanError::Instance)?;
        Ok((entry, instance))
    }

    /// Creates the physical/logical device for an existing instance. When
    /// `surface` is supplied, the queue family must support presentation and
    /// the swapchain device extension is enabled.
    ///
    /// On failure the instance and `surface` (when supplied) are destroyed, so
    /// callers do not have to sequence raw handle cleanup themselves.
    pub fn from_instance(
        entry: Entry,
        instance: Instance,
        surface: Option<vk::SurfaceKHR>,
    ) -> Result<Self, VulkanError> {
        let surface_loader = ash::khr::surface::Instance::new(&entry, &instance);
        let selection = match select_device(&instance, &surface_loader, surface) {
            Ok(selection) => selection,
            Err(error) => {
                destroy_instance(&entry, &instance, surface);
                return Err(error);
            }
        };
        Self::create_with_selection(entry, instance, selection, surface)
    }

    /// Creates the logical device for an explicit physical device. Used by the
    /// DRM backend, which acquires a `VK_KHR_display` surface on one specific
    /// device and must not let the generic selector pick another GPU.
    pub fn from_instance_on_device(
        entry: Entry,
        instance: Instance,
        physical_device: vk::PhysicalDevice,
        surface: Option<vk::SurfaceKHR>,
    ) -> Result<Self, VulkanError> {
        let surface_loader = ash::khr::surface::Instance::new(&entry, &instance);
        let selection = match select_device_on(&instance, &surface_loader, physical_device, surface)
        {
            Ok(queue_family_index) => DeviceSelection {
                physical_device,
                queue_family_index,
            },
            Err(error) => {
                destroy_instance(&entry, &instance, surface);
                return Err(error);
            }
        };
        Self::create_with_selection(entry, instance, selection, surface)
    }

    fn create_with_selection(
        entry: Entry,
        instance: Instance,
        selection: DeviceSelection,
        surface: Option<vk::SurfaceKHR>,
    ) -> Result<Self, VulkanError> {
        // SAFETY: `selection.physical_device` belongs to `instance`.
        let extensions = match unsafe {
            instance.enumerate_device_extension_properties(selection.physical_device)
        } {
            Ok(extensions) => extensions,
            Err(error) => {
                destroy_instance(&entry, &instance, surface);
                return Err(VulkanError::EnumerateDeviceExtensions(error));
            }
        };
        let has_extension = |name: &std::ffi::CStr| {
            extensions.iter().any(|properties| {
                // SAFETY: the loader returns null-terminated names.
                (unsafe { CStr::from_ptr(properties.extension_name.as_ptr()) }) == name
            })
        };
        let has_swapchain = has_extension(ash::khr::swapchain::NAME);
        if surface.is_some() && !has_swapchain {
            destroy_instance(&entry, &instance, surface);
            return Err(VulkanError::MissingDeviceExtension(
                "VK_KHR_swapchain".into(),
            ));
        }
        // External-memory import is optional: a driver without the dma-buf
        // extensions still renders shm clients, so the global stays advertised
        // and only imports fail.
        let dmabuf_supported = has_extension(ash::khr::external_memory::NAME)
            && has_extension(ash::khr::external_memory_fd::NAME)
            && has_extension(ash::ext::external_memory_dma_buf::NAME)
            && has_extension(ash::ext::image_drm_format_modifier::NAME);

        let priorities = [1.0_f32];
        let queue_info = vk::DeviceQueueCreateInfo::default()
            .queue_family_index(selection.queue_family_index)
            .queue_priorities(&priorities);
        let mut enabled_extensions: Vec<*const std::ffi::c_char> = Vec::new();
        if surface.is_some() {
            enabled_extensions.push(ash::khr::swapchain::NAME.as_ptr());
        }
        if dmabuf_supported {
            enabled_extensions.push(ash::khr::external_memory::NAME.as_ptr());
            enabled_extensions.push(ash::khr::external_memory_fd::NAME.as_ptr());
            enabled_extensions.push(ash::ext::external_memory_dma_buf::NAME.as_ptr());
            enabled_extensions.push(ash::ext::image_drm_format_modifier::NAME.as_ptr());
        }
        let device_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(std::slice::from_ref(&queue_info))
            .enabled_extension_names(&enabled_extensions);

        // SAFETY: queue and device descriptions reference live stack values.
        let device = match unsafe {
            instance.create_device(selection.physical_device, &device_info, None)
        } {
            Ok(device) => device,
            Err(error) => {
                destroy_instance(&entry, &instance, surface);
                return Err(VulkanError::Device(error));
            }
        };
        // SAFETY: the queue family and index were validated above.
        let queue = unsafe { device.get_device_queue(selection.queue_family_index, 0) };

        Ok(Self {
            _entry: entry,
            instance,
            physical_device: selection.physical_device,
            device,
            queue,
            queue_family_index: selection.queue_family_index,
            dmabuf_supported,
        })
    }

    #[must_use]
    pub fn instance(&self) -> &Instance {
        &self.instance
    }

    #[must_use]
    pub const fn entry(&self) -> &Entry {
        &self._entry
    }

    #[must_use]
    pub const fn physical_device(&self) -> vk::PhysicalDevice {
        self.physical_device
    }

    #[must_use]
    pub const fn device(&self) -> &ash::Device {
        &self.device
    }

    #[must_use]
    pub const fn queue(&self) -> vk::Queue {
        self.queue
    }

    #[must_use]
    pub const fn queue_family_index(&self) -> u32 {
        self.queue_family_index
    }

    /// Whether client dma-bufs can be imported through external memory.
    #[must_use]
    pub const fn dmabuf_supported(&self) -> bool {
        self.dmabuf_supported
    }

    /// Builds a graphics pipeline for `material` rendering into `format`.
    pub fn create_pipeline<'a>(
        &'a self,
        material: &Material,
        format: vk::Format,
    ) -> Result<GraphicsPipeline<'a>, VulkanError> {
        GraphicsPipeline::new(self, material, format)
    }

    /// Builds a graphics pipeline with descriptor set layouts, used by
    /// textured materials.
    pub fn create_pipeline_with_descriptor_layouts<'a>(
        &'a self,
        material: &Material,
        format: vk::Format,
        set_layouts: &[vk::DescriptorSetLayout],
    ) -> Result<GraphicsPipeline<'a>, VulkanError> {
        GraphicsPipeline::new_with_descriptor_layouts(self, material, format, set_layouts)
    }

    fn create_shader_module(&self, module: &SpirvModule) -> Result<vk::ShaderModule, VulkanError> {
        let info = vk::ShaderModuleCreateInfo::default().code(module.words());
        // SAFETY: the code slice outlives the call and is word-aligned.
        unsafe { self.device.create_shader_module(&info, None) }.map_err(VulkanError::ShaderModule)
    }

    fn create_render_pass(&self, format: vk::Format) -> Result<vk::RenderPass, VulkanError> {
        let attachment = vk::AttachmentDescription {
            format,
            samples: vk::SampleCountFlags::TYPE_1,
            load_op: vk::AttachmentLoadOp::LOAD,
            store_op: vk::AttachmentStoreOp::STORE,
            stencil_load_op: vk::AttachmentLoadOp::DONT_CARE,
            stencil_store_op: vk::AttachmentStoreOp::DONT_CARE,
            // The target is cleared and transitioned before the render pass, so
            // multiple pipelines can draw into the same image without clearing
            // each other.
            initial_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ..Default::default()
        };
        let color_reference = [vk::AttachmentReference {
            attachment: 0,
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        }];
        let subpass = vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_reference);
        let dependency = vk::SubpassDependency {
            src_subpass: vk::SUBPASS_EXTERNAL,
            dst_subpass: 0,
            src_stage_mask: vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            dst_stage_mask: vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            dst_access_mask: vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            ..Default::default()
        };
        let info = vk::RenderPassCreateInfo::default()
            .attachments(std::slice::from_ref(&attachment))
            .subpasses(std::slice::from_ref(&subpass))
            .dependencies(std::slice::from_ref(&dependency));

        // SAFETY: all referenced descriptions outlive the call.
        unsafe { self.device.create_render_pass(&info, None) }.map_err(VulkanError::RenderPass)
    }

    fn create_pipeline_layout(
        &self,
        set_layouts: &[vk::DescriptorSetLayout],
    ) -> Result<vk::PipelineLayout, VulkanError> {
        // Every pipeline gets the same 48-byte block: time in seconds,
        // physical width/height, one reserved float, then eight per-object
        // shader parameters. Built-in shaders ignore it; custom materials can
        // read it with a matching `push_constant` block. Keeping the range on
        // every layout avoids a second pipeline cache just for material
        // variants.
        let frame = vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
            .offset(0)
            .size(48);
        let info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(set_layouts)
            .push_constant_ranges(std::slice::from_ref(&frame));
        // SAFETY: all referenced layouts outlive the created pipeline layout.
        unsafe { self.device.create_pipeline_layout(&info, None) }
            .map_err(VulkanError::PipelineLayout)
    }
}

struct DeviceSelection {
    physical_device: vk::PhysicalDevice,
    queue_family_index: u32,
}

fn select_device(
    instance: &Instance,
    surface_loader: &ash::khr::surface::Instance,
    surface: Option<vk::SurfaceKHR>,
) -> Result<DeviceSelection, VulkanError> {
    // SAFETY: `instance` is valid.
    let devices =
        unsafe { instance.enumerate_physical_devices() }.map_err(VulkanError::EnumerateDevices)?;
    for device in devices {
        match select_device_on(instance, surface_loader, device, surface) {
            Ok(queue_family_index) => {
                return Ok(DeviceSelection {
                    physical_device: device,
                    queue_family_index,
                });
            }
            Err(VulkanError::NoGraphicsQueue | VulkanError::NoPresentQueue) => {}
            Err(error) => return Err(error),
        }
    }
    if surface.is_some() {
        Err(VulkanError::NoPresentQueue)
    } else {
        Err(VulkanError::NoGraphicsQueue)
    }
}

fn select_device_on(
    instance: &Instance,
    surface_loader: &ash::khr::surface::Instance,
    physical_device: vk::PhysicalDevice,
    surface: Option<vk::SurfaceKHR>,
) -> Result<u32, VulkanError> {
    // SAFETY: `physical_device` comes from `instance`.
    let families = unsafe { instance.get_physical_device_queue_family_properties(physical_device) };
    for (index, family) in families.iter().enumerate() {
        if !family.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
            continue;
        }
        let Ok(queue_family_index) = u32::try_from(index) else {
            continue;
        };
        if let Some(surface) = surface {
            // SAFETY: `physical_device`, `queue_family_index` and `surface` are valid.
            match unsafe {
                surface_loader.get_physical_device_surface_support(
                    physical_device,
                    queue_family_index,
                    surface,
                )
            } {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => return Err(VulkanError::vk("query surface support", error)),
            }
        }
        return Ok(queue_family_index);
    }
    if surface.is_some() {
        Err(VulkanError::NoPresentQueue)
    } else {
        Err(VulkanError::NoGraphicsQueue)
    }
}

fn destroy_instance(entry: &Entry, instance: &Instance, surface: Option<vk::SurfaceKHR>) {
    // SAFETY: the instance is valid, and `surface` (when present) was created
    // from it and has no remaining children.
    unsafe {
        if let Some(surface) = surface {
            ash::khr::surface::Instance::new(entry, instance).destroy_surface(surface, None);
        }
        instance.destroy_instance(None);
    }
}

impl Drop for VulkanContext {
    fn drop(&mut self) {
        // SAFETY: the pipeline object created from this context must not outlive
        // it; the borrow in `GraphicsPipeline` enforces that.
        unsafe {
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// Copyable view of a live [`GraphicsPipeline`].
///
/// Recorded batches need pipeline handles without borrowing the renderer that
/// owns them. The handles stay valid for as long as the pipeline itself lives;
/// [`SceneRenderer`](crate::SceneRenderer) keeps pipelines alive for the frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PipelineBinding<'a> {
    pub(crate) context: &'a VulkanContext,
    pub(crate) pipeline: vk::Pipeline,
    pub(crate) layout: vk::PipelineLayout,
    pub(crate) render_pass: vk::RenderPass,
    pub(crate) format: vk::Format,
}

/// A compiled graphics pipeline tied to a [`VulkanContext`].
pub struct GraphicsPipeline<'a> {
    context: &'a VulkanContext,
    pipeline: vk::Pipeline,
    layout: vk::PipelineLayout,
    render_pass: vk::RenderPass,
    format: vk::Format,
}

impl fmt::Debug for GraphicsPipeline<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GraphicsPipeline")
            .field("pipeline", &self.pipeline)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl<'a> GraphicsPipeline<'a> {
    fn new(
        context: &'a VulkanContext,
        material: &Material,
        format: vk::Format,
    ) -> Result<Self, VulkanError> {
        Self::new_with_descriptor_layouts(context, material, format, &[])
    }

    fn new_with_descriptor_layouts(
        context: &'a VulkanContext,
        material: &Material,
        format: vk::Format,
        set_layouts: &[vk::DescriptorSetLayout],
    ) -> Result<Self, VulkanError> {
        if format == vk::Format::UNDEFINED {
            return Err(VulkanError::InvalidFormat);
        }

        let vertex_name =
            CString::new(material.vertex_entry()).map_err(|_| VulkanError::InvalidEntryName)?;
        let fragment_name =
            CString::new(material.fragment_entry()).map_err(|_| VulkanError::InvalidEntryName)?;

        let vertex_module = context.create_shader_module(material.vertex_module())?;
        let fragment_module = match context.create_shader_module(material.fragment_module()) {
            Ok(module) => module,
            Err(error) => {
                // SAFETY: the module was created by this device.
                unsafe { context.device.destroy_shader_module(vertex_module, None) };
                return Err(error);
            }
        };

        let layout = match context.create_pipeline_layout(set_layouts) {
            Ok(layout) => layout,
            Err(error) => {
                // SAFETY: modules were created by this device.
                unsafe {
                    context.device.destroy_shader_module(fragment_module, None);
                    context.device.destroy_shader_module(vertex_module, None);
                }
                return Err(error);
            }
        };
        let render_pass = match context.create_render_pass(format) {
            Ok(render_pass) => render_pass,
            Err(error) => {
                // SAFETY: objects were created by this device.
                unsafe {
                    context.device.destroy_pipeline_layout(layout, None);
                    context.device.destroy_shader_module(fragment_module, None);
                    context.device.destroy_shader_module(vertex_module, None);
                }
                return Err(error);
            }
        };

        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vertex_module)
                .name(vertex_name.as_c_str()),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(fragment_module)
                .name(fragment_name.as_c_str()),
        ];
        let binding = [vk::VertexInputBindingDescription {
            binding: 0,
            stride: u32::try_from(size_of::<Vertex>()).map_err(|_| VulkanError::VertexLayout)?,
            input_rate: vk::VertexInputRate::VERTEX,
        }];
        let attributes = [
            vk::VertexInputAttributeDescription {
                location: 0,
                binding: 0,
                format: vk::Format::R32G32_SFLOAT,
                offset: 0,
            },
            vk::VertexInputAttributeDescription {
                location: 1,
                binding: 0,
                format: vk::Format::R32G32_SFLOAT,
                offset: 8,
            },
            vk::VertexInputAttributeDescription {
                location: 2,
                binding: 0,
                format: vk::Format::R32G32B32A32_SFLOAT,
                offset: 16,
            },
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&binding)
            .vertex_attribute_descriptions(&attributes);
        let topology = match material.topology() {
            Topology::TriangleList => vk::PrimitiveTopology::TRIANGLE_LIST,
            Topology::TriangleStrip => vk::PrimitiveTopology::TRIANGLE_STRIP,
        };
        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(topology)
            .primitive_restart_enable(false);
        let viewport_state = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blend_attachment = [vk::PipelineColorBlendAttachmentState {
            blend_enable: vk::TRUE,
            src_color_blend_factor: vk::BlendFactor::SRC_ALPHA,
            dst_color_blend_factor: vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
            color_blend_op: vk::BlendOp::ADD,
            src_alpha_blend_factor: vk::BlendFactor::ONE,
            dst_alpha_blend_factor: vk::BlendFactor::ZERO,
            alpha_blend_op: vk::BlendOp::ADD,
            color_write_mask: vk::ColorComponentFlags::RGBA,
        }];
        let color_blend =
            vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachment);
        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state =
            vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

        let pipeline_info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&rasterization)
            .multisample_state(&multisample)
            .color_blend_state(&color_blend)
            .dynamic_state(&dynamic_state)
            .layout(layout)
            .render_pass(render_pass)
            .subpass(0)
            .base_pipeline_handle(vk::Pipeline::null())
            .base_pipeline_index(-1);

        // SAFETY: every referenced structure is live for the duration of the call.
        let result = unsafe {
            context.device.create_graphics_pipelines(
                vk::PipelineCache::null(),
                std::slice::from_ref(&pipeline_info),
                None,
            )
        };

        // SAFETY: shader modules are no longer needed after pipeline creation.
        unsafe {
            context.device.destroy_shader_module(fragment_module, None);
            context.device.destroy_shader_module(vertex_module, None);
        }

        let pipeline = match result {
            Ok(mut pipelines) => match pipelines.pop() {
                Some(pipeline) => pipeline,
                None => {
                    // SAFETY: layout and render pass were created by this device.
                    unsafe {
                        context.device.destroy_render_pass(render_pass, None);
                        context.device.destroy_pipeline_layout(layout, None);
                    }
                    return Err(VulkanError::NoPipeline);
                }
            },
            Err((pipelines, error)) => {
                // SAFETY: partial pipelines and objects belong to this device.
                unsafe {
                    for pipeline in pipelines {
                        context.device.destroy_pipeline(pipeline, None);
                    }
                    context.device.destroy_render_pass(render_pass, None);
                    context.device.destroy_pipeline_layout(layout, None);
                }
                return Err(VulkanError::Pipeline(error));
            }
        };

        Ok(Self {
            context,
            pipeline,
            layout,
            render_pass,
            format,
        })
    }

    #[must_use]
    pub const fn pipeline(&self) -> vk::Pipeline {
        self.pipeline
    }

    #[must_use]
    pub const fn layout(&self) -> vk::PipelineLayout {
        self.layout
    }

    #[must_use]
    pub const fn render_pass(&self) -> vk::RenderPass {
        self.render_pass
    }

    #[must_use]
    pub const fn format(&self) -> vk::Format {
        self.format
    }

    #[must_use]
    pub fn context(&self) -> &'a VulkanContext {
        self.context
    }

    /// Copies the pipeline handles for use in a recorded batch.
    pub(crate) const fn binding(&self) -> PipelineBinding<'a> {
        PipelineBinding {
            context: self.context,
            pipeline: self.pipeline,
            layout: self.layout,
            render_pass: self.render_pass,
            format: self.format,
        }
    }
}

impl Drop for GraphicsPipeline<'_> {
    fn drop(&mut self) {
        // SAFETY: pipeline, layout and render pass belong to `context`.
        unsafe {
            self.context.device.destroy_pipeline(self.pipeline, None);
            self.context
                .device
                .destroy_pipeline_layout(self.layout, None);
            self.context
                .device
                .destroy_render_pass(self.render_pass, None);
        }
    }
}

#[derive(Debug, Error)]
pub enum VulkanError {
    #[error("Vulkan loader is unavailable: {0}")]
    Loader(String),
    #[error("{operation} failed: {result:?}")]
    Vk {
        operation: &'static str,
        result: vk::Result,
    },
    #[error("Vulkan instance creation failed: {0:?}")]
    Instance(vk::Result),
    #[error("physical device enumeration failed: {0:?}")]
    EnumerateDevices(vk::Result),
    #[error("no Vulkan physical device with a graphics queue")]
    NoGraphicsQueue,
    #[error("no queue family supports presentation to the window surface")]
    NoPresentQueue,
    #[error("Vulkan logical device creation failed: {0:?}")]
    Device(vk::Result),
    #[error("instance extension enumeration failed: {0:?}")]
    EnumerateInstanceExtensions(vk::Result),
    #[error("required instance extension is unavailable: {0}")]
    MissingInstanceExtension(String),
    #[error("device extension enumeration failed: {0:?}")]
    EnumerateDeviceExtensions(vk::Result),
    #[error("required device extension is unavailable: {0}")]
    MissingDeviceExtension(String),
    #[error("window surface creation failed: {0:?}")]
    Surface(vk::Result),
    #[error("swapchain creation failed: {0:?}")]
    Swapchain(vk::Result),
    #[error("swapchain is out of date")]
    SwapchainOutOfDate,
    #[error(
        "{swapchains} presentation targets do not match {outputs} registered outputs; \
         every output needs exactly one swapchain"
    )]
    OutputMismatch { swapchains: usize, outputs: usize },
    #[error("surface reports no supported format")]
    NoSurfaceFormat,
    #[error("surface reports no supported present mode")]
    NoPresentMode,
    #[error("swapchain image acquisition failed: {0:?}")]
    Acquire(vk::Result),
    #[error("swapchain presentation failed: {0:?}")]
    Present(vk::Result),
    #[error("framebuffer creation failed: {0:?}")]
    Framebuffer(vk::Result),
    #[error("semaphore creation failed: {0:?}")]
    Semaphore(vk::Result),
    #[error("fence creation failed: {0:?}")]
    Fence(vk::Result),
    #[error("command pool creation failed: {0:?}")]
    CommandPool(vk::Result),
    #[error("SPIR-V shader module creation failed: {0:?}")]
    ShaderModule(vk::Result),
    #[error("pipeline layout creation failed: {0:?}")]
    PipelineLayout(vk::Result),
    #[error("render pass creation failed: {0:?}")]
    RenderPass(vk::Result),
    #[error("graphics pipeline creation failed: {0:?}")]
    Pipeline(vk::Result),
    #[error("Vulkan returned no graphics pipeline")]
    NoPipeline,
    #[error("render target format must not be undefined")]
    InvalidFormat,
    #[error("SPIR-V entry point name contains a null byte")]
    InvalidEntryName,
    #[error("vertex layout does not fit in a Vulkan stride")]
    VertexLayout,
    #[error("offscreen target extent {width}x{height} is empty")]
    InvalidExtent { width: u32, height: u32 },
    #[error("unsupported offscreen format: {0:?}")]
    UnsupportedFormat(vk::Format),
    #[error("pipeline format {pipeline:?} does not match target format {target:?}")]
    FormatMismatch {
        pipeline: vk::Format,
        target: vk::Format,
    },
    #[error("pipeline and offscreen target belong to different Vulkan contexts")]
    ContextMismatch,
    #[error("no memory type satisfies the requested properties")]
    NoMemoryType,
    #[error("cannot allocate a zero-sized buffer")]
    EmptyBuffer,
    #[error("SPIR-V module is invalid: {0}")]
    Spirv(#[from] SpirvError),
    #[error("material is invalid: {0}")]
    Material(#[from] MaterialError),
    #[error("material {0} is not registered with this scene renderer")]
    UnknownMaterial(MaterialId),
    #[error("texture {0:?} is not registered")]
    TextureNotFound(crate::TextureId),
    #[error("texture limit reached")]
    TextureLimitReached,
    #[error("texture id space exhausted")]
    TextureIdOverflow,
    #[error("dma-buf import is not supported by this Vulkan device")]
    UnsupportedDmabuf,
    #[error("invalid dma-buf image: {0}")]
    InvalidDmabuf(String),
    #[error("unsupported draw command: {0}")]
    UnsupportedDrawCommand(&'static str),
    #[error("bundled font is invalid: {0}")]
    Font(&'static str),
    #[error("invalid text size: {0}")]
    InvalidTextSize(f32),
    #[error("glyph atlas is full")]
    TextAtlasFull,
    #[error("buffer size mismatch: expected {expected} bytes, got {actual}")]
    BufferSizeMismatch { expected: u64, actual: usize },
    #[error("vertex count does not fit in a Vulkan draw call")]
    VertexCountOverflow,
    #[error("index count does not fit in a Vulkan draw call")]
    IndexCountOverflow,
    #[error("index {index} is outside the {vertex_count}-vertex buffer")]
    IndexOutOfBounds { index: u32, vertex_count: usize },
    #[error("custom vertex {0} contains a non-finite component")]
    InvalidCustomVertex(usize),
    #[error("offscreen frame is too large")]
    FrameTooLarge,
}

impl VulkanError {
    pub(crate) const fn vk(operation: &'static str, result: vk::Result) -> Self {
        Self::Vk { operation, result }
    }
}

#[cfg(test)]
mod tests {
    use super::VulkanContext;
    use crate::{Material, MaterialId, SpirvModule};
    use ash::vk;

    fn vertex_module() -> SpirvModule {
        SpirvModule::from_bytes(include_bytes!("../tests/shaders/basic.vert.spv")).unwrap()
    }

    fn fragment_module() -> SpirvModule {
        SpirvModule::from_bytes(include_bytes!("../tests/shaders/basic.frag.spv")).unwrap()
    }

    fn basic_material() -> Material {
        Material::from_stages(
            MaterialId::from_raw(0),
            vertex_module(),
            fragment_module(),
            "main",
            "main",
        )
        .unwrap()
    }

    #[test]
    fn creates_context_and_pipeline_when_vulkan_is_available() {
        let context = match VulkanContext::new() {
            Ok(context) => context,
            Err(error) => {
                eprintln!("skipping Vulkan test: {error}");
                return;
            }
        };
        let pipeline = context
            .create_pipeline(&basic_material(), vk::Format::B8G8R8A8_UNORM)
            .unwrap();
        assert_ne!(pipeline.pipeline(), vk::Pipeline::null());
        assert_ne!(pipeline.render_pass(), vk::RenderPass::null());
    }
}
