use super::*;

pub(super) fn render_capture(
    desktop: &DesktopConfig,
    workspace: &mut Workspace,
    frame: ShmFrame,
) -> Result<ouroboroswm_renderer::RenderedFrame, Box<dyn Error>> {
    let scale = desktop.scale.max(f64::EPSILON) as f32;
    let width = dimension(desktop.width * scale, "config.desktop.width")?;
    let height = dimension(desktop.height * scale, "config.desktop.height")?;
    let context = VulkanContext::new()?;
    let target = OffscreenTarget::new(&context, width, height, DEFAULT_FORMAT)?;
    let mut renderer = SceneRenderer::new(&context, DEFAULT_FORMAT)?;
    workspace.ensure_materials(&mut renderer)?;
    workspace.ensure_images(&mut renderer)?;
    let texture =
        renderer
            .textures_mut()
            .upload(frame.width, frame.height, frame.format, &frame.pixels)?;
    let windows = [WindowDraw::new(frame.object, Some(texture))];
    let scene = workspace
        .scene(desktop, &windows, renderer.material())?
        .scaled(scale);
    Ok(renderer.render(&target, &scene, Color::BLACK)?)
}

pub(super) fn capture_buffer(state: &mut State, surface: &WlSurface, object: ObjectId) {
    match take_shm_update(surface) {
        Some(ShmUpdate::Frame(copied)) => state.pending.push(ShmFrame {
            object,
            surface: Some(surface.clone()),
            width: copied.width,
            height: copied.height,
            format: copied.format,
            pixels: copied.pixels,
        }),
        Some(ShmUpdate::Removed) => {
            // `wl_surface.attach(null)` means the client has no content. Drop
            // the texture so the previous frame cannot linger as a ghost.
            state.pending_removals.insert(surface.clone());
            state.mark_dirty();
        }
        None => {}
    }
}

pub(super) enum ShmUpdate {
    Frame(CopiedShm),
    Removed,
}

/// Takes the committed buffer and copies it immediately.
///
/// The buffer is consumed before `on_commit_buffer_handler`, so Smithay will
/// not release it for us. Without the explicit release the client runs out of
/// shm buffers after one or two frames and appears frozen.
pub(super) fn take_shm_update(surface: &WlSurface) -> Option<ShmUpdate> {
    let buffer = with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .buffer
            .take()
    });
    match buffer {
        Some(BufferAssignment::NewBuffer(buffer)) => {
            let copied = with_buffer_contents(&buffer, copy_shm);
            buffer.release();
            match copied {
                Ok(Ok(copied)) => Some(ShmUpdate::Frame(copied)),
                Ok(Err(error)) => {
                    eprintln!("cannot copy shm buffer: {error}");
                    None
                }
                Err(error) => {
                    eprintln!("cannot access shm buffer: {error}");
                    None
                }
            }
        }
        Some(BufferAssignment::Removed) => Some(ShmUpdate::Removed),
        None => None,
    }
}

/// Convenience wrapper for surfaces (the DnD icon) that only care about pixels.
pub(super) fn take_shm_frame(surface: &WlSurface) -> Option<CopiedShm> {
    match take_shm_update(surface)? {
        ShmUpdate::Frame(copied) => Some(copied),
        ShmUpdate::Removed => None,
    }
}

pub(crate) struct ShmFrame {
    pub(crate) object: ObjectId,
    /// Surface that committed the buffer. Root windows are keyed by the same
    /// surface stored in `State::windows`; child surfaces are keyed by their
    /// own `WlSurface`. `None` is only used by synthetic capture frames.
    pub(crate) surface: Option<WlSurface>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: vk::Format,
    pub(crate) pixels: Vec<u8>,
}

pub(crate) struct CopiedShm {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: vk::Format,
    pub(crate) pixels: Vec<u8>,
}

/// Copies a client shm buffer immediately. The pointer from
/// `with_buffer_contents` is only valid inside that callback.
#[allow(unsafe_code)]
pub(super) fn copy_shm(
    pixels: *const u8,
    len: usize,
    data: BufferData,
) -> Result<CopiedShm, String> {
    if data.width <= 0 || data.height <= 0 {
        return Err(format!("invalid shm size {}x{}", data.width, data.height));
    }
    let width = u32::try_from(data.width).map_err(|_| "width overflow".to_owned())?;
    let height = u32::try_from(data.height).map_err(|_| "height overflow".to_owned())?;
    let stride = usize::try_from(data.stride).map_err(|_| "negative stride".to_owned())?;
    let offset = usize::try_from(data.offset).map_err(|_| "negative offset".to_owned())?;
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(4))
        .ok_or_else(|| "row size overflow".to_owned())?;
    if stride < row_bytes {
        return Err(format!("stride {stride} is smaller than row {row_bytes}"));
    }
    let end = offset
        .checked_add(
            stride
                .checked_mul(height.saturating_sub(1) as usize)
                .ok_or_else(|| "buffer size overflow".to_owned())?,
        )
        .and_then(|start| start.checked_add(row_bytes))
        .ok_or_else(|| "buffer size overflow".to_owned())?;
    if end > len {
        return Err(format!("buffer needs {end} bytes, got {len}"));
    }

    let force_opaque = match data.format {
        wl_shm::Format::Argb8888 => false,
        wl_shm::Format::Xrgb8888 => true,
        other => return Err(format!("unsupported shm format {other:?}")),
    };
    // SAFETY: the pointer is valid for `len` bytes for the duration of the
    // callback, and all bounds were checked above. Pixels are copied before
    // returning; no reference escapes.
    let source = unsafe { std::slice::from_raw_parts(pixels, len) };
    let mut output = vec![0u8; row_bytes * height as usize];
    for row in 0..height as usize {
        let source_start = offset + row * stride;
        let destination_start = row * row_bytes;
        output[destination_start..destination_start + row_bytes]
            .copy_from_slice(&source[source_start..source_start + row_bytes]);
        if force_opaque {
            let (pixels, _) =
                output[destination_start..destination_start + row_bytes].as_chunks_mut::<4>();
            for pixel in pixels {
                pixel[3] = 255;
            }
        }
    }

    Ok(CopiedShm {
        width,
        height,
        format: vk::Format::B8G8R8A8_UNORM,
        pixels: output,
    })
}
