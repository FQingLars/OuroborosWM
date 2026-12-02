//! Shared Vulkan allocation helpers used by offscreen targets and textures.

use ash::vk;

use crate::vulkan::{VulkanContext, VulkanError};

pub(crate) struct HostBuffer<'a> {
    context: &'a VulkanContext,
    pub(crate) buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
}

impl<'a> HostBuffer<'a> {
    pub(crate) fn new(
        context: &'a VulkanContext,
        size: u64,
        usage: vk::BufferUsageFlags,
    ) -> Result<Self, VulkanError> {
        if size == 0 {
            return Err(VulkanError::EmptyBuffer);
        }
        let device = context.device();
        let info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: info is fully initialized.
        let buffer = unsafe { device.create_buffer(&info, None) }
            .map_err(|error| VulkanError::vk("create host buffer", error))?;
        // SAFETY: `buffer` was created by this device.
        let requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
        let memory_type = match find_memory_type(
            context,
            requirements,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        ) {
            Ok(index) => index,
            Err(error) => {
                // SAFETY: `buffer` was created by this device.
                unsafe { device.destroy_buffer(buffer, None) };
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
                // SAFETY: `buffer` was created by this device.
                unsafe { device.destroy_buffer(buffer, None) };
                return Err(VulkanError::vk("allocate host buffer memory", error));
            }
        };
        // SAFETY: memory satisfies the buffer requirements.
        if let Err(error) = unsafe { device.bind_buffer_memory(buffer, memory, 0) } {
            // SAFETY: objects are owned by this device.
            unsafe {
                device.free_memory(memory, None);
                device.destroy_buffer(buffer, None);
            }
            return Err(VulkanError::vk("bind host buffer memory", error));
        }
        Ok(Self {
            context,
            buffer,
            memory,
            size,
        })
    }

    pub(crate) fn write(&self, bytes: &[u8]) -> Result<(), VulkanError> {
        if u64::try_from(bytes.len()) != Ok(self.size) {
            return Err(VulkanError::BufferSizeMismatch {
                expected: self.size,
                actual: bytes.len(),
            });
        }
        let device = self.context.device();
        // SAFETY: the memory is host-visible/coherent and the size matches.
        let pointer =
            unsafe { device.map_memory(self.memory, 0, self.size, vk::MemoryMapFlags::empty()) }
                .map_err(|error| VulkanError::vk("map host buffer", error))?;
        // SAFETY: the mapping has exactly `self.size` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.cast::<u8>(), bytes.len());
            device.unmap_memory(self.memory);
        }
        Ok(())
    }

    pub(crate) fn read(&self) -> Result<Vec<u8>, VulkanError> {
        let device = self.context.device();
        // SAFETY: the memory is host-visible/coherent and the size matches.
        let pointer =
            unsafe { device.map_memory(self.memory, 0, self.size, vk::MemoryMapFlags::empty()) }
                .map_err(|error| VulkanError::vk("map host buffer for readback", error))?;
        // SAFETY: the mapping has exactly `self.size` bytes.
        let pixels = unsafe {
            std::slice::from_raw_parts(
                pointer.cast::<u8>(),
                usize::try_from(self.size).unwrap_or(0),
            )
            .to_vec()
        };
        // SAFETY: the mapping was created above.
        unsafe { device.unmap_memory(self.memory) };
        Ok(pixels)
    }
}

impl Drop for HostBuffer<'_> {
    fn drop(&mut self) {
        // SAFETY: objects were created by this device and the buffer is idle.
        unsafe {
            self.context.device().destroy_buffer(self.buffer, None);
            self.context.device().free_memory(self.memory, None);
        }
    }
}

pub(crate) fn validate_extent(width: u32, height: u32) -> Result<(), VulkanError> {
    if width == 0 || height == 0 {
        return Err(VulkanError::InvalidExtent { width, height });
    }
    Ok(())
}

pub(crate) fn bytes_per_pixel(format: vk::Format) -> Result<u32, VulkanError> {
    match format {
        vk::Format::B8G8R8A8_UNORM
        | vk::Format::B8G8R8A8_SRGB
        | vk::Format::R8G8B8A8_UNORM
        | vk::Format::R8G8B8A8_SRGB => Ok(4),
        other => Err(VulkanError::UnsupportedFormat(other)),
    }
}

pub(crate) fn find_memory_type(
    context: &VulkanContext,
    requirements: vk::MemoryRequirements,
    properties: vk::MemoryPropertyFlags,
) -> Result<u32, VulkanError> {
    find_memory_type_masked(context, requirements, u32::MAX, properties)
}

/// Finds a memory type that satisfies both the image requirements and an
/// externally supplied bitmask (for example `VkMemoryFdPropertiesKHR`).
pub(crate) fn find_memory_type_masked(
    context: &VulkanContext,
    requirements: vk::MemoryRequirements,
    memory_type_bits: u32,
    properties: vk::MemoryPropertyFlags,
) -> Result<u32, VulkanError> {
    // SAFETY: the physical device belongs to the instance.
    let memory_properties = unsafe {
        context
            .instance()
            .get_physical_device_memory_properties(context.physical_device())
    };
    for index in 0..memory_properties.memory_type_count {
        let supported = requirements.memory_type_bits & memory_type_bits & (1 << index) != 0;
        let flags = memory_properties.memory_types[index as usize].property_flags;
        if supported && flags.contains(properties) {
            return Ok(index);
        }
    }
    Err(VulkanError::NoMemoryType)
}
