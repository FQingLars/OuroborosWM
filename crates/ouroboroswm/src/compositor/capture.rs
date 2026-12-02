use super::*;

pub(super) fn render_capture(
    desktop: &DesktopConfig,
    workspace: &mut Workspace,
    frame: PendingFrame,
) -> Result<ouroboroswm_renderer::RenderedFrame, Box<dyn Error>> {
    let scale = desktop.scale.max(f64::EPSILON) as f32;
    let width = dimension(desktop.width * scale, "config.desktop.width")?;
    let height = dimension(desktop.height * scale, "config.desktop.height")?;
    let context = VulkanContext::new()?;
    let target = OffscreenTarget::new(&context, width, height, DEFAULT_FORMAT)?;
    let mut renderer = SceneRenderer::new(&context, DEFAULT_FORMAT)?;
    workspace.ensure_materials(&mut renderer)?;
    workspace.ensure_images(&mut renderer)?;
    workspace.finish_animations();
    let object = frame.object();
    let texture = match frame {
        PendingFrame::Shm(frame) => renderer.textures_mut().upload(
            frame.width,
            frame.height,
            frame.format,
            &frame.pixels,
        )?,
        PendingFrame::Dmabuf(frame) => renderer.textures_mut().import_dmabuf(frame.image)?,
    };
    let windows = [WindowDraw::new(object, Some(texture))];
    let scene = workspace
        .scene(desktop, &windows, renderer.material())?
        .scaled(scale);
    let scene = renderer.prepare_scene(&scene)?;
    Ok(renderer.render(&target, &scene, Color::BLACK)?)
}

