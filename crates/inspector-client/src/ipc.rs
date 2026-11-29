//! Background JSON-lines client for the compositor inspector socket.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

pub const SOCKET_ENV: &str = "OUROBOROSWM_INSPECTOR_SOCKET";
const RETRY_DELAY: Duration = Duration::from_millis(500);
const READ_TIMEOUT: Duration = Duration::from_millis(50);
const STOP_CHECK: Duration = Duration::from_millis(25);

/// Unsolicited server event. The server does not have to emit them; the client
/// keeps polling as a fallback.
#[derive(Clone, Debug, PartialEq)]
pub struct Notification {
    /// `tree_changed`, `object_changed`, or any future event name.
    pub event: String,
    /// Object path for object-scoped events.
    pub path: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Event {
    Connected,
    Disconnected(String),
    Response(Value),
    Notification(Notification),
    /// A line the client could not understand. The connection stays open.
    Warning(String),
}

/// One parsed socket line: either a reply to a request or a push event.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Line {
    Response(Value),
    Notification(Notification),
}

/// Parses one JSON line. Replies always carry an `id` key (possibly `null`);
/// unsolicited events carry an `event` string and no `id`.
pub(crate) fn parse_line(line: &str) -> Result<Line, String> {
    let value: Value =
        serde_json::from_str(line).map_err(|error| format!("invalid response: {error}"))?;
    if value.get("id").is_none()
        && let Some(event) = value.get("event").and_then(Value::as_str)
    {
        return Ok(Line::Notification(Notification {
            event: event.to_owned(),
            path: value.get("path").and_then(Value::as_str).map(str::to_owned),
        }));
    }
    Ok(Line::Response(value))
}

/// Session to the compositor. A worker thread owns the socket, so the GUI
/// never blocks on connect/read/write, and reconnects when the compositor
/// restarts.
pub struct IpcClient {
    socket: PathBuf,
    requests: Sender<Vec<u8>>,
    events: Receiver<Event>,
    next_id: u64,
    stop: Arc<AtomicBool>,
}

impl IpcClient {
    #[must_use]
    pub fn spawn(socket: PathBuf) -> Self {
        let (requests, request_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let path = socket.clone();
        thread::Builder::new()
            .name("inspector-ipc".into())
            .spawn(move || run(path, request_rx, event_tx, worker_stop))
            .expect("cannot spawn inspector IPC thread");
        Self {
            socket,
            requests,
            events,
            next_id: 1,
            stop,
        }
    }

    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Asks the worker to stop. Used when switching to another socket before
    /// the client is dropped.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn request(
        &mut self,
        method: &str,
        path: Option<&str>,
        property: Option<&str>,
        value: Option<Value>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let mut request = json!({"id": id, "method": method});
        if let Some(path) = path {
            request["path"] = json!(path);
        }
        if let Some(property) = property {
            request["property"] = json!(property);
        }
        if let Some(value) = value {
            request["value"] = value;
        }
        let _ = self.requests.send(request.to_string().into_bytes());
        id
    }

    pub fn poll(&self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        events
    }
}

