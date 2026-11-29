//! Inspector window: a tree of scene objects and an editable attribute pane.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;
use serde_json::{Value, json};

use ouroboroswm_inspect::{AttributeView, ObjectView, TreeView};

use crate::ipc::{Event, IpcClient, Notification, default_socket, normalize_socket_path};

const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Fallback polling slows down once the server has sent at least one push
/// event; notifications refresh immediately.
const PUSH_POLL_INTERVAL: Duration = Duration::from_millis(1000);
const UI_TICK: Duration = Duration::from_millis(250);
const HISTORY_LIMIT: usize = 128;

const ACCENT: egui::Color32 = egui::Color32::from_rgb(137, 180, 250);
const WARNING: egui::Color32 = egui::Color32::from_rgb(250, 179, 135);
const DANGER: egui::Color32 = egui::Color32::LIGHT_RED;

/// One successful `set` made by this client. The GUI never pretends to undo
/// server-side or Lua-side changes, so only edits listed here are reversible.
#[derive(Clone, Debug, PartialEq)]
struct EditRecord {
    path: String,
    property: String,
    /// Effective source value before the edit.
    previous: Value,
    /// Value sent by the edit.
    new: Value,
}

impl EditRecord {
    fn key(&self) -> (String, String) {
        (self.path.clone(), self.property.clone())
    }

    fn describe(&self) -> String {
        format!(
            "{}: {} → {}",
            self.property,
            format_value(&self.previous),
            format_value(&self.new)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryOp {
    Edit,
    Undo,
    Redo,
}

/// Local undo/redo stack. Entries move only after the server confirms the
/// request, so a rejected edit leaves history unchanged.
#[derive(Debug)]
struct History {
    undo: Vec<EditRecord>,
    redo: Vec<EditRecord>,
    limit: usize,
}

impl Default for History {
    fn default() -> Self {
        Self::new(HISTORY_LIMIT)
    }
}

impl History {
    fn new(limit: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            limit: limit.max(1),
        }
    }

    fn push(&mut self, record: EditRecord) {
        if self.undo.len() >= self.limit {
            self.undo.remove(0);
        }
        self.undo.push(record);
        self.redo.clear();
    }

    fn peek_undo(&self) -> Option<&EditRecord> {
        self.undo.last()
    }

    fn peek_redo(&self) -> Option<&EditRecord> {
        self.redo.last()
    }

    fn commit_undo(&mut self, record: &EditRecord) {
        if let Some(index) = self.undo.iter().rposition(|entry| entry == record) {
            let entry = self.undo.remove(index);
            self.redo.push(entry);
        }
    }

    fn commit_redo(&mut self, record: &EditRecord) {
        if let Some(index) = self.redo.iter().rposition(|entry| entry == record) {
            let entry = self.redo.remove(index);
            self.undo.push(entry);
        }
    }

    fn undo_len(&self) -> usize {
        self.undo.len()
    }

    fn redo_len(&self) -> usize {
        self.redo.len()
    }

    fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[derive(Debug)]
struct PendingEdit {
    record: EditRecord,
    op: HistoryOp,
}

/// Which views disagree with the schema default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DefaultDiff {
    None,
    Source,
    Computed,
    Both,
}

fn default_diff(attribute: &AttributeView) -> DefaultDiff {
    let source = attribute.source != attribute.default;
    let computed = attribute.computed != attribute.default;
    match (source, computed) {
        (false, false) => DefaultDiff::None,
        (true, false) => DefaultDiff::Source,
        (false, true) => DefaultDiff::Computed,
        (true, true) => DefaultDiff::Both,
    }
}

fn diff_summary(diff: DefaultDiff) -> Option<&'static str> {
    match diff {
        DefaultDiff::None => None,
        DefaultDiff::Source => Some("source differs from default"),
        DefaultDiff::Computed => Some("computed differs from default"),
        DefaultDiff::Both => Some("source and computed differ from default"),
    }
}

pub struct InspectorApp {
    ipc: Option<IpcClient>,
    tree: Option<TreeView>,
    selected: Option<String>,
    search: String,
    status: String,
    connected: bool,
    last_poll: Instant,
    tree_request: Option<u64>,
    get_requests: HashMap<u64, String>,
    pending_edits: HashMap<u64, PendingEdit>,
    history: History,
    edit_buffers: HashMap<(String, String), String>,
    edit_errors: HashMap<(String, String), String>,
    object_count: usize,
    socket_input: String,
    socket_editor_open: bool,
    connect_error: Option<String>,
    push_active: bool,
    tree_dirty: bool,
    dirty_objects: HashSet<String>,
}

impl InspectorApp {
    /// `startup` is `Some` when `--socket` or `OUROBOROSWM_INSPECTOR_SOCKET`
    /// named a socket. Without one the app opens on a connect screen instead
    /// of guessing.
    pub fn new(startup: Option<PathBuf>) -> Self {
        let socket_input = startup.clone().unwrap_or_else(default_socket);
        let mut app = Self {
            ipc: None,
            tree: None,
            selected: None,
            search: String::new(),
            status: "not connected".to_owned(),
            connected: false,
            last_poll: Instant::now() - POLL_INTERVAL,
            tree_request: None,
            get_requests: HashMap::new(),
            pending_edits: HashMap::new(),
            history: History::default(),
            edit_buffers: HashMap::new(),
            edit_errors: HashMap::new(),
            object_count: 0,
            socket_input: socket_input.display().to_string(),
            socket_editor_open: false,
            connect_error: None,
            push_active: false,
            tree_dirty: false,
            dirty_objects: HashSet::new(),
        };
        if let Some(socket) = startup {
            app.connect_to(socket);
        }
        app
    }

