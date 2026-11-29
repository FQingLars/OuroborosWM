use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

/// Global counter: ids are unique across *all* registries in the process, so an
/// id issued by one registry can never silently resolve to a different type in
/// another one.
static NEXT_TYPE_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_type_id() -> TypeId {
    TypeId(NEXT_TYPE_ID.fetch_add(1, Ordering::Relaxed))
}

/// Stable identifier of a registered object type.
///
/// Ids are assigned by [`crate::TypeRegistry`] from a process-wide counter and
/// are never reused, including after a failed registration. An id issued by one
/// registry is unknown to every other registry.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypeId(u64);

impl TypeId {
    /// Raw numeric value, useful for IPC and persistence.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Debug for TypeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TypeId({})", self.0)
    }
}

impl fmt::Display for TypeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Handle for a change subscription.
///
/// Ids are never reused, so an unsubscribed id can be safely ignored even if it
/// arrives late from an external client.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SubscriptionId(u64);

impl SubscriptionId {
    pub(crate) const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw numeric value, useful for IPC.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Debug for SubscriptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SubscriptionId({})", self.0)
    }
}

impl fmt::Display for SubscriptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
