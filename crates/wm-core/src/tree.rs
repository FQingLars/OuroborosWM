use std::collections::HashMap;

use thiserror::Error;

use crate::{Event, ObjectId, Rect};

/// An object in the WM tree.
///
/// The core stores only structural state. Type names, attributes and computed
/// styles live in `ouroboroswm-inspect` / `ouroboroswm-style`.
#[derive(Debug)]
pub struct Object {
    id: ObjectId,
    parent: Option<ObjectId>,
    children: Vec<ObjectId>,
    rect: Rect,
    visible: bool,
    z: i32,
}

impl Object {
    #[must_use]
    pub const fn id(&self) -> ObjectId {
        self.id
    }

    #[must_use]
    pub const fn parent(&self) -> Option<ObjectId> {
        self.parent
    }

    #[must_use]
    pub fn children(&self) -> &[ObjectId] {
        &self.children
    }

    #[must_use]
    pub const fn rect(&self) -> Rect {
        self.rect
    }

    #[must_use]
    pub const fn visible(&self) -> bool {
        self.visible
    }

    #[must_use]
    pub const fn z(&self) -> i32 {
        self.z
    }
}

/// Errors returned by tree operations.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum TreeError {
    #[error("object {0} not found")]
    NotFound(ObjectId),
    #[error("reparenting object {id} under {new_parent} would create a cycle")]
    Cycle { id: ObjectId, new_parent: ObjectId },
}

/// The authoritative object tree.
///
/// Children are stored in paint order (first child is painted first). The core
/// deliberately does not sort, tile or validate layout results.
#[derive(Debug, Default)]
pub struct ObjectTree {
    objects: HashMap<ObjectId, Object>,
    roots: Vec<ObjectId>,
    next_id: u64,
    focused: Option<ObjectId>,
    events: Vec<Event>,
}

impl ObjectTree {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an object under `parent` (or as a root) and returns its ID.
    pub fn create(&mut self, parent: Option<ObjectId>, rect: Rect) -> Result<ObjectId, TreeError> {
        if let Some(parent_id) = parent {
            self.object(parent_id)?;
        }

        let id = ObjectId::from_raw(self.next_id);
        self.next_id += 1;
        self.objects.insert(
            id,
            Object {
                id,
                parent,
                children: Vec::new(),
                rect,
                visible: true,
                z: 0,
            },
        );

        if let Some(parent_id) = parent {
            let parent_object = self
                .objects
                .get_mut(&parent_id)
                .ok_or(TreeError::NotFound(parent_id))?;
            parent_object.children.push(id);
        } else {
            self.roots.push(id);
        }

        self.events.push(Event::Created { id, parent });
        Ok(id)
    }

    /// Removes `id` and its whole subtree. Returns every removed ID in preorder.
    pub fn remove(&mut self, id: ObjectId) -> Result<Vec<ObjectId>, TreeError> {
        let parent = self.object(id)?.parent;
        let removed = self.subtree_preorder(id)?;

        self.detach(id, parent);

        for object_id in &removed {
            let object_parent = self.objects.get(object_id).and_then(Object::parent);
            self.objects.remove(object_id);
            self.events.push(Event::Removed {
                id: *object_id,
                parent: object_parent,
            });
        }

        if let Some(focused) = self.focused
            && removed.contains(&focused)
        {
            self.focused = None;
            self.events.push(Event::FocusChanged {
                old: Some(focused),
                new: None,
            });
        }

        Ok(removed)
    }

    /// Moves `id` under `new_parent`, rejecting cycles.
    pub fn reparent(
        &mut self,
        id: ObjectId,
        new_parent: Option<ObjectId>,
    ) -> Result<(), TreeError> {
        let old_parent = self.object(id)?.parent;

        if let Some(parent_id) = new_parent {
            self.object(parent_id)?;
            if parent_id == id || self.ancestors(parent_id)?.contains(&id) {
                return Err(TreeError::Cycle {
                    id,
                    new_parent: parent_id,
                });
            }
        }

        if old_parent == new_parent {
            return Ok(());
        }

        self.detach(id, old_parent);

        if let Some(parent_id) = new_parent {
            let parent_object = self
                .objects
                .get_mut(&parent_id)
                .ok_or(TreeError::NotFound(parent_id))?;
            parent_object.children.push(id);
        } else {
            self.roots.push(id);
        }

        let object = self.objects.get_mut(&id).ok_or(TreeError::NotFound(id))?;
        object.parent = new_parent;

        self.events.push(Event::Reparented {
            id,
            old_parent,
            new_parent,
        });
        Ok(())
    }

