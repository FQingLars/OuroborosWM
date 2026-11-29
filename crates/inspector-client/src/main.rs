//! Standalone GUI inspector for OuroborosWM.
//!
//! It speaks the same newline-delimited JSON protocol as the built-in overlay:
//! `tree`, `get`, `set`, `reset`, `ping`. Edits go through the compositor's
//! inline `User` cascade and are autosaved there, so this client never writes
//! `user.json` itself. Undo/redo is local to this GUI and only covers edits the
//! GUI itself sent.

use std::path::PathBuf;

mod app;
mod ipc;

use app::InspectorApp;

fn main() -> eframe::Result<()> {
    let startup = match startup_socket() {
        Ok(socket) => socket,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("OuroborosWM Inspector")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([720.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "OuroborosWM Inspector",
        options,
        Box::new(move |_cc| Ok(Box::new(InspectorApp::new(startup)))),
    )
}

/// `Some` only for an explicit `--socket` or `OUROBOROSWM_INSPECTOR_SOCKET`;
/// otherwise the GUI opens on its connect screen.
fn startup_socket() -> Result<Option<PathBuf>, String> {
    let mut args = std::env::args().skip(1);
    let mut socket = None;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--socket" => {
                socket = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--socket requires a path".to_owned())?,
                ));
            }
            "--help" | "-h" => {
                return Err("usage: ouroboroswm-inspector [--socket PATH]\n\
                     defaults to $OUROBOROSWM_INSPECTOR_SOCKET; without either the\n\
                     GUI starts on a connect screen (prefilled with\n\
                     $XDG_RUNTIME_DIR/ouroboroswm-inspector.sock)"
                    .to_owned());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    match socket {
        Some(socket) => ipc::normalize_socket_path(&socket.to_string_lossy())
            .map(Some)
            .ok_or_else(|| "socket path is empty".to_owned()),
        None => Ok(ipc::env_socket()),
    }
}
