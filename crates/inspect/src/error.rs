use thiserror::Error;

use crate::{AttributeKind, ObjectId, TypeId};

/// Errors produced by type registration and attribute inspection.
#[derive(Debug, Error)]
pub enum InspectError {
    /// A type with the same name is already registered.
    #[error("object type `{0}` is already registered")]
    DuplicateType(String),

    /// The type id was not issued by this registry.
    #[error("unknown type id {0}")]
    UnknownType(TypeId),

    /// No type with this name is registered.
    #[error("unknown type name `{0}`")]
    UnknownTypeName(String),

    /// The object is not bound to any type.
    #[error("object {0} is not bound to a type")]
    UnboundObject(ObjectId),

    /// The bound type's schema has no attribute with this name.
    #[error("unknown attribute `{0}`")]
    UnknownAttribute(String),

    /// The attribute is declared read-only, so its source value cannot change.
    #[error("attribute `{0}` is read-only")]
    ReadOnlyAttribute(String),

    /// The value does not satisfy the attribute's [`AttributeKind`].
    #[error("invalid value for attribute `{attribute}` ({kind}): {reason}")]
    InvalidValue {
        attribute: String,
        kind: AttributeKind,
        reason: String,
    },
}
