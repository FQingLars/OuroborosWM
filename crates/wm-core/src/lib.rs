//! Core object tree for OuroborosWM.
//!
//! This crate owns identity, hierarchy, geometry, visibility and focus. It does
//! not know about rendering, Lua or layout algorithms: those are layered on top.

pub mod event;
pub mod geometry;
pub mod id;
pub mod tree;

pub use event::Event;
pub use geometry::{Point, Rect};
pub use id::ObjectId;
pub use tree::{Object, ObjectTree, TreeError};
