//! Watch filters (plan 03 §7.4, D26).

use metor_ci_types::api::{JobFilter, RunnerFilter};
use metor_ci_types::{Job, JobStateKind, ObjectType, Runner, Spec};
use serde_json::Value;

use crate::db::entities::events;

/// What a watch delivers. Updates and deletes match if either the new payload or `prev_state`
/// matches, so watchers see objects leave the filter.
#[derive(Clone, Debug)]
pub struct WatchFilter {
    pub ty: ObjectType,
    pub id: Option<i64>,
    pub states: Option<Vec<JobStateKind>>,
    pub parent: Option<i64>,
    pub runner_id: Option<i64>,
    pub name: Option<String>,
}

impl WatchFilter {
    /// Every event of type `T`, optionally only object `id`.
    pub fn all<T: Spec>(id: Option<i64>) -> Self {
        Self {
            ty: T::TYPE,
            id,
            states: None,
            parent: None,
            runner_id: None,
            name: None,
        }
    }

    /// Job events matching `f`.
    pub fn jobs(f: &JobFilter) -> Self {
        Self {
            states: f.state.clone(),
            parent: f.parent.map(|p| p.0),
            runner_id: f.runner_id.map(|r| r.0),
            name: f.name.clone(),
            ..Self::all::<Job>(None)
        }
    }

    /// Runner events matching `f`.
    pub fn runners(f: &RunnerFilter) -> Self {
        Self {
            name: f.name.clone(),
            ..Self::all::<Runner>(None)
        }
    }

    /// Whether a watch with this filter delivers `e`.
    pub fn matches(&self, e: &events::Model) -> bool {
        if ObjectType::from(e.object_type) != self.ty || self.id.is_some_and(|id| id != e.object_id)
        {
            return false;
        }
        let new = e
            .payload
            .as_ref()
            .is_some_and(|p| self.side(p.get("state"), Some(p)));
        let old = e.op != "create"
            && self.side(
                e.prev_state.as_ref().and_then(|p| p.get("state")),
                e.payload.as_ref(),
            );
        new || old
    }

    /// One side of the D26 check. `envelope` is `None` for deletes, whose name and parent are
    /// unknown, so those filters pass.
    fn side(&self, state: Option<&Value>, envelope: Option<&Value>) -> bool {
        let field = |v: Option<&Value>, k: &str| v.and_then(|v| v.get(k)).cloned();
        if let Some(states) = &self.states {
            let kind = field(state, "state");
            let ok = kind
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|k| states.iter().any(|s| s.as_str() == k));
            if !ok {
                return false;
            }
        }
        if let Some(r) = self.runner_id
            && field(state, "runner_id").and_then(|v| v.as_i64()) != Some(r)
        {
            return false;
        }
        if let (Some(p), Some(env)) = (self.parent, envelope)
            && env.get("parent").and_then(Value::as_i64) != Some(p)
        {
            return false;
        }
        if let (Some(n), Some(env)) = (&self.name, envelope)
            && env.get("name").and_then(Value::as_str) != Some(n.as_str())
        {
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use serde_json::json;

    use super::*;
    use crate::db::entities::DbObjectType;

    fn ev(op: &str, payload: Option<Value>, prev: Option<Value>) -> events::Model {
        events::Model {
            seq: 1,
            object_type: DbObjectType::Job,
            object_id: 7,
            op: op.into(),
            payload,
            prev_state: prev,
            created_at: Utc::now(),
        }
    }

    fn running(r: i64) -> Value {
        json!({"state": "running", "runner_id": r})
    }

    #[test]
    fn d26_old_or_new() {
        let f = WatchFilter {
            states: Some(vec![JobStateKind::Running]),
            ..WatchFilter::all::<Job>(None)
        };
        let leave = ev(
            "update",
            Some(json!({"name": "ci", "state": {"state": "succeeded"}})),
            Some(json!({"state": running(1)})),
        );
        assert!(f.matches(&leave));
        let other = ev(
            "update",
            Some(json!({"name": "ci", "state": {"state": "succeeded"}})),
            Some(json!({"state": {"state": "pending"}})),
        );
        assert!(!f.matches(&other));
        let del = ev("delete", None, Some(json!({"state": running(1)})));
        assert!(f.matches(&del));
        let by_runner = WatchFilter {
            runner_id: Some(2),
            ..WatchFilter::all::<Job>(None)
        };
        assert!(!by_runner.matches(&leave));
        assert!(WatchFilter::all::<Job>(Some(7)).matches(&del));
        assert!(!WatchFilter::all::<Job>(Some(8)).matches(&del));
        assert!(!WatchFilter::all::<Runner>(None).matches(&del));
    }
}
