//! Watch filters.

use metor_ci_types::api::{
    ArtifactFilter, IdentityProviderFilter, JobFilter, JobSpecFilter, ProjectFilter, QueueFilter,
    RoleBindingFilter, RunnerFilter, WebhookFilter,
};
use metor_ci_types::{ObjectType, ProjectId, Spec};
use serde_json::Value;
use sqlx::{Postgres, QueryBuilder};

use crate::db::EventRow;
use crate::model::list;

/// Per-type filter criteria carried by [`WatchFilter`].
#[derive(Clone, Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "one per watch, so boxing saves nothing"
)]
pub enum FilterCriteria {
    Job(JobFilter),
    /// `online` is never set, since heartbeats emit no events.
    Runner(RunnerFilter),
    Queue(QueueFilter),
    Webhook(WebhookFilter),
    IdentityProvider(IdentityProviderFilter),
    RoleBinding(RoleBindingFilter),
    JobSpec(JobSpecFilter),
    Project(ProjectFilter),
    Artifact(ArtifactFilter),
}

impl FilterCriteria {
    /// Returns the object type these criteria apply to.
    pub const fn ty(&self) -> ObjectType {
        match self {
            Self::Job(_) => ObjectType::Job,
            Self::Runner(_) => ObjectType::Runner,
            Self::Queue(_) => ObjectType::Queue,
            Self::Webhook(_) => ObjectType::Webhook,
            Self::IdentityProvider(_) => ObjectType::IdentityProvider,
            Self::RoleBinding(_) => ObjectType::RoleBinding,
            Self::JobSpec(_) => ObjectType::JobSpec,
            Self::Project(_) => ObjectType::Project,
            Self::Artifact(_) => ObjectType::Artifact,
        }
    }

    /// The project the criteria are narrowed to, for the types that live in projects.
    fn project(&self) -> Option<ProjectId> {
        match self {
            Self::Job(f) => f.project,
            Self::Queue(f) => f.project,
            Self::Webhook(f) => f.project,
            Self::JobSpec(f) => f.project,
            Self::Artifact(f) => f.project,
            _ => None,
        }
    }

    fn name_only(&self) -> Option<Option<&str>> {
        match self {
            Self::Runner(f) => Some(f.name.as_deref()),
            Self::Queue(f) => Some(f.name.as_deref()),
            Self::Webhook(f) => Some(f.name.as_deref()),
            Self::IdentityProvider(f) => Some(f.name.as_deref()),
            Self::JobSpec(f) => Some(f.name.as_deref()),
            Self::Project(f) => Some(f.name.as_deref()),
            Self::Job(_) | Self::RoleBinding(_) | Self::Artifact(_) => None,
        }
    }
}

/// What a watch delivers.
///
/// The criteria fall into two groups. State criteria (`state`, `runner_id`, `ran_by`) pass if
/// either the new state or `prev_state` matches, so watchers see objects leave the filter.
/// Fixed criteria (`parent`, `root`, `depends_on`, `name`, `queue`) concern fields that never change after
/// creation, so the new payload alone decides them. A delete has no payload; see
/// [`WatchFilter::has_fixed`].
#[derive(Clone, Debug)]
pub struct WatchFilter {
    pub id: Option<i64>,
    pub criteria: FilterCriteria,
}

impl WatchFilter {
    /// Returns the object type this filter watches.
    pub const fn ty(&self) -> ObjectType {
        self.criteria.ty()
    }

