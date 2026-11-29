//! The cascade engine: layers, specificity and computed styles.

use std::collections::HashMap;

use serde_json::Value;

use crate::{
    ComputedStyle, PropertyRegistry, Specificity, StyleError, StyleSheet, StyleTarget, VariableMap,
    normalize_name, resolve_value,
};

/// Cascade layer. Precedence is `Default < Theme < User`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    /// Built-in defaults, lowest precedence.
    Default,
    /// Theme-provided rules.
    Theme,
    /// User edits, highest precedence.
    User,
}

impl Layer {
    /// All layers in increasing precedence order.
    pub const ALL: [Self; 3] = [Self::Default, Self::Theme, Self::User];

    fn index(self) -> usize {
        match self {
            Self::Default => 0,
            Self::Theme => 1,
            Self::User => 2,
        }
    }
}

/// Three values, one per cascade layer.
#[derive(Clone, Debug, Default)]
struct Layered<T> {
    default: T,
    theme: T,
    user: T,
}

impl<T> Layered<T> {
    fn get(&self, layer: Layer) -> &T {
        match layer {
            Layer::Default => &self.default,
            Layer::Theme => &self.theme,
            Layer::User => &self.user,
        }
    }

    fn get_mut(&mut self, layer: Layer) -> &mut T {
        match layer {
            Layer::Default => &mut self.default,
            Layer::Theme => &mut self.theme,
            Layer::User => &mut self.user,
        }
    }

    fn iter(&self) -> [&T; 3] {
        [&self.default, &self.theme, &self.user]
    }
}

/// Total ordering of declarations: layer, then specificity, then source order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    layer: usize,
    specificity: Specificity,
    source_order: usize,
}

/// Holds the three style layers, property definitions and variables.
#[derive(Clone, Debug, Default)]
pub struct StyleEngine {
    registry: PropertyRegistry,
    sheets: Layered<StyleSheet>,
    /// Per-object inspector edits. They outrank every selector layer.
    inline: HashMap<u64, HashMap<String, Value>>,
    global_variables: VariableMap,
    layer_variables: Layered<VariableMap>,
}

impl StyleEngine {
    /// Creates an engine with no rules, properties or variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the property registry.
    pub fn with_registry(mut self, registry: PropertyRegistry) -> Self {
        self.registry = registry;
        self
    }

    /// The property registry used by [`StyleEngine::compute`].
    pub fn registry(&self) -> &PropertyRegistry {
        &self.registry
    }

    /// Mutable access to the property registry.
    pub fn registry_mut(&mut self) -> &mut PropertyRegistry {
        &mut self.registry
    }

    /// The style sheet of a layer.
    pub fn sheet(&self, layer: Layer) -> &StyleSheet {
        self.sheets.get(layer)
    }

    /// Mutable access to a layer's style sheet.
    pub fn sheet_mut(&mut self, layer: Layer) -> &mut StyleSheet {
        self.sheets.get_mut(layer)
    }

    /// Replaces a layer's style sheet.
    pub fn set_sheet(&mut self, layer: Layer, sheet: StyleSheet) {
        *self.sheets.get_mut(layer) = sheet;
    }

    /// Sets a per-object inline declaration, outranking every selector rule.
    ///
    /// Inspector edits use this path: they are stored separately from both the
    /// layer sheets and the object's source attributes.
    pub fn set_inline(&mut self, id: u64, property: impl Into<String>, value: Value) {
        self.inline
            .entry(id)
            .or_default()
            .insert(property.into(), value);
    }

    /// Removes one inline declaration, returning whether it existed.
    pub fn remove_inline(&mut self, id: u64, property: &str) -> bool {
        let Some(declarations) = self.inline.get_mut(&id) else {
            return false;
        };
        let removed = declarations.remove(property).is_some();
        if declarations.is_empty() {
            self.inline.remove(&id);
        }
        removed
    }

    /// Removes every inline declaration of an object.
    pub fn clear_inline(&mut self, id: u64) -> bool {
        self.inline.remove(&id).is_some()
    }

    /// Inline declarations of an object, if any.
    pub fn inline(&self, id: u64) -> Option<&HashMap<String, Value>> {
        self.inline.get(&id)
    }

    /// Sets a variable in one layer. Names without `--` are prefixed.
    pub fn set_variable(&mut self, layer: Layer, name: impl Into<String>, value: Value) {
        self.layer_variables
            .get_mut(layer)
            .insert(normalize_name(name), value);
    }

    /// Sets several variables in one layer.
    pub fn set_variables(
        &mut self,
        layer: Layer,
        variables: impl IntoIterator<Item = (String, Value)>,
    ) {
        for (name, value) in variables {
            self.set_variable(layer, name, value);
        }
    }

    /// Removes a variable from one layer.
    pub fn remove_variable(&mut self, layer: Layer, name: &str) {
        self.layer_variables
            .get_mut(layer)
            .remove(&normalize_name(name));
    }

