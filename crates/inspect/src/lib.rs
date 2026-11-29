//! Object registry, attribute schemas and change subscriptions.
//!
//! This crate owns the inspection side of the desktop tree: the set of known
//! object types and their attribute schemas, the per-object source values edited
//! by the inspector, and the subscriptions used to notify observers (including
//! the autosave layer) about source changes.
//!
//! It deliberately knows nothing about Lua, Vulkan, the style engine or layout:
//! the style engine fills the *computed* value map, and the renderer consumes the
//! result. Computed values are never written into the source map, so they cannot
//! leak into persisted user settings.

mod change;
mod error;
mod id;
mod inspector;
mod path;
mod registry;
mod schema;
mod view;

pub use change::Change;
pub use error::InspectError;
pub use id::{SubscriptionId, TypeId};
pub use inspector::Inspector;
pub use path::{ObjectPath, PathSegment};
pub use registry::TypeRegistry;
pub use schema::{AttributeDef, AttributeKind, ObjectType};
pub use view::{AttributeView, ObjectView, RectView, TreeView, VIEW_FORMAT_VERSION};

pub use ouroboroswm_core::ObjectId;
