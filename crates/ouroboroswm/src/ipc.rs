//! External inspector IPC.
//!
//! A small newline-delimited JSON server on a Unix socket. It exposes the same
//! source/computed view as the built-in overlay and edits go through the same
//! `set_style_attribute` path (inline cascade + autosave). There is no separate
//! privileged API: external clients see exactly what the overlay sees.
//!
//! Requests:
//! ```json
//! {"id":1,"method":"tree"}
//! {"id":2,"method":"get","path":"panel/button:menu"}
//! {"id":3,"method":"set","path":"panel","property":"background","value":"#ff0000"}
//! {"id":4,"method":"reset","path":"panel","property":"background"}
//! {"id":5,"method":"ping"}
//! ```

use std::collections::VecDeque;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};

use ouroboroswm_inspect::{ObjectPath, VIEW_FORMAT_VERSION};

use crate::workspace::Workspace;

pub const INSPECTOR_SOCKET_ENV: &str = "OUROBOROSWM_INSPECTOR_SOCKET";
const MAX_CLIENTS: usize = 32;
const MAX_LINE: usize = 256 * 1024;

/// Default socket: `$XDG_RUNTIME_DIR/ouroboroswm-inspector.sock`, with a
/// `/tmp` fallback for containers that do not set the runtime dir. Set
/// `OUROBOROSWM_INSPECTOR_SOCKET=off` to disable the server.
#[must_use]
pub fn default_socket_path() -> Option<PathBuf> {
    match std::env::var_os(INSPECTOR_SOCKET_ENV) {
        Some(value) if value == "off" || value.is_empty() => None,
        Some(value) => Some(PathBuf::from(value)),
        None => {
            let dir = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"));
            Some(dir.join("ouroboroswm-inspector.sock"))
        }
    }
}

#[derive(Debug, Deserialize)]
struct Request {
    #[serde(default)]
    id: Option<u64>,
    method: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    property: Option<String>,
    #[serde(default)]
    value: Option<Value>,
}

struct Client {
    stream: UnixStream,
    input: Vec<u8>,
    output: VecDeque<u8>,
    closing: bool,
}