    /// Sets a variable shared by all layers (lowest variable precedence).
    pub fn set_global_variable(&mut self, name: impl Into<String>, value: Value) {
        self.global_variables.insert(normalize_name(name), value);
    }

    /// Sets several shared variables.
    pub fn set_global_variables(&mut self, variables: impl IntoIterator<Item = (String, Value)>) {
        for (name, value) in variables {
            self.set_global_variable(name, value);
        }
    }

    /// Removes a shared variable.
    pub fn remove_global_variable(&mut self, name: &str) {
        self.global_variables.remove(&normalize_name(name));
    }

    /// Effective variable value visible from `layer`: layer value or shared value.
    pub fn variable(&self, layer: Layer, name: &str) -> Option<&Value> {
        let name = normalize_name(name);
        self.layer_variables
            .get(layer)
            .get(&name)
            .or_else(|| self.global_variables.get(&name))
    }

    /// Value of a shared variable.
    pub fn global_variable(&self, name: &str) -> Option<&Value> {
        self.global_variables.get(&normalize_name(name))
    }

    /// Resolves every variable value up front, reporting cycles and bad refs.
    pub fn validate_variables(&self) -> Result<(), StyleError> {
        let variables = self.merged_variables();
        for value in variables.values() {
            resolve_value(value, &variables)?;
        }
        Ok(())
    }

    /// Computes the style for `target` given an optional parent's style.
    ///
    /// Returns an error if a value that actually wins the cascade refers to
    /// an unknown variable, a malformed variable or a variable cycle.
    pub fn compute(
        &self,
        target: &StyleTarget,
        parent: Option<&ComputedStyle>,
    ) -> Result<ComputedStyle, StyleError> {
        let variables = self.merged_variables();
        let winners = self.winning_declarations(target);
        let mut computed = ComputedStyle::default();

        for definition in self.registry.iter() {
            let raw = winners.get(&definition.name).map_or_else(
                || {
                    if definition.inheritable {
                        parent
                            .and_then(|style| style.get(&definition.name))
                            .cloned()
                            .unwrap_or_else(|| definition.default.clone())
                    } else {
                        definition.default.clone()
                    }
                },
                |(_, value)| (*value).clone(),
            );
            computed.insert(definition.name.clone(), resolve_value(&raw, &variables)?);
        }

        // Unregistered properties are still usable as plain visual values;
        // without a definition they are neither inherited nor defaulted.
        for (property, (_, value)) in &winners {
            if !self.registry.contains(property) {
                computed.insert(property.clone(), resolve_value(value, &variables)?);
            }
        }

        Ok(computed)
    }

    fn winning_declarations<'a>(
        &'a self,
        target: &StyleTarget,
    ) -> HashMap<String, (Rank, &'a Value)> {
        let mut winners: HashMap<String, (Rank, &Value)> = HashMap::new();
        for layer in Layer::ALL {
            for (source_order, rule) in self.sheets.get(layer).rules().iter().enumerate() {
                if !rule.selector.matches(target) {
                    continue;
                }
                let rank = Rank {
                    layer: layer.index(),
                    specificity: rule.selector.specificity(),
                    source_order,
                };
                for (property, value) in &rule.declarations {
                    if winners
                        .get(property.as_str())
                        .is_none_or(|(current, _)| rank >= *current)
                    {
                        winners.insert(property.clone(), (rank, value));
                    }
                }
            }
        }

        if let Some(declarations) = self.inline.get(&target.id) {
            // One rank above User: inline edits always win a selector rule,
            // regardless of specificity. Specificity stays default so two
            // inline declarations of the same property resolve by insertion.
            let rank = Rank {
                layer: Layer::User.index() + 1,
                specificity: Specificity::default(),
                source_order: 0,
            };
            for (property, value) in declarations {
                if winners
                    .get(property.as_str())
                    .is_none_or(|(current, _)| rank >= *current)
                {
                    winners.insert(property.clone(), (rank, value));
                }
            }
        }
        winners
    }

    fn merged_variables(&self) -> VariableMap {
        let mut merged = self.global_variables.clone();
        for variables in self.layer_variables.iter() {
            for (name, value) in variables {
                merged.insert(name.clone(), value.clone());
            }
        }
        merged
    }
}

#[cfg(test)]
mod tests {
    use super::{Layer, Rank};
    use crate::Specificity;

    #[test]
    fn rank_ignores_source_order_across_layers() {
        let low = Rank {
            layer: Layer::User.index(),
            specificity: Specificity::default(),
            source_order: 0,
        };
        let high = Rank {
            layer: Layer::Theme.index(),
            specificity: Specificity {
                ids: 9,
                classes_and_states: 9,
                types: 9,
            },
            source_order: 99,
        };
        assert!(low > high);
    }
}
