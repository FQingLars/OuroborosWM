//! Decoupled description of the object a style is computed for.

/// Identity of a scene object as seen by the cascade.
///
/// This type intentionally knows nothing about `wm-core`: callers map their
/// own object ids, types, classes and states onto these plain values. The
/// optional [`parent`](StyleTarget::parent) carries the ancestor chain, which
/// is all the selector matcher needs for descendant and child combinators.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyleTarget {
    /// Numeric object id, matched by `#<digits>` selectors.
    pub id: u64,
    /// Object type name, matched by bare selectors such as `panel`.
    pub type_name: String,
    /// Class names, matched by `.class` selectors.
    pub classes: Vec<String>,
    /// State names, matched by `:state` selectors.
    pub states: Vec<String>,
    /// Immediate parent, recursively holding the rest of the ancestor chain.
    pub parent: Option<Box<StyleTarget>>,
}

impl StyleTarget {
    /// Creates a target with no classes, states or parent.
    pub fn new(id: u64, type_name: impl Into<String>) -> Self {
        Self {
            id,
            type_name: type_name.into(),
            ..Self::default()
        }
    }

    /// Adds class names to the target.
    pub fn with_classes(mut self, classes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.classes = classes.into_iter().map(Into::into).collect();
        self
    }

    /// Adds state names to the target.
    pub fn with_states(mut self, states: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.states = states.into_iter().map(Into::into).collect();
        self
    }

    /// Attaches the immediate parent (and through it, all ancestors).
    pub fn with_parent(mut self, parent: StyleTarget) -> Self {
        self.parent = Some(Box::new(parent));
        self
    }
}