    fn connect_to(&mut self, socket: PathBuf) {
        if let Some(old) = self.ipc.take() {
            old.stop();
        }
        self.socket_input = socket.display().to_string();
        self.ipc = Some(IpcClient::spawn(socket));
        self.connected = false;
        self.tree = None;
        self.selected = None;
        self.tree_request = None;
        self.get_requests.clear();
        self.pending_edits.clear();
        self.edit_buffers.clear();
        self.edit_errors.clear();
        // History refers to paths and values on the previous session.
        self.history.clear();
        self.object_count = 0;
        self.push_active = false;
        self.tree_dirty = false;
        self.dirty_objects.clear();
        self.connect_error = None;
        self.socket_editor_open = false;
        self.status = format!("connecting to {}", self.socket_input);
        self.last_poll = Instant::now() - POLL_INTERVAL;
    }

    fn connect_from_input(&mut self) {
        let Some(socket) = normalize_socket_path(&self.socket_input) else {
            self.connect_error = Some("socket path is empty".to_owned());
            return;
        };
        self.connect_to(socket);
    }

    fn socket_display(&self) -> String {
        self.ipc
            .as_ref()
            .map(|ipc| ipc.socket().display().to_string())
            .unwrap_or_else(|| self.socket_input.clone())
    }

    fn poll_interval(&self) -> Duration {
        if self.connected && self.push_active {
            PUSH_POLL_INTERVAL
        } else {
            POLL_INTERVAL
        }
    }

    fn request(
        &mut self,
        method: &str,
        path: Option<&str>,
        property: Option<&str>,
        value: Option<Value>,
    ) -> Option<u64> {
        self.ipc
            .as_mut()
            .map(|ipc| ipc.request(method, path, property, value))
    }

    fn request_tree(&mut self) {
        if let Some(id) = self.request("tree", None, None, None) {
            self.tree_request = Some(id);
        }
    }

    fn request_object(&mut self, path: &str) {
        if self.get_requests.values().any(|pending| pending == path) {
            return;
        }
        if let Some(id) = self.request("get", Some(path), None, None) {
            self.get_requests.insert(id, path.to_owned());
        }
    }

    fn poll_ipc(&mut self) {
        let events = self.ipc.as_ref().map(IpcClient::poll).unwrap_or_default();
        for event in events {
            match event {
                Event::Connected => {
                    self.connected = true;
                    self.last_poll = Instant::now() - POLL_INTERVAL;
                    self.status = format!("connected to {}", self.socket_display());
                    self.request_tree();
                }
                Event::Disconnected(error) => {
                    self.connected = false;
                    self.tree_request = None;
                    self.get_requests.clear();
                    self.pending_edits.clear();
                    self.status = error;
                }
                Event::Response(response) => self.handle_response(response),
                Event::Notification(notification) => self.handle_notification(notification),
                Event::Warning(message) => self.status = message,
            }
        }
    }

    fn handle_notification(&mut self, notification: Notification) {
        if !self.push_active {
            self.push_active = true;
        }
        self.status = format!("push: {}", notification.event);
        match notification.event.as_str() {
            "tree_changed" | "tree" => self.tree_dirty = true,
            "object_changed" | "object" => match notification.path {
                Some(path) => {
                    self.dirty_objects.insert(path);
                }
                None => self.tree_dirty = true,
            },
            // Unknown events are treated as a full-tree hint.
            _ => self.tree_dirty = true,
        }
    }

