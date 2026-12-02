use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::InspectError;

/// The set of values accepted by an attribute.
///
/// Validation happens at the API boundary: every source and computed value is
/// checked against the kind before it is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttributeKind {
    Bool,
    /// A signed or unsigned JSON integer; floats are rejected.
    Int,
    /// Any JSON number; integer inputs are normalized to `f64` when stored.
    Float,
    String,
    /// A string matching `#RRGGBB` or `#RRGGBBAA` (case-insensitive hex).
    Color,
    /// A string that is a member of the allowed list.
    Enum(Vec<String>),
    List,
    Map,
    /// JSON array or object. Used by union-shaped visual properties such as
    /// `background_gradient` (list or `{from,to}`) and `content_inset`
    /// (map or four-element array).
    Structured,
    /// A path/identifier of an asset from the configuration whitelist.
    Asset,
}

impl fmt::Display for AttributeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Bool => "bool",
            Self::Int => "int",
            Self::Float => "float",
            Self::String => "string",
            Self::Color => "color",
            Self::Enum(_) => "enum",
            Self::List => "list",
            Self::Map => "map",
            Self::Structured => "structured",
            Self::Asset => "asset",
        };
        f.write_str(name)
    }
}

impl AttributeKind {
    /// Returns `true` when `value` satisfies this kind.
    #[must_use]
    pub fn accepts(&self, value: &Value) -> bool {
        self.validate(value).is_ok()
    }

    /// Validates `value`, returning a human-readable reason on mismatch.
    pub fn validate(&self, value: &Value) -> Result<(), String> {
        match self {
            Self::Bool => check(value.is_boolean(), "boolean", value),
            Self::Int => check(
                value.as_i64().is_some() || value.as_u64().is_some(),
                "integer",
                value,
            ),
            Self::Float => check(value.is_number(), "number", value),
            Self::String | Self::Asset => check(value.is_string(), "string", value),
            Self::Color => validate_color(value),
            Self::Enum(allowed) => validate_enum(allowed, value),
            Self::List => check(value.is_array(), "array", value),
            Self::Map => check(value.is_object(), "object", value),
            Self::Structured => check(
                value.is_array() || value.is_object(),
                "array or object",
                value,
            ),
        }
    }
}

fn check(ok: bool, expected: &str, value: &Value) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(format!("expected {expected}, got {value}"))
    }
}

fn validate_color(value: &Value) -> Result<(), String> {
    let Some(text) = value.as_str() else {
        return Err(format!("expected `#RRGGBB` or `#RRGGBBAA`, got {value}"));
    };
    let digits = text.strip_prefix('#').unwrap_or("");
    if matches!(digits.len(), 6 | 8) && digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(format!("expected `#RRGGBB` or `#RRGGBBAA`, got `{text}`"))
    }
}

fn validate_enum(allowed: &[String], value: &Value) -> Result<(), String> {
    let Some(text) = value.as_str() else {
        return Err(format!("expected a string from {allowed:?}, got {value}"));
    };
    if allowed.iter().any(|candidate| candidate == text) {
        Ok(())
    } else {
        Err(format!("expected a string from {allowed:?}, got `{text}`"))
    }
}

/// Declaration of a single inspectable attribute.
///
/// Every attribute has a `default`: it is the value returned by `get` when no
/// source override exists, and the value restored by `reset`. Defaults are
/// *not* source values; they are not written to the autosave layer.
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeDef {
    pub name: String,
    pub kind: AttributeKind,
    pub default: Value,
    pub read_only: bool,
    pub inheritable: bool,
    pub description: String,
}

impl AttributeDef {
    /// Creates a writable, non-inheritable attribute with an empty description.
    #[must_use]
    pub fn new(name: impl Into<String>, kind: AttributeKind, default: Value) -> Self {
        Self {
            name: name.into(),
            kind,
            default,
            read_only: false,
            inheritable: false,
            description: String::new(),
        }
    }

    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    #[must_use]
    pub fn inheritable(mut self) -> Self {
        self.inheritable = true;
        self
    }

    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Validates `value` against this attribute's kind.
    pub fn validate(&self, value: &Value) -> Result<(), InspectError> {
        self.kind
            .validate(value)
            .map_err(|reason| InspectError::InvalidValue {
                attribute: self.name.clone(),
                kind: self.kind.clone(),
                reason,
            })
    }
}

/// Schema of an object type: a name and the attributes it exposes.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectType {
    pub name: String,
    pub attributes: Vec<AttributeDef>,
}

impl ObjectType {
    #[must_use]
    pub fn new(name: impl Into<String>, attributes: Vec<AttributeDef>) -> Self {
        Self {
            name: name.into(),
            attributes,
        }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn attributes(&self) -> &[AttributeDef] {
        &self.attributes
    }
}

#[cfg(test)]
mod tests {
    use super::{AttributeKind, ObjectType};
    use crate::{AttributeDef, InspectError};
    use serde_json::json;

    #[test]
    fn int_rejects_float_and_accepts_unsigned() {
        let kind = AttributeKind::Int;
        assert!(kind.accepts(&json!(-1)));
        assert!(kind.accepts(&json!(u64::MAX)));
        assert!(!kind.accepts(&json!(1.0)));
    }

    #[test]
    fn float_accepts_integers() {
        assert!(AttributeKind::Float.accepts(&json!(1)));
        assert!(AttributeKind::Float.accepts(&json!(1.5)));
        assert!(!AttributeKind::Float.accepts(&json!("1.5")));
    }

    #[test]
    fn attribute_validation_names_the_attribute() {
        let def = AttributeDef::new("visible", AttributeKind::Bool, json!(true));
        assert!(def.validate(&json!(false)).is_ok());
        assert!(matches!(
            def.validate(&json!("false")),
            Err(InspectError::InvalidValue { attribute, .. }) if attribute == "visible"
        ));
    }

    #[test]
    fn attribute_kind_serde_roundtrip() {
        let kind = AttributeKind::Enum(vec!["docked".into(), "floating".into()]);
        let encoded = serde_json::to_string(&kind).unwrap();
        let decoded: AttributeKind = serde_json::from_str(&encoded).unwrap();
        assert_eq!(kind, decoded);
    }

    #[test]
    fn object_type_accessors() {
        let ty = ObjectType::new("button", vec![]);
        assert_eq!(ty.name(), "button");
        assert!(ty.attributes().is_empty());
    }
}