    pub fn set_rect(&mut self, id: ObjectId, rect: Rect) -> Result<(), TreeError> {
        let object = self.objects.get_mut(&id).ok_or(TreeError::NotFound(id))?;
        if object.rect == rect {
            return Ok(());
        }
        let old = object.rect;
        object.rect = rect;
        self.events
            .push(Event::GeometryChanged { id, old, new: rect });
        Ok(())
    }

    pub fn set_visible(&mut self, id: ObjectId, visible: bool) -> Result<(), TreeError> {
        let object = self.objects.get_mut(&id).ok_or(TreeError::NotFound(id))?;
        if object.visible == visible {
            return Ok(());
        }
        object.visible = visible;
        self.events.push(Event::VisibilityChanged { id, visible });
        Ok(())
    }

    pub fn set_z(&mut self, id: ObjectId, z: i32) -> Result<(), TreeError> {
        let object = self.objects.get_mut(&id).ok_or(TreeError::NotFound(id))?;
        if object.z == z {
            return Ok(());
        }
        let old = object.z;
        object.z = z;
        self.events.push(Event::ZChanged { id, old, new: z });
        Ok(())
    }

    pub fn set_focus(&mut self, focused: Option<ObjectId>) -> Result<(), TreeError> {
        if let Some(id) = focused {
            self.object(id)?;
        }
        if self.focused == focused {
            return Ok(());
        }
        let old = self.focused;
        self.focused = focused;
        self.events.push(Event::FocusChanged { old, new: focused });
        Ok(())
    }

    #[must_use]
    pub fn focused(&self) -> Option<ObjectId> {
        self.focused
    }

    pub fn object(&self, id: ObjectId) -> Result<&Object, TreeError> {
        self.objects.get(&id).ok_or(TreeError::NotFound(id))
    }

    pub fn children(&self, id: ObjectId) -> Result<&[ObjectId], TreeError> {
        Ok(&self.object(id)?.children)
    }

    pub fn parent(&self, id: ObjectId) -> Result<Option<ObjectId>, TreeError> {
        Ok(self.object(id)?.parent)
    }

    #[must_use]
    pub fn roots(&self) -> &[ObjectId] {
        &self.roots
    }