impl Drop for IpcClient {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(path: PathBuf, requests: Receiver<Vec<u8>>, events: Sender<Event>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        let mut stream = match UnixStream::connect(&path) {
            Ok(stream) => stream,
            Err(error) => {
                if events
                    .send(Event::Disconnected(format!(
                        "cannot connect to {}: {error}",
                        path.display()
                    )))
                    .is_err()
                {
                    return;
                }
                if sleep_or_stop(&stop, RETRY_DELAY) {
                    return;
                }
                continue;
            }
        };
        if events.send(Event::Connected).is_err() {
            return;
        }
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let mut pending = Vec::<u8>::new();
        let mut buffer = [0_u8; 8192];
        let mut alive = true;
        while alive && !stop.load(Ordering::Relaxed) {
            loop {
                match requests.try_recv() {
                    Ok(line) => {
                        if stream.write_all(&line).is_err() || stream.write_all(b"\n").is_err() {
                            alive = false;
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            if !alive {
                break;
            }
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    pending.extend_from_slice(&buffer[..read]);
                    while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
                        let line = pending.drain(..=position).collect::<Vec<_>>();
                        let line = String::from_utf8_lossy(&line[..line.len().saturating_sub(1)]);
                        match parse_line(&line) {
                            Ok(Line::Response(value)) => {
                                if events.send(Event::Response(value)).is_err() {
                                    return;
                                }
                            }
                            Ok(Line::Notification(notification)) => {
                                if events.send(Event::Notification(notification)).is_err() {
                                    return;
                                }
                            }
                            Err(error) => {
                                if events.send(Event::Warning(error)).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(error) => {
                    let _ = events.send(Event::Disconnected(error.to_string()));
                    break;
                }
            }
        }
        if events
            .send(Event::Disconnected("connection closed".into()))
            .is_err()
        {
            return;
        }
        if sleep_or_stop(&stop, RETRY_DELAY) {
            return;
        }
    }
}

/// Sleeps in small chunks so switching sockets does not wait for the full
/// reconnect delay.
fn sleep_or_stop(stop: &AtomicBool, duration: Duration) -> bool {
    let mut remaining = duration;
    while remaining > Duration::ZERO {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        let chunk = remaining.min(STOP_CHECK);
        thread::sleep(chunk);
        remaining -= chunk;
    }
    stop.load(Ordering::Relaxed)
}

/// Socket from `OUROBOROSWM_INSPECTOR_SOCKET`, if it names one.
#[must_use]
pub fn env_socket() -> Option<PathBuf> {
    match std::env::var_os(SOCKET_ENV) {
        Some(value) if !value.is_empty() && value != "off" => Some(PathBuf::from(value)),
        _ => None,
    }
}

/// Conventional socket used when no explicit path was configured.
#[must_use]
pub fn conventional_socket() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join("ouroboroswm-inspector.sock")
}

/// Socket used by the server when `OUROBOROSWM_INSPECTOR_SOCKET` is unset.
#[must_use]
pub fn default_socket() -> PathBuf {
    env_socket().unwrap_or_else(conventional_socket)
}

/// Trims a user-supplied socket path and expands a leading `~` or `~/…`.
/// Accepts an optional `unix:` scheme because other inspector tooling uses it.
/// Returns `None` for an empty path or an unresolvable home directory.
#[must_use]
pub fn expand_socket_path(input: &str, home: Option<&Path>) -> Option<PathBuf> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let trimmed = trimmed.strip_prefix("unix:").unwrap_or(trimmed).trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home.map(|home| home.join(rest));
    }
    Some(PathBuf::from(trimmed))
}

/// [`expand_socket_path`] with `$HOME` taken from the environment.
#[must_use]
pub fn normalize_socket_path(input: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    expand_socket_path(input, home.as_deref())
}

#[cfg(test)]
mod tests {
    use super::{Event, IpcClient, Line, Notification, expand_socket_path, parse_line};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn socket_path() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let counter = NEXT.fetch_add(1, Ordering::Relaxed);
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ouroboroswm-ipc-test-{}-{unique}-{counter}.sock",
            std::process::id()
        ))
    }

    #[test]
    fn notifications_are_lines_without_ids() {
        assert_eq!(
            parse_line(r#"{"event":"tree_changed"}"#).unwrap(),
            Line::Notification(Notification {
                event: "tree_changed".into(),
                path: None,
            })
        );
        assert_eq!(
            parse_line(r#"{"event":"object_changed","path":"panel"}"#).unwrap(),
            Line::Notification(Notification {
                event: "object_changed".into(),
                path: Some("panel".into()),
            })
        );
        assert!(matches!(
            parse_line(r#"{"id":1,"ok":true,"result":{}}"#).unwrap(),
            Line::Response(_)
        ));
        // `id: null` is still a reply: error responses carry it.
        assert!(matches!(
            parse_line(r#"{"id":null,"ok":false,"error":"boom"}"#).unwrap(),
            Line::Response(_)
        ));
        assert!(parse_line("{not json").is_err());
    }

    #[test]
    fn socket_paths_are_trimmed_and_expanded() {
        let home = Path::new("/home/inspector");
        assert_eq!(
            expand_socket_path("  /tmp/inspector.sock  ", None),
            Some(PathBuf::from("/tmp/inspector.sock"))
        );
        assert_eq!(
            expand_socket_path("unix:/tmp/inspector.sock", None),
            Some(PathBuf::from("/tmp/inspector.sock"))
        );
        assert_eq!(
            expand_socket_path("~/run/inspector.sock", Some(home)),
            Some(PathBuf::from("/home/inspector/run/inspector.sock"))
        );
        assert_eq!(
            expand_socket_path("~", Some(home)),
            Some(PathBuf::from("/home/inspector"))
        );
        assert_eq!(expand_socket_path("~/run", None), None);
        assert_eq!(expand_socket_path("", Some(home)), None);
        assert_eq!(expand_socket_path("unix:", None), None);
        assert_eq!(
            expand_socket_path("relative.sock", None),
            Some(PathBuf::from("relative.sock"))
        );
    }

    #[test]
    fn client_sends_requests_and_reads_responses() {
        let path = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert!(line.contains("\"method\":\"ping\""));
            stream
                .write_all(b"{\"id\":1,\"ok\":true,\"result\":{\"format_version\":1}}\n")
                .unwrap();
            std::thread::sleep(Duration::from_millis(100));
        });
        let mut client = IpcClient::spawn(path.clone());
        let deadline = Instant::now() + Duration::from_secs(2);
        while !client
            .poll()
            .iter()
            .any(|event| matches!(event, Event::Connected))
        {
            assert!(Instant::now() < deadline, "client did not connect");
            std::thread::sleep(Duration::from_millis(10));
        }
        client.request("ping", None, None, None);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if client
                .poll()
                .iter()
                .any(|event| matches!(event, Event::Response(response) if response["ok"] == true))
            {
                break;
            }
            assert!(Instant::now() < deadline, "no response");
            std::thread::sleep(Duration::from_millis(10));
        }
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn client_forwards_unsolicited_events() {
        let path = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .write_all(b"{\"event\":\"object_changed\",\"path\":\"panel\"}\n")
                .unwrap();
            std::thread::sleep(Duration::from_millis(100));
        });
        let client = IpcClient::spawn(path.clone());
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut connected = false;
        let mut notified = false;
        while Instant::now() < deadline {
            for event in client.poll() {
                match event {
                    Event::Connected => connected = true,
                    Event::Notification(notification) => {
                        assert_eq!(notification.event, "object_changed");
                        assert_eq!(notification.path.as_deref(), Some("panel"));
                        notified = true;
                    }
                    _ => {}
                }
            }
            if connected && notified {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(connected, "client did not connect");
        assert!(notified, "notification was not forwarded");
        drop(client);
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }
}
