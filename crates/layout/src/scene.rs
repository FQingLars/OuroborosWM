use std::collections::BTreeMap;

use ouroboroswm_core::{ObjectId, ObjectTree, Rect};
use ouroboroswm_inspect::Inspector;
use serde_json::Value;

/// Type name reported for an unbound object that has no parent.
pub const ROOT_TYPE: &str = "root";
/// Type name reported for an unbound object below a parent.
pub const OBJECT_TYPE: &str = "object";

/// A plain, Lua-friendly snapshot of one tree node.
///
/// Attributes are the *effective* inspector values (source override or schema
/// default), so layout code can read `object.attributes.thickness` without
/// touching Rust. Unbound objects report [`ROOT_TYPE`] or [`OBJECT_TYPE`] as
/// their type; every bound object reports its registered type name.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutObject {
    pub id: ObjectId,
    pub parent: Option<ObjectId>,
    pub type_name: String,
    pub rect: Rect,
    pub z: i32,
    pub visible: bool,
    pub children: Vec<ObjectId>,
    pub attributes: BTreeMap<String, Value>,
}

/// The complete input of one layout pass.
///
/// `width` and `height` are the logical desktop dimensions for this pass, not
/// necessarily the values from the configuration file: a resize passes the new
/// window size.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutScene {
    pub width: f32,
    pub height: f32,
    pub objects: Vec<LayoutObject>,
}

impl LayoutScene {
    /// Captures `tree` and `inspector` at logical size `width` × `height`.
    ///
    /// Objects are stored in preorder, matching [`ObjectTree::preorder`], so Lua
    /// can process parents before children. The snapshot is a value: mutating
    /// the tree afterwards does not change it.
    #[must_use]
    pub fn from_tree(tree: &ObjectTree, inspector: &Inspector, width: f32, height: f32) -> Self {
        let objects = tree
            .preorder()
            .into_iter()
            .filter_map(|id| {
                let object = tree.object(id).ok()?;
                let parent = object.parent();
                let type_name = inspector
                    .bound_type(id)
                    .ok()
                    .and_then(|type_id| inspector.registry().name(type_id).ok())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        if parent.is_none() {
                            ROOT_TYPE.to_owned()
                        } else {
                            OBJECT_TYPE.to_owned()
                        }
                    });
                let mut attributes = BTreeMap::new();
                if let Ok(type_id) = inspector.bound_type(id)
                    && let Ok(schema) = inspector.schema(type_id)
                {
                    for definition in schema {
                        if let Ok(value) = inspector.get_computed(id, &definition.name) {
                            attributes.insert(definition.name.clone(), value);
                        }
                    }
                }
                Some(LayoutObject {
                    id,
                    parent,
                    type_name,
                    rect: object.rect(),
                    z: object.z(),
                    visible: object.visible(),
                    children: object.children().to_vec(),
                    attributes,
                })
            })
            .collect();

        Self {
            width,
            height,
            objects,
        }
    }
}

/// A rectangle the Lua layout wants applied to `id`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutAssignment {
    pub id: ObjectId,
    pub rect: Rect,
}