    #[must_use]
    pub fn contains(&self, id: ObjectId) -> bool {
        self.objects.contains_key(&id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Preorder traversal of the whole forest.
    #[must_use]
    pub fn preorder(&self) -> Vec<ObjectId> {
        let mut output = Vec::with_capacity(self.objects.len());
        let mut stack: Vec<ObjectId> = self.roots.iter().rev().copied().collect();

        while let Some(id) = stack.pop() {
            output.push(id);
            if let Some(object) = self.objects.get(&id) {
                stack.extend(object.children.iter().rev().copied());
            }
        }

        output
    }

    /// Preorder traversal of `id` and its descendants.
    pub fn subtree_preorder(&self, id: ObjectId) -> Result<Vec<ObjectId>, TreeError> {
        self.object(id)?;
        let mut output = Vec::new();
        let mut stack = vec![id];

        while let Some(current) = stack.pop() {
            output.push(current);
            if let Some(object) = self.objects.get(&current) {
                stack.extend(object.children.iter().rev().copied());
            }
        }

        Ok(output)
    }

    /// Returns ancestors from the direct parent up to the root.
    pub fn ancestors(&self, id: ObjectId) -> Result<Vec<ObjectId>, TreeError> {
        self.object(id)?;
        let mut output = Vec::new();
        let mut current = self.objects.get(&id).and_then(Object::parent);

        while let Some(parent) = current {
            output.push(parent);
            current = self.objects.get(&parent).and_then(Object::parent);
        }

        Ok(output)
    }

    /// Drains buffered events. Call once per event-loop tick.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    fn detach(&mut self, id: ObjectId, parent: Option<ObjectId>) {
        if let Some(parent_id) = parent {
            if let Some(parent_object) = self.objects.get_mut(&parent_id) {
                parent_object.children.retain(|child| *child != id);
            }
        } else {
            self.roots.retain(|root| *root != id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ObjectTree, TreeError};
    use crate::{Event, ObjectId, Point, Rect};

    fn tree() -> ObjectTree {
        ObjectTree::new()
    }

    #[test]
    fn create_roots_and_children() {
        let mut tree = tree();
        let root = tree
            .create(None, Rect::new(0.0, 0.0, 100.0, 100.0))
            .unwrap();
        let child = tree
            .create(Some(root), Rect::new(10.0, 10.0, 20.0, 20.0))
            .unwrap();

        assert_eq!(tree.roots(), &[root]);
        assert_eq!(tree.children(root).unwrap(), &[child]);
        assert_eq!(tree.parent(child).unwrap(), Some(root));
        assert_eq!(tree.len(), 2);
        assert!(tree.contains(root));
        assert_eq!(
            tree.take_events(),
            vec![
                Event::Created {
                    id: root,
                    parent: None
                },
                Event::Created {
                    id: child,
                    parent: Some(root)
                },
            ]
        );
    }

    #[test]
    fn create_under_missing_parent_fails_without_inserting() {
        let mut tree = tree();
        let missing = ObjectId::from_raw(999);
        let error = tree.create(Some(missing), Rect::default()).unwrap_err();
        assert_eq!(error, TreeError::NotFound(missing));
        assert!(tree.is_empty());
    }

    #[test]
    fn ids_are_not_reused_after_removal() {
        let mut tree = tree();
        let root = tree.create(None, Rect::default()).unwrap();
        let child = tree.create(Some(root), Rect::default()).unwrap();
        tree.remove(child).unwrap();
        let next = tree.create(Some(root), Rect::default()).unwrap();
        assert_ne!(next, child);
        assert_eq!(next.get(), child.get() + 1);
    }

    #[test]
    fn remove_collects_the_whole_subtree_and_clears_focus() {
        let mut tree = tree();
        let root = tree.create(None, Rect::default()).unwrap();
        let child = tree.create(Some(root), Rect::default()).unwrap();
        let grandchild = tree.create(Some(child), Rect::default()).unwrap();
        let sibling = tree.create(Some(root), Rect::default()).unwrap();
        tree.set_focus(Some(grandchild)).unwrap();
        tree.take_events();

        let removed = tree.remove(child).unwrap();
        assert_eq!(removed, vec![child, grandchild]);
        assert!(!tree.contains(child));
        assert!(!tree.contains(grandchild));
        assert!(tree.contains(root));
        assert!(tree.contains(sibling));
        assert_eq!(tree.focused(), None);

        let events = tree.take_events();
        assert_eq!(
            events,
            vec![
                Event::Removed {
                    id: child,
                    parent: Some(root)
                },
                Event::Removed {
                    id: grandchild,
                    parent: Some(child)
                },
                Event::FocusChanged {
                    old: Some(grandchild),
                    new: None
                },
            ]
        );
    }

    #[test]
    fn remove_root_clears_root_list() {
        let mut tree = tree();
        let root = tree.create(None, Rect::default()).unwrap();
        assert_eq!(tree.remove(root).unwrap(), vec![root]);
        assert!(tree.roots().is_empty());
        assert!(tree.is_empty());
    }

    #[test]
    fn remove_missing_object_is_an_error() {
        let mut tree = tree();
        let missing = ObjectId::from_raw(7);
        assert_eq!(tree.remove(missing), Err(TreeError::NotFound(missing)));
    }

    #[test]
    fn reparent_moves_between_parents_and_roots() {
        let mut tree = tree();
        let a = tree.create(None, Rect::default()).unwrap();
        let b = tree.create(None, Rect::default()).unwrap();
        let child = tree.create(Some(a), Rect::default()).unwrap();
        tree.take_events();

        tree.reparent(child, Some(b)).unwrap();
        assert_eq!(tree.parent(child).unwrap(), Some(b));
        assert!(tree.children(a).unwrap().is_empty());
        assert_eq!(tree.children(b).unwrap(), &[child]);
        assert_eq!(
            tree.take_events(),
            vec![Event::Reparented {
                id: child,
                old_parent: Some(a),
                new_parent: Some(b)
            }]
        );

        tree.reparent(child, None).unwrap();
        assert_eq!(tree.parent(child).unwrap(), None);
        assert!(tree.roots().contains(&child));
    }

    #[test]
    fn reparent_to_same_parent_is_a_noop() {
        let mut tree = tree();
        let root = tree.create(None, Rect::default()).unwrap();
        let child = tree.create(Some(root), Rect::default()).unwrap();
        tree.take_events();
        tree.reparent(child, Some(root)).unwrap();
        assert!(tree.take_events().is_empty());
    }

    #[test]
    fn reparent_rejects_self_and_descendants() {
        let mut tree = tree();
        let root = tree.create(None, Rect::default()).unwrap();
        let child = tree.create(Some(root), Rect::default()).unwrap();
        let grandchild = tree.create(Some(child), Rect::default()).unwrap();

        assert_eq!(
            tree.reparent(root, Some(root)),
            Err(TreeError::Cycle {
                id: root,
                new_parent: root
            })
        );
        assert_eq!(
            tree.reparent(root, Some(grandchild)),
            Err(TreeError::Cycle {
                id: root,
                new_parent: grandchild
            })
        );
        assert_eq!(tree.parent(root).unwrap(), None);
    }

    #[test]
    fn geometry_and_visibility_emit_only_on_change() {
        let mut tree = tree();
        let id = tree.create(None, Rect::new(0.0, 0.0, 10.0, 10.0)).unwrap();
        tree.take_events();

        tree.set_rect(id, Rect::new(0.0, 0.0, 10.0, 10.0)).unwrap();
        assert!(tree.take_events().is_empty());

        tree.set_rect(id, Rect::new(5.0, 5.0, 20.0, 20.0)).unwrap();
        assert_eq!(
            tree.take_events(),
            vec![Event::GeometryChanged {
                id,
                old: Rect::new(0.0, 0.0, 10.0, 10.0),
                new: Rect::new(5.0, 5.0, 20.0, 20.0)
            }]
        );

        tree.set_visible(id, false).unwrap();
        assert_eq!(
            tree.take_events(),
            vec![Event::VisibilityChanged { id, visible: false }]
        );
        tree.set_visible(id, false).unwrap();
        assert!(tree.take_events().is_empty());
    }

    #[test]
    fn focus_requires_existing_object() {
        let mut tree = tree();
        let id = tree.create(None, Rect::default()).unwrap();
        let missing = ObjectId::from_raw(404);
        tree.take_events();

        assert_eq!(
            tree.set_focus(Some(missing)),
            Err(TreeError::NotFound(missing))
        );
        tree.set_focus(Some(id)).unwrap();
        assert_eq!(tree.focused(), Some(id));
        assert_eq!(
            tree.take_events(),
            vec![Event::FocusChanged {
                old: None,
                new: Some(id)
            }]
        );

        tree.set_focus(None).unwrap();
        assert_eq!(tree.focused(), None);
    }

    #[test]
    fn preorder_and_ancestors_are_stable() {
        let mut tree = tree();
        let a = tree.create(None, Rect::default()).unwrap();
        let b = tree.create(None, Rect::default()).unwrap();
        let a1 = tree.create(Some(a), Rect::default()).unwrap();
        let a2 = tree.create(Some(a), Rect::default()).unwrap();
        let a11 = tree.create(Some(a1), Rect::default()).unwrap();

        assert_eq!(tree.preorder(), vec![a, a1, a11, a2, b]);
        assert_eq!(tree.subtree_preorder(a).unwrap(), vec![a, a1, a11, a2]);
        assert_eq!(tree.ancestors(a11).unwrap(), vec![a1, a]);
        assert_eq!(tree.ancestors(a).unwrap(), Vec::<ObjectId>::new());
    }

    #[test]
    fn set_z_emits_a_change_only_when_different() {
        let mut tree = ObjectTree::new();
        let id = tree.create(None, Rect::new(0.0, 0.0, 10.0, 10.0)).unwrap();
        tree.take_events();

        assert_eq!(tree.object(id).unwrap().z(), 0);
        tree.set_z(id, 5).unwrap();
        assert_eq!(tree.object(id).unwrap().z(), 5);
        assert_eq!(
            tree.take_events(),
            vec![crate::Event::ZChanged { id, old: 0, new: 5 }]
        );

        tree.set_z(id, 5).unwrap();
        assert!(tree.take_events().is_empty());
    }

    #[test]
    fn hit_testing_uses_object_rect() {
        let mut tree = tree();
        let id = tree
            .create(None, Rect::new(10.0, 10.0, 50.0, 50.0))
            .unwrap();
        let object = tree.object(id).unwrap();
        assert!(object.rect().contains(Point::new(20.0, 20.0)));
        assert!(!object.rect().contains(Point::new(100.0, 20.0)));
    }
}
