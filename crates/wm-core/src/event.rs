use crate::{ObjectId, Rect};

/// State changes emitted by [`crate::ObjectTree`].
///
/// Events are buffered until [`crate::ObjectTree::take_events`] is called. This
/// keeps the core independent of a particular event loop.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Created {
        id: ObjectId,
        parent: Option<ObjectId>,
    },
    Removed {
        id: ObjectId,
        parent: Option<ObjectId>,
    },
    Reparented {
        id: ObjectId,
        old_parent: Option<ObjectId>,
        new_parent: Option<ObjectId>,
    },
    GeometryChanged {
        id: ObjectId,
        old: Rect,
        new: Rect,
    },
    VisibilityChanged {
        id: ObjectId,
        visible: bool,
    },
    ZChanged {
        id: ObjectId,
        old: i32,
        new: i32,
    },
    FocusChanged {
        old: Option<ObjectId>,
        new: Option<ObjectId>,
    },
}
