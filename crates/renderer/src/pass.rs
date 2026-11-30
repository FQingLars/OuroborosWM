//! Shared record path for drawing a slice of [`DrawBatch`]es into one image.
//!
//! Both the offscreen readback target and the window swapchain use this so the
//! multi-pipeline, clear-once contract lives in one place.

use ash::vk;

use crate::Color;
use crate::gpu::HostBuffer;
use crate::offscreen::DrawBatch;
use crate::vulkan::{VulkanContext, VulkanError};

pub(crate) struct RecordedFrame<'a> {
    context: &'a VulkanContext,
    framebuffers: Vec<vk::Framebuffer>,
    // Vertex and index buffers must stay alive until the submission completes.
    _vertex_buffers: Vec<Option<HostBuffer<'a>>>,
    _index_buffers: Vec<Option<HostBuffer<'a>>>,
}

impl Drop for RecordedFrame<'_> {
    fn drop(&mut self) {
        destroy_framebuffers(self.context, &self.framebuffers);
    }
}

/// Records a full-frame draw. The command buffer must already be in the
/// recording state; the caller submits it and keeps the returned guard alive
/// until the submission has completed.
///
/// The image is discarded, cleared with `clear`, drawn batch-by-batch, then
/// transitioned to `final_layout`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_scene<'a>(
    context: &'a VulkanContext,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    view: vk::ImageView,
    extent: vk::Extent2D,
    batches: &[DrawBatch<'_>],
    clear: Color,
    final_layout: vk::ImageLayout,
) -> Result<RecordedFrame<'a>, VulkanError> {
    let render_area = vk::Rect2D {
        offset: vk::Offset2D { x: 0, y: 0 },
        extent,
    };
    record_frame(
        context,
        command_buffer,
        image,
        view,
        extent,
        batches,
        Some(clear),
        vk::ImageLayout::UNDEFINED,
        final_layout,
        render_area,
    )
}

/// Records a partial update into an image that already holds the previous
/// frame. Only `region` is written; pixels outside it are preserved. The caller
/// must transition the image to `initial_layout` beforehand (or pass
/// `TRANSFER_SRC_OPTIMAL` after a previous `record_scene`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_scene_partial<'a>(
    context: &'a VulkanContext,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    view: vk::ImageView,
    extent: vk::Extent2D,
    batches: &[DrawBatch<'_>],
    initial_layout: vk::ImageLayout,
    final_layout: vk::ImageLayout,
    region: vk::Rect2D,
) -> Result<RecordedFrame<'a>, VulkanError> {
    record_frame(
        context,
        command_buffer,
        image,
        view,
        extent,
        batches,
        None,
        initial_layout,
        final_layout,
        region,
    )
}

