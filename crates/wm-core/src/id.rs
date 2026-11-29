use std::fmt;

/// Stable identifier of an object in the tree.
///
/// IDs are never reused. A removed object keeps its ID as a stale handle and
/// every operation on it fails with [`crate::TreeError::NotFound`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectId(u64);

impl ObjectId {
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Debug for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectId({})", self.0)
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::ObjectId;

    #[test]
    fn raw_roundtrip() {
        let id = ObjectId::from_raw(42);
        assert_eq!(id.get(), 42);
    }

    #[test]
    fn ids_are_ordered_and_hashable() {
        use std::collections::HashSet;

        let a = ObjectId::from_raw(1);
        let b = ObjectId::from_raw(2);
        assert!(a < b);
        assert_eq!(HashSet::from([a, b]).len(), 2);
    }
}
