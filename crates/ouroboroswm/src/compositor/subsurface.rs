//! `wl_subsurface` bookkeeping for surfaces that are not scene objects.
//!
//! Only toplevels, popups and layer surfaces become tree objects. GTK/Firefox
//! put the real window content in a `wl_subsurface`, so the compositor has to
//! follow the parent chain to the owning object, keep the committed position,
//! and capture the child buffer under its own `WlSurface` key.
//!
//! Commit timing is left to Smithay's surface transactions: a synchronized
//! subsurface's cached state is applied together with its parent's commit,
//! while a desynchronized one applies immediately. `CompositorHandler::commit`
//! is only invoked after the state was applied, so recording the position and
//! the buffer there gives exactly the protocol-visible frame for both modes.
//! The `applied` flag makes that contract explicit: a child is not drawn until
//! the commit handler has run at least once.

use super::*;

use crate::workspace::accumulate_offset;

use smithay::wayland::compositor::{
    SubsurfaceCachedState, get_children, get_parent, is_sync_subsurface,
};
use smithay::wayland::shell::xdg::SurfaceCachedState;

/// Guard against a malicious or broken surface graph.
const MAX_SUBSURFACE_DEPTH: usize = 32;

/// Applied state of one subsurface, updated from its commit handler.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SubsurfaceCommit {
    /// `SubsurfaceCachedState::location` applied by the last visible commit.
    pub(super) offset: (f32, f32),
    /// `wl_subsurface.set_sync`/`set_desync` at the last visible commit.
    pub(super) sync: bool,
    /// Set by the first `commit` handler; false while the state is still only
    /// pending in a parent transaction.
    pub(super) applied: bool,
}

impl SubsurfaceCommit {
    fn pending(offset: (f32, f32), sync: bool) -> Self {
        Self {
            offset,
            sync,
            applied: false,
        }
    }

    /// Records the state that just became visible to the compositor.
    fn apply(&mut self, offset: (f32, f32), sync: bool) {
        self.offset = offset;
        self.sync = sync;
        self.applied = true;
    }

    /// Whether this child has committed content that may be drawn.
    fn visible(&self) -> bool {
        self.applied
    }
}

/// One tracked subsurface: its parent surface and applied state.
pub(crate) struct SubsurfaceRecord {
    pub(super) parent: WlSurface,
    pub(super) commit: SubsurfaceCommit,
}

/// A child surface with its accumulated position relative to the root surface.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChildSurface {
    pub(crate) surface: WlSurface,
    /// Offset relative to the root surface origin, in logical surface units.
    pub(crate) offset: (f32, f32),
    /// Effective sync/desync mode at the last applied commit.
    pub(crate) sync: bool,
}

impl State {
    /// Registers a new `wl_subsurface` child. The parent may still be unmapped;
    /// the owning object is resolved from the parent chain at render time.
    pub(super) fn track_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
        let offset = subsurface_location(surface);
        let sync = is_sync_subsurface(surface);
        self.subsurfaces.insert(
            surface.clone(),
            SubsurfaceRecord {
                parent: parent.clone(),
                commit: SubsurfaceCommit::pending(offset, sync),
            },
        );
    }

    /// Updates the recorded state of a subsurface after its commit was applied.
    pub(super) fn apply_subsurface_state(&mut self, surface: &WlSurface) {
        let offset = subsurface_location(surface);
        let sync = is_sync_subsurface(surface);
        if let Some(record) = self.subsurfaces.get_mut(surface) {
            record.commit.apply(offset, sync);
        }
    }

    /// Drops a destroyed surface and every record below it.
    pub(super) fn forget_subsurface(&mut self, surface: &WlSurface) {
        self.subsurfaces.remove(surface);
        let mut stack = vec![surface.clone()];
        while let Some(parent) = stack.pop() {
            let children: Vec<WlSurface> = self
                .subsurfaces
                .iter()
                .filter(|(_, record)| record.parent == parent)
                .map(|(child, _)| child.clone())
                .collect();
            for child in children {
                self.subsurfaces.remove(&child);
                stack.push(child);
            }
        }
    }

    /// Root scene object owning `surface`: the surface itself when it is a
    /// mapped window, otherwise its nearest ancestor that is one.
    pub(super) fn root_object_for_surface(&self, surface: &WlSurface) -> Option<ObjectId> {
        resolve_root_object(surface.clone(), get_parent, |surface| {
            self.windows.get(surface).copied()
        })
    }

    /// Committed child surfaces in Smithay's stacking order, offsets relative
    /// to `surface`.
    pub(crate) fn child_surfaces(&self, surface: &WlSurface) -> Vec<ChildSurface> {
        let mut children = Vec::new();
        self.collect_child_surfaces(surface, (0.0, 0.0), 0, &mut children);
        children
    }

    fn collect_child_surfaces(
        &self,
        surface: &WlSurface,
        parent_offset: (f32, f32),
        depth: usize,
        out: &mut Vec<ChildSurface>,
    ) {
        if depth >= MAX_SUBSURFACE_DEPTH {
            return;
        }
        for child in get_children(surface) {
            let Some(record) = self.subsurfaces.get(&child) else {
                continue;
            };
            if !record.commit.visible() {
                continue;
            }
            let offset = accumulate_offset(parent_offset, record.commit.offset);
            out.push(ChildSurface {
                surface: child.clone(),
                offset,
                sync: record.commit.sync,
            });
            self.collect_child_surfaces(&child, offset, depth + 1, out);
        }
    }

    /// `xdg_surface.set_window_geometry` of a mapped surface.
    pub(crate) fn window_geometry(&self, surface: &WlSurface) -> Option<Rect> {
        let geometry = with_states(surface, |states| {
            states
                .cached_state
                .get::<SurfaceCachedState>()
                .current()
                .geometry
        })?;
        let rect = Rect::new(
            geometry.loc.x as f32,
            geometry.loc.y as f32,
            geometry.size.w as f32,
            geometry.size.h as f32,
        );
        (rect.is_finite() && !rect.is_empty()).then_some(rect)
    }
}

