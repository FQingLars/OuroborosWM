//! Errors produced while parsing selectors or computing styles.

use thiserror::Error;

/// Every failure mode of the style engine.
///
/// The engine is deliberately fail-fast: malformed selectors, malformed
/// variable references, unknown variables and variable cycles are reported
/// instead of being silently replaced with placeholder values.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum StyleError {
    /// A selector string does not belong to the supported CSS subset.
    #[error("invalid selector `{input}`: {reason}")]
    InvalidSelector {
        /// The original input string.
        input: String,
        /// Human-readable explanation of the syntax problem.
        reason: String,
    },

    /// A `var(--name)` reference points at a variable that was never set.
    #[error("unknown variable `{name}`")]
    UnknownVariable {
        /// The referenced variable name, including the `--` prefix.
        name: String,
    },

    /// Variable references form a cycle.
    #[error("variable cycle detected: {chain}", chain = chain.join(" -> "))]
    VariableCycle {
        /// The cycle, starting and ending with the same variable.
        chain: Vec<String>,
    },

    /// A string starts with `var(` but is not a valid `var(--name)` reference.
    #[error("invalid variable reference `{value}`; expected `var(--name)`")]
    InvalidVariableReference {
        /// The offending string value.
        value: String,
    },

    /// A property was registered twice.
    #[error("property `{name}` is already registered")]
    DuplicateProperty {
        /// The duplicated property name.
        name: String,
    },
}
