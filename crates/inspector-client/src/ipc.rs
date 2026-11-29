//! Background JSON-lines client for the compositor inspector socket.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

pub const SOCKET_ENV: &str = "OUROBOROSWM_INSPECTOR_SOCKET";
const RETRY_DELAY: Duration = Duration::from_millis(500);
const READ_TIMEOUT: Duration = Duration::from_millis(50);

#[derive(Clone, Debug)]
pub enum Event {
    Connected,
    Disconnected(String),
    Response(Value),
}

/// Session to the compositor. A worker thread owns the socket, so the GUI
/// never blocks on connect/read/write, and reconnects when the compositor
/// restarts.
pub struct IpcClient {
    socket: PathBuf,
    requests: Sender<Vec<u8>>,
    events: Receiver<Event>,
    next_id: u64,
}

impl IpcClient {
    #[must_use]
    pub fn spawn(socket: PathBuf) -> Self {
        let (requests, request_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let path = socket.clone();
        thread::Builder::new()
            .name("inspector-ipc".into())
            .spawn(move || run(path, request_rx, event_tx))
            .expect("cannot spawn inspector IPC thread");
        Self {
            socket,
            requests,
            events,
            next_id: 1,
        }
    }

    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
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

fn run(path: PathBuf, requests: Receiver<Vec<u8>>, events: Sender<Event>) {
    loop {
        let mut stream = match UnixStream::connect(&path) {
            Ok(stream) => stream,
            Err(error) => {
                let _ = events.send(Event::Disconnected(format!(
                    "cannot connect to {}: {error}",
                    path.display()
                )));
                thread::sleep(RETRY_DELAY);
                continue;
            }
        };
        let _ = events.send(Event::Connected);
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let mut pending = Vec::<u8>::new();
        let mut buffer = [0_u8; 8192];
        loop {
            while let Ok(line) = requests.try_recv() {
                if stream.write_all(&line).is_err() || stream.write_all(b"\n").is_err() {
                    break;
                }
            }
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    pending.extend_from_slice(&buffer[..read]);
                    while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
                        let line = pending.drain(..=position).collect::<Vec<_>>();
                        let line = String::from_utf8_lossy(&line[..line.len().saturating_sub(1)]);
                        match serde_json::from_str::<Value>(&line) {
                            Ok(value) => {
                                let _ = events.send(Event::Response(value));
                            }
                            Err(error) => {
                                let _ = events.send(Event::Disconnected(format!(
                                    "invalid response: {error}"
                                )));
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
        let _ = events.send(Event::Disconnected("connection closed".into()));
        thread::sleep(RETRY_DELAY);
    }
}

/// Socket used by the server when `OUROBOROSWM_INSPECTOR_SOCKET` is unset.
#[must_use]
pub fn default_socket() -> PathBuf {
    match std::env::var_os(SOCKET_ENV) {
        Some(value) if !value.is_empty() && value != "off" => PathBuf::from(value),
        _ => {
            let dir = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"));
            dir.join("ouroboroswm-inspector.sock")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Event, IpcClient};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn socket_path() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ouroboroswm-ipc-test-{}-{unique}.sock",
            std::process::id()
        ))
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
}
