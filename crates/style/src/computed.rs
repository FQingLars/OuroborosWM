//! Result of the cascade.

use std::collections::HashMap;

use serde_json::Value;

/// Fully resolved visual properties for one object.
///
/// Computed values are derived data: they must not be persisted as source
/// styles. All `var(...)` references have already been resolved.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComputedStyle {
    values: HashMap<String, Value>,
}

impl ComputedStyle {
    /// Looks up a computed property by name.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values.get(name)
    }

    /// Whether a property has a computed value.
    pub fn contains(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    /// Iterates over all computed properties in unspecified order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.values
            .iter()
            .map(|(name, value)| (name.as_str(), value))
    }

    /// Number of computed properties.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether no properties were computed.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Inserts a fully resolved property value.
    ///
    /// Style integration code uses this to merge inspector fallbacks into the
    /// cascade result; the value must already be resolved.
    pub fn insert(&mut self, name: String, value: Value) {
        self.values.insert(name, value);
    }
}
