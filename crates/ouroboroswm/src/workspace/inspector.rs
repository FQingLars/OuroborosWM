use super::*;

/// Keep in sync with the inspector row height and list math.
pub(crate) const INSPECTOR_LINE_HEIGHT: f32 = 15.0;

/// Built-in scene overlay. It is a normal tree subtree, not a privileged UI
/// layer; all text rows use the same inspector type and renderer.
pub(super) struct InspectorUi {
    pub(super) object: ObjectId,
    pub(super) list: ObjectId,
    pub(super) details: ObjectId,
    pub(super) objects: Vec<ObjectId>,
    pub(super) object_index: usize,
    pub(super) attribute_index: usize,
    /// First visible list row, controlled by wheel/page scrolling.
    pub(super) list_start: usize,
    /// Inline text/number editor for the selected attribute.
    pub(super) editing: Option<InspectorEdit>,
    /// Objects whose descendants are hidden in the hierarchy view.
    pub(super) collapsed: HashSet<ObjectId>,
    /// Show computed values instead of source/default values.
    pub(super) show_computed: bool,
    /// Case-insensitive object-list filter.
    pub(super) filter: String,
    /// True while the filter editor owns the keyboard.
    pub(super) filtering: bool,
    /// Maximum in-memory undo entries for inspector edits.
    pub(super) undo_limit: usize,
}

pub(super) struct InspectorEdit {
    pub(super) object: ObjectId,
    pub(super) attribute: String,
    pub(super) buffer: String,
    pub(super) error: Option<String>,
}

/// One inspector edit, kept for undo/redo.
pub(super) struct InspectorChange {
    pub(super) object: ObjectId,
    property: String,
    previous: Option<serde_json::Value>,
    next: serde_json::Value,
}