    /// Every event of type `T`, optionally only object `id`.
    pub fn all<T: Spec>(id: Option<i64>) -> Self {
        let criteria = match T::TYPE {
            ObjectType::Job => FilterCriteria::Job(JobFilter::default()),
            ObjectType::Runner => FilterCriteria::Runner(RunnerFilter::default()),
            ObjectType::Queue => FilterCriteria::Queue(QueueFilter::default()),
            ObjectType::Webhook => FilterCriteria::Webhook(WebhookFilter::default()),
            ObjectType::IdentityProvider => {
                FilterCriteria::IdentityProvider(IdentityProviderFilter::default())
            }
            ObjectType::RoleBinding => FilterCriteria::RoleBinding(RoleBindingFilter::default()),
            ObjectType::JobSpec => FilterCriteria::JobSpec(JobSpecFilter::default()),
            ObjectType::Project => FilterCriteria::Project(ProjectFilter::default()),
            ObjectType::Artifact => FilterCriteria::Artifact(ArtifactFilter::default()),
        };
        Self { id, criteria }
    }

    /// Spec events matching `f`.
    pub fn job_specs(f: &JobSpecFilter) -> Self {
        Self {
            id: None,
            criteria: FilterCriteria::JobSpec(f.clone()),
        }
    }

    /// Job events matching `f`.
    pub fn jobs(f: &JobFilter) -> Self {
        Self {
            id: None,
            criteria: FilterCriteria::Job(f.clone()),
        }
    }

    /// Runner events matching `f`.
    pub fn runners(f: &RunnerFilter) -> Self {
        Self {
            id: None,
            criteria: FilterCriteria::Runner(RunnerFilter {
                name: f.name.clone(),
                online: None,
            }),
        }
    }

    /// Queue events matching `f`.
    pub fn queues(f: &QueueFilter) -> Self {
        Self {
            id: None,
            criteria: FilterCriteria::Queue(f.clone()),
        }
    }

    /// Webhook events matching `f`.
    pub fn webhooks(f: &WebhookFilter) -> Self {
        Self {
            id: None,
            criteria: FilterCriteria::Webhook(f.clone()),
        }
    }

    /// Identity provider events matching `f`.
    pub fn identity_providers(f: &IdentityProviderFilter) -> Self {
        Self {
            id: None,
            criteria: FilterCriteria::IdentityProvider(f.clone()),
        }
    }

    /// Project events matching `f`.
    pub fn projects(f: &ProjectFilter) -> Self {
        Self {
            id: None,
            criteria: FilterCriteria::Project(f.clone()),
        }
    }

    /// Artifact events matching `f`.
    pub fn artifacts(f: &ArtifactFilter) -> Self {
        Self {
            id: None,
            criteria: FilterCriteria::Artifact(f.clone()),
        }
    }

    /// Role binding events matching `f`.
    pub fn role_bindings(f: &RoleBindingFilter) -> Self {
        Self {
            id: None,
            criteria: FilterCriteria::RoleBinding(f.clone()),
        }
    }

    /// Whether the filter has fixed criteria.
    ///
    /// A delete event carries only `prev_state`, so [`matches`](Self::matches) can't judge fixed
    /// criteria for it and passes them. The watcher then decides from the objects it knows
    /// match.
    pub fn has_fixed(&self) -> bool {
        if self.criteria.project().is_some() {
            return true;
        }
        if let Some(name) = self.criteria.name_only() {
            return name.is_some();
        }
        match &self.criteria {
            FilterCriteria::Job(f) => {
                f.parent.is_some()
                    || f.root.is_some()
                    || f.depends_on.is_some()
                    || f.name.is_some()
                    || f.queue.is_some()
                    || f.webhook.is_some()
                    || f.action.is_some()
                    || f.ids.is_some()
                    || f.linked_to.is_some()
                    || f.spec.is_some()
                    || f.spec_run.is_some()
                    || !f.meta.is_empty()
            }
            FilterCriteria::RoleBinding(f) => f.name.is_some() || f.provider.is_some(),
            // Every artifact criterion is fixed: the job, task, kind and run never change.
            FilterCriteria::Artifact(f) => {
                f.job.is_some()
                    || f.task.is_some()
                    || f.kind.is_some()
                    || f.spec.is_some()
                    || f.spec_run.is_some()
            }
            _ => unreachable!("handled by name_only"),
        }
    }