pub(super) fn capture_buffer(state: &mut State, surface: &WlSurface, object: ObjectId) {
    match take_shm_update(surface) {
        Some(ShmUpdate::Frame(copied)) => state.pending.push(PendingFrame::Shm(ShmFrame {
            object,
            surface: Some(surface.clone()),
            width: copied.width,
            height: copied.height,
            format: copied.format,
            pixels: copied.pixels,
        })),
        Some(ShmUpdate::Dmabuf(image, buffer)) => {
            state.pending.push(PendingFrame::Dmabuf(DmabufFrame {
                object,
                surface: Some(surface.clone()),
                image,
                _buffer: DmabufBuffer(Some(buffer)),
            }))
        }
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
    /// The dmabuf stays alive until the renderer imports it; the `wl_buffer`
    /// is released by [`DmabufBuffer`] after the copy, or when the pending
    /// frame is dropped without being imported.
    Dmabuf(DmabufImage, wl_buffer::WlBuffer),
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
            if let Ok(dmabuf) = get_dmabuf(&buffer) {
                return match dmabuf_image(dmabuf) {
                    Ok(image) => Some(ShmUpdate::Dmabuf(image, buffer)),
                    Err(error) => {
                        eprintln!("cannot import dmabuf: {error}");
                        buffer.release();
                        None
                    }
                };
            }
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

/// Copies the attached buffer without consuming or releasing it.
///
/// Used for roleless surfaces that may later become the pointer cursor. A
/// normal role gets the buffer processed by `on_commit_buffer_handler` as usual.
fn peek_shm_update(surface: &WlSurface) -> Option<ShmUpdate> {
    enum Assignment {
        Buffer(wl_buffer::WlBuffer),
        Removed,
    }
    let assignment = with_states(surface, |states| {
        match states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .buffer
            .as_ref()
        {
            Some(BufferAssignment::NewBuffer(buffer)) => Some(Assignment::Buffer(buffer.clone())),
            Some(BufferAssignment::Removed) => Some(Assignment::Removed),
            None => None,
        }
    });
    match assignment? {
        Assignment::Buffer(buffer) => match with_buffer_contents(&buffer, copy_shm) {
            Ok(Ok(copied)) => Some(ShmUpdate::Frame(copied)),
            Ok(Err(error)) => {
                eprintln!("cannot copy cursor candidate: {error}");
                None
            }
            Err(error) => {
                eprintln!("cannot access cursor candidate: {error}");
                None
            }
        },
        Assignment::Removed => Some(ShmUpdate::Removed),
    }
}

/// Convenience wrapper for surfaces (the DnD icon) that only care about pixels.
pub(super) fn take_shm_frame(surface: &WlSurface) -> Option<CopiedShm> {
    match take_shm_update(surface)? {
        ShmUpdate::Frame(copied) => Some(copied),
        ShmUpdate::Dmabuf(_, buffer) => {
            // Cursor and drag images are CPU-uploaded; dmabuf icons are not
            // supported yet, so release the client buffer instead of
            // stalling its pool.
            buffer.release();
            None
        }
        ShmUpdate::Removed => None,
    }
}

/// Whether the dmabuf uses the single-plane linear ARGB/XRGB subset the
/// renderer can import.
pub(super) fn dmabuf_supported(dmabuf: &Dmabuf) -> bool {
    use smithay::backend::allocator::{Buffer, Fourcc, Modifier};

    if dmabuf.num_planes() != 1 || dmabuf.format().modifier != Modifier::Linear {
        return false;
    }
    let size = dmabuf.size();
    size.w > 0 && size.h > 0 && matches!(dmabuf.format().code, Fourcc::Argb8888 | Fourcc::Xrgb8888)
}

/// Converts a Smithay dmabuf into the descriptor consumed by the Vulkan
/// renderer. Only the formats advertised by `dmabuf_supported` are accepted.
pub(super) fn dmabuf_image(dmabuf: &Dmabuf) -> Result<DmabufImage, String> {
    use smithay::backend::allocator::{Buffer, Fourcc};

    if !dmabuf_supported(dmabuf) {
        return Err("unsupported dmabuf format or modifier".to_owned());
    }
    let size = dmabuf.size();
    let width = u32::try_from(size.w).map_err(|_| "dmabuf width is invalid".to_owned())?;
    let height = u32::try_from(size.h).map_err(|_| "dmabuf height is invalid".to_owned())?;
    let format = dmabuf.format();
    let mut planes = Vec::with_capacity(dmabuf.num_planes());
    for ((fd, offset), stride) in dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides()) {
        let fd = fd
            .try_clone_to_owned()
            .map_err(|error| format!("clone dmabuf fd: {error}"))?;
        planes.push(DmabufPlane { fd, offset, stride });
    }
    Ok(DmabufImage {
        width,
        height,
        format: vk::Format::B8G8R8A8_UNORM,
        modifier: u64::from(format.modifier),
        opaque: format.code == Fourcc::Xrgb8888,
        planes,
    })
}

/// A client-provided cursor image (`wl_pointer.set_cursor`).
///
/// Dimensions and hotspot are stored in physical buffer pixels so the
/// presenter can reuse the same `width/scale - hotspot/scale` math as themed
/// XCursor images.
pub(crate) struct CursorFrame {
    pub(crate) surface: WlSurface,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: vk::Format,
    pub(crate) pixels: Vec<u8>,
    pub(crate) hotspot_x: f32,
    pub(crate) hotspot_y: f32,
    pub(crate) scale: f32,
}

impl CursorFrame {
    fn with_logical_hotspot(mut self, surface: &WlSurface) -> Self {
        let (x, y) = cursor_hotspot(surface);
        self.hotspot_x = x * self.scale;
        self.hotspot_y = y * self.scale;
        self
    }
}

fn cursor_buffer_scale(surface: &WlSurface) -> f32 {
    let scale = with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .buffer_scale
    });
    f32::from(i16::try_from(scale.max(1)).unwrap_or(1))
}

