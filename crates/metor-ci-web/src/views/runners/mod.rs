//! The runners pages (D80): the list and one runner's detail.

mod detail;
mod list;

use std::collections::BTreeMap;
use std::time::Duration;

use metor_ci_types::api::JobFilter;
use metor_ci_types::runner::well_known;

pub use detail::RunnerPage;
pub use list::RunnersPage;

use crate::views::jobs::ACTIVE;

/// The active jobs of every runner: one store grouped by owner, instead of a socket per row.
fn owned_jobs() -> JobFilter {
    JobFilter {
        state: Some(
            ACTIVE
                .iter()
                .copied()
                .filter(|s| {
                    matches!(
                        s,
                        metor_ci_types::JobStateKind::Claimed
                            | metor_ci_types::JobStateKind::Running
                            | metor_ci_types::JobStateKind::Cancelling
                    )
                })
                .collect(),
        ),
        ..Default::default()
    }
}

/// How often runner lists are fetched again, since heartbeats emit no events (D35): half the
/// stale threshold, at least every five seconds.
fn refresh_every(stale_after_secs: u64) -> Duration {
    Duration::from_secs((stale_after_secs / 2).max(5))
}

/// A runner's metadata in a few chips: each tag, then the other keys as `key=value`.
pub fn metadata_summary(metadata: &BTreeMap<String, serde_json::Value>) -> Vec<String> {
    let mut chips: Vec<String> = match metadata.get(well_known::TAGS) {
        Some(serde_json::Value::Array(tags)) => tags
            .iter()
            .map(|t| t.as_str().map_or_else(|| t.to_string(), str::to_string))
            .collect(),
        Some(serde_json::Value::Object(tags)) => tags
            .iter()
            .map(|(k, v)| format!("{k}={}", scalar(v)))
            .collect(),
        _ => Vec::new(),
    };
    chips.extend(
        metadata
            .iter()
            .filter(|(k, _)| k.as_str() != well_known::TAGS)
            .map(|(k, v)| format!("{k}={}", scalar(v))),
    );
    chips
}

/// A JSON value as short text: strings without quotes.
fn scalar(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn summaries_list_tags_then_other_keys() {
        let metadata: BTreeMap<String, serde_json::Value> = serde_json::from_value(json!({
            "tags": ["gpu", "linux"],
            "os": "linux",
            "core_count": 8,
        }))
        .unwrap();
        assert_eq!(
            metadata_summary(&metadata),
            ["gpu", "linux", "core_count=8", "os=linux"]
        );
        assert!(metadata_summary(&BTreeMap::new()).is_empty());
    }

    #[test]
    fn refreshes_twice_per_stale_window() {
        assert_eq!(refresh_every(60), Duration::from_secs(30));
        assert_eq!(refresh_every(4), Duration::from_secs(5));
    }
}
