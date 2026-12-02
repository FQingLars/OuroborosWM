use super::*;

impl Workspace {
    pub fn set_style_attribute(
        &mut self,
        object: ObjectId,
        property: &str,
        value: serde_json::Value,
    ) -> Result<(), Box<dyn Error>> {
        self.apply_style_value(object, property, Some(value))
    }

    /// Explicit display/persistence name of an object, if it has one.
    #[must_use]
    pub fn object_name(&self, object: ObjectId) -> Option<&str> {
        self.names.get(&object).map(String::as_str)
    }

    /// Stable path from the root, built from type/name/sibling index.
    ///
    /// `ObjectId` is intentionally not part of this identity: ids change when
    /// the workspace is rebuilt from a hot-reloaded config.
    pub fn object_path(&self, object: ObjectId) -> Result<ObjectPath, Box<dyn Error>> {
        let mut segments = Vec::new();
        let mut current = Some(object);
        while let Some(id) = current {
            if id == self.root {
                break;
            }
            let node = self.tree.object(id)?;
            let type_name = self.object_type_name(id);
            let name = self.names.get(&id).cloned().unwrap_or_default();
            let index = self.sibling_index(id, &type_name)?;
            segments.push(PathSegment::new(type_name, name, index));
            current = node.parent();
        }
        segments.reverse();
        Ok(ObjectPath::new(segments))
    }

    /// Canonical override/IPC key for an object.
    pub fn object_path_key(&self, object: ObjectId) -> Result<String, Box<dyn Error>> {
        Ok(self.object_path(object)?.key())
    }

    /// Resolves an [`ObjectPath`] back to the current runtime handle.
    ///
    /// Segments with a type only match that type; named segments match the
    /// explicit name. This is the IPC/override counterpart of [`Self::object_path`].
    pub fn object_by_path(&self, path: &ObjectPath) -> Result<ObjectId, Box<dyn Error>> {
        let mut current = self.root;
        for segment in path.segments() {
            let children = self.tree.children(current)?;
            let mut index = 0;
            let mut found = None;
            for child in children {
                if !segment.type_name.is_empty()
                    && self.object_type_name(*child) != segment.type_name
                {
                    continue;
                }
                if segment.name.is_empty() {
                    if index == segment.index {
                        found = Some(*child);
                        break;
                    }
                    index += 1;
                } else if self
                    .names
                    .get(child)
                    .is_some_and(|name| name == &segment.name)
                {
                    found = Some(*child);
                    break;
                }
            }
            current = found.ok_or_else(|| format!("object path not found: {}", path.key()))?;
        }
        Ok(current)
    }

    /// Serializable snapshot of one object, addressed by `ObjectPath`.
    pub fn object_view(&self, object: ObjectId) -> Result<ObjectView, Box<dyn Error>> {
        let paths = self.path_map()?;
        self.object_view_with_paths(object, &paths)
    }

    /// Serializable preorder snapshot used by the external inspector.
    pub fn tree_view(&self) -> Result<TreeView, Box<dyn Error>> {
        let paths = self.path_map()?;
        let objects = self
            .tree
            .preorder()
            .into_iter()
            .map(|id| self.object_view_with_paths(id, &paths))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(TreeView {
            format_version: VIEW_FORMAT_VERSION,
            root: String::new(),
            objects,
        })
    }

    pub(crate) fn path_map(&self) -> Result<HashMap<ObjectId, String>, Box<dyn Error>> {
        let mut paths = HashMap::new();
        for id in self.tree.preorder() {
            paths.insert(id, self.object_path_key(id)?);
        }
        Ok(paths)
    }