    /// Builds a query returning the ids of objects that match this filter now.
    pub fn ids_query(&self) -> QueryBuilder<Postgres> {
        let mut qb = list::select_ids(self.ty());
        match &self.criteria {
            FilterCriteria::Runner(f) => list::push_runner_where(&mut qb, f, 0),
            FilterCriteria::RoleBinding(f) => list::push_role_binding_where(&mut qb, f),
            FilterCriteria::Job(f) => list::push_job_where(&mut qb, f),
            FilterCriteria::Artifact(f) => list::push_artifact_where(&mut qb, f),
            other => {
                let name = other.name_only().flatten();
                list::push_name_where(&mut qb, name);
            }
        }
        list::push_project_where(&mut qb, self.criteria.project());
        if let Some(id) = self.id {
            qb.push(" AND id = ").push_bind(id);
        }
        qb
    }

    /// Whether a watch with this filter delivers `e`, judging fixed criteria as passed for
    /// deletes.
    pub fn matches(&self, e: &EventRow) -> bool {
        if e.object_type != self.ty().as_str() || self.id.is_some_and(|id| id != e.object_id) {
            return false;
        }
        if let Some(p) = &e.payload
            && !self.matches_fixed(p)
        {
            return false;
        }
        let new = e.payload.as_ref().and_then(|p| p.get("state"));
        let old = e.prev_state.as_ref().and_then(|p| p.get("state"));
        (e.payload.is_some() && self.matches_state(new))
            || (e.op != "create" && self.matches_state(old))
    }

    /// Whether `object`, an event payload, passes the fixed criteria.
    pub fn matches_fixed(&self, object: &Value) -> bool {
        if let Some(p) = self.criteria.project()
            && object.get("project").and_then(Value::as_i64) != Some(p.0)
        {
            return false;
        }
        let name = || object.get("name").and_then(Value::as_str);
        if let Some(expected) = self.criteria.name_only() {
            return expected.is_none_or(|n| name() == Some(n));
        }
        match &self.criteria {
            FilterCriteria::Job(f) => {
                let parent = object.get("parent").and_then(Value::as_i64);
                let deps = object.get("depends_on").and_then(Value::as_array);
                f.parent.is_none_or(|p| parent == Some(p.0))
                    && f.root.is_none_or(|root| root == parent.is_none())
                    && f.depends_on.is_none_or(|d| {
                        deps.is_some_and(|ds| ds.iter().any(|x| x.as_i64() == Some(d.0)))
                    })
                    && f.name.as_deref().is_none_or(|n| name() == Some(n))
                    && f.queue
                        .is_none_or(|q| object.get("queue").and_then(Value::as_i64) == Some(q.0))
                    && f.webhook.is_none_or(|w| {
                        object
                            .get("trigger")
                            .and_then(|t| t.get("webhook_id"))
                            .and_then(Value::as_i64)
                            == Some(w.0)
                    })
                    && f.action.is_none_or(|a| {
                        object
                            .get("trigger")
                            .and_then(|t| t.get("artifact_id"))
                            .and_then(Value::as_i64)
                            == Some(a.0)
                    })
                    && f.ids.as_ref().is_none_or(|ids| {
                        let id = object.get("id").and_then(Value::as_i64);
                        ids.iter().any(|i| Some(i.0) == id)
                    })
                    && f.linked_to.as_ref().is_none_or(|ids| {
                        let named = |v: Option<i64>| ids.iter().any(|i| Some(i.0) == v);
                        named(parent) || deps.is_some_and(|ds| ds.iter().any(|d| named(d.as_i64())))
                    })
                    && {
                        let run = object.get("spec_run");
                        let field = |k: &str| run.and_then(|r| r.get(k)).and_then(Value::as_i64);
                        f.spec.is_none_or(|s| field("spec") == Some(s.0))
                            && f.spec_run.is_none_or(|n| {
                                i64::try_from(n)
                                    .ok()
                                    .is_some_and(|n| field("number") == Some(n))
                            })
                    }
                    && (f.meta.is_empty()
                        || object
                            .get("metadata")
                            .and_then(|m| {
                                serde_json::from_value::<metor_ci_types::Metadata>(m.clone()).ok()
                            })
                            .is_some_and(|m| m.matches(&f.meta)))
            }
            FilterCriteria::RoleBinding(f) => {
                f.name.as_deref().is_none_or(|n| name() == Some(n))
                    && f.provider
                        .is_none_or(|p| object.get("provider").and_then(Value::as_i64) == Some(p.0))
            }
            FilterCriteria::Artifact(f) => {
                let job = object.get("job").and_then(Value::as_i64);
                let run = object.get("spec_run");
                let field = |k: &str| run.and_then(|r| r.get(k)).and_then(Value::as_i64);
                let kind = object.get("kind").and_then(Value::as_str);
                f.job
                    .as_ref()
                    .is_none_or(|ids| ids.iter().any(|i| Some(i.0) == job))
                    && f.task.as_ref().is_none_or(|t| {
                        object.get("task").and_then(Value::as_str) == Some(t.as_str())
                    })
                    && f.kind
                        .as_ref()
                        .is_none_or(|ks| ks.iter().any(|k| Some(k.as_str()) == kind))
                    && f.spec.is_none_or(|s| field("spec") == Some(s.0))
                    && f.spec_run.is_none_or(|n| {
                        i64::try_from(n)
                            .ok()
                            .is_some_and(|n| field("number") == Some(n))
                    })
            }
            _ => unreachable!("handled by name_only"),
        }
    }

