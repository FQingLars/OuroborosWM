//! Declarative style sheet IR.
//!
//! Rules use the existing CSS-subset parser and cascade layers. The IR adds the
//! missing contract: a declaration may only name a property that some object
//! type exposes in its schema, and every value is validated before commit.

use std::collections::BTreeMap;

use ouroboroswm_style::{Layer, Selector};
use serde_json::Value;

use crate::IrError;

/// One style rule in a declarative sheet.
#[derive(Clone, Debug, PartialEq)]
pub struct StyleRuleSpec {
    /// Cascade layer.
    pub layer: Layer,
    /// Parsed selector.
    pub selector: Selector,
    /// Property values.
    pub declarations: BTreeMap<String, Value>,
}

impl StyleRuleSpec {
    /// Parses a selector and creates a rule.
    pub fn new(
        layer: Layer,
        selector: &str,
        declarations: BTreeMap<String, Value>,
    ) -> Result<Self, IrError> {
        let selector = Selector::parse(selector).map_err(|error| IrError::InvalidSelector {
            selector: selector.to_owned(),
            reason: error.to_string(),
        })?;
        Ok(Self {
            layer,
            selector,
            declarations,
        })
    }
}

/// An ordered list of style rules. Source order is significant.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StyleSheetSpec {
    rules: Vec<StyleRuleSpec>,
}

impl StyleSheetSpec {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, rule: StyleRuleSpec) {
        self.rules.push(rule);
    }

    #[must_use]
    pub fn rules(&self) -> &[StyleRuleSpec] {
        &self.rules
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

/// A declared event handler. The function itself lives in the behavior runtime;
/// the IR only records which event is bound to which named function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventHandlerSpec {
    /// Event name (`click`, `pointer_down`, `window_open`, ...).
    pub event: String,
    /// Function name inside the behavior module.
    pub function: String,
}

impl EventHandlerSpec {
    /// Creates a handler binding and rejects empty names.
    pub fn new(event: impl Into<String>, function: impl Into<String>) -> Result<Self, IrError> {
        let event = event.into();
        let function = function.into();
        if function.is_empty() {
            return Err(IrError::EmptyHandler(event));
        }
        Ok(Self { event, function })
    }
}
