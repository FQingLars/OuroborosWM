//! Geometry proposals.
//!
//! Layout, drag, restore and tiling all describe *proposed* rectangles. The
//! committed tree is changed only after the batch validates. Animation is a
//! presentation projection and must not rewrite the canonical rectangle every
//! frame.

use ouroboroswm_core::Rect;

use crate::StableKey;

/// One rectangle proposed for a node.
#[derive(Clone, Debug, PartialEq)]
pub struct GeometryProposal {
    /// Target key.
    pub target: StableKey,
    /// Proposed rectangle in logical coordinates.
    pub rect: Rect,
}

/// A group of geometry proposals applied atomically.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GeometryBatch {
    proposals: Vec<GeometryProposal>,
}

impl GeometryBatch {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, proposal: GeometryProposal) {
        self.proposals.push(proposal);
    }

    #[must_use]
    pub fn proposals(&self) -> &[GeometryProposal] {
        &self.proposals
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.proposals.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.proposals.len()
    }
}