    /// Whether one side of an event passes the state criteria. `state` is a serialized
    /// `JobState`, or `None` for objects without one.
    fn matches_state(&self, state: Option<&Value>) -> bool {
        let FilterCriteria::Job(f) = &self.criteria else {
            return true;
        };
        let kind = state.and_then(|s| s.get("state")).and_then(Value::as_str);
        let runner = state
            .and_then(|s| s.get("runner_id"))
            .and_then(Value::as_i64);
        let owned = matches!(kind, Some("claimed" | "running" | "cancelling"));
        f.state
            .as_ref()
            .is_none_or(|ss| ss.iter().any(|s| Some(s.as_str()) == kind))
            && f.runner_id.is_none_or(|r| owned && runner == Some(r.0))
            && f.ran_by.is_none_or(|r| runner == Some(r.0))
    }
}

impl From<&JobFilter> for WatchFilter {
    fn from(f: &JobFilter) -> Self {
        Self::jobs(f)
    }
}

impl From<&RunnerFilter> for WatchFilter {
    fn from(f: &RunnerFilter) -> Self {
        Self::runners(f)
    }
}

impl From<&QueueFilter> for WatchFilter {
    fn from(f: &QueueFilter) -> Self {
        Self::queues(f)
    }
}

impl From<&WebhookFilter> for WatchFilter {
    fn from(f: &WebhookFilter) -> Self {
        Self::webhooks(f)
    }
}

impl From<&IdentityProviderFilter> for WatchFilter {
    fn from(f: &IdentityProviderFilter) -> Self {
        Self::identity_providers(f)
    }
}

impl From<&RoleBindingFilter> for WatchFilter {
    fn from(f: &RoleBindingFilter) -> Self {
        Self::role_bindings(f)
    }
}

impl From<&ProjectFilter> for WatchFilter {
    fn from(f: &ProjectFilter) -> Self {
        Self::projects(f)
    }
}

impl From<&ArtifactFilter> for WatchFilter {
    fn from(f: &ArtifactFilter) -> Self {
        Self::artifacts(f)
    }
}