    fn handle_response(&mut self, response: Value) {
        let id = response.get("id").and_then(Value::as_u64);
        if response.get("ok").and_then(Value::as_bool) != Some(true) {
            let error = response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("request failed")
                .to_owned();
            if let Some(id) = id {
                if let Some(pending) = self.pending_edits.remove(&id) {
                    let key = pending.record.key();
                    self.edit_errors.insert(key, error.clone());
                    self.status = format!("{} failed: {error}", pending.record.property);
                    return;
                }
                self.get_requests.remove(&id);
                if self.tree_request == Some(id) {
                    self.tree_request = None;
                }
            }
            self.status = error;
            return;
        }
        let Some(result) = response.get("result").cloned() else {
            return;
        };
        if let Some(id) = id {
            if let Some(pending) = self.pending_edits.remove(&id) {
                self.finish_edit(pending);
                if let Ok(object) = serde_json::from_value::<ObjectView>(result)
                    && !self.replace_object(object)
                {
                    self.tree_dirty = true;
                }
                return;
            }
            if self.get_requests.remove(&id).is_some() {
                if let Ok(object) = serde_json::from_value::<ObjectView>(result)
                    && !self.replace_object(object)
                {
                    self.tree_dirty = true;
                }
                return;
            }
            if self.tree_request == Some(id) {
                self.tree_request = None;
                self.apply_tree(result);
                return;
            }
        }
        // Replies without a tracked id: identify by shape.
        if result.get("format_version").is_some() {
            self.apply_tree(result);
        } else if let Ok(object) = serde_json::from_value::<ObjectView>(result) {
            self.replace_object(object);
        }
    }

    fn apply_tree(&mut self, result: Value) {
        let Ok(tree) = serde_json::from_value::<TreeView>(result) else {
            return;
        };
        self.object_count = tree.objects.len();
        self.tree = Some(tree);
        if self
            .selected
            .as_ref()
            .is_some_and(|path| !self.object_exists(path))
        {
            self.selected = None;
        }
    }

    fn finish_edit(&mut self, pending: PendingEdit) {
        let key = pending.record.key();
        let status = match pending.op {
            HistoryOp::Edit => format!(
                "set {} = {}",
                pending.record.property,
                format_value(&pending.record.new)
            ),
            HistoryOp::Undo => format!("undo {}", pending.record.property),
            HistoryOp::Redo => format!("redo {}", pending.record.property),
        };
        match pending.op {
            HistoryOp::Edit => self.history.push(pending.record),
            HistoryOp::Undo => self.history.commit_undo(&pending.record),
            HistoryOp::Redo => self.history.commit_redo(&pending.record),
        }
        self.edit_buffers.remove(&key);
        self.edit_errors.remove(&key);
        self.status = status;
    }

    fn object_exists(&self, path: &str) -> bool {
        self.tree
            .as_ref()
            .is_some_and(|tree| tree.objects.iter().any(|object| object.path == path))
    }

    fn replace_object(&mut self, updated: ObjectView) -> bool {
        let Some(tree) = &mut self.tree else {
            return false;
        };
        if let Some(object) = tree
            .objects
            .iter_mut()
            .find(|object| object.path == updated.path)
        {
            *object = updated;
            true
        } else {
            false
        }
    }

