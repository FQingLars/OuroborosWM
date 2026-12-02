//! Declarative component tree.
//!
//! `TreeSpec` is a side-effect-free description. It never creates runtime
//! objects by itself; a validator accepts it and a transactional adapter turns
//! it into committed state. Parent links use stable keys, not declaration
//! order or runtime ids.

use std::collections::BTreeMap;

use ouroboroswm_core::Rect;
use serde_json::Value;

use crate::StableKey;

/// One declared UI node.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeSpec {
    /// Durable identity.
    pub key: StableKey,
    /// Optional display name used by the inspector and persistence.
    pub name: Option<String>,
    /// Registered object type name.
    pub type_name: String,
    /// Parent key, `None` for a root.
    pub parent: Option<StableKey>,
    /// Initial geometry, if the declaration owns it.
    pub rect: Option<Rect>,
    /// Schema-validated attributes.
    pub attributes: BTreeMap<String, Value>,
    /// Style classes.
    pub classes: Vec<String>,
    /// Style states such as `hovered` or `selected`.
    pub states: Vec<String>,
    /// Stacking offset inside the parent.
    pub z: i32,
    /// Whether the node participates in hit-testing and rendering.
    pub visible: bool,
}

impl NodeSpec {
    /// Creates a visible node with no attributes, classes or geometry.
    #[must_use]
    pub fn new(key: StableKey, type_name: impl Into<String>) -> Self {
        Self {
            key,
            name: None,
            type_name: type_name.into(),
            parent: None,
            rect: None,
            attributes: BTreeMap::new(),
            classes: Vec::new(),
            states: Vec::new(),
            z: 0,
            visible: true,
        }
    }

    #[must_use]
    pub fn with_parent(mut self, parent: StableKey) -> Self {
        self.parent = Some(parent);
        self
    }

    #[must_use]
    pub fn with_rect(mut self, rect: Rect) -> Self {
        self.rect = Some(rect);
        self
    }

    #[must_use]
    pub fn with_attribute(mut self, name: impl Into<String>, value: Value) -> Self {
        self.attributes.insert(name.into(), value);
        self
    }

    #[must_use]
    pub fn with_classes(mut self, classes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.classes.extend(classes.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub fn with_states(mut self, states: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.states.extend(states.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub fn with_z(mut self, z: i32) -> Self {
        self.z = z;
        self
    }

    #[must_use]
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }
}

/// A flat list of nodes; parent links define the tree.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TreeSpec {
    nodes: Vec<NodeSpec>,
}

impl TreeSpec {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, node: NodeSpec) {
        self.nodes.push(node);
    }

    #[must_use]
    pub fn nodes(&self) -> &[NodeSpec] {
        &self.nodes
    }

    #[must_use]
    pub fn get(&self, key: &StableKey) -> Option<&NodeSpec> {
        self.nodes.iter().find(|node| &node.key == key)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}