impl Client {
    fn new(stream: UnixStream) -> std::io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            input: Vec::new(),
            output: VecDeque::new(),
            closing: false,
        })
    }

    /// Returns false when the connection should be dropped.
    fn poll(&mut self, workspace: &mut Workspace, changed: &mut bool) -> bool {
        let mut buffer = [0_u8; 8192];
        loop {
            match self.stream.read(&mut buffer) {
                Ok(0) => {
                    self.closing = true;
                    break;
                }
                Ok(read) => {
                    self.input.extend_from_slice(&buffer[..read]);
                    if self.input.len() > MAX_LINE * 4 {
                        self.reply(error_response(None, "request is too large"));
                        self.input.clear();
                        self.closing = true;
                        break;
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return false,
            }
        }
        while let Some(position) = self.input.iter().position(|byte| *byte == b'\n') {
            let line = self.input.drain(..=position).collect::<Vec<_>>();
            let line = String::from_utf8_lossy(&line[..line.len().saturating_sub(1)]);
            if line.len() > MAX_LINE {
                self.reply(error_response(None, "request is too large"));
                continue;
            }
            let (response, request_changed) = handle_request(workspace, &line);
            *changed |= request_changed;
            self.reply(response);
        }
        while !self.output.is_empty() {
            let buffer = self.output.make_contiguous();
            match self.stream.write(buffer) {
                Ok(0) => return false,
                Ok(written) => {
                    self.output.drain(..written);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return false,
            }
        }
        !self.closing || !self.output.is_empty()
    }

    fn reply(&mut self, response: Value) {
        let mut line = response.to_string();
        line.push('\n');
        self.output.extend(line.into_bytes());
    }
}

/// Nonblocking Unix-socket server owned by `Protocol` and polled from the
/// compositor loop.
pub struct InspectorServer {
    listener: UnixListener,
    path: PathBuf,
    clients: Vec<Client>,
}

impl InspectorServer {
    pub fn new() -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let Some(path) = default_socket_path() else {
            return Ok(None);
        };
        Ok(Some(Self::new_at(path)?))
    }

    pub fn new_at(path: PathBuf) -> Result<Self, Box<dyn std::error::Error>> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if metadata.file_type().is_socket() {
                fs::remove_file(&path)?;
            } else {
                return Err(format!("{} exists and is not a socket", path.display()).into());
            }
        }
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            listener,
            path,
            clients: Vec::new(),
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accepts connections, processes complete requests and flushes replies.
    /// Returns true when an edit changed the workspace.
    pub fn poll(&mut self, workspace: &mut Workspace) -> bool {
        for _ in 0..8 {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if self.clients.len() < MAX_CLIENTS
                        && let Ok(client) = Client::new(stream)
                    {
                        self.clients.push(client);
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        let mut changed = false;
        let mut index = 0;
        while index < self.clients.len() {
            if self.clients[index].poll(workspace, &mut changed) {
                index += 1;
            } else {
                self.clients.remove(index);
            }
        }
        if changed {
            let event = json!({"event": "tree_changed"});
            for client in &mut self.clients {
                client.reply(event.clone());
            }
        }
        changed
    }
}

impl Drop for InspectorServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn error_response(id: Option<u64>, message: impl Into<String>) -> Value {
    json!({"id": id, "ok": false, "error": message.into()})
}

/// Handles one JSON line. Kept free of socket I/O so it can be tested directly.
pub(crate) fn handle_request(workspace: &mut Workspace, line: &str) -> (Value, bool) {
    let request: Request = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(error) => {
            return (
                error_response(None, format!("invalid json: {error}")),
                false,
            );
        }
    };
    let id = request.id;
    let mut changed = false;
    let result = match request.method.as_str() {
        "ping" => Ok(json!({
            "ok": true,
            "format_version": VIEW_FORMAT_VERSION,
            "protocol": "ouroboroswm-inspector",
            "protocol_version": 1,
            "features": ["tree", "get", "set", "reset", "push"],
            "socket": default_socket_path().map(|path| path.display().to_string()),
            "time_ms": SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        })),
        "subscribe" => Ok(json!({"subscribed": true, "event": "tree_changed"})),
        "tree" => workspace
            .tree_view()
            .map(|tree| json!(tree))
            .map_err(|error| error.to_string()),
        "get" => {
            let path = request.path.as_deref().and_then(ObjectPath::parse);
            match path {
                Some(path) => workspace
                    .object_by_path(&path)
                    .and_then(|object| workspace.object_view(object))
                    .map(|object| json!(object))
                    .map_err(|error| error.to_string()),
                None => Err("missing or malformed path".into()),
            }
        }
        "set" => match (
            request.path.as_deref().and_then(ObjectPath::parse),
            request.property.as_deref(),
            request.value,
        ) {
            (Some(path), Some(property), Some(value)) => {
                let result = workspace.object_by_path(&path).and_then(|object| {
                    workspace.set_inspector_attribute(object, property, value)?;
                    workspace.refresh_inspector()?;
                    workspace.object_view(object)
                });
                result
                    .map(|object| {
                        changed = true;
                        json!(object)
                    })
                    .map_err(|error| error.to_string())
            }
            _ => Err("set requires path, property and value".into()),
        },
        "reset" => match (
            request.path.as_deref().and_then(ObjectPath::parse),
            request.property.as_deref(),
        ) {
            (Some(path), Some(property)) => {
                let result = workspace.object_by_path(&path).and_then(|object| {
                    workspace.reset_inspector_attribute(object, property)?;
                    workspace.object_view(object)
                });
                result
                    .map(|object| {
                        changed = true;
                        json!(object)
                    })
                    .map_err(|error| error.to_string())
            }
            _ => Err("reset requires path and property".into()),
        },
        other => Err(format!("unknown method: {other}")),
    };
    match result {
        Ok(value) => (json!({"id": id, "ok": true, "result": value}), changed),
        Err(error) => (error_response(id, error.to_string()), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::DesktopConfig;
    use ouroboroswm_core::Rect;
    use std::time::Duration;

    fn desktop() -> DesktopConfig {
        DesktopConfig {
            name: "ipc".into(),
            width: 800.0,
            height: 600.0,
            panel_height: 32.0,
            background: "#11111b".into(),
            panel_background: "#1e1e2e".into(),
            panel_foreground: "#cdd6f4".into(),
            focus_border: "#89b4fa".into(),
            focus_width: 2.0,
            scale: 1.0,
            output_scales: std::collections::BTreeMap::new(),
            wallpaper: None,
        }
    }

    fn request(workspace: &mut Workspace, value: Value) -> Value {
        let (response, _) = handle_request(workspace, &value.to_string());
        response
    }

    #[test]
    fn tree_and_get_expose_stable_paths() {
        let mut workspace = Workspace::new(&desktop()).unwrap();
        let menu = workspace
            .tree
            .preorder()
            .into_iter()
            .find(|id| workspace.object_name(*id) == Some("menu"))
            .unwrap();
        let path = workspace.object_path_key(menu).unwrap();
        assert_eq!(path, "panel/button:menu");

        let tree = request(&mut workspace, json!({"id": 1, "method": "tree"}));
        assert_eq!(tree["ok"], true);
        let objects = tree["result"]["objects"].as_array().unwrap();
        assert!(objects.iter().any(|object| object["path"] == path));

        let object = request(
            &mut workspace,
            json!({"id": 2, "method": "get", "path": path}),
        );
        assert_eq!(object["ok"], true);
        assert_eq!(object["result"]["path"], path);
        assert_eq!(object["result"]["type_name"], "button");
        assert!(object["result"]["attributes"].as_array().unwrap().len() > 2);
    }

    #[test]
    fn set_and_reset_edit_by_path_and_persist() {
        let mut workspace = Workspace::new(&desktop()).unwrap();
        let menu = workspace
            .tree
            .preorder()
            .into_iter()
            .find(|id| workspace.object_name(*id) == Some("menu"))
            .unwrap();
        let path = workspace.object_path_key(menu).unwrap();

        let set = request(
            &mut workspace,
            json!({"id": 3, "method": "set", "path": path, "property": "background", "value": "#123456"}),
        );
        assert_eq!(set["ok"], true);
        let attributes = set["result"]["attributes"].as_array().unwrap();
        let background = attributes
            .iter()
            .find(|attribute| attribute["name"] == "background")
            .unwrap();
        assert_eq!(background["source"], "#123456");
        assert_eq!(background["computed"], "#123456");
        assert_eq!(background["overridden"], true);
        assert_eq!(
            workspace.overrides().get(&path).unwrap()["background"],
            "#123456"
        );

        let reset = request(
            &mut workspace,
            json!({"id": 4, "method": "reset", "path": path, "property": "background"}),
        );
        assert_eq!(reset["ok"], true);
        assert!(workspace.overrides().get(&path).is_none());
    }

    #[test]
    fn malformed_requests_report_errors_without_panicking() {
        let mut workspace = Workspace::new(&desktop()).unwrap();
        let (response, _) = handle_request(&mut workspace, "{not json");
        assert_eq!(response["ok"], false);
        assert!(response["error"].as_str().unwrap().contains("invalid json"));

        let response = request(&mut workspace, json!({"id": 5, "method": "nope"}));
        assert_eq!(response["ok"], false);
        assert!(
            response["error"]
                .as_str()
                .unwrap()
                .contains("unknown method")
        );

        let response = request(&mut workspace, json!({"id": 6, "method": "set"}));
        assert_eq!(response["ok"], false);
        assert!(
            response["error"]
                .as_str()
                .unwrap()
                .contains("requires path")
        );

        let response = request(
            &mut workspace,
            json!({"id": 7, "method": "get", "path": "missing/thing"}),
        );
        assert_eq!(response["ok"], false);
    }

    #[test]
    fn resolve_roundtrips_nested_paths() {
        let mut workspace = Workspace::new(&desktop()).unwrap();
        let extra = workspace
            .shell
            .spawn_text(
                &mut workspace.tree,
                Some(workspace.panel),
                Rect::new(1.0, 2.0, 3.0, 4.0),
            )
            .unwrap();
        let key = workspace.object_path_key(extra).unwrap();
        let path = ObjectPath::parse(&key).unwrap();
        assert_eq!(workspace.object_by_path(&path).unwrap(), extra);
    }

    #[test]
    fn edits_broadcast_a_tree_changed_event() {
        let path = std::env::temp_dir().join(format!(
            "ouroboroswm-ipc-push-{}-{}.sock",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut server = InspectorServer::new_at(path.clone()).unwrap();
        let mut workspace = Workspace::new(&desktop()).unwrap();
        let mut writer = UnixStream::connect(&path).unwrap();
        let mut reader = UnixStream::connect(&path).unwrap();
        writer.set_nonblocking(true).unwrap();
        reader.set_nonblocking(true).unwrap();
        for _ in 0..20 {
            server.poll(&mut workspace);
            std::thread::sleep(Duration::from_millis(5));
        }
        writer
            .write_all(
                b"{\"id\":7,\"method\":\"set\",\"path\":\"panel\",\"property\":\"background\",\"value\":\"#123456\"}\n",
            )
            .unwrap();

        let mut event_bytes = Vec::new();
        for _ in 0..100 {
            server.poll(&mut workspace);
            let mut buffer = [0_u8; 4096];
            if let Ok(read) = reader.read(&mut buffer)
                && read > 0
            {
                event_bytes.extend_from_slice(&buffer[..read]);
                if event_bytes.contains(&b'\n') {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let line = String::from_utf8_lossy(&event_bytes);
        let event: Value = serde_json::from_str(line.lines().next().unwrap()).unwrap();
        assert_eq!(event["event"], "tree_changed");
        assert_eq!(
            workspace
                .tree_view()
                .unwrap()
                .objects
                .iter()
                .find(|object| object.path == "panel")
                .unwrap()
                .attributes
                .iter()
                .find(|attribute| attribute.name == "background")
                .unwrap()
                .computed,
            json!("#123456")
        );
        drop(writer);
        drop(reader);
        drop(server);
        assert!(!path.exists());
    }

    #[test]
    fn the_socket_roundtrips_a_request() {
        let path = std::env::temp_dir().join(format!(
            "ouroboroswm-ipc-{}-{}.sock",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut server = InspectorServer::new_at(path.clone()).unwrap();
        let mut workspace = Workspace::new(&desktop()).unwrap();
        let mut stream = UnixStream::connect(&path).unwrap();
        stream.set_nonblocking(true).unwrap();
        stream
            .write_all(b"{\"id\":1,\"method\":\"ping\"}\n")
            .unwrap();

        let mut received = Vec::new();
        for _ in 0..100 {
            server.poll(&mut workspace);
            let mut buffer = [0_u8; 4096];
            match stream.read(&mut buffer) {
                Ok(read) if read > 0 => {
                    received.extend_from_slice(&buffer[..read]);
                    if received.contains(&b'\n') {
                        break;
                    }
                }
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        let response: Value = serde_json::from_slice(&received).unwrap();
        assert_eq!(response["ok"], true);
        assert_eq!(response["result"]["format_version"], VIEW_FORMAT_VERSION);
        drop(stream);
        drop(server);
        assert!(!path.exists());
    }
}
