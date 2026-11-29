//! `var(--name)` expansion with cycle detection.

use std::collections::HashMap;

use serde_json::Value;

use crate::StyleError;

/// Named variable values. Keys are canonical `--name` identifiers.
pub type VariableMap = HashMap<String, Value>;

/// Adds the `--` prefix when the caller omitted it.
pub(crate) fn normalize_name(name: impl Into<String>) -> String {
    let name = name.into();
    if name.starts_with("--") {
        name
    } else {
        format!("--{name}")
    }
}

/// Resolves a value that is exactly `var(--name)`, recursively.
///
/// Non-string values and strings without a `var(` prefix are returned
/// unchanged. A string that starts with `var(` but is malformed is an error.
pub(crate) fn resolve_value(value: &Value, variables: &VariableMap) -> Result<Value, StyleError> {
    let mut stack = Vec::new();
    resolve_value_inner(value, variables, &mut stack)
}

fn resolve_value_inner(
    value: &Value,
    variables: &VariableMap,
    stack: &mut Vec<String>,
) -> Result<Value, StyleError> {
    let Value::String(text) = value else {
        return Ok(value.clone());
    };

    let Some(inner) = text
        .strip_prefix("var(")
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        if text.starts_with("var(") {
            return Err(StyleError::InvalidVariableReference {
                value: text.clone(),
            });
        }
        return Ok(value.clone());
    };

    if !is_variable_name(inner) {
        return Err(StyleError::InvalidVariableReference {
            value: text.clone(),
        });
    }

    resolve_variable(inner, variables, stack)
}

fn resolve_variable(
    name: &str,
    variables: &VariableMap,
    stack: &mut Vec<String>,
) -> Result<Value, StyleError> {
    if let Some(start) = stack.iter().position(|seen| seen == name) {
        let mut chain: Vec<String> = stack[start..].to_vec();
        chain.push(name.to_owned());
        return Err(StyleError::VariableCycle { chain });
    }

    let Some(value) = variables.get(name) else {
        return Err(StyleError::UnknownVariable {
            name: name.to_owned(),
        });
    };

    if matches!(value, Value::String(text) if text.starts_with("var(")) {
        stack.push(name.to_owned());
        let resolved = resolve_value_inner(value, variables, stack);
        stack.pop();
        resolved
    } else {
        Ok(value.clone())
    }
}

fn is_variable_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("--") else {
        return false;
    };
    !rest.is_empty()
        && rest
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{VariableMap, normalize_name, resolve_value};
    use crate::StyleError;

    #[test]
    fn names_are_normalized() {
        assert_eq!(normalize_name("accent"), "--accent");
        assert_eq!(normalize_name("--accent"), "--accent");
    }

    #[test]
    fn nested_references_resolve_and_cycles_report_a_chain() {
        let mut variables = VariableMap::new();
        variables.insert("--a".into(), json!("var(--b)"));
        variables.insert("--b".into(), json!("var(--c)"));
        variables.insert("--c".into(), json!("value"));
        assert_eq!(
            resolve_value(&json!("var(--a)"), &variables).unwrap(),
            json!("value")
        );

        variables.insert("--c".into(), json!("var(--a)"));
        let error = resolve_value(&json!("var(--a)"), &variables).unwrap_err();
        match error {
            StyleError::VariableCycle { chain } => {
                assert_eq!(chain.first().unwrap(), "--a");
                assert_eq!(chain.last().unwrap(), "--a");
            }
            other => panic!("expected VariableCycle, got {other:?}"),
        }
    }

    #[test]
    fn malformed_references_are_errors() {
        let variables = VariableMap::new();
        for input in ["var(nope)", "var(--ok) extra", "var(", "var(--a b)"] {
            assert!(matches!(
                resolve_value(&json!(input), &variables),
                Err(StyleError::InvalidVariableReference { .. })
            ));
        }
        assert_eq!(
            resolve_value(&json!("plain"), &variables).unwrap(),
            json!("plain")
        );
    }
}