    fn object<'a>(&'a self, path: &str) -> Option<&'a ObjectView> {
        self.tree
            .as_ref()?
            .objects
            .iter()
            .find(|object| object.path == path)
    }

    fn effective_source(&self, path: &str, property: &str) -> Option<Value> {
        self.object(path)?
            .attributes
            .iter()
            .find(|attribute| attribute.name == property)
            .map(|attribute| attribute.source.clone())
    }

    fn rows(&self) -> Vec<(String, usize)> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let depths: HashMap<&str, usize> = tree
            .objects
            .iter()
            .map(|object| (object.path.as_str(), depth_of(tree, &object.path)))
            .collect();
        let needle = self.search.trim().to_ascii_lowercase();
        tree.objects
            .iter()
            .filter(|object| {
                if needle.is_empty() {
                    return true;
                }
                let name = object.name.as_deref().unwrap_or_default();
                object.path.to_ascii_lowercase().contains(&needle)
                    || name.to_ascii_lowercase().contains(&needle)
                    || object.type_name.to_ascii_lowercase().contains(&needle)
            })
            .map(|object| {
                (
                    object.path.clone(),
                    *depths.get(object.path.as_str()).unwrap_or(&0),
                )
            })
            .collect()
    }

    fn show_status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("OuroborosWM Inspector");
                ui.separator();
                if self.connected {
                    ui.colored_label(egui::Color32::from_rgb(166, 227, 161), "● connected");
                } else {
                    ui.colored_label(egui::Color32::from_rgb(243, 139, 168), "● disconnected");
                }
                if self.ipc.is_some() {
                    ui.label(egui::RichText::new(self.socket_display()).small().weak());
                    if ui
                        .small_button("socket…")
                        .on_hover_text("Connect to another inspector socket")
                        .clicked()
                    {
                        self.socket_editor_open = !self.socket_editor_open;
                        if self.socket_editor_open {
                            self.socket_input = self.socket_display();
                            self.connect_error = None;
                        }
                    }
                    ui.separator();
                    let undo_len = self.history.undo_len();
                    let undo_hint = self
                        .history
                        .peek_undo()
                        .map(EditRecord::describe)
                        .unwrap_or_else(|| "nothing to undo".to_owned());
                    if ui
                        .add_enabled(
                            undo_len > 0 && self.connected,
                            egui::Button::new(format!("↶ Undo ({undo_len})")),
                        )
                        .on_hover_text(undo_hint)
                        .clicked()
                    {
                        self.undo();
                    }
                    let redo_len = self.history.redo_len();
                    let redo_hint = self
                        .history
                        .peek_redo()
                        .map(EditRecord::describe)
                        .unwrap_or_else(|| "nothing to redo".to_owned());
                    if ui
                        .add_enabled(
                            redo_len > 0 && self.connected,
                            egui::Button::new(format!("↷ Redo ({redo_len})")),
                        )
                        .on_hover_text(redo_hint)
                        .clicked()
                    {
                        self.redo();
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.push_active {
                        ui.label(egui::RichText::new("push").small().weak());
                    }
                    if self.object_count > 0 {
                        ui.label(
                            egui::RichText::new(format!("{} objects", self.object_count))
                                .small()
                                .weak(),
                        );
                    }
                    ui.label(egui::RichText::new(&self.status).small());
                });
            });
            if self.socket_editor_open {
                self.show_socket_editor(ui);
            }
        });
    }

    fn show_socket_editor(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("socket");
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.socket_input)
                    .desired_width(520.0)
                    .hint_text("/run/user/1000/ouroboroswm-inspector.sock"),
            );
            let enter =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if ui.button("Connect").clicked() || enter {
                self.connect_from_input();
            }
            if ui.button("Cancel").clicked() {
                self.socket_editor_open = false;
                self.connect_error = None;
            }
            if let Some(error) = &self.connect_error {
                ui.colored_label(DANGER, error);
            }
        });
    }

    fn show_connect_screen(&mut self, ui: &mut egui::Ui) {
        ui.add_space(80.0);
        ui.vertical_centered(|ui| {
            ui.heading("Connect to OuroborosWM");
            ui.label("Path to the inspector socket");
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.socket_input)
                    .desired_width(560.0)
                    .hint_text("/run/user/1000/ouroboroswm-inspector.sock"),
            );
            let enter =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if ui.button("Connect").clicked() || enter {
                self.connect_from_input();
            }
            if let Some(error) = &self.connect_error {
                ui.colored_label(DANGER, error);
            }
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(
                    "Start the compositor with its inspector enabled, or pass --socket PATH.",
                )
                .small()
                .weak(),
            );
        });
    }

    fn show_tree(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Objects");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("⟳").on_hover_text("Refresh").clicked() {
                    self.request_tree();
                }
            });
        });
        ui.add(
            egui::TextEdit::singleline(&mut self.search)
                .hint_text("filter path / name / type")
                .desired_width(f32::INFINITY),
        );
        ui.separator();
        let rows = self.rows();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (path, depth) in rows {
                    let Some(object) = self.object(&path) else {
                        continue;
                    };
                    let label = object
                        .name
                        .clone()
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| {
                            if object.path.is_empty() {
                                "root".to_owned()
                            } else {
                                object.type_name.clone()
                            }
                        });
                    let type_name = object.type_name.clone();
                    let visible = object.visible;
                    let focused = object.focused;
                    let selected = self.selected.as_deref() == Some(path.as_str());
                    let clicked = ui
                        .horizontal(|ui| {
                            ui.add_space(depth as f32 * 14.0);
                            let mut text = egui::RichText::new(label);
                            if !visible {
                                text = text.weak();
                            }
                            if focused {
                                text = text.strong().color(ACCENT);
                            }
                            let clicked = ui
                                .push_id(("object", &path), |ui| {
                                    ui.selectable_label(selected, text)
                                })
                                .inner
                                .clicked();
                            ui.label(egui::RichText::new(type_name).small().weak());
                            clicked
                        })
                        .inner;
                    if clicked {
                        self.selected = Some(path.clone());
                    }
                }
            });
    }

    fn show_details(&mut self, ui: &mut egui::Ui) {
        let Some(path) = self.selected.clone() else {
            ui.centered_and_justified(|ui| ui.label("Select an object in the tree"));
            return;
        };
        let Some(object) = self.object(&path).cloned() else {
            ui.label("object no longer exists");
            return;
        };
        ui.horizontal(|ui| {
            ui.heading(
                object
                    .name
                    .clone()
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| object.type_name.clone()),
            );
            ui.label(egui::RichText::new(&object.type_name).weak());
            if object.visible {
                ui.label("visible");
            } else {
                ui.label(egui::RichText::new("hidden").weak());
            }
            if object.focused {
                ui.colored_label(ACCENT, "focused");
            }
        });
        ui.label(egui::RichText::new(&object.path).monospace().weak());
        ui.label(format!(
            "rect {:.0},{:.0}  {:.0}×{:.0}    z {}",
            object.rect.x, object.rect.y, object.rect.width, object.rect.height, object.z
        ));
        ui.separator();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if object.attributes.is_empty() {
                    ui.label("no registered attributes");
                }
                for attribute in &object.attributes {
                    self.show_attribute(ui, &path, attribute);
                    ui.separator();
                }
            });
    }

    fn show_attribute(&mut self, ui: &mut egui::Ui, path: &str, attribute: &AttributeView) {
        let key = (path.to_owned(), attribute.name.clone());
        let editable = !attribute.read_only;
        let diff = default_diff(attribute);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(&attribute.name).strong());
            ui.label(egui::RichText::new(&attribute.kind).small().weak());
            if attribute.read_only {
                ui.label(egui::RichText::new("read-only").small().weak());
            }
            if let Some(summary) = diff_summary(diff) {
                ui.colored_label(WARNING, "≠ default")
                    .on_hover_text(format!("{summary}: {}", format_value(&attribute.default)));
            }
            if attribute.overridden {
                ui.colored_label(WARNING, "* override");
                if ui.button("Reset to default").clicked() {
                    self.request("reset", Some(path), Some(&attribute.name), None);
                    self.edit_buffers.remove(&key);
                    self.edit_errors.remove(&key);
                    self.status = format!("reset {}", attribute.name);
                }
            }
        });
        if editable {
            match attribute.kind.as_str() {
                "bool" => {
                    let mut value = attribute.source.as_bool().unwrap_or(false);
                    if ui.checkbox(&mut value, "value").changed() {
                        self.send_set(path, &attribute.name, json!(value));
                    }
                }
                "enum" => {
                    let current = attribute.source.as_str().unwrap_or_default().to_owned();
                    let mut selected = current.clone();
                    egui::ComboBox::from_id_salt(("enum", path, &attribute.name))
                        .selected_text(if selected.is_empty() {
                            "—".to_owned()
                        } else {
                            selected.clone()
                        })
                        .show_ui(ui, |ui| {
                            for value in &attribute.values {
                                ui.selectable_value(&mut selected, value.clone(), value);
                            }
                        });
                    if selected != current {
                        self.send_set(path, &attribute.name, json!(selected));
                    }
                }
                "list" | "map" => self.show_json_editor(ui, &key, path, attribute),
                _ => {
                    let mut buffer = self
                        .edit_buffers
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| format_value(&attribute.source));
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut buffer)
                            .desired_width(f32::INFINITY)
                            .hint_text(placeholder(&attribute.kind)),
                    );
                    let apply = response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    self.edit_buffers.insert(key.clone(), buffer.clone());
                    if (ui.button("apply").clicked() || apply)
                        && let Err(error) =
                            self.apply_buffer(path, &attribute.name, &attribute.kind, &buffer)
                    {
                        self.edit_errors.insert(key.clone(), error);
                    }
                }
            }
        } else {
            let text = match attribute.kind.as_str() {
                "list" | "map" => pretty(&attribute.source),
                _ => format_value(&attribute.source),
            };
            ui.label(egui::RichText::new(text).monospace());
        }
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(format!("computed {}", format_value(&attribute.computed)))
                    .small()
                    .weak(),
            );
            if diff != DefaultDiff::None {
                ui.label(
                    egui::RichText::new(format!("default {}", format_value(&attribute.default)))
                        .small()
                        .color(WARNING),
                );
            }
        });
        if let Some(error) = self.edit_errors.get(&key) {
            ui.colored_label(DANGER, error);
        }
        if !attribute.description.is_empty() {
            ui.label(egui::RichText::new(&attribute.description).small().weak());
        }
    }

    fn show_json_editor(
        &mut self,
        ui: &mut egui::Ui,
        key: &(String, String),
        path: &str,
        attribute: &AttributeView,
    ) {
        let mut buffer = self
            .edit_buffers
            .get(key)
            .cloned()
            .unwrap_or_else(|| pretty(&attribute.source));
        let response = ui.add(
            egui::TextEdit::multiline(&mut buffer)
                .code_editor()
                .desired_rows(4)
                .desired_width(f32::INFINITY)
                .hint_text(if attribute.kind == "list" {
                    "[…]"
                } else {
                    "{…}"
                }),
        );
        let apply = ui.button("apply").clicked()
            || (response.has_focus()
                && ui
                    .input(|input| input.modifiers.command && input.key_pressed(egui::Key::Enter)));
        self.edit_buffers.insert(key.clone(), buffer.clone());
        if apply {
            match parse_value(&attribute.kind, &buffer) {
                Ok(value) => {
                    self.edit_errors.remove(key);
                    self.send_set(path, &attribute.name, value);
                }
                Err(error) => {
                    self.edit_errors.insert(key.clone(), error);
                }
            }
        }
    }

    fn apply_buffer(
        &mut self,
        path: &str,
        property: &str,
        kind: &str,
        buffer: &str,
    ) -> Result<(), String> {
        let value = parse_value(kind, buffer)?;
        let key = (path.to_owned(), property.to_owned());
        self.edit_buffers
            .insert(key.clone(), editor_value(kind, &value));
        self.edit_errors.remove(&key);
        self.send_set(path, property, value);
        Ok(())
    }

    fn has_pending(&self, path: &str, property: &str) -> bool {
        self.pending_edits
            .values()
            .any(|pending| pending.record.path == path && pending.record.property == property)
    }

    fn send_set(&mut self, path: &str, property: &str, value: Value) {
        if self.ipc.is_none() {
            self.status = "not connected".to_owned();
            return;
        }
        if self.has_pending(path, property) {
            self.status = format!("{property}: still saving");
            return;
        }
        let Some(previous) = self.effective_source(path, property) else {
            self.status = format!("{property}: attribute is gone");
            return;
        };
        if previous == value {
            self.status = format!("{property}: unchanged");
            return;
        }
        let record = EditRecord {
            path: path.to_owned(),
            property: property.to_owned(),
            previous,
            new: value.clone(),
        };
        self.submit(record, HistoryOp::Edit, value);
    }

    fn submit(&mut self, record: EditRecord, op: HistoryOp, value: Value) {
        let verb = match op {
            HistoryOp::Edit => "set",
            HistoryOp::Undo => "undo",
            HistoryOp::Redo => "redo",
        };
        let Some(id) = self.request(
            "set",
            Some(&record.path),
            Some(&record.property),
            Some(value),
        ) else {
            self.status = "not connected".to_owned();
            return;
        };
        self.status = format!("{verb} {}", record.property);
        self.pending_edits.insert(id, PendingEdit { record, op });
    }

    fn undo(&mut self) {
        let Some(record) = self.history.peek_undo().cloned() else {
            return;
        };
        if !self.object_exists(&record.path) {
            self.status = "undo: object no longer exists".to_owned();
            return;
        }
        if self.has_pending(&record.path, &record.property) {
            self.status = "undo: still saving".to_owned();
            return;
        }
        let value = record.previous.clone();
        self.submit(record, HistoryOp::Undo, value);
    }

    fn redo(&mut self) {
        let Some(record) = self.history.peek_redo().cloned() else {
            return;
        };
        if !self.object_exists(&record.path) {
            self.status = "redo: object no longer exists".to_owned();
            return;
        }
        if self.has_pending(&record.path, &record.property) {
            self.status = "redo: still saving".to_owned();
            return;
        }
        let value = record.new.clone();
        self.submit(record, HistoryOp::Redo, value);
    }

    fn maybe_poll(&mut self) {
        if !self.connected || self.tree_request.is_some() {
            return;
        }
        if self.last_poll.elapsed() < self.poll_interval() {
            return;
        }
        self.request_tree();
        self.last_poll = Instant::now();
    }

    fn apply_push_refresh(&mut self) {
        if !self.connected {
            self.tree_dirty = false;
            self.dirty_objects.clear();
            return;
        }
        if self.tree_dirty && self.tree_request.is_none() {
            self.tree_dirty = false;
            self.request_tree();
            self.last_poll = Instant::now();
        }
        let paths: Vec<String> = self.dirty_objects.drain().collect();
        for path in paths {
            if self.object_exists(&path) {
                self.request_object(&path);
            } else {
                self.tree_dirty = true;
            }
        }
    }
}

