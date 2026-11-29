//! Inspector window: a tree of scene objects and an editable attribute pane.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui;
use serde_json::{Value, json};

use ouroboroswm_inspect::{ObjectView, TreeView};

use crate::ipc::{Event, IpcClient};

const POLL_INTERVAL: Duration = Duration::from_millis(250);

pub struct InspectorApp {
    ipc: IpcClient,
    tree: Option<TreeView>,
    selected: Option<String>,
    search: String,
    status: String,
    connected: bool,
    last_poll: Instant,
    tree_request: Option<u64>,
    edit_buffers: HashMap<(String, String), String>,
    edit_errors: HashMap<(String, String), String>,
}

impl InspectorApp {
    pub fn new(ipc: IpcClient) -> Self {
        let mut app = Self {
            ipc,
            tree: None,
            selected: None,
            search: String::new(),
            status: "connecting…".to_owned(),
            connected: false,
            last_poll: Instant::now() - POLL_INTERVAL,
            tree_request: None,
            edit_buffers: HashMap::new(),
            edit_errors: HashMap::new(),
        };
        app.request_tree();
        app
    }

    fn request_tree(&mut self) {
        let id = self.ipc.request("tree", None, None, None);
        self.tree_request = Some(id);
    }

    fn poll_ipc(&mut self) {
        for event in self.ipc.poll() {
            match event {
                Event::Connected => {
                    self.connected = true;
                    self.status = format!("connected to {}", self.ipc.socket().display());
                    self.request_tree();
                }
                Event::Disconnected(error) => {
                    self.connected = false;
                    self.status = error;
                }
                Event::Response(response) => self.handle_response(response),
            }
        }
    }

    fn handle_response(&mut self, response: Value) {
        let id = response.get("id").and_then(Value::as_u64);
        if response.get("ok").and_then(Value::as_bool) != Some(true) {
            let error = response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("request failed");
            self.status = error.to_owned();
            return;
        }
        let Some(result) = response.get("result") else {
            return;
        };
        if result.get("format_version").is_some() {
            if self.tree_request.is_some_and(|request| Some(request) == id)
                && let Ok(tree) = serde_json::from_value::<TreeView>(result.clone())
            {
                self.tree = Some(tree);
                self.tree_request = None;
                self.status = format!(
                    "{} objects",
                    self.tree.as_ref().map_or(0, |tree| tree.objects.len())
                );
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|path| !self.object_exists(path))
                {
                    self.selected = None;
                }
            }
            return;
        }
        if let Ok(object) = serde_json::from_value::<ObjectView>(result.clone()) {
            self.replace_object(object);
        }
    }

    fn object_exists(&self, path: &str) -> bool {
        self.tree
            .as_ref()
            .is_some_and(|tree| tree.objects.iter().any(|object| object.path == path))
    }

    fn replace_object(&mut self, updated: ObjectView) {
        let Some(tree) = &mut self.tree else {
            return;
        };
        if let Some(object) = tree
            .objects
            .iter_mut()
            .find(|object| object.path == updated.path)
        {
            *object = updated;
        }
    }

    fn object<'a>(&'a self, path: &str) -> Option<&'a ObjectView> {
        self.tree
            .as_ref()?
            .objects
            .iter()
            .find(|object| object.path == path)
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
                                text = text.strong().color(egui::Color32::from_rgb(137, 180, 250));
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
                ui.colored_label(egui::Color32::from_rgb(137, 180, 250), "focused");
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

    fn show_attribute(
        &mut self,
        ui: &mut egui::Ui,
        path: &str,
        attribute: &ouroboroswm_inspect::AttributeView,
    ) {
        let key = (path.to_owned(), attribute.name.clone());
        let editable = !attribute.read_only && attribute.kind != "list" && attribute.kind != "map";
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(&attribute.name).strong());
            ui.label(egui::RichText::new(&attribute.kind).small().weak());
            if attribute.overridden {
                ui.colored_label(egui::Color32::from_rgb(250, 179, 135), "* override");
                if ui.small_button("reset").clicked() {
                    self.ipc
                        .request("reset", Some(path), Some(&attribute.name), None);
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
                    if let Some(error) = self.edit_errors.get(&key) {
                        ui.colored_label(egui::Color32::LIGHT_RED, error);
                    }
                }
            }
        } else {
            ui.label(
                egui::RichText::new(
                    serde_json::to_string_pretty(&attribute.source).unwrap_or_default(),
                )
                .monospace(),
            );
        }
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(format!("computed {}", format_value(&attribute.computed)))
                    .small()
                    .weak(),
            );
            if attribute.overridden {
                ui.label(
                    egui::RichText::new(format!("default {}", format_value(&attribute.default)))
                        .small()
                        .weak(),
                );
            }
        });
        if !attribute.description.is_empty() {
            ui.label(egui::RichText::new(&attribute.description).small().weak());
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
        self.edit_buffers.insert(key.clone(), format_value(&value));
        self.edit_errors.remove(&key);
        self.send_set(path, property, value);
        Ok(())
    }

    fn send_set(&mut self, path: &str, property: &str, value: Value) {
        self.ipc
            .request("set", Some(path), Some(property), Some(value));
        self.status = format!("set {property}");
    }
}

impl eframe::App for InspectorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_ipc();
        if self.last_poll.elapsed() >= POLL_INTERVAL
            && self.tree_request.is_none()
            && self.connected
        {
            self.request_tree();
            self.last_poll = Instant::now();
        }
        ui.ctx().request_repaint_after(POLL_INTERVAL);

        egui::Panel::top("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("OuroborosWM Inspector");
                ui.separator();
                if self.connected {
                    ui.colored_label(egui::Color32::from_rgb(166, 227, 161), "● connected");
                } else {
                    ui.colored_label(egui::Color32::from_rgb(243, 139, 168), "● disconnected");
                }
                ui.label(
                    egui::RichText::new(self.ipc.socket().display().to_string())
                        .small()
                        .weak(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(&self.status).small());
                });
            });
        });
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
        _ => Ok(json!(text)),
    }
}

#[cfg(test)]
mod tests {
    use super::{depth_of, format_value, parse_value};
    use ouroboroswm_inspect::{ObjectView, RectView, TreeView};
    use serde_json::json;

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
    fn values_render_without_json_quotes() {
        assert_eq!(format_value(&json!("hello")), "hello");
        assert_eq!(format_value(&json!(1.5)), "1.5");
        assert_eq!(format_value(&json!(true)), "true");
        assert_eq!(format_value(&json!(null)), "");
    }
}
