//! Minimal clipboard smoke client.
//!
//! Start `target/debug/ouroboroswm --compositor` (or `--window`/`--drm`),
//! then:
//!
//! ```sh
//! WAYLAND_DISPLAY=wayland-N cargo run -p ouroboroswm --example clipboard_client -- set hello
//! WAYLAND_DISPLAY=wayland-N cargo run -p ouroboroswm --example clipboard_client -- get
//! ```
//!
//! `set` keeps running so the selection source stays alive; kill it after
//! `get` printed the text.

use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const MIME: &str = "text/plain;charset=utf-8";
const WIDTH: i32 = 8;
const HEIGHT: i32 = 8;

enum Mode {
    Set(String),
    Get,
}

struct State {
    mode: Mode,
    configured: bool,
    pending_offer: Option<wl_data_offer::WlDataOffer>,
    reader: Option<UnixStream>,
    printed: bool,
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
noop_dispatch!(wl_compositor::WlCompositor, ());
noop_dispatch!(wl_shm::WlShm, ());
noop_dispatch!(wl_shm_pool::WlShmPool, ());
noop_dispatch!(wl_buffer::WlBuffer, ());
noop_dispatch!(wl_surface::WlSurface, ());
noop_dispatch!(wl_seat::WlSeat, ());
noop_dispatch!(wl_data_device_manager::WlDataDeviceManager, ());
noop_dispatch!(wl_data_offer::WlDataOffer, ());

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(
        _state: &mut Self,
        xdg: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            xdg.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    fn event(
        _state: &mut Self,
        _toplevel: &xdg_toplevel::XdgToplevel,
        _event: xdg_toplevel::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    wayland_client::event_created_child!(State, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ())
    ]);

    fn event(
        state: &mut Self,
        _device: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => state.pending_offer = Some(id),
            wl_data_device::Event::Selection { .. } => {
                let Some(offer) = state.pending_offer.take() else {
                    return;
                };
                let (reader, writer) = match UnixStream::pair() {
                    Ok(pair) => pair,
                    Err(error) => {
                        eprintln!("clipboard-client: pipe: {error}");
                        return;
                    }
                };
                offer.receive(MIME.into(), writer.as_fd());
                if let Err(error) = reader.set_read_timeout(Some(Duration::from_secs(2))) {
                    eprintln!("clipboard-client: timeout setup: {error}");
                    return;
                }
                state.reader = Some(reader);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for State {
    fn event(
        state: &mut Self,
        _source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_data_source::Event::Send { fd, .. } = event {
            write_selection(state, fd);
        }
    }
}

fn write_selection(state: &mut State, fd: OwnedFd) {
    let Mode::Set(text) = &state.mode else {
        return;
    };
    let mut file = std::fs::File::from(fd);
    if let Err(error) = file.write_all(text.as_bytes()) {
        eprintln!("clipboard-client: write selection: {error}");
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mode = match (args.next().as_deref(), args.next()) {
        (Some("set"), Some(text)) => Mode::Set(text),
        (Some("get"), None) => Mode::Get,
        _ => {
            eprintln!("usage: clipboard_client set <text> | clipboard_client get");
            std::process::exit(2);
        }
    };
    let is_set = matches!(mode, Mode::Set(_));

    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let qh = queue.handle();

    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=6, ())?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let xdg: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=9, ())?;
    let manager: wl_data_device_manager::WlDataDeviceManager = globals.bind(&qh, 1..=3, ())?;
    let device = manager.get_data_device(&seat, &qh, ());

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = xdg.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(if is_set {
        "clipboard-set".into()
    } else {
        "clipboard-get".into()
    });
    surface.commit();

    let mut state = State {
        mode,
        configured: false,
        pending_offer: None,
        reader: None,
        printed: false,
    };
    while !state.configured {
        queue.blocking_dispatch(&mut state)?;
    }

    attach_buffer(&compositor, &shm, &surface, &qh)?;
    connection.flush()?;

    if is_set {
        let source = manager.create_data_source(&qh, ());
        source.offer(MIME.into());
        device.set_selection(Some(&source), 0);
        connection.flush()?;
        eprintln!("clipboard-client: selection set, waiting");
        loop {
            queue.blocking_dispatch(&mut state)?;
        }
    }

    for _ in 0..20 {
        queue.roundtrip(&mut state)?;
        if let Some(mut reader) = state.reader.take() {
            let mut text = String::new();
            reader.read_to_string(&mut text)?;
            println!("{text}");
            state.printed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if !state.printed {
        eprintln!("clipboard-client: no selection");
        std::process::exit(1);
    }
    Ok(())
}

fn attach_buffer(
    compositor: &wl_compositor::WlCompositor,
    shm: &wl_shm::WlShm,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<State>,
) -> Result<(), Box<dyn std::error::Error>> {
    let stride = WIDTH * 4;
    let size = (stride * HEIGHT) as usize;
    let file = shm_file(size)?;
    let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
    let buffer = pool.create_buffer(0, WIDTH, HEIGHT, stride, wl_shm::Format::Xrgb8888, qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage(0, 0, WIDTH, HEIGHT);
    surface.commit();
    // The pool and buffer stay alive for the lifetime of the process.
    std::mem::forget(pool);
    std::mem::forget(buffer);
    let _ = compositor;
    Ok(())
}

fn shm_file(size: usize) -> std::io::Result<std::fs::File> {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "ouroboroswm-clipboard-{}-{unique}",
        std::process::id()
    ));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    let _ = std::fs::remove_file(path);
    file.set_len(size as u64)?;
    file.write_all_at(&vec![0u8; size], 0)?;
    Ok(file)
}
