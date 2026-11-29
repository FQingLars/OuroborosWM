//! Minimal `zwlr_screencopy_unstable_v1` client: captures one frame to PPM.
//!
//! Used to inspect what the compositor actually presents:
//! `WAYLAND_DISPLAY=wayland-1 cargo run -p ouroboroswm --example screencopy -- out.ppm`
//!
//! The frame is captured without the cursor by default; pass `--cursor` to
//! include it. Only `wl_shm` buffers are negotiated, matching the compositor's
//! screencopy implementation.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
};

#[derive(Default)]
struct State {
    shm_format: Option<wl_shm::Format>,
    width: u32,
    height: u32,
    stride: u32,
    buffer_done: bool,
    ready: bool,
    failed: bool,
}

macro_rules! noop_dispatch {
    ($interface:ty, $data:ty) => {
        impl Dispatch<$interface, $data> for State {
            fn event(
                _state: &mut Self,
                _proxy: &$interface,
                _event: <$interface as wayland_client::Proxy>::Event,
                _data: &$data,
                _conn: &Connection,
                _qh: &QueueHandle<Self>,
            ) {
            }
        }
    };
}

noop_dispatch!(wl_registry::WlRegistry, GlobalListContents);
noop_dispatch!(wl_shm::WlShm, ());
noop_dispatch!(wl_shm_pool::WlShmPool, ());
noop_dispatch!(wl_buffer::WlBuffer, ());
noop_dispatch!(wl_output::WlOutput, ());
noop_dispatch!(zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, ());

impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _frame: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        use zwlr_screencopy_frame_v1::Event;
        match event {
            Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                // An unknown enum value means the compositor announced a
                // format we cannot decode; fail instead of writing garbage.
                match format.into_result() {
                    Ok(format) => state.shm_format = Some(format),
                    Err(_) => state.failed = true,
                }
                state.width = width;
                state.height = height;
                state.stride = stride;
                // v1/v2 never send `buffer_done`; treat `buffer` as the go
                // signal for them.
                state.buffer_done = true;
            }
            Event::BufferDone => state.buffer_done = true,
            Event::Flags { .. } | Event::Damage { .. } | Event::LinuxDmabuf { .. } => {}
            Event::Ready { .. } => state.ready = true,
            Event::Failed => state.failed = true,
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut path = None;
    let mut overlay_cursor = false;
    for arg in args.by_ref() {
        if arg == "--cursor" {
            overlay_cursor = true;
        } else if path.is_none() {
            path = Some(arg);
        }
    }
    let path = path.unwrap_or_else(|| "/tmp/opencode/live.ppm".to_owned());

    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let qh = queue.handle();
    let mut state = State::default();

    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let manager: zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 =
        globals.bind(&qh, 1..=3, ())?;
    let output: wl_output::WlOutput = globals.bind(&qh, 1..=4, ())?;

    // Ask for the frame description first: the buffer can only be allocated
    // once the compositor announced its size and stride.
    let frame = manager.capture_output(i32::from(overlay_cursor), &output, &qh, ());
    while !state.buffer_done && !state.failed {
        queue.blocking_dispatch(&mut state)?;
    }
    if state.failed {
        return Err("screencopy: compositor failed the frame".into());
    }
    let format = state
        .shm_format
        .ok_or("screencopy: no shm buffer format announced")?;
    let (width, height, stride) = (state.width, state.height, state.stride);
    if width == 0 || height == 0 || stride < width * 4 {
        return Err(format!("screencopy: bad geometry {width}x{height} stride {stride}").into());
    }
    eprintln!(
        "screencopy: {width}x{height} stride={stride} format={format:?} cursor={overlay_cursor}"
    );

    let size = stride as usize * height as usize;
    let file = shm_file(size)?;
    let pool = shm.create_pool(file.as_fd(), size as i32, &qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        stride as i32,
        format,
        &qh,
        (),
    );
    frame.copy(&buffer);

    while !state.ready && !state.failed {
        queue.blocking_dispatch(&mut state)?;
    }
    if state.failed {
        return Err("screencopy: copy failed".into());
    }

    let pixels = read_pixels(&file, size)?;
    write_ppm(&path, &pixels, width, height, stride, format)?;
    eprintln!("screencopy: wrote {path}");
    drop(buffer);
    pool.destroy();
    std::thread::sleep(Duration::from_millis(20));
    let _ = connection.flush();
    Ok(())
}

fn read_pixels(file: &File, size: usize) -> std::io::Result<Vec<u8>> {
    let mut file = file.try_clone()?;
    file.seek(SeekFrom::Start(0))?;
    let mut pixels = vec![0_u8; size];
    file.read_exact(&mut pixels)?;
    Ok(pixels)
}

/// Converts an ARGB8888/XRGB8888 little-endian (BGRA byte order) frame into a
/// binary P6 PPM.
fn write_ppm(
    path: &str,
    pixels: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    format: wl_shm::Format,
) -> Result<(), Box<dyn std::error::Error>> {
    let format = match format {
        wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 => format,
        other => return Err(format!("screencopy: unsupported shm format {other:?}").into()),
    };
    let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for row in 0..height as usize {
        let base = row * stride as usize;
        for column in 0..width as usize {
            let px = base + column * 4;
            let (b, g, r) = (pixels[px], pixels[px + 1], pixels[px + 2]);
            // XRGB has no alpha; ARGB is composited by the compositor already,
            // so both are written opaque.
            let _ = format;
            rgb.extend_from_slice(&[r, g, b]);
        }
    }
    let mut out = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    write!(out, "P6\n{width} {height}\n255\n")?;
    out.write_all(&rgb)?;
    Ok(())
}

fn shm_file(size: usize) -> std::io::Result<File> {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path =
        std::env::temp_dir().join(format!("ouroboroswm-shot-{}-{unique}", std::process::id()));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    std::fs::remove_file(path)?;
    file.set_len(size as u64)?;
    Ok(file)
}
