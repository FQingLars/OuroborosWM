//! Typed effects produced by behavior handlers.
//!
//! Handlers never mutate the tree directly. They return a batch; the core
//! validates the whole batch against the committed tree and applies it
//! transactionally. External actions are deliberately not part of this type.

use serde_json::Value;

use crate::StableKey;

/// One state transition requested by a handler.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Set a schema-defined attribute.
    SetAttribute {
        /// Target key.
        target: StableKey,
        /// Attribute name.
        property: String,
        /// Validated value.
        value: Value,
    },
    /// Show or hide a node.
    SetVisible {
        /// Target key.
        target: StableKey,
        /// New visibility.
        visible: bool,
    },
    /// Move keyboard focus. `None` clears focus.
    Focus {
        /// Target key.
        target: Option<StableKey>,
    },
    /// Raise a node inside its parent.
    Raise {
        /// Target key.
        target: StableKey,
    },
    /// Request a close. The core may still ask the close-request policy first.
    Close {
        /// Target key.
        target: StableKey,
    },
    /// Arm an `on_frame` animation.
    RequestFrame {
        /// Target key.
        target: StableKey,
    },
    /// Capture or release pointer input for a node.
    CapturePointer {
        /// Target key.
        target: StableKey,
        /// `true` captures until release, `false` releases.
        capture: bool,
    },
}

/// A group of effects that must be applied together or not at all.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectBatch {
    effects: Vec<Effect>,
}

impl EffectBatch {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, effect: Effect) {
        self.effects.push(effect);
    }

    #[must_use]
    pub fn effects(&self) -> &[Effect] {
        &self.effects
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.effects.len()
    }
}
