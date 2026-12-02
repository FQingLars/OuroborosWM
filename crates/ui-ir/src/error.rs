//! Error type for the declarative UI contract.
//!
//! Everything here is a load/validation failure. Runtime protocol errors stay
//! in the compositor; the IR only decides whether a candidate document may be
//! committed at all.

use thiserror::Error;

/// A violation of the UI contract.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum IrError {
    /// A stable key was empty.
    #[error("stable key must not be empty")]
    EmptyKey,

    /// A stable key contains a control character.
    #[error("stable key contains a control character")]
    ControlInKey,

    /// Two nodes use the same stable key.
    #[error("duplicate stable key `{0}`")]
    DuplicateKey(String),

    /// A node references a parent that does not exist.
    #[error("node `{key}` references unknown parent `{parent}`")]
    UnknownParent {
        /// Child key.
        key: String,
        /// Missing parent key.
        parent: String,
    },

    /// Parent links form a cycle.
    #[error("parent cycle at node `{0}`")]
    ParentCycle(String),

    /// An object type was not registered.
    #[error("unknown object type `{0}`")]
    UnknownType(String),

    /// An object type has an empty name.
    #[error("object type name must not be empty")]
    EmptyTypeName,

    /// An attribute is not declared by the target type.
    #[error("type `{type_name}` has no attribute `{attribute}`")]
    UnknownAttribute {
        /// Type name.
        type_name: String,
        /// Attribute name.
        attribute: String,
    },

    /// An attribute value does not satisfy its declared kind.
    #[error("invalid value for `{type_name}.{attribute}`: {reason}")]
    InvalidValue {
        /// Type name.
        type_name: String,
        /// Attribute name.
        attribute: String,
        /// Validation reason.
        reason: String,
    },

    /// A style rule cannot be parsed.
    #[error("invalid selector `{selector}`: {reason}")]
    InvalidSelector {
        /// Original selector text.
        selector: String,
        /// Parser reason.
        reason: String,
    },

    /// A style declaration names a property that no type declares.
    #[error("unknown style property `{0}`")]
    UnknownProperty(String),

    /// Two types declare the same property with different kinds.
    #[error("property `{0}` is declared with conflicting kinds")]
    ConflictingPropertyKind(String),

    /// A style value does not satisfy the property kind.
    #[error("invalid value for style property `{property}`: {reason}")]
    InvalidPropertyValue {
        /// Property name.
        property: String,
        /// Validation reason.
        reason: String,
    },

    /// An effect names an object that is not in the tree.
    #[error("effect `{effect}` targets unknown key `{key}`")]
    UnknownTarget {
        /// Effect kind.
        effect: String,
        /// Missing key.
        key: String,
    },

    /// An effect tries to mutate a read-only attribute.
    #[error("attribute `{type_name}.{attribute}` is read-only")]
    ReadOnlyAttribute {
        /// Type name.
        type_name: String,
        /// Attribute name.
        attribute: String,
    },

    /// A geometry proposal is malformed.
    #[error("invalid geometry for `{key}`: {reason}")]
    InvalidGeometry {
        /// Target key.
        key: String,
        /// Validation reason.
        reason: String,
    },

    /// A handler declaration is incomplete.
    #[error("handler for event `{0}` must name a function")]
    EmptyHandler(String),
}
