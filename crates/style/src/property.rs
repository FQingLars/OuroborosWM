//! Registry of known visual properties.

use std::collections::HashMap;

use serde_json::Value;

use crate::StyleError;

/// Definition of a visual property the cascade understands.
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyDefinition {
    /// Property name used in declarations.
    pub name: String,
    /// Whether the property takes the parent's computed value when unset.
    pub inheritable: bool,
    /// Value used when neither a rule nor inheritance provides one.
    pub default: Value,
}

impl PropertyDefinition {
    /// Creates a property definition.
    pub fn new(name: impl Into<String>, inheritable: bool, default: Value) -> Self {
        Self {
            name: name.into(),
            inheritable,
            default,
        }
    }
}

/// Set of known properties and their inheritance rules.
#[derive(Clone, Debug, Default)]
pub struct PropertyRegistry {
    properties: HashMap<String, PropertyDefinition>,
}

impl PropertyRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a property, rejecting duplicate names.
    pub fn register(&mut self, definition: PropertyDefinition) -> Result<(), StyleError> {
        if self.properties.contains_key(&definition.name) {
            return Err(StyleError::DuplicateProperty {
                name: definition.name,
            });
        }
        self.properties.insert(definition.name.clone(), definition);
        Ok(())
    }

    /// Looks up a property definition.
    pub fn get(&self, name: &str) -> Option<&PropertyDefinition> {
        self.properties.get(name)
    }

    /// Whether a property is registered.
    pub fn contains(&self, name: &str) -> bool {
        self.properties.contains_key(name)
    }

    /// All registered definitions in unspecified order.
    pub fn iter(&self) -> impl Iterator<Item = &PropertyDefinition> {
        self.properties.values()
    }

    /// Number of registered properties.
    pub fn len(&self) -> usize {
        self.properties.len()
    }

    /// Whether no properties are registered.
    pub fn is_empty(&self) -> bool {
        self.properties.is_empty()
    }
}