    pub(crate) fn object_view_with_paths(
        &self,
        object: ObjectId,
        paths: &HashMap<ObjectId, String>,
    ) -> Result<ObjectView, Box<dyn Error>> {
        let node = self.tree.object(object)?;
        let path = paths
            .get(&object)
            .cloned()
            .ok_or_else(|| format!("missing path for {object}"))?;
        let type_name = if object == self.root {
            "root".to_owned()
        } else {
            self.object_type_name(object)
        };
        let attributes = self
            .shell
            .inspector()
            .bound_type(object)
            .ok()
            .and_then(|type_id| self.shell.inspector().schema(type_id).ok())
            .map(|definitions| {
                definitions
                    .iter()
                    .map(|definition| {
                        let overridden = self
                            .styles
                            .engine()
                            .inline(object.get())
                            .is_some_and(|inline| inline.contains_key(&definition.name));
                        let source = self.source_attribute_value(object, &definition.name);
                        let computed = self
                            .styles
                            .effective(object)
                            .and_then(|style| style.get(&definition.name))
                            .cloned()
                            .or_else(|| {
                                self.shell
                                    .inspector()
                                    .get_computed(object, &definition.name)
                                    .ok()
                            })
                            .unwrap_or_else(|| definition.default.clone());
                        AttributeView::from_definition(definition, source, computed, overridden)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let children = node
            .children()
            .iter()
            .filter_map(|child| paths.get(child).cloned())
            .collect();
        let parent = node.parent().and_then(|parent| paths.get(&parent).cloned());
        Ok(ObjectView {
            path,
            type_name,
            name: self.names.get(&object).cloned(),
            parent,
            rect: RectView::from(node.rect()),
            z: node.z(),
            visible: node.visible(),
            focused: self.tree.focused() == Some(object),
            children,
            attributes,
        })
    }

    /// Applies persisted overrides by path, with a legacy-name fallback for
    /// sidecars written before `ObjectPath` existed.
    pub(crate) fn apply_persisted_overrides(&mut self) -> Result<(), Box<dyn Error>> {
        let entries: Vec<(
            String,
            std::collections::BTreeMap<String, serde_json::Value>,
        )> = self
            .overrides
            .iter()
            .map(|(key, properties)| (key.clone(), properties.clone()))
            .collect();
        let mut by_path = HashMap::new();
        let mut by_name = HashMap::new();
        for id in self.tree.preorder() {
            if id == self.root {
                continue;
            }
            if let Ok(key) = self.object_path_key(id) {
                by_path.insert(key, id);
            }
            if let Some(name) = self.names.get(&id) {
                by_name.entry(name.clone()).or_insert(id);
            }
        }
        for (key, properties) in entries {
            let Some(id) = by_path
                .get(&key)
                .copied()
                .or_else(|| by_name.get(&key).copied())
            else {
                continue;
            };
            for (property, value) in properties {
                self.styles.set_inline(id, property, value);
            }
        }
        Ok(())
    }

    pub(crate) fn apply_overrides_for_object(
        &mut self,
        object: ObjectId,
        skip_minimized: bool,
    ) -> Result<(), Box<dyn Error>> {
        let path = self.object_path(object)?;
        let key = path.key();
        let mut keys = Vec::new();
        if let Some(legacy) = path.legacy_name()
            && legacy != key
        {
            keys.push(legacy.to_owned());
        }
        keys.push(key);
        for key in keys {
            if let Some(properties) = self.overrides.get(&key).cloned() {
                for (property, value) in properties {
                    // A fresh launch should show its window even if an older
                    // session persisted `minimized=true` for the same app.
                    if skip_minimized && property == "minimized" {
                        continue;
                    }
                    self.styles.set_inline(object, property, value);
                }
            }
        }
        Ok(())
    }

    /// Persists (or removes) one inline value under the object's stable path.
    pub(super) fn persist_style_value(
        &mut self,
        object: ObjectId,
        property: &str,
        value: Option<serde_json::Value>,
    ) -> Result<(), Box<dyn Error>> {
        let path = self.object_path(object)?;
        let key = path.key();
        match &value {
            Some(value) => self.overrides.set(&key, property, value.clone()),
            None => self.overrides.remove(&key, property),
        }
        if let Some(legacy) = path.legacy_name()
            && legacy != key
        {
            self.overrides.remove(legacy, property);
        }
        Ok(())
    }

    pub(crate) fn object_type_name(&self, object: ObjectId) -> String {
        self.shell
            .inspector()
            .bound_type(object)
            .ok()
            .and_then(|type_id| {
                self.shell
                    .inspector()
                    .registry()
                    .name(type_id)
                    .ok()
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "object".to_owned())
    }

    pub(crate) fn sibling_index(
        &self,
        object: ObjectId,
        type_name: &str,
    ) -> Result<usize, Box<dyn Error>> {
        let node = self.tree.object(object)?;
        let Some(parent) = node.parent() else {
            return Ok(0);
        };
        let mut index = 0;
        for sibling in self.tree.children(parent)? {
            if *sibling == object {
                break;
            }
            if self.object_type_name(*sibling) == type_name {
                index += 1;
            }
        }
        Ok(index)
    }

    /// Assigns a stable persistence name to a tree object. Existing overrides
    /// for its path (or legacy name) are applied immediately.
    pub fn name_object(&mut self, object: ObjectId, name: String) -> Result<(), Box<dyn Error>> {
        self.name_object_impl(object, name, false)
    }

    pub(crate) fn name_object_impl(
        &mut self,
        object: ObjectId,
        name: String,
        skip_minimized: bool,
    ) -> Result<(), Box<dyn Error>> {
        if self.names.get(&object) == Some(&name) {
            return Ok(());
        }
        self.names.insert(object, name);
        self.apply_overrides_for_object(object, skip_minimized)?;
        self.refresh_styles()?;
        if self.is_window(object) {
            self.dispatch_window_restore(object)?;
        }
        Ok(())
    }

    /// Assigns a collision-free name to a client window and applies overrides
    /// for the resulting path. Auto names use `window:<app_id>` with `#N`
    /// suffixes, so several windows of one application do not share edits.
    pub(crate) fn assign_window_name(
        &mut self,
        object: ObjectId,
        app_id: &str,
    ) -> Result<(), Box<dyn Error>> {
        let current = self.names.get(&object).cloned();
        if current
            .as_deref()
            .is_some_and(|name| !name.starts_with("window:"))
        {
            return Ok(());
        }
        let base = format!(
            "window:{}",
            if app_id.is_empty() { "window" } else { app_id }
        );
        let mut candidate = base.clone();
        let mut suffix = 2;
        while self
            .names
            .iter()
            .any(|(id, name)| *id != object && name == &candidate)
        {
            candidate = format!("{base}#{suffix}");
            suffix += 1;
        }
        if current.as_deref() == Some(candidate.as_str()) {
            return Ok(());
        }
        self.name_object_impl(object, candidate, true)
    }

    /// Flushes pending inspector edits after the autosave debounce.
    pub fn autosave_tick(&mut self) -> Result<bool, Box<dyn Error>> {
        let Some(path) = self.overrides_path.as_deref() else {
            return Ok(false);
        };
        Ok(self.overrides.save_if_due(path, Instant::now())?)
    }

    /// Persists pending inspector edits immediately (shutdown/tests).
    pub fn save_overrides_now(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(path) = self.overrides_path.as_deref() else {
            return Ok(());
        };
        self.overrides.save_now(path)?;
        Ok(())
    }

    /// Persisted inspector edits, used when rebuilding the workspace.
    #[must_use]
    pub fn overrides(&self) -> &Overrides {
        &self.overrides
    }

    /// Path of the sidecar autosave file, if persistence is enabled.
    #[must_use]
    pub fn overrides_path(&self) -> Option<&std::path::Path> {
        self.overrides_path.as_deref()
    }
}
