//! Renderer-neutral display list.
//!
//! The renderer consumes this data; objects never draw themselves. Material and
//! image references are names resolved by the trusted asset registry, not raw
//! GPU handles.

use ouroboroswm_core::{Point, Rect};

/// One drawing operation in logical top-left coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum DrawOp {
    /// Solid or material-backed rectangle.
    Rect {
        /// Destination rectangle.
        rect: Rect,
        /// Fallback colour.
        color: String,
        /// Optional named custom material.
        material: Option<String>,
        /// Shader parameters, or `None` to fall back to the style.
        params: Option<[f32; 8]>,
        /// Stacking order.
        z: i32,
    },
    /// Text run.
    Text {
        /// Baseline origin.
        origin: Point,
        /// Text content.
        text: String,
        /// Font size.
        size: f32,
        /// Text colour.
        color: String,
        /// Optional named material.
        material: Option<String>,
        /// Stacking order.
        z: i32,
    },
    /// Named image asset.
    Image {
        /// Asset name.
        name: String,
        /// Destination rectangle.
        rect: Rect,
        /// Tint colour.
        tint: String,
        /// Stacking order.
        z: i32,
    },
    /// The object's own client surface.
    Surface {
        /// Destination rectangle.
        rect: Rect,
        /// Tint colour.
        tint: String,
        /// Stacking order.
        z: i32,
    },
}

/// An ordered display list. Order and `z` are both significant.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DrawList {
    ops: Vec<DrawOp>,
}

impl DrawList {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, op: DrawOp) {
        self.ops.push(op);
    }

    #[must_use]
    pub fn ops(&self) -> &[DrawOp] {
        &self.ops
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.ops.len()
    }
}
