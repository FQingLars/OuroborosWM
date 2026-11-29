//! Minimal xdg-shell client that commits one XRGB8888 shm buffer.
//!
//! Used to smoke-test `ouroboroswm --capture`: run the compositor, then:
//! `WAYLAND_DISPLAY=wayland-N cargo run -p ouroboroswm --example shm_client`.

use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const WIDTH: i32 = 320;
const HEIGHT: i32 = 200;

#[derive(Default)]
struct State {
    configured: bool,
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let qh = queue.handle();

    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=6, ())?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let xdg: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ())?;

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = xdg.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title("shm-client".into());
    surface.commit();

    let mut state = State::default();
    while !state.configured {
        queue.blocking_dispatch(&mut state)?;
    }
    eprintln!("shm-client: configured");

    let stride = WIDTH * 4;
    let size = (stride * HEIGHT) as usize;
    let file = shm_file(size)?;
    let row = [0u8, 0, 255, 255].repeat(WIDTH as usize);
    for y in 0..HEIGHT {
        file.write_all_at(&row, (y * stride) as u64)?;
    }

    let pool = shm.create_pool(file.as_fd(), size as i32, &qh, ());
    let buffer = pool.create_buffer(0, WIDTH, HEIGHT, stride, wl_shm::Format::Xrgb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage(0, 0, WIDTH, HEIGHT);
    surface.commit();
    connection.flush()?;
    eprintln!("shm-client: buffer committed");

    // The compositor writes the capture and exits; no need to keep dispatching.
    std::thread::sleep(Duration::from_millis(300));
    eprintln!("shm-client: done");

    pool.destroy();
    Ok(())
}

fn shm_file(size: usize) -> std::io::Result<std::fs::File> {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path =
        std::env::temp_dir().join(format!("ouroboroswm-shm-{}-{unique}", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    std::fs::remove_file(path)?;
    file.set_len(size as u64)?;
    Ok(file)
}
