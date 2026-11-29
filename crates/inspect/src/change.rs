use ouroboroswm_core::ObjectId;
use serde_json::Value;

/// A source-value mutation delivered to subscribers.
///
/// `old` and `new` are *effective source values*: defaults are resolved, so
/// setting an attribute for the first time reports its default as `old`, and
/// `reset` reports the default as `new`. Computed values are never reported:
/// they are produced by the style engine, not by inspector edits.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub object: ObjectId,
    pub attribute: String,
    pub old: Option<Value>,
    pub new: Option<Value>,
}