impl eframe::App for InspectorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_ipc();
        self.maybe_poll();
        self.apply_push_refresh();
        ui.ctx().request_repaint_after(UI_TICK);

        self.show_status_bar(ui);

        if self.ipc.is_none() {
            egui::CentralPanel::default().show(ui, |ui| self.show_connect_screen(ui));
            return;
        }
        egui::Panel::left("tree")
            .resizable(true)
            .default_size(360.0)
            .show(ui, |ui| self.show_tree(ui));
        egui::CentralPanel::default().show(ui, |ui| self.show_details(ui));
    }
}

fn depth_of(tree: &TreeView, path: &str) -> usize {
    let mut depth = 0;
    let mut current = path;
    while let Some(object) = tree.objects.iter().find(|object| object.path == current) {
        let Some(parent) = object.parent.as_deref() else {
            break;
        };
        depth += 1;
        if parent.is_empty() {
            break;
        }
        current = parent;
    }
    depth
}

fn format_value(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Null => String::new(),
        value => value.to_string(),
    }
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn editor_value(kind: &str, value: &Value) -> String {
    match kind {
        "list" | "map" => pretty(value),
        _ => format_value(value),
    }
}

fn placeholder(kind: &str) -> &'static str {
    match kind {
        "color" => "#RRGGBB or #RRGGBBAA",
        "int" => "integer",
        "float" => "number",
        "asset" => "relative asset path",
        _ => "",
    }
}

