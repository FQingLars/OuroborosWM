use super::*;

impl Workspace {
    pub(crate) fn apply_outcome(
        &mut self,
        target: ObjectId,
        outcome: BehaviorOutcome,
    ) -> Result<DispatchOutcome, Box<dyn Error>> {
        for error in &outcome.errors {
            eprintln!("lua handler: {error}");
        }

        // Handlers express intent; the adapter converts it into the typed
        // effect/geometry contract and validates the whole batch before any
        // state is touched.
        let (effects, geometry) = self.effects_for_outcome(&outcome)?;
        let tree = self.effect_tree()?;
        let validator = Validator::new(self.shell.inspector().registry().clone())?;
        if let Err(error) = validator
            .validate_effects(&tree, &effects)
            .and_then(|()| validator.validate_geometry(&tree, &geometry))
        {
            eprintln!("lua handler: {error}");
            return Ok(DispatchOutcome {
                consumed: outcome.consumed,
                capture: false,
            });
        }

        let relayout = outcome
            .effects
            .iter()
            .any(|effect| matches!(effect, EffectIntent::Window(_) | EffectIntent::Rect { .. }));
        let mut capture = false;
        for effect in effects.effects() {
            match effect {
                Effect::SetAttribute {
                    target,
                    property,
                    value,
                } => {
                    let object = self.object_for_effect(target)?;
                    self.set_style_attribute(object, property, value.clone())?;
                    if property == "maximized" || property == "fullscreen" {
                        // The state must reach the client even when Lua kept
                        // the same geometry (for example a screen-sized app).
                        self.note_resize(object);
                    }
                }
                Effect::SetVisible { target, visible } => {
                    let object = self.object_for_effect(target)?;
                    let changed = self
                        .tree
                        .object(object)
                        .is_ok_and(|node| node.visible() != *visible);
                    self.tree.set_visible(object, *visible)?;
                    if changed {
                        self.note_visibility(object, *visible);
                    }
                }
                Effect::Focus { target } => {
                    let next = target
                        .as_ref()
                        .map(|key| self.object_for_effect(key))
                        .transpose()?;
                    self.set_focus(next)?;
                }
                Effect::Raise { target } => {
                    let object = self.object_for_effect(target)?;
                    if object != self.root {
                        self.raise_window(object)?;
                    }
                }
                Effect::Close { target } => {
                    let object = self.object_for_effect(target)?;
                    if !self.close_request_active {
                        self.request_close(object)?;
                    }
                }
                Effect::RequestFrame { target } => {
                    self.frames.request(self.object_for_effect(target)?);
                }
                Effect::CapturePointer { capture: value, .. } => capture = *value,
            }
        }
        self.write_geometry(&geometry)?;
        if let Some(presentation) = outcome.presentation {
            self.presentations.insert(target, presentation);
        }

        if relayout
            && let Some(root) = self.tree.object(self.root).ok().map(|node| node.rect())
            && root.width > 0.0
            && root.height > 0.0
        {
            self.relayout(root.width, root.height)?;
        }
        Ok(DispatchOutcome {
            consumed: outcome.consumed,
            capture,
        })
    }

    /// Validates and applies one geometry change through the same contract as
    /// handler effects. Used by protocol adapters (layer-shell, X11) that
    /// receive geometry outside Lua.
    pub fn apply_geometry_proposal(
        &mut self,
        object: ObjectId,
        rect: Rect,
    ) -> Result<(), Box<dyn Error>> {
        let mut geometry = GeometryBatch::new();
        geometry.push(GeometryProposal {
            target: self.effect_key(object)?,
            rect,
        });
        self.apply_geometry(&geometry)
    }

    pub(crate) fn apply_geometry(
        &mut self,
        geometry: &GeometryBatch,
    ) -> Result<(), Box<dyn Error>> {
        let tree = self.effect_tree()?;
        let validator = Validator::new(self.shell.inspector().registry().clone())?;
        validator.validate_geometry(&tree, geometry)?;
        self.write_geometry(geometry)
    }

    pub(crate) fn write_geometry(
        &mut self,
        geometry: &GeometryBatch,
    ) -> Result<(), Box<dyn Error>> {
        for proposal in geometry.proposals() {
            let object = self.object_for_effect(&proposal.target)?;
            if self.tree.object(object)?.rect() == proposal.rect {
                continue;
            }
            self.tree.set_rect(object, proposal.rect)?;
            self.note_resize(object);
        }
        Ok(())
    }

