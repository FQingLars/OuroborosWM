//! Stable, human-readable object identity.
//!
//! Runtime [`ouroboroswm_core::ObjectId`] values are allocation details and
//! change across hot reload. External identity (styles, overrides, IPC, tests)
//! uses [`StableKey`] instead. Keys are deliberately opaque here; the inspector
//! turns them into versioned `ObjectPath` values at the IPC boundary.

use std::fmt;

use crate::IrError;

/// A durable key for one declared object.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StableKey(String);

impl StableKey {
    /// Creates a key. Empty keys and control characters are rejected so a key
    /// can always be rendered and stored safely.
    pub fn new(value: impl Into<String>) -> Result<Self, IrError> {
        let value = value.into();
        if value.is_empty() {
            return Err(IrError::EmptyKey);
        }
        if value.chars().any(char::is_control) {
            return Err(IrError::ControlInKey);
        }
        Ok(Self(value))
    }

    /// Returns the key text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StableKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&str> for StableKey {
    type Error = IrError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<String> for StableKey {
    type Error = IrError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}