impl From<&JobSpecFilter> for WatchFilter {
    fn from(f: &JobSpecFilter) -> Self {
        Self::job_specs(f)
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use metor_ci_types::{Job, JobId, JobStateKind, Runner, RunnerId};
    use serde_json::json;

    use super::*;

    fn ev(op: &str, payload: Option<Value>, prev: Option<Value>) -> EventRow {
        EventRow {
            seq: 1,
            object_type: ObjectType::Job.as_str().into(),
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

    fn jobs(f: JobFilter) -> WatchFilter {
        WatchFilter::jobs(&f)
    }

    #[test]
    fn d26_old_or_new() {
        let f = jobs(JobFilter {
            state: Some(vec![JobStateKind::Running]),
            ..Default::default()
        });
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
        let by_runner = jobs(JobFilter {
            runner_id: Some(RunnerId(2)),
            ..Default::default()
        });
        assert!(!by_runner.matches(&leave));
        assert!(WatchFilter::all::<Job>(Some(7)).matches(&del));
        assert!(!WatchFilter::all::<Job>(Some(8)).matches(&del));
        assert!(!WatchFilter::all::<Runner>(None).matches(&del));
    }

    #[test]
    fn owner_and_ran_by() {
        let finished = json!({"state": "succeeded", "runner_id": 1});
        let ev = |state: Value| ev("update", Some(json!({"state": state})), None);
        let owner = jobs(JobFilter {
            runner_id: Some(RunnerId(1)),
            ..Default::default()
        });
        let ran_by = jobs(JobFilter {
            ran_by: Some(RunnerId(1)),
            ..Default::default()
        });
        assert!(owner.matches(&ev(running(1))));
        assert!(!owner.matches(&ev(finished.clone())));
        assert!(ran_by.matches(&ev(running(1))));
        assert!(ran_by.matches(&ev(finished)));
        assert!(!ran_by.matches(&ev(running(2))));
    }

    #[test]
    fn fixed_criteria() {
        let child = json!({"id": 10, "name": "a", "parent": 3, "depends_on": [4, 5],
                           "state": running(1)});
        let root = json!({"id": 11, "name": "b", "parent": null, "depends_on": [],
                          "state": running(1)});
        let f = |f: JobFilter| jobs(f);
        let cases = [
            (
                f(JobFilter {
                    root: Some(true),
                    ..Default::default()
                }),
                false,
                true,
            ),
            (
                f(JobFilter {
                    root: Some(false),
                    ..Default::default()
                }),
                true,
                false,
            ),
            (
                f(JobFilter {
                    depends_on: Some(JobId(5)),
                    ..Default::default()
                }),
                true,
                false,
            ),
            (
                f(JobFilter {
                    parent: Some(JobId(3)),
                    name: Some("a".into()),
                    ..Default::default()
                }),
                true,
                false,
            ),
            // By id, and by a parent or dependency in the list.
            (
                f(JobFilter {
                    ids: Some(vec![JobId(11), JobId(12)]),
                    ..Default::default()
                }),
                false,
                true,
            ),
            (
                f(JobFilter {
                    linked_to: Some(vec![JobId(5)]),
                    ..Default::default()
                }),
                true,
                false,
            ),
            (
                f(JobFilter {
                    linked_to: Some(vec![JobId(3), JobId(99)]),
                    ..Default::default()
                }),
                true,
                false,
            ),
        ];
        for (filter, child_ok, root_ok) in cases {
            assert!(filter.has_fixed());
            assert_eq!(filter.matches_fixed(&child), child_ok, "{filter:?}");
            assert_eq!(filter.matches_fixed(&root), root_ok, "{filter:?}");
            assert_eq!(
                filter.matches(&ev("update", Some(child.clone()), None)),
                child_ok
            );
            // A delete has no payload, so fixed criteria pass here; the watcher decides.
            assert!(filter.matches(&ev("delete", None, Some(json!({"state": running(1)})))));
        }
        assert!(!WatchFilter::all::<Job>(None).has_fixed());
    }
}