/// Hotspot in logical surface coordinates, as stored by Smithay's
/// `wl_pointer.set_cursor` implementation.
pub(super) fn cursor_hotspot(surface: &WlSurface) -> (f32, f32) {
    with_states(surface, |states| {
        states
            .data_map
            .get::<CursorImageSurfaceData>()
            .and_then(|data| data.lock().ok())
            .map_or((0.0, 0.0), |data| {
                (data.hotspot.x.max(0) as f32, data.hotspot.y.max(0) as f32)
            })
    })
}

/// Copies the committed cursor surface buffer into `State`.
///
/// `current` distinguishes the surface currently selected by
/// `wl_pointer.set_cursor` from a roleless surface that may become the cursor
/// in the next `set_cursor` request. Clients commonly commit the cursor buffer
/// before calling `set_cursor`, so the latter is kept in a small cache until the
/// role is assigned.
pub(super) fn capture_cursor_surface(state: &mut State, surface: &WlSurface, current: bool) {
    let scale = cursor_buffer_scale(surface);
    // A roleless surface may still become a normal window/subsurface later, so
    // only peek at its buffer. The selected cursor surface is owned by the
    // cursor role and can be consumed like any other compositor buffer.
    let update = if current {
        take_shm_update(surface)
    } else {
        peek_shm_update(surface)
    };
    match update {
        Some(ShmUpdate::Frame(copied)) => {
            let frame = CursorFrame {
                surface: surface.clone(),
                width: copied.width,
                height: copied.height,
                format: copied.format,
                pixels: copied.pixels,
                hotspot_x: 0.0,
                hotspot_y: 0.0,
                scale,
            }
            .with_logical_hotspot(surface);
            if current {
                state.cursor_surface_frame = Some(frame);
            } else {
                state.cursor_candidates.insert(surface.clone(), frame);
            }
            state.mark_dirty();
        }
        Some(ShmUpdate::Dmabuf(_, buffer)) => {
            // Cursor images are CPU-uploaded; a dmabuf cursor is not
            // supported yet. Release the client buffer and drop any stale
            // cursor frame so the previous image does not linger.
            buffer.release();
            if current {
                state.cursor_surface_frame = None;
            } else {
                state.cursor_candidates.remove(surface);
            }
            state.mark_dirty();
        }
        Some(ShmUpdate::Removed) => {
            if current {
                state.cursor_surface_frame = None;
            } else {
                state.cursor_candidates.remove(surface);
            }
            state.mark_dirty();
        }
        None => {}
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

/// A committed client buffer waiting for the presentation loop to turn it into
/// a texture. Shm frames carry copied pixels; dmabuf frames carry the imported
/// plane descriptors and keep the `wl_buffer` alive until the copy completes.
pub(crate) enum PendingFrame {
    Shm(ShmFrame),
    Dmabuf(DmabufFrame),
}

impl PendingFrame {
    pub(crate) fn object(&self) -> ObjectId {
        match self {
            Self::Shm(frame) => frame.object,
            Self::Dmabuf(frame) => frame.object,
        }
    }

    pub(crate) fn surface(&self) -> Option<&WlSurface> {
        match self {
            Self::Shm(frame) => frame.surface.as_ref(),
            Self::Dmabuf(frame) => frame.surface.as_ref(),
        }
    }
}

pub(crate) struct DmabufFrame {
    pub(crate) object: ObjectId,
    pub(crate) surface: Option<WlSurface>,
    pub(crate) image: DmabufImage,
    /// Released after the renderer has copied the dmabuf into an owned
    /// texture, or when the pending frame is discarded.
    pub(crate) _buffer: DmabufBuffer,
}

/// Releases the `wl_buffer` on drop so discarded frames cannot exhaust the
/// client's buffer pool. Smithay will not release a buffer that was taken from
/// `SurfaceAttributes` before `on_commit_buffer_handler`.
pub(crate) struct DmabufBuffer(Option<wl_buffer::WlBuffer>);

impl Drop for DmabufBuffer {
    fn drop(&mut self) {
        if let Some(buffer) = self.0.take() {
            buffer.release();
        }
    }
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