    pub(crate) fn effects_for_outcome(
        &self,
        outcome: &BehaviorOutcome,
    ) -> Result<(EffectBatch, GeometryBatch), Box<dyn Error>> {
        let mut effects = EffectBatch::new();
        let mut geometry = GeometryBatch::new();

        for intent in &outcome.effects {
            match intent {
                EffectIntent::SetAttribute {
                    target,
                    property,
                    value,
                } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    effects.push(Effect::SetAttribute {
                        target: self.effect_key(object)?,
                        property: property.clone(),
                        value: value.clone(),
                    });
                }
                EffectIntent::Rect { target, rect } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    geometry.push(GeometryProposal {
                        target: self.effect_key(object)?,
                        rect: *rect,
                    });
                }
                EffectIntent::Focus { target } => {
                    let target = target
                        .as_ref()
                        .map(|target| {
                            self.resolve_target(target)
                                .map(|object| self.effect_key(object))
                                .transpose()
                        })
                        .transpose()?
                        .flatten();
                    effects.push(Effect::Focus { target });
                }
                EffectIntent::Raise { target } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    effects.push(Effect::Raise {
                        target: self.effect_key(object)?,
                    });
                }
                EffectIntent::Close { target } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    effects.push(Effect::Close {
                        target: self.effect_key(object)?,
                    });
                }
                EffectIntent::RequestFrame { target } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    effects.push(Effect::RequestFrame {
                        target: self.effect_key(object)?,
                    });
                }
                EffectIntent::Capture { target, capture } => {
                    let object = self
                        .resolve_target(target)
                        .ok_or_else(|| format!("effect target does not exist: {target:?}"))?;
                    effects.push(Effect::CapturePointer {
                        target: self.effect_key(object)?,
                        capture: *capture,
                    });
                }
                EffectIntent::Window(action) => {
                    self.push_window_action(action, &mut effects, &mut geometry)?;
                }
            }
        }

        Ok((effects, geometry))
    }

    pub(crate) fn push_window_action(
        &self,
        action: &WindowAction,
        effects: &mut EffectBatch,
        geometry: &mut GeometryBatch,
    ) -> Result<(), Box<dyn Error>> {
        let Some(object) = self.resolve_target(&action.id) else {
            return Ok(());
        };
        let key = self.effect_key(object)?;
        if action.animate {
            effects.push(Effect::RequestFrame {
                target: key.clone(),
            });
        }
        for (property, value) in &action.set {
            effects.push(Effect::SetAttribute {
                target: key.clone(),
                property: property.clone(),
                value: value.clone(),
            });
        }
        if let Some(visible) = action.visible {
            effects.push(Effect::SetVisible {
                target: key.clone(),
                visible,
            });
        }
        if let Some(rect) = action.rect {
            geometry.push(GeometryProposal {
                target: key.clone(),
                rect,
            });
        }
        if action.focus {
            effects.push(Effect::Focus {
                target: Some(key.clone()),
            });
        }
        if action.raise {
            effects.push(Effect::Raise {
                target: key.clone(),
            });
        }
        if action.close {
            effects.push(Effect::Close { target: key });
        }
        Ok(())
    }

    pub(crate) fn effect_key(&self, object: ObjectId) -> Result<StableKey, Box<dyn Error>> {
        if object == self.root {
            return Ok(StableKey::new("root")?);
        }
        Ok(StableKey::new(self.object_path_key(object)?)?)
    }

    pub(crate) fn object_for_effect(&self, key: &StableKey) -> Result<ObjectId, Box<dyn Error>> {
        if key.as_str() == "root" {
            return Ok(self.root);
        }
        // Top-level names may contain a colon (`window:kitty`). ObjectPath's
        // canonical key keeps that name verbatim, but parsing it as
        // `type:name` would split it and look for the wrong child. Resolve the
        // explicit name first, then fall back to the structured path.
        if let Some((object, _)) = self
            .names
            .iter()
            .find(|(_, name)| name.as_str() == key.as_str())
            && self.tree.contains(*object)
        {
            return Ok(*object);
        }
        let path = ObjectPath::parse(key.as_str())
            .ok_or_else(|| format!("invalid object path: {}", key.as_str()))?;
        self.object_by_path(&path)
    }

    pub(crate) fn effect_tree(&self) -> Result<TreeSpec, Box<dyn Error>> {
        let mut tree = TreeSpec::new();
        let root = self.tree.object(self.root)?;
        tree.push(NodeSpec {
            key: StableKey::new("root")?,
            name: None,
            type_name: "root".to_owned(),
            parent: None,
            rect: Some(root.rect()),
            attributes: BTreeMap::new(),
            classes: Vec::new(),
            states: Vec::new(),
            z: root.z(),
            visible: root.visible(),
        });
        for object in self.tree.preorder() {
            if object == self.root {
                continue;
            }
            let node = self.tree.object(object)?;
            let parent = node
                .parent()
                .map(|parent| self.effect_key(parent))
                .transpose()?;
            tree.push(NodeSpec {
                key: self.effect_key(object)?,
                name: None,
                type_name: self.object_type_name(object),
                parent,
                rect: Some(node.rect()),
                attributes: BTreeMap::new(),
                classes: Vec::new(),
                states: Vec::new(),
                z: node.z(),
                visible: node.visible(),
            });
        }
        Ok(tree)
    }
}
