//! Cascade state for UI objects and the computed values read by the renderer.

use std::collections::HashMap;

use ouroboroswm_core::{ObjectId, ObjectTree};
use ouroboroswm_inspect::Inspector;
use ouroboroswm_style::{
    ComputedStyle, Layer, PropertyDefinition, PropertyRegistry, Rule, StyleEngine, StyleError,
    StyleSheet, StyleTarget,
};
use serde_json::Value;

use crate::{UiError, UiVariable};
use ouroboroswm_ui_ir::StyleSheetSpec;

/// Per-object selector metadata supplied by `wm.spawn`.
#[derive(Clone, Debug, Default)]
pub struct StyleMeta {
    pub classes: Vec<String>,
    pub states: Vec<String>,
}

/// Owns the cascade engine and the computed style of every bound object.
#[derive(Debug)]
pub struct StyleRuntime {
    engine: StyleEngine,
    meta: HashMap<ObjectId, StyleMeta>,
    effective: HashMap<ObjectId, ComputedStyle>,
}

impl StyleRuntime {
    /// Builds a runtime from every registered type schema and the declared rules.
    pub fn new(
        registry: &ouroboroswm_inspect::TypeRegistry,
        styles: &StyleSheetSpec,
        variables: &[UiVariable],
        meta: HashMap<ObjectId, StyleMeta>,
    ) -> Result<Self, UiError> {
        let mut properties = PropertyRegistry::new();
        for ty in registry.iter() {
            for attribute in ty.attributes() {
                if !properties.contains(&attribute.name) {
                    properties.register(PropertyDefinition::new(
                        attribute.name.clone(),
                        attribute.inheritable,
                        Value::Null,
                    ))?;
                }
            }
        }
        for rule in styles.rules() {
            for property in rule.declarations.keys() {
                if !properties.contains(property) {
                    properties.register(PropertyDefinition::new(
                        property.clone(),
                        false,
                        Value::Null,
                    ))?;
                }
            }
        }

        let mut engine = StyleEngine::new().with_registry(properties);
        for layer in Layer::ALL {
            let mut sheet = StyleSheet::new();
            for rule in styles.rules().iter().filter(|rule| rule.layer == layer) {
                sheet.push(Rule::new(
                    rule.selector.clone(),
                    rule.declarations
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect(),
                ));
            }
            engine.set_sheet(layer, sheet);
        }
        for variable in variables {
            match variable.layer {
                Some(layer) => {
                    engine.set_variable(layer, variable.name.clone(), variable.value.clone())
                }
                None => engine.set_global_variable(variable.name.clone(), variable.value.clone()),
            }
        }

        Ok(Self {
            engine,
            meta,
            effective: HashMap::new(),
        })
    }

    /// Wraps an already configured engine, used by the Rust fallback theme.
    #[must_use]
    pub fn from_engine(engine: StyleEngine, meta: HashMap<ObjectId, StyleMeta>) -> Self {
        Self {
            engine,
            meta,
            effective: HashMap::new(),
        }
    }

    /// Cascade engine, for inline inspector edits and diagnostics.
    #[must_use]
    pub fn engine(&self) -> &StyleEngine {
        &self.engine
    }

    /// Recomputes every bound object in tree order and writes the cascade
    /// result to the inspector's computed map.
    ///
    /// Source/default values are read through `Inspector::get`; the previous
    /// computed map is never used as input, so a removed rule disappears.
    pub fn compute(&mut self, tree: &ObjectTree, inspector: &mut Inspector) -> Result<(), UiError> {
        let mut targets: HashMap<ObjectId, StyleTarget> = HashMap::new();
        let mut effective: HashMap<ObjectId, ComputedStyle> = HashMap::new();
        let mut cascades: Vec<(ObjectId, Vec<String>, ComputedStyle)> = Vec::new();

        for id in tree.preorder() {
            let Ok(type_id) = inspector.bound_type(id) else {
                continue;
            };
            let type_name = inspector.registry().name(type_id)?.to_owned();
            let meta = self.meta.get(&id).cloned().unwrap_or_default();

            let parent = tree.parent(id)?;
            let mut target = StyleTarget::new(id.get(), type_name)
                .with_classes(meta.classes)
                .with_states(meta.states);
            if let Some(parent) = parent
                && let Some(parent_target) = targets.get(&parent)
            {
                target = target.with_parent(parent_target.clone());
            }

            let parent_style = parent.and_then(|parent| effective.get(&parent));
            let cascade = self.engine.compute(&target, parent_style)?;

            let mut style = ComputedStyle::default();
            let mut declared = Vec::new();
            {
                let schema = inspector.registry().schema(type_id)?;
                for definition in schema {
                    declared.push(definition.name.clone());
                    if let Ok(value) = inspector.get(id, &definition.name) {
                        style.insert(definition.name.clone(), value);
                    }
                }
            }
            for (name, value) in cascade.iter() {
                if !value.is_null() {
                    style.insert(name.to_owned(), value.clone());
                }
            }

            targets.insert(id, target);
            effective.insert(id, style);
            cascades.push((id, declared, cascade));
        }

        for (id, declared, cascade) in cascades {
            inspector.clear_computed(id)?;
            for (name, value) in cascade.iter() {
                if !value.is_null() && declared.iter().any(|field| field == name) {
                    inspector.set_computed(id, name, value.clone())?;
                }
            }
        }

        self.effective = effective;
        Ok(())
    }

    /// Effective computed style of an object (source/default + cascade).
    #[must_use]
    pub fn effective(&self, id: ObjectId) -> Option<&ComputedStyle> {
        self.effective.get(&id)
    }

    /// Adds an inspector edit that outranks every selector layer.
    pub fn set_inline(&mut self, id: ObjectId, property: impl Into<String>, value: Value) {
        self.engine.set_inline(id.get(), property, value);
    }

    /// Removes one inline edit of an object.
    pub fn remove_inline(&mut self, id: ObjectId, property: &str) -> bool {
        self.engine.remove_inline(id.get(), property)
    }

    /// Removes all inline edits of an object.
    pub fn clear_inline(&mut self, id: ObjectId) -> bool {
        self.engine.clear_inline(id.get())
    }

    /// Validates variables without recomputing styles.
    pub fn validate_variables(&self) -> Result<(), StyleError> {
        self.engine.validate_variables()
    }
}
