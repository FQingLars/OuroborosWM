//! Serializable inspector snapshots.
//!
//! These types are shared by the built-in overlay and external IPC clients.
//! They address objects by [`ObjectPath`](crate::ObjectPath), never by
//! `ObjectId`, so a snapshot stays meaningful across hot reloads.

use serde::{Deserialize, Serialize};

use ouroboroswm_core::Rect;

use crate::{AttributeDef, AttributeKind};

/// Bumped when the snapshot shape changes incompatibly.
pub const VIEW_FORMAT_VERSION: u32 = 1;

/// Rectangle in logical compositor coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RectView {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl From<Rect> for RectView {
    fn from(rect: Rect) -> Self {
        Self {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }
    }
}

/// One attribute with its schema metadata and both value views.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttributeView {
    pub name: String,
    /// `bool`, `int`, `float`, `string`, `color`, `enum`, `list`, `map`, `asset`.
    pub kind: String,
    /// Allowed values for `enum`, empty for other kinds.
    pub values: Vec<String>,
    /// Effective source value: inline edit, then inspector source, then default.
    pub source: serde_json::Value,
    /// Cascade result, including inheritance.
    pub computed: serde_json::Value,
    pub default: serde_json::Value,
    pub read_only: bool,
    pub inheritable: bool,
    pub description: String,
    /// True when an inline `User`-above edit or a persisted override is active.
    pub overridden: bool,
}

impl AttributeView {
    #[must_use]
    pub fn from_definition(
        definition: &AttributeDef,
        source: serde_json::Value,
        computed: serde_json::Value,
        overridden: bool,
    ) -> Self {
        let values = match &definition.kind {
            AttributeKind::Enum(values) => values.clone(),
            _ => Vec::new(),
        };
        Self {
            name: definition.name.clone(),
            kind: definition.kind.to_string(),
            values,
            source,
            computed,
            default: definition.default.clone(),
            read_only: definition.read_only,
            inheritable: definition.inheritable,
            description: definition.description.clone(),
            overridden,
        }
    }
}

/// One object in a preorder snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjectView {
    /// Canonical `ObjectPath` key; the root is the empty string.
    pub path: String,
    pub type_name: String,
    pub name: Option<String>,
    pub parent: Option<String>,
    pub rect: RectView,
    pub z: i32,
    pub visible: bool,
    pub focused: bool,
    pub children: Vec<String>,
    pub attributes: Vec<AttributeView>,
}

/// Whole-tree snapshot in preorder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TreeView {
    pub format_version: u32,
    pub root: String,
    pub objects: Vec<ObjectView>,
}