fn parse_value(kind: &str, text: &str) -> Result<Value, String> {
    match kind {
        "int" => text
            .trim()
            .parse::<i64>()
            .map(|value| json!(value))
            .map_err(|error| format!("invalid integer: {error}")),
        "float" => {
            let value = text
                .trim()
                .parse::<f64>()
                .map_err(|error| format!("invalid number: {error}"))?;
            if value.is_finite() {
                Ok(json!(value))
            } else {
                Err("number must be finite".into())
            }
        }
        "color" => {
            let color = text.trim().trim_start_matches('#').to_ascii_lowercase();
            if (color.len() == 6 || color.len() == 8)
                && color.chars().all(|c| c.is_ascii_hexdigit())
            {
                Ok(json!(format!("#{color}")))
            } else {
                Err("expected #RRGGBB or #RRGGBBAA".into())
            }
        }
        "list" | "map" => {
            let value: Value =
                serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
            let (expected, matches) = if kind == "list" {
                ("array", value.is_array())
            } else {
                ("object", value.is_object())
            };
            if matches {
                Ok(value)
            } else {
                Err(format!("expected JSON {expected}"))
            }
        }
        _ => Ok(json!(text)),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DefaultDiff, EditRecord, History, default_diff, depth_of, diff_summary, editor_value,
        format_value, parse_value,
    };
    use ouroboroswm_inspect::{AttributeView, ObjectView, RectView, TreeView};
    use serde_json::{Value, json};

    fn object(path: &str, parent: Option<&str>) -> ObjectView {
        ObjectView {
            path: path.into(),
            type_name: "text".into(),
            name: None,
            parent: parent.map(str::to_owned),
            rect: RectView {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            z: 0,
            visible: true,
            focused: false,
            children: Vec::new(),
            attributes: Vec::new(),
        }
    }

    fn edit(previous: Value, new: Value) -> EditRecord {
        EditRecord {
            path: "panel".into(),
            property: "background".into(),
            previous,
            new,
        }
    }

    fn attribute(source: Value, computed: Value, default: Value) -> AttributeView {
        AttributeView {
            name: "background".into(),
            kind: "color".into(),
            values: Vec::new(),
            source,
            computed,
            default,
            read_only: false,
            inheritable: false,
            description: String::new(),
            overridden: false,
        }
    }

    #[test]
    fn depth_follows_parent_paths() {
        let tree = TreeView {
            format_version: 1,
            root: String::new(),
            objects: vec![
                object("", None),
                object("panel", Some("")),
                object("panel/button:menu", Some("panel")),
            ],
        };
        assert_eq!(depth_of(&tree, ""), 0);
        assert_eq!(depth_of(&tree, "panel"), 1);
        assert_eq!(depth_of(&tree, "panel/button:menu"), 2);
    }

    #[test]
    fn scalar_editors_validate_and_normalize() {
        assert_eq!(parse_value("int", " 42 ").unwrap(), json!(42));
        assert!(parse_value("int", "x").is_err());
        assert_eq!(parse_value("float", "1.5").unwrap(), json!(1.5));
        assert!(parse_value("float", "NaN").is_err());
        assert_eq!(parse_value("color", "0AFF0A").unwrap(), json!("#0aff0a"));
        assert!(parse_value("color", "12345").is_err());
        assert_eq!(parse_value("string", " hi ").unwrap(), json!(" hi "));
    }

    #[test]
    fn list_and_map_editors_accept_json_only() {
        assert_eq!(parse_value("list", "[1, 2]").unwrap(), json!([1, 2]));
        assert_eq!(
            parse_value("map", r#"{"a": 1, "b": [true]}"#).unwrap(),
            json!({"a": 1, "b": [true]})
        );
        assert!(parse_value("list", r#"{"a":1}"#).is_err());
        assert!(parse_value("map", "[1]").is_err());
        assert!(parse_value("list", "not json").is_err());
        assert!(parse_value("map", "").is_err());
        assert_eq!(editor_value("list", &json!([1, 2])), "[\n  1,\n  2\n]");
    }

    #[test]
    fn default_diff_marks_each_side() {
        let same = attribute(json!("#123456"), json!("#123456"), json!("#123456"));
        assert_eq!(default_diff(&same), DefaultDiff::None);
        assert_eq!(diff_summary(default_diff(&same)), None);

        let source = attribute(json!("#111111"), json!("#000000"), json!("#000000"));
        assert_eq!(default_diff(&source), DefaultDiff::Source);
        assert_eq!(
            diff_summary(default_diff(&source)),
            Some("source differs from default")
        );

        let computed = attribute(json!("#000000"), json!("#222222"), json!("#000000"));
        assert_eq!(default_diff(&computed), DefaultDiff::Computed);
        assert_eq!(
            diff_summary(default_diff(&computed)),
            Some("computed differs from default")
        );

        let both = attribute(json!("#111111"), json!("#222222"), json!("#000000"));
        assert_eq!(default_diff(&both), DefaultDiff::Both);
        assert_eq!(
            diff_summary(default_diff(&both)),
            Some("source and computed differ from default")
        );
    }

    #[test]
    fn history_undo_and_redo_move_between_stacks() {
        let mut history = History::default();
        assert!(history.peek_undo().is_none());
        assert!(history.peek_redo().is_none());

        let first = edit(json!("#000000"), json!("#111111"));
        history.push(first.clone());
        let second = edit(json!("#111111"), json!("#222222"));
        history.push(second.clone());
        assert_eq!(history.undo_len(), 2);
        assert_eq!(history.peek_undo(), Some(&second));

        history.commit_undo(&second);
        assert_eq!(history.undo_len(), 1);
        assert_eq!(history.redo_len(), 1);
        assert_eq!(history.peek_redo(), Some(&second));
        assert_eq!(history.peek_undo(), Some(&first));

        history.commit_undo(&first);
        assert_eq!(history.undo_len(), 0);
        assert_eq!(history.redo_len(), 2);

        history.commit_redo(&first);
        assert_eq!(history.peek_undo(), Some(&first));
        assert_eq!(history.redo_len(), 1);

        history.commit_redo(&second);
        assert_eq!(history.undo_len(), 2);
        assert_eq!(history.redo_len(), 0);
        assert!(history.peek_undo().is_some());
    }

    #[test]
    fn a_new_edit_clears_redo() {
        let mut history = History::default();
        let first = edit(json!("#000000"), json!("#111111"));
        history.push(first.clone());
        history.commit_undo(&first);
        assert_eq!(history.redo_len(), 1);

        let second = edit(json!("#000000"), json!("#333333"));
        history.push(second);
        assert_eq!(history.redo_len(), 0);
        assert_eq!(history.undo_len(), 1);
    }

    #[test]
    fn history_is_bounded() {
        let mut history = History::new(2);
        for index in 0..3 {
            history.push(edit(json!(index), json!(index + 1)));
        }
        assert_eq!(history.undo_len(), 2);
        let latest = history.peek_undo().cloned().unwrap();
        history.commit_undo(&latest);
        let remaining = history.peek_undo().cloned().unwrap();
        assert_eq!(remaining.previous, json!(1));
    }

    #[test]
    fn history_ignores_unknown_commits() {
        let mut history = History::default();
        let unknown = edit(json!(1), json!(2));
        history.commit_undo(&unknown);
        history.commit_redo(&unknown);
        assert_eq!(history.undo_len(), 0);
        assert_eq!(history.redo_len(), 0);
    }

    #[test]
    fn values_render_without_json_quotes() {
        assert_eq!(format_value(&json!("hello")), "hello");
        assert_eq!(format_value(&json!(1.5)), "1.5");
        assert_eq!(format_value(&json!(true)), "true");
        assert_eq!(format_value(&json!(null)), "");
    }
}
