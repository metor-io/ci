//! Runner selectors: which runners may claim a job (D9, D10, D45).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A predicate over runner metadata. Runners evaluate it locally before claiming.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunnerSelector {
    /// The key is present and its value equals `value`; numbers compare by value.
    Exact { key: String, value: Value },
    /// The key's value is an array containing `value`, or both are strings and `value` is a
    /// substring.
    Contains { key: String, value: Value },
    /// At least one selector matches; empty never matches.
    Any { selectors: Vec<RunnerSelector> },
    /// Every selector matches; empty matches every runner.
    All { selectors: Vec<RunnerSelector> },
}

impl Default for RunnerSelector {
    /// Matches every runner.
    fn default() -> Self {
        Self::All {
            selectors: Vec::new(),
        }
    }
}

impl RunnerSelector {
    pub fn exact(key: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::Exact {
            key: key.into(),
            value: value.into(),
        }
    }

    pub fn contains(key: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::Contains {
            key: key.into(),
            value: value.into(),
        }
    }

    pub fn any(selectors: impl IntoIterator<Item = RunnerSelector>) -> Self {
        Self::Any {
            selectors: selectors.into_iter().collect(),
        }
    }

    pub fn all(selectors: impl IntoIterator<Item = RunnerSelector>) -> Self {
        Self::All {
            selectors: selectors.into_iter().collect(),
        }
    }

    pub fn matches(&self, metadata: &BTreeMap<String, Value>) -> bool {
        match self {
            Self::Exact { key, value } => metadata.get(key).is_some_and(|v| json_eq(v, value)),
            Self::Contains { key, value } => match (metadata.get(key), value) {
                (Some(Value::Array(items)), _) => items.iter().any(|i| json_eq(i, value)),
                (Some(Value::String(hay)), Value::String(needle)) => hay.contains(needle.as_str()),
                _ => false,
            },
            Self::Any { selectors } => selectors.iter().any(|s| s.matches(metadata)),
            Self::All { selectors } => selectors.iter().all(|s| s.matches(metadata)),
        }
    }

    /// Nesting depth; a leaf is 1.
    pub fn depth(&self) -> usize {
        match self {
            Self::Exact { .. } | Self::Contains { .. } => 1,
            Self::Any { selectors } | Self::All { selectors } => {
                1 + selectors.iter().map(Self::depth).max().unwrap_or(0)
            }
        }
    }

    /// The number of selectors in the tree, this one included.
    pub fn node_count(&self) -> usize {
        match self {
            Self::Exact { .. } | Self::Contains { .. } => 1,
            Self::Any { selectors } | Self::All { selectors } => {
                1 + selectors.iter().map(Self::node_count).sum::<usize>()
            }
        }
    }

    /// Every leaf key, depth first.
    pub fn keys(&self) -> Vec<&str> {
        match self {
            Self::Exact { key, .. } | Self::Contains { key, .. } => vec![key.as_str()],
            Self::Any { selectors } | Self::All { selectors } => {
                selectors.iter().flat_map(Self::keys).collect()
            }
        }
    }
}

/// JSON equality with numbers compared by value, so `1` equals `1.0`.
fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(x), Some(y)) => x == y,
            _ => match (x.as_u64(), y.as_u64()) {
                (Some(x), Some(y)) => x == y,
                _ => x.as_f64() == y.as_f64(),
            },
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| json_eq(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| json_eq(v, w)))
        }
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn meta(v: Value) -> BTreeMap<String, Value> {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn exact_numeric_eq() {
        let m = meta(json!({"cores": 32, "os": "linux"}));
        assert!(RunnerSelector::exact("cores", 32.0).matches(&m));
        assert!(RunnerSelector::exact("os", "linux").matches(&m));
        assert!(!RunnerSelector::exact("os", "macos").matches(&m));
    }

    #[test]
    fn exact_missing_key() {
        assert!(!RunnerSelector::exact("gpu", Value::Null).matches(&meta(json!({}))));
    }

    #[test]
    fn contains_array_and_substring() {
        let m = meta(json!({"tags": ["gpu", "x86"], "arch": "x86_64", "cores": 8}));
        assert!(RunnerSelector::contains("tags", "gpu").matches(&m));
        assert!(!RunnerSelector::contains("tags", "arm").matches(&m));
        assert!(RunnerSelector::contains("arch", "x86").matches(&m));
        assert!(!RunnerSelector::contains("cores", 8).matches(&m));
    }

    #[test]
    fn empty_any_false_all_true() {
        let m = meta(json!({}));
        assert!(RunnerSelector::default().matches(&m));
        assert!(!RunnerSelector::any([]).matches(&m));
    }

    #[test]
    fn nested_depth_and_count() {
        let s = RunnerSelector::all([
            RunnerSelector::any([RunnerSelector::exact("a", 1)]),
            RunnerSelector::exact("b", 2),
        ]);
        assert_eq!(s.depth(), 3);
        assert_eq!(s.node_count(), 4);
        assert_eq!(s.keys(), vec!["a", "b"]);
    }
}