#[allow(clippy::too_many_arguments)]
fn record_frame<'a>(
    context: &'a VulkanContext,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    view: vk::ImageView,
    extent: vk::Extent2D,
    batches: &[DrawBatch<'_>],
    clear: Option<Color>,
    initial_layout: vk::ImageLayout,
    final_layout: vk::ImageLayout,
    render_area: vk::Rect2D,
) -> Result<RecordedFrame<'a>, VulkanError> {
    let device = context.device();
    let range = vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };

    let mut framebuffers = Vec::with_capacity(batches.len());
    let mut vertex_buffers = Vec::with_capacity(batches.len());
    let mut index_buffers = Vec::with_capacity(batches.len());
    for batch in batches {
        let attachments = [view];
        let framebuffer_info = vk::FramebufferCreateInfo::default()
            .render_pass(batch.pipeline.render_pass)
            .attachments(&attachments)
            .width(extent.width)
            .height(extent.height)
            .layers(1);
        // SAFETY: the view matches the pipeline render pass format.
        match unsafe { device.create_framebuffer(&framebuffer_info, None) } {
            Ok(framebuffer) => framebuffers.push(framebuffer),
            Err(error) => {
                destroy_framebuffers(context, &framebuffers);
                return Err(VulkanError::Framebuffer(error));
            }
        }

        let vertex_buffer = if batch.vertices.is_empty() {
            None
        } else {
            // SAFETY: `Vertex` is `repr(C)` and the slice is valid for the
            // duration of `write`.
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    batch.vertices.as_ptr().cast::<u8>(),
                    std::mem::size_of_val(batch.vertices.as_slice()),
                )
            };
            let size = match u64::try_from(bytes.len()) {
                Ok(size) => size,
                Err(_) => {
                    destroy_framebuffers(context, &framebuffers);
                    return Err(VulkanError::VertexCountOverflow);
                }
            };
            let buffer = match HostBuffer::new(context, size, vk::BufferUsageFlags::VERTEX_BUFFER) {
                Ok(buffer) => buffer,
                Err(error) => {
                    destroy_framebuffers(context, &framebuffers);
                    return Err(error);
                }
            };
            if let Err(error) = buffer.write(bytes) {
                destroy_framebuffers(context, &framebuffers);
                return Err(error);
            }
            Some(buffer)
        };
        vertex_buffers.push(vertex_buffer);

        let index_buffer = match batch.indices.as_deref() {
            Some(indices) if !indices.is_empty() => {
                // SAFETY: `u32` has no padding and the slice is valid for the
                // duration of `write`.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        indices.as_ptr().cast::<u8>(),
                        std::mem::size_of_val(indices),
                    )
                };
                let size = match u64::try_from(bytes.len()) {
                    Ok(size) => size,
                    Err(_) => {
                        destroy_framebuffers(context, &framebuffers);
                        return Err(VulkanError::IndexCountOverflow);
                    }
                };
                match HostBuffer::new(context, size, vk::BufferUsageFlags::INDEX_BUFFER) {
                    Ok(buffer) => {
                        if let Err(error) = buffer.write(bytes) {
                            destroy_framebuffers(context, &framebuffers);
                            return Err(error);
                        }
                        Some(buffer)
                    }
                    Err(error) => {
                        destroy_framebuffers(context, &framebuffers);
                        return Err(error);
                    }
                }
            }
            _ => None,
        };
        index_buffers.push(index_buffer);
    }

    let result = record_inner(
        context,
        command_buffer,
        image,
        extent,
        batches,
        &framebuffers,
        &vertex_buffers,
        &index_buffers,
        clear,
        initial_layout,
        final_layout,
        range,
        render_area,
    );
    match result {
        Ok(()) => Ok(RecordedFrame {
            context,
            framebuffers,
            _vertex_buffers: vertex_buffers,
            _index_buffers: index_buffers,
        }),
        Err(error) => {
            destroy_framebuffers(context, &framebuffers);
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_inner(
    context: &VulkanContext,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    extent: vk::Extent2D,
    batches: &[DrawBatch<'_>],
    framebuffers: &[vk::Framebuffer],
    vertex_buffers: &[Option<HostBuffer<'_>>],
    index_buffers: &[Option<HostBuffer<'_>>],
    clear: Option<Color>,
    initial_layout: vk::ImageLayout,
    final_layout: vk::ImageLayout,
    range: vk::ImageSubresourceRange,
    render_area: vk::Rect2D,
) -> Result<(), VulkanError> {
    let device = context.device();
    let clear_value = clear.map(|clear| vk::ClearColorValue {
        float32: [clear.r, clear.g, clear.b, clear.a],
    });

    // SAFETY: all handles are valid for this command buffer.
    unsafe {
        let initial_access = match initial_layout {
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL => vk::AccessFlags::TRANSFER_READ,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            _ => vk::AccessFlags::empty(),
        };
        if let Some(clear_value) = clear_value {
            let to_transfer_dst = vk::ImageMemoryBarrier::default()
                .src_access_mask(initial_access)
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(initial_layout)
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
                &[to_transfer_dst],
            );
            device.cmd_clear_color_image(
                command_buffer,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &clear_value,
                &[range],
            );
            let to_color_attachment = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(range);
            device.cmd_pipeline_barrier(
                command_buffer,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_color_attachment],
            );
        } else {
            let to_color_attachment = vk::ImageMemoryBarrier::default()
                .src_access_mask(initial_access)
                .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .old_layout(initial_layout)
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(range);
            device.cmd_pipeline_barrier(
                command_buffer,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_color_attachment],
            );
        }

        for (index, batch) in batches.iter().enumerate() {
            if index > 0 {
                let between_batches = vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                    .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                    .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(image)
                    .subresource_range(range);
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[between_batches],
                );
            }

            let begin = vk::RenderPassBeginInfo::default()
                .render_pass(batch.pipeline.render_pass)
                .framebuffer(framebuffers[index])
                .render_area(render_area);
            device.cmd_begin_render_pass(command_buffer, &begin, vk::SubpassContents::INLINE);
            device.cmd_bind_pipeline(
                command_buffer,
                vk::PipelineBindPoint::GRAPHICS,
                batch.pipeline.pipeline,
            );
            if let Some(push_constants) = batch.push_constants {
                device.cmd_push_constants(
                    command_buffer,
                    batch.pipeline.layout,
                    vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                    0,
                    &push_constants,
                );
            }
            if let Some(descriptor_set) = batch.descriptor_set {
                device.cmd_bind_descriptor_sets(
                    command_buffer,
                    vk::PipelineBindPoint::GRAPHICS,
                    batch.pipeline.layout,
                    0,
                    &[descriptor_set],
                    &[],
                );
            }
            let viewport = vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: extent.width as f32,
                height: extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };
            device.cmd_set_viewport(command_buffer, 0, &[viewport]);
            device.cmd_set_scissor(command_buffer, 0, &[render_area]);
            if let Some(vertex_buffer) = &vertex_buffers[index] {
                let vertex_count = u32::try_from(batch.vertices.len())
                    .map_err(|_| VulkanError::VertexCountOverflow)?;
                device.cmd_bind_vertex_buffers(command_buffer, 0, &[vertex_buffer.buffer], &[0]);
                if let Some(index_buffer) = &index_buffers[index] {
                    let index_count = u32::try_from(batch.draw_count())
                        .map_err(|_| VulkanError::IndexCountOverflow)?;
                    device.cmd_bind_index_buffer(
                        command_buffer,
                        index_buffer.buffer,
                        0,
                        vk::IndexType::UINT32,
                    );
                    device.cmd_draw_indexed(command_buffer, index_count, 1, 0, 0, 0);
                } else {
                    device.cmd_draw(command_buffer, vertex_count, 1, 0, 0);
                }
            }
            device.cmd_end_render_pass(command_buffer);
        }

        let (dst_stage, dst_access) = match final_layout {
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL => (
                vk::PipelineStageFlags::TRANSFER,
                vk::AccessFlags::TRANSFER_READ,
            ),
            vk::ImageLayout::PRESENT_SRC_KHR => (
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::AccessFlags::empty(),
            ),
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::AccessFlags::SHADER_READ,
            ),
            _ => (
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            ),
        };
        let finish = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(dst_access)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(final_layout)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(range);
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[finish],
        );
    }

    Ok(())
}

fn destroy_framebuffers(context: &VulkanContext, framebuffers: &[vk::Framebuffer]) {
    for framebuffer in framebuffers {
        // SAFETY: framebuffers were created by this device and are no longer
        // used by a pending submission.
        unsafe {
            context.device().destroy_framebuffer(*framebuffer, None);
        }
    }
}
