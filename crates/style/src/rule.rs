//! Style rules and sheets.

use serde_json::Value;

use crate::Selector;

/// One `(property name, value)` pair in a rule.
pub type Declaration = (String, Value);

/// A selector together with the declarations that apply when it matches.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    /// Selector tested against a [`crate::StyleTarget`].
    pub selector: Selector,
    /// Declarations in source order.
    pub declarations: Vec<Declaration>,
}

impl Rule {
    /// Creates a rule.
    pub fn new(selector: Selector, declarations: Vec<Declaration>) -> Self {
        Self {
            selector,
            declarations,
        }
    }
}

/// An ordered collection of rules. Rule index is its source order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StyleSheet {
    rules: Vec<Rule>,
}

impl StyleSheet {
    /// Creates an empty sheet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a sheet from rules.
    pub fn with_rules(rules: Vec<Rule>) -> Self {
        Self { rules }
    }

    /// Appends a rule at the end of the sheet.
    pub fn push(&mut self, rule: Rule) {
        self.rules.push(rule);
    }

    /// Rules in source order.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Number of rules in the sheet.
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Whether the sheet contains no rules.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

impl From<Vec<Rule>> for StyleSheet {
    fn from(rules: Vec<Rule>) -> Self {
        Self::with_rules(rules)
    }
}
