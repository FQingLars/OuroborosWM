//! Generic Lua layout bridge for OuroborosWM.
//!
//! This crate contains **no layout policy**. The Rust core cannot tile, float or
//! stack windows; it only snapshots the object tree, calls the configuration's
//! `layout` function and returns the rectangles Lua asked for. The workspace
//! converts them to `ui-ir` `GeometryProposal`s and applies the validated batch.
//!
//! # Lua API
//!
//! The configuration must define a global function:
//!
//! ```lua
//! function layout(ctx)
//!     local rects = {}
//!     for _, object in ipairs(ctx.objects) do
//!         if object.type == "root" then
//!             table.insert(rects, {
//!                 id = object.id,
//!                 x = 0,
//!                 y = 0,
//!                 width = ctx.width,
//!                 height = ctx.height,
//!             })
//!         end
//!     end
//!     return rects
//! end
//! ```
//!
//! ## Context
//!
//! `ctx` describes one layout pass:
//!
//! - `ctx.width`, `ctx.height` — logical desktop size for this pass. A resize
//!   passes the new size, so the same function handles startup and resizes.
//! - `ctx.objects` — array of object views in preorder (parents first).
//! - `ctx.by_id` — map from object id to the same view, for lookups.
//!
//! Each view has:
//!
//! - `id` — integer object id.
//! - `parent` — parent id, or `nil` for top-level objects.
//! - `type` — registered inspector type name (`"panel"`, `"window"`, a
//!   custom Lua/Rust type, ...). Unbound objects use the structural fallbacks
//!   `"root"` and `"object"`.
//! - `rect` — current rectangle as `{ x, y, width, height }`.
//! - `z`, `visible` — paint order and visibility.
//! - `children` — array of direct child ids.
//! - `attributes` — effective attribute values by name (source override or
//!   schema default).
//!
//! Nothing in this API is specific to panels or windows: rules keyed by
//! `object.type` or attribute values work the same for future object types.
//!
//! ## Result
//!
//! `layout` may return `nil` (no changes) or an array of assignments:
//!
//! ```lua
//! { id = 3, x = 0, y = 0, width = 1280, height = 32 }
//! ```
//!
//! Every `id`, `x`, `y`, `width` and `height` field is required. The bridge
//! does not clamp, round or otherwise validate geometry; that is layout policy.
//! An unknown object id or a malformed result is an error and no assignment is
//! applied, so a failed pass leaves the tree exactly as it was.

mod engine;
mod error;
mod scene;

pub use engine::{ENTRY_POINT, LayoutEngine};
pub use error::LayoutError;
pub use scene::{LayoutAssignment, LayoutObject, LayoutScene, OBJECT_TYPE, ROOT_TYPE};