/// Keep in sync with the inspector's `size` attribute and the row math in
/// `refresh_inspector` (the list fits `height / 15` rows).
impl Workspace {
    pub(super) fn resize_inspector(
        &mut self,
        width: f32,
        height: f32,
    ) -> Result<(), Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_ref() else {
            return Ok(());
        };
        let object = inspector.object;
        let list = inspector.list;
        let details = inspector.details;
        let old = self.tree.object(object)?.rect();
        let inspector_width = old.width.min((width * 0.5).max(220.0));
        let rect = Rect::new(
            (width - inspector_width).max(0.0),
            old.y,
            inspector_width,
            (height - old.y - 4.0).max(120.0),
        );
        self.apply_geometry_proposal(object, rect)?;
        let list_height = ((rect.height - 44.0) * 0.45).max(40.0);
        self.apply_geometry_proposal(
            list,
            Rect::new(rect.x + 8.0, rect.y + 28.0, rect.width - 16.0, list_height),
        )?;
        self.apply_geometry_proposal(
            details,
            Rect::new(
                rect.x + 8.0,
                rect.y + 28.0 + list_height + 8.0,
                rect.width - 16.0,
                (rect.height - list_height - 48.0).max(40.0),
            ),
        )?;
        self.refresh_inspector()
    }

    /// Recomputes the cascade for every bound object and refreshes the cached
    /// panel style used by diagnostics.
    pub(crate) fn set_inspector_attribute(
        &mut self,
        object: ObjectId,
        property: &str,
        value: serde_json::Value,
    ) -> Result<(), Box<dyn Error>> {
        if !self.tree.contains(object) {
            return Err(format!("object {object} does not exist").into());
        }
        let Some(kind) = self.attribute_kind(object, property) else {
            return Err(format!("unknown attribute `{property}`").into());
        };
        kind.validate(&value)
            .map_err(|reason| format!("invalid `{property}`: {reason}"))?;
        let previous = self
            .styles
            .engine()
            .inline(object.get())
            .and_then(|inline| inline.get(property).cloned());
        if previous.as_ref() == Some(&value) {
            return Ok(());
        }
        self.history.push(InspectorChange {
            object,
            property: property.to_owned(),
            previous,
            next: value.clone(),
        });
        let limit = self
            .inspector
            .as_ref()
            .map_or(128, |inspector| inspector.undo_limit);
        while self.history.len() > limit {
            self.history.remove(0);
        }
        self.redo.clear();
        self.apply_style_value(object, property, Some(value))
    }

    /// Removes the inline/persisted override for one attribute. Unlike
    /// `undo_inspector` this is an explicit «restore cascade» action, so it is
    /// not pushed into the undo history.
    pub(crate) fn reset_inspector_attribute(
        &mut self,
        object: ObjectId,
        property: &str,
    ) -> Result<(), Box<dyn Error>> {
        self.apply_style_value(object, property, None)?;
        self.refresh_inspector()
    }

    /// Writes (or removes, for `None`) one inline value and its autosave entry.
    ///
    /// Style recomputation can fail (layout, cascade); in that case both the
    /// inline map and the persisted sidecar are restored before returning, so
    /// callers never observe a half-applied edit.
    pub(super) fn apply_style_value(
        &mut self,
        object: ObjectId,
        property: &str,
        value: Option<serde_json::Value>,
    ) -> Result<(), Box<dyn Error>> {
        let previous_inline = self.styles.engine().inline(object.get()).cloned();
        let previous_overrides = self.overrides.clone();
        match &value {
            Some(value) => self.styles.set_inline(object, property, value.clone()),
            None => {
                self.styles.remove_inline(object, property);
            }
        }
        self.persist_style_value(object, property, value)?;
        if let Err(error) = self.refresh_styles() {
            self.styles.clear_inline(object);
            if let Some(inline) = previous_inline {
                for (name, value) in inline {
                    self.styles.set_inline(object, &name, value);
                }
            }
            self.overrides = previous_overrides;
            let _ = self.refresh_styles();
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn undo_inspector(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(change) = self.history.pop() else {
            return Ok(false);
        };
        self.apply_style_value(change.object, &change.property, change.previous.clone())?;
        self.redo.push(change);
        self.refresh_inspector()?;
        Ok(true)
    }

    pub(super) fn redo_inspector(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(change) = self.redo.pop() else {
            return Ok(false);
        };
        self.apply_style_value(change.object, &change.property, Some(change.next.clone()))?;
        self.history.push(change);
        self.refresh_inspector()?;
        Ok(true)
    }

    /// Persistence name of an object, if it has one.
    #[must_use]
    pub fn inspector_visible(&self) -> bool {
        self.inspector.as_ref().is_some_and(|inspector| {
            self.tree
                .object(inspector.object)
                .is_ok_and(|object| object.visible())
        })
    }

    /// True when the inspector owns the pointer at a scene-space point.
    #[must_use]
    pub fn inspector_contains(&self, x: f64, y: f64) -> bool {
        let Some(inspector) = self.inspector.as_ref() else {
            return false;
        };
        if !self.inspector_visible() {
            return false;
        }
        self.tree
            .object(inspector.object)
            .is_ok_and(|object| object.rect().contains(Point::new(x as f32, y as f32)))
    }

    /// True while an inline editor has the keyboard.
    #[must_use]
    pub fn inspector_editing(&self) -> bool {
        self.inspector
            .as_ref()
            .is_some_and(|inspector| inspector.editing.is_some())
    }

    /// True while the filter editor has the keyboard.
    #[must_use]
    pub fn inspector_filtering(&self) -> bool {
        self.inspector
            .as_ref()
            .is_some_and(|inspector| inspector.filtering)
    }

    /// True while any inspector text field owns the keyboard.
    #[must_use]
    pub fn inspector_typing(&self) -> bool {
        self.inspector_editing() || self.inspector_filtering()
    }

    /// Selects an inspector row from a scene-space pointer position.
    ///
    /// Any click inside the overlay is consumed, even when it hits empty space,
    /// so inspector clicks never reach the client underneath. Clicking an
    /// already-selected attribute activates it (cycle or begin text edit).
    pub fn handle_inspector_pointer(&mut self, x: f64, y: f64) -> Result<bool, Box<dyn Error>> {
        if !self.inspector_contains(x, y) {
            return Ok(false);
        }
        let Some(inspector) = self.inspector.as_ref() else {
            return Ok(true);
        };
        let list = inspector.list;
        let details = inspector.details;
        let list_rect = self.tree.object(list)?.rect();
        let details_rect = self.tree.object(details)?.rect();
        let point = Point::new(x as f32, y as f32);

        if list_rect.contains(point) {
            let row = ((y as f32 - list_rect.y) / INSPECTOR_LINE_HEIGHT).floor() as isize;
            if row >= 1 {
                let index = inspector.list_start as isize + row - 1;
                if index >= 0 && (index as usize) < inspector.objects.len() {
                    let inspector = self.inspector.as_mut().expect("checked above");
                    inspector.object_index = index as usize;
                    inspector.attribute_index = 0;
                    inspector.editing = None;
                    self.refresh_inspector()?;
                }
            }
            return Ok(true);
        }

        if details_rect.contains(point) {
            let row = ((y as f32 - details_rect.y) / INSPECTOR_LINE_HEIGHT).floor() as isize;
            if row >= 2 {
                let index = (row - 2) as usize;
                let Some(object) = self.selected_object() else {
                    return Ok(true);
                };
                if index < self.attribute_names(object).len() {
                    let already_selected = self
                        .inspector
                        .as_ref()
                        .is_some_and(|inspector| inspector.attribute_index == index);
                    let inspector = self.inspector.as_mut().expect("checked above");
                    inspector.attribute_index = index;
                    if already_selected {
                        self.activate_selected()?;
                    }
                    self.refresh_inspector()?;
                }
            }
            return Ok(true);
        }

        // Empty area inside the overlay still belongs to the inspector.
        if let Some(inspector) = self.inspector.as_mut() {
            inspector.editing = None;
        }
        self.refresh_inspector()?;
        Ok(true)
    }

    /// Handles one key while the inline editor or filter field is active.
    ///
    /// Return `true` for every key the inspector consumed; the caller must not
    /// forward it to the focused client.
    pub fn handle_inspector_edit_sym(
        &mut self,
        sym: smithay::input::keyboard::Keysym,
    ) -> Result<bool, Box<dyn Error>> {
        if self.inspector_editing() {
            match sym.raw() {
                keysyms::KEY_BackSpace => {
                    if let Some(edit) = self
                        .inspector
                        .as_mut()
                        .and_then(|inspector| inspector.editing.as_mut())
                    {
                        edit.buffer.pop();
                        edit.error = None;
                    }
                    self.refresh_inspector()?;
                }
                keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                    self.commit_inspector_edit()?;
                }
                keysyms::KEY_Escape => {
                    if let Some(inspector) = self.inspector.as_mut() {
                        inspector.editing = None;
                    }
                    self.refresh_inspector()?;
                }
                _ => {
                    let code = smithay::input::keyboard::xkb::keysym_to_utf32(sym);
                    if let Some(character) = char::from_u32(code)
                        && !character.is_control()
                    {
                        self.handle_inspector_text(character)?;
                    }
                }
            }
            return Ok(true);
        }
        if !self.inspector_filtering() {
            return Ok(false);
        }
        match sym.raw() {
            keysyms::KEY_BackSpace => {
                if let Some(inspector) = self.inspector.as_mut() {
                    inspector.filter.pop();
                }
                self.refresh_inspector()?;
            }
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                if let Some(inspector) = self.inspector.as_mut() {
                    inspector.filtering = false;
                }
                self.refresh_inspector()?;
            }
            keysyms::KEY_Escape => {
                if let Some(inspector) = self.inspector.as_mut() {
                    inspector.filter.clear();
                    inspector.filtering = false;
                }
                self.refresh_inspector()?;
            }
            _ => {
                let code = smithay::input::keyboard::xkb::keysym_to_utf32(sym);
                if let Some(character) = char::from_u32(code)
                    && !character.is_control()
                {
                    self.handle_inspector_filter_text(character)?;
                }
            }
        }
        Ok(true)
    }

    /// Appends a character to the active object-list filter.
    pub fn handle_inspector_filter_text(
        &mut self,
        character: char,
    ) -> Result<bool, Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        if !inspector.filtering || character.is_control() || inspector.filter.chars().count() >= 64
        {
            return Ok(false);
        }
        inspector.filter.push(character);
        self.refresh_inspector()?;
        Ok(true)
    }

    /// Appends a character to the active inline editor.
    pub fn handle_inspector_text(&mut self, character: char) -> Result<bool, Box<dyn Error>> {
        let Some(edit) = self
            .inspector
            .as_mut()
            .and_then(|inspector| inspector.editing.as_mut())
        else {
            return Ok(false);
        };
        if !character.is_control() && edit.buffer.chars().count() < 256 {
            edit.buffer.push(character);
            edit.error = None;
        }
        self.refresh_inspector()?;
        Ok(true)
    }

    /// Handles inspector hotkeys. Returns `true` when the key was consumed and
    /// must not be forwarded to the focused client.
    pub fn handle_inspector_key(
        &mut self,
        scancode: u32,
        ctrl: bool,
    ) -> Result<bool, Box<dyn Error>> {
        // F12 toggles the overlay from anywhere.
        if scancode == 88 {
            self.toggle_inspector()?;
            return Ok(true);
        }
        if !self.inspector_visible() {
            return Ok(false);
        }
        if self.inspector_typing() {
            return Ok(true);
        }

        let handled = match scancode {
            1 => {
                self.set_inspector_visible(false)?;
                true
            }
            103 => self.move_object_selection(-1)?,
            108 => self.move_object_selection(1)?,
            104 => self.move_object_page(-1)?,
            109 => self.move_object_page(1)?,
            105 => self.move_attribute_selection(-1)?,
            106 => self.move_attribute_selection(1)?,
            12 => self.adjust_selected(-1)?,
            13 => self.adjust_selected(1)?,
            28 => self.activate_selected()?,
            57 => self.toggle_collapsed()?,
            46 => self.toggle_computed()?,
            33 => self.begin_filter()?,
            19 => self.reset_selected()?,
            44 if ctrl => self.undo_inspector()?,
            21 if ctrl => self.redo_inspector()?,
            _ => false,
        };
        if handled {
            self.refresh_inspector()?;
        }
        Ok(handled)
    }

    pub(super) fn toggle_inspector(&mut self) -> Result<(), Box<dyn Error>> {
        let visible = self.inspector_visible();
        self.set_inspector_visible(!visible)?;
        self.refresh_inspector()
    }

    pub(super) fn set_inspector_visible(&mut self, visible: bool) -> Result<(), Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_ref() else {
            return Ok(());
        };
        let object = inspector.object;
        for node in [inspector.object, inspector.list, inspector.details] {
            self.tree.set_visible(node, visible)?;
        }
        self.shell
            .inspector_mut()
            .set(object, "visible", json!(visible))?;
        if !visible && let Some(inspector) = self.inspector.as_mut() {
            inspector.editing = None;
            inspector.filtering = false;
        }
        Ok(())
    }

    pub(super) fn move_object_selection(&mut self, delta: i32) -> Result<bool, Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        if inspector.objects.is_empty() {
            return Ok(false);
        }
        let next = inspector.object_index as i64 + i64::from(delta);
        inspector.object_index = next.clamp(0, inspector.objects.len() as i64 - 1) as usize;
        inspector.attribute_index = 0;
        self.ensure_object_visible();
        Ok(true)
    }

    pub(super) fn move_object_page(&mut self, direction: i32) -> Result<bool, Box<dyn Error>> {
        let rows = self.inspector_rows().max(1) as i32;
        self.move_object_selection(direction.saturating_mul(rows))
    }

    /// Scrolls the object list by `lines` rows without moving the selection.
    pub fn handle_inspector_scroll(&mut self, lines: f64) -> Result<bool, Box<dyn Error>> {
        if !self.inspector_visible() || !lines.is_finite() {
            return Ok(false);
        }
        let rows = self.inspector_rows().max(1);
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        let max_start = inspector.objects.len().saturating_sub(rows);
        let start = inspector.list_start as f64 + lines;
        inspector.list_start = start.round().clamp(0.0, max_start as f64) as usize;
        self.refresh_inspector()?;
        Ok(true)
    }

    pub(super) fn inspector_rows(&self) -> usize {
        let Some(inspector) = self.inspector.as_ref() else {
            return 1;
        };
        self.tree.object(inspector.list).map_or(1, |object| {
            ((object.rect().height / INSPECTOR_LINE_HEIGHT).floor() as usize).max(1)
        })
    }

    /// Keeps the selected object inside the visible list window.
    pub(super) fn ensure_object_visible(&mut self) {
        let rows = self.inspector_rows().max(1);
        let Some(inspector) = self.inspector.as_mut() else {
            return;
        };
        if inspector.object_index < inspector.list_start {
            inspector.list_start = inspector.object_index;
        } else if inspector.object_index >= inspector.list_start.saturating_add(rows) {
            inspector.list_start = inspector
                .object_index
                .saturating_add(1)
                .saturating_sub(rows);
        }
    }

    pub(super) fn toggle_collapsed(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(object) = self.selected_object() else {
            return Ok(false);
        };
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        if !inspector.collapsed.remove(&object) {
            inspector.collapsed.insert(object);
        }
        Ok(true)
    }

    pub(super) fn toggle_computed(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_ref() else {
            return Ok(false);
        };
        let show = !inspector.show_computed;
        let object = inspector.object;
        if let Some(inspector) = self.inspector.as_mut() {
            inspector.show_computed = show;
        }
        self.shell
            .inspector_mut()
            .set(object, "show_computed", json!(show))?;
        Ok(true)
    }

    pub(super) fn begin_filter(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        inspector.filtering = true;
        inspector.editing = None;
        Ok(true)
    }

    pub(super) fn move_attribute_selection(&mut self, delta: i32) -> Result<bool, Box<dyn Error>> {
        let Some(object) = self.selected_object() else {
            return Ok(false);
        };
        let count = self.attribute_names(object).len();
        if count == 0 {
            return Ok(false);
        }
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        let next = inspector.attribute_index as i64 + i64::from(delta);
        inspector.attribute_index = next.clamp(0, count as i64 - 1) as usize;
        Ok(true)
    }

    pub(super) fn activate_selected(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(object) = self.selected_object() else {
            return Ok(false);
        };
        let Some(name) = self.selected_attribute(object) else {
            return Ok(false);
        };
        let kind = self
            .attribute_kind(object, &name)
            .ok_or("selected attribute has no type")?;
        let current = self
            .shell
            .inspector()
            .get_computed(object, &name)
            .unwrap_or(serde_json::Value::Null);
        let next = match kind {
            AttributeKind::Bool => json!(!current.as_bool().unwrap_or(false)),
            AttributeKind::Enum(values) => next_enum(&current, &values, 1),
            AttributeKind::Color
            | AttributeKind::String
            | AttributeKind::Int
            | AttributeKind::Float
            | AttributeKind::Asset
            | AttributeKind::List
            | AttributeKind::Map
            | AttributeKind::Structured => {
                return self.begin_inspector_edit(object, &name, &current);
            }
        };
        self.set_inspector_attribute(object, &name, next)?;
        Ok(true)
    }

    pub(super) fn begin_inspector_edit(
        &mut self,
        object: ObjectId,
        attribute: &str,
        current: &serde_json::Value,
    ) -> Result<bool, Box<dyn Error>> {
        let buffer = match current {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Number(number) => number.to_string(),
            _ => serde_json::to_string(current).unwrap_or_default(),
        };
        let Some(inspector) = self.inspector.as_mut() else {
            return Ok(false);
        };
        inspector.editing = Some(InspectorEdit {
            object,
            attribute: attribute.to_owned(),
            buffer,
            error: None,
        });
        self.refresh_inspector()?;
        Ok(true)
    }

    pub(super) fn commit_inspector_edit(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(edit) = self
            .inspector
            .as_mut()
            .and_then(|inspector| inspector.editing.take())
        else {
            return Ok(());
        };
        let Some(kind) = self.attribute_kind(edit.object, &edit.attribute) else {
            self.refresh_inspector()?;
            return Ok(());
        };
        match parse_edit_value(&edit.buffer, &kind) {
            Ok(value) => {
                self.set_inspector_attribute(edit.object, &edit.attribute, value)?;
                self.refresh_inspector()?;
            }
            Err(error) => {
                if let Some(inspector) = self.inspector.as_mut() {
                    inspector.editing = Some(InspectorEdit {
                        error: Some(error),
                        ..edit
                    });
                }
                self.refresh_inspector()?;
            }
        }
        Ok(())
    }

    pub(super) fn adjust_selected(&mut self, delta: i32) -> Result<bool, Box<dyn Error>> {
        let Some(object) = self.selected_object() else {
            return Ok(false);
        };
        let Some(name) = self.selected_attribute(object) else {
            return Ok(false);
        };
        let Some(kind) = self.attribute_kind(object, &name) else {
            return Ok(false);
        };
        let current = self
            .shell
            .inspector()
            .get_computed(object, &name)
            .unwrap_or(serde_json::Value::Null);
        let next = match kind {
            AttributeKind::Bool => json!(!current.as_bool().unwrap_or(false)),
            AttributeKind::Int => {
                json!(current.as_i64().unwrap_or(0) + i64::from(delta))
            }
            AttributeKind::Float => {
                json!(current.as_f64().unwrap_or(0.0) + f64::from(delta) * 0.5)
            }
            AttributeKind::Enum(values) => next_enum(&current, &values, delta),
            _ => return Ok(false),
        };
        self.set_inspector_attribute(object, &name, next)?;
        Ok(true)
    }

    /// Drops the inspector inline override and returns to the cascade value.
    pub(super) fn reset_selected(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(object) = self.selected_object() else {
            return Ok(false);
        };
        let Some(name) = self.selected_attribute(object) else {
            return Ok(false);
        };
        self.apply_style_value(object, &name, None)?;
        Ok(true)
    }

    pub(super) fn selected_object(&self) -> Option<ObjectId> {
        let inspector = self.inspector.as_ref()?;
        inspector.objects.get(inspector.object_index).copied()
    }

    pub(super) fn selected_attribute(&self, object: ObjectId) -> Option<String> {
        let names = self.attribute_names(object);
        let index = self.inspector.as_ref()?.attribute_index;
        names.get(index).cloned()
    }

    pub(super) fn attribute_names(&self, object: ObjectId) -> Vec<String> {
        self.shell
            .inspector()
            .bound_type(object)
            .ok()
            .and_then(|type_id| self.shell.inspector().schema(type_id).ok())
            .map(|definitions| {
                definitions
                    .iter()
                    .map(|definition| definition.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn attribute_kind(&self, object: ObjectId, name: &str) -> Option<AttributeKind> {
        let type_id = self.shell.inspector().bound_type(object).ok()?;
        self.shell
            .inspector()
            .schema(type_id)
            .ok()?
            .iter()
            .find(|definition| definition.name == name)
            .map(|definition| definition.kind.clone())
    }

    /// Source view of one attribute: inline inspector edit first, then the
    /// inspector source/default value.
    pub(super) fn source_attribute_value(&self, object: ObjectId, name: &str) -> serde_json::Value {
        self.styles
            .engine()
            .inline(object.get())
            .and_then(|inline| inline.get(name).cloned())
            .or_else(|| self.shell.inspector().get(object, name).ok())
            .unwrap_or(serde_json::Value::Null)
    }

    pub(super) fn ensure_inspector(
        &mut self,
        desktop: &DesktopConfig,
    ) -> Result<(), Box<dyn Error>> {
        if self.inspector.is_some() {
            return Ok(());
        }
        let width = 360.0_f32.min((desktop.width * 0.5).max(220.0));
        let top = desktop.panel_height.max(0.0) + 4.0;
        let height = (desktop.height - top - 4.0).max(120.0);
        let rect = Rect::new((desktop.width - width).max(0.0), top, width, height);

        let object = self
            .shell
            .spawn_inspector(&mut self.tree, Some(self.root), rect)?;
        self.tree.set_z(object, 10_000)?;
        self.tree.set_visible(object, false)?;
        {
            let inspector = self.shell.inspector_mut();
            inspector.set(object, "width", json!(width))?;
            inspector.set(object, "content", json!("INSPECTOR  F12"))?;
            inspector.set(object, "size", json!(13.0))?;
            inspector.set(object, "background", json!("#1e1e2e"))?;
            inspector.set(object, "border_color", json!("#89b4fa"))?;
            inspector.set(object, "border_width", json!(1.0))?;
        }

        let list_height = ((height - 44.0) * 0.45).max(40.0);
        let list = self.shell.spawn_inspector(
            &mut self.tree,
            Some(object),
            Rect::new(rect.x + 8.0, rect.y + 28.0, width - 16.0, list_height),
        )?;
        let details = self.shell.spawn_inspector(
            &mut self.tree,
            Some(object),
            Rect::new(
                rect.x + 8.0,
                rect.y + 28.0 + list_height + 8.0,
                width - 16.0,
                (height - list_height - 48.0).max(40.0),
            ),
        )?;
        for row in [list, details] {
            self.tree.set_z(row, 10_001)?;
            self.tree.set_visible(row, false)?;
            let inspector = self.shell.inspector_mut();
            inspector.set(row, "background", json!("#00000000"))?;
            inspector.set(row, "border_width", json!(0.0))?;
            inspector.set(row, "size", json!(11.0))?;
            inspector.set(row, "content", json!(""))?;
        }

        self.names.insert(object, "inspector".to_owned());
        self.names.insert(list, "inspector-list".to_owned());
        self.names.insert(details, "inspector-details".to_owned());
        self.inspector = Some(InspectorUi {
            object,
            list,
            details,
            objects: Vec::new(),
            object_index: 0,
            attribute_index: 0,
            list_start: 0,
            editing: None,
            collapsed: HashSet::new(),
            show_computed: false,
            filter: String::new(),
            filtering: false,
            undo_limit: undo_limit_from(std::env::var("OUROBOROSWM_UNDO_LIMIT").ok().as_deref()),
        });
        self.refresh_inspector()
    }

    pub(crate) fn refresh_inspector(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(inspector) = self.inspector.as_ref() else {
            return Ok(());
        };
        let inspector_object = inspector.object;
        let list = inspector.list;
        let details = inspector.details;

        let collapsed = inspector.collapsed.clone();
        let filter = inspector.filter.clone();
        let filter_lower = filter.to_lowercase();
        let show_computed = inspector.show_computed;

        let mut objects = Vec::new();
        for id in self.tree.preorder() {
            if id == inspector_object
                || self
                    .tree
                    .ancestors(id)?
                    .into_iter()
                    .any(|ancestor| ancestor == inspector_object)
            {
                continue;
            }
            if self.shell.inspector().bound_type(id).is_err() {
                continue;
            }
            let ancestors = self.tree.ancestors(id)?;
            if ancestors
                .iter()
                .any(|ancestor| collapsed.contains(ancestor))
            {
                continue;
            }
            if !filter_lower.is_empty() {
                let label = self.inspector_label(id).to_lowercase();
                if !label.contains(&filter_lower) && !id.get().to_string().contains(&filter_lower) {
                    continue;
                }
            }
            objects.push(id);
        }

        let object_index = if objects.is_empty() {
            0
        } else {
            self.inspector
                .as_ref()
                .map_or(0, |ui| ui.object_index)
                .min(objects.len() - 1)
        };
        let selected = objects.get(object_index).copied();
        let attribute_names = selected
            .map(|id| self.attribute_names(id))
            .unwrap_or_default();
        let attribute_index = if attribute_names.is_empty() {
            0
        } else {
            self.inspector
                .as_ref()
                .map_or(0, |ui| ui.attribute_index)
                .min(attribute_names.len() - 1)
        };

        let list_height = self
            .tree
            .object(list)
            .map_or(200.0, |object| object.rect().height);
        let max_list = ((list_height / 15.0).floor() as usize).max(1);
        let max_start = objects.len().saturating_sub(max_list);
        let requested_start = self.inspector.as_ref().map_or(0, |ui| ui.list_start);
        let start = requested_start.min(max_start);
        let list_text = objects
            .iter()
            .enumerate()
            .skip(start)
            .take(max_list)
            .map(|(index, id)| {
                let marker = if index == object_index { ">" } else { " " };
                let ancestors = self.tree.ancestors(*id).unwrap_or_default();
                let indent = "  ".repeat(ancestors.len().saturating_sub(1));
                let has_children = self
                    .tree
                    .children(*id)
                    .unwrap_or(&[])
                    .iter()
                    .any(|child| self.shell.inspector().bound_type(*child).is_ok());
                let branch = if has_children {
                    if collapsed.contains(id) { "+" } else { "-" }
                } else {
                    " "
                };
                format!("{marker} {indent}{branch} {}", self.inspector_label(*id))
            })
            .collect::<Vec<_>>()
            .join("\n");

        let mut detail_lines = Vec::new();
        if let Some(id) = selected {
            detail_lines.push(self.inspector_label(id));
            detail_lines.push(format!(
                "id={} z={} {}",
                id.get(),
                self.tree.object(id)?.z(),
                if show_computed { "COMPUTED" } else { "SOURCE" }
            ));
            let editing = self
                .inspector
                .as_ref()
                .and_then(|inspector| inspector.editing.as_ref());
            for (index, name) in attribute_names.iter().enumerate() {
                let marker = if index == attribute_index { ">" } else { " " };
                let value = if show_computed {
                    self.shell.inspector().get_computed(id, name)
                } else {
                    Ok(self.source_attribute_value(id, name))
                }
                .unwrap_or(serde_json::Value::Null);
                let read_only = self.attribute_kind(id, name).is_some_and(|_| {
                    self.shell
                        .inspector()
                        .bound_type(id)
                        .ok()
                        .and_then(|type_id| self.shell.inspector().schema(type_id).ok())
                        .and_then(|schema| schema.iter().find(|def| def.name == *name))
                        .is_some_and(|def| def.read_only)
                });
                let source_marker = if self
                    .styles
                    .engine()
                    .inline(id.get())
                    .is_some_and(|inline| inline.contains_key(name))
                    || self
                        .shell
                        .inspector()
                        .source(id)
                        .ok()
                        .is_some_and(|source| source.contains_key(name))
                {
                    "*"
                } else {
                    ""
                };
                let suffix = if read_only { " (ro)" } else { "" };
                let value = editing
                    .filter(|edit| edit.object == id && edit.attribute == *name)
                    .map_or_else(
                        || compact_value(&value),
                        |edit| format!("[{}]", edit.buffer),
                    );
                detail_lines.push(format!("{marker} {source_marker}{name}={value}{suffix}"));
            }
            detail_lines.push(String::new());
            if let Some(edit) = editing {
                if let Some(error) = &edit.error {
                    detail_lines.push(format!("invalid: {error}"));
                }
                detail_lines.push("type text  Enter commit  Esc cancel".to_owned());
            } else if self.inspector_filtering() {
                detail_lines.push(format!("filter: /{filter}  Enter apply  Esc clear"));
            } else {
                detail_lines.push("-/= edit  arrows move  Enter cycle/edit".to_owned());
                detail_lines
                    .push("PgUp/PgDn page  wheel scroll  space fold  c computed".to_owned());
                detail_lines.push("f filter  r reset  Ctrl+Z undo  Ctrl+Y redo".to_owned());
            }
        } else {
            detail_lines.push("no objects".to_owned());
        }

        let list_text = if filter.is_empty() {
            format!("OBJECTS\n{list_text}")
        } else {
            format!("OBJECTS /{filter}\n{list_text}")
        };
        let detail_text = detail_lines.join("\n");
        {
            let inspector = self.shell.inspector_mut();
            inspector.set(list, "content", json!(list_text))?;
            inspector.set(details, "content", json!(detail_text))?;
            inspector.set(inspector_object, "show_computed", json!(show_computed))?;
            if let Some(id) = selected {
                inspector.set(inspector_object, "target_id", json!(id.get() as i64))?;
            }
        }

        let ui = self
            .inspector
            .as_mut()
            .ok_or("inspector state disappeared")?;
        ui.objects = objects;
        ui.object_index = object_index;
        ui.attribute_index = attribute_index;
        ui.list_start = start;
        self.refresh_styles()
    }

    pub(super) fn inspector_label(&self, id: ObjectId) -> String {
        let type_name = self
            .shell
            .inspector()
            .bound_type(id)
            .ok()
            .and_then(|type_id| self.shell.inspector().registry().name(type_id).ok())
            .unwrap_or("?");
        let name = self.names.get(&id).map_or("", String::as_str);
        if name.is_empty() {
            format!("{type_name} #{}", id.get())
        } else {
            format!("{name} [{type_name}] #{}", id.get())
        }
    }
}

fn next_enum(current: &serde_json::Value, values: &[String], delta: i32) -> serde_json::Value {
    if values.is_empty() {
        return serde_json::Value::Null;
    }
    let index = current
        .as_str()
        .and_then(|value| values.iter().position(|candidate| candidate == value))
        .unwrap_or(0) as i64;
    let next = (index + i64::from(delta)).rem_euclid(values.len() as i64);
    serde_json::json!(values[next as usize])
}

pub(crate) fn parse_edit_value(
    buffer: &str,
    kind: &AttributeKind,
) -> Result<serde_json::Value, String> {
    match kind {
        AttributeKind::String | AttributeKind::Asset => Ok(json!(buffer)),
        AttributeKind::Color => {
            let text = buffer.trim();
            let digits = text.strip_prefix('#').unwrap_or(text);
            if matches!(digits.len(), 6 | 8) && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                Ok(json!(format!("#{}", digits.to_ascii_lowercase())))
            } else {
                Err("expected #RRGGBB or #RRGGBBAA".to_owned())
            }
        }
        AttributeKind::Int => buffer
            .trim()
            .parse::<i64>()
            .map(|value| json!(value))
            .map_err(|_| "expected an integer".to_owned()),
        AttributeKind::Float => {
            let value = buffer
                .trim()
                .parse::<f64>()
                .map_err(|_| "expected a number".to_owned())?;
            if value.is_finite() {
                Ok(json!(value))
            } else {
                Err("expected a finite number".to_owned())
            }
        }
        AttributeKind::List => {
            let value: serde_json::Value = serde_json::from_str(buffer)
                .map_err(|error| format!("expected a JSON array: {error}"))?;
            if value.is_array() {
                Ok(value)
            } else {
                Err("expected a JSON array".to_owned())
            }
        }
        AttributeKind::Map => {
            let value: serde_json::Value = serde_json::from_str(buffer)
                .map_err(|error| format!("expected a JSON object: {error}"))?;
            if value.is_object() {
                Ok(value)
            } else {
                Err("expected a JSON object".to_owned())
            }
        }
        AttributeKind::Structured => {
            let value: serde_json::Value = serde_json::from_str(buffer)
                .map_err(|error| format!("expected a JSON array or object: {error}"))?;
            if value.is_array() || value.is_object() {
                Ok(value)
            } else {
                Err("expected a JSON array or object".to_owned())
            }
        }
        _ => Err("this attribute is not text editable".to_owned()),
    }
}

fn compact_value(value: &serde_json::Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 30 {
        let mut shortened: String = text.chars().take(29).collect();
        shortened.push('…');
        shortened
    } else {
        text
    }
}

/// Parses `OUROBOROSWM_UNDO_LIMIT`; invalid or absent uses 128.
pub(crate) fn undo_limit_from(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .map_or(128, |value| value.min(10_000))
}