fn subsurface_location(surface: &WlSurface) -> (f32, f32) {
    let location = with_states(surface, |states| {
        states
            .cached_state
            .get::<SubsurfaceCachedState>()
            .current()
            .location
    });
    (location.x as f32, location.y as f32)
}

/// Walks `start` and its parents until a surface maps to a scene object.
///
/// The walk is generic so the multi-level parent resolution can be tested
/// without constructing protocol surfaces; `MAX_SUBSURFACE_DEPTH` also stops a
/// malformed parent cycle from looping forever.
fn resolve_root_object<T: Clone + Eq>(
    start: T,
    parent: impl Fn(&T) -> Option<T>,
    window: impl Fn(&T) -> Option<ObjectId>,
) -> Option<ObjectId> {
    let mut current = start;
    for _ in 0..MAX_SUBSURFACE_DEPTH {
        if let Some(object) = window(&current) {
            return Some(object);
        }
        current = parent(&current)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // `WlSurface` cannot be constructed without a live client, so the commit
    // record (the part the protocol wrappers feed) is tested directly.
    #[test]
    fn child_state_is_visible_only_after_the_commit_handler_applied_it() {
        // A synchronized child's set_position/buffer commit sits in the parent
        // transaction until the parent commits. The commit handler (which calls
        // `apply`) does not run before that, so the child must not be drawn yet.
        let mut commit = SubsurfaceCommit::pending((0.0, 0.0), true);
        assert!(!commit.visible());
        assert_eq!(commit.offset, (0.0, 0.0));

        // The parent commit applies the state and Smithay calls the handler.
        commit.apply((45.0, 45.0), true);
        assert!(commit.visible());
        assert_eq!(commit.offset, (45.0, 45.0));
        assert!(commit.sync);
    }

    #[test]
    fn a_desynchronized_child_applies_its_own_commit_immediately() {
        let mut commit = SubsurfaceCommit::pending((0.0, 0.0), false);
        commit.apply((10.0, 20.0), false);
        assert!(commit.visible());
        assert_eq!(commit.offset, (10.0, 20.0));
        assert!(!commit.sync);
    }

    #[test]
    fn the_owning_window_is_found_through_several_parent_levels() {
        use std::collections::HashMap;

        // 1 <- 2 <- 3, only the root is a scene object.
        let parents: HashMap<u32, u32> = [(2, 1), (3, 2)].into_iter().collect();
        let parent = |id: &u32| parents.get(id).copied();
        let window = |id: &u32| (*id == 1).then(|| ObjectId::from_raw(7));
        assert_eq!(
            resolve_root_object(3, parent, window),
            Some(ObjectId::from_raw(7))
        );
        // A surface whose root never maps has no owner.
        let unmapped = |_: &u32| None;
        assert_eq!(resolve_root_object(3, unmapped, |_| None), None);
        // Parent cycles terminate instead of looping forever.
        let cycle: HashMap<u32, u32> = [(1, 2), (2, 1)].into_iter().collect();
        assert_eq!(
            resolve_root_object(1, |id: &u32| cycle.get(id).copied(), |_| None),
            None
        );
    }
}
