//! Watch filters (plan 03 §7.4, D26, D79).

use metor_ci_types::api::{
    IdentityProviderFilter, JobFilter, JobSpecFilter, QueueFilter, RoleBindingFilter, RunnerFilter,
    WebhookFilter,
};
use metor_ci_types::{
    IdentityProvider, Job, ObjectType, Queue, RoleBinding, Runner, Spec, Webhook,
};
use sea_orm::{ColumnTrait, QueryFilter, Select};
use serde_json::Value;

use crate::db::entities::{events, objects};
use crate::model::list;

/// What a watch delivers.
///
/// The criteria fall into two groups. State criteria (`state`, `runner_id`, `ran_by`) pass if
/// either the new state or `prev_state` matches, so watchers see objects leave the filter (D26).
/// Fixed criteria (`parent`, `root`, `depends_on`, `name`, `queue`) concern fields that never change after
/// creation, so the new payload alone decides them. A delete has no payload; see
/// [`WatchFilter::has_fixed`].
#[derive(Clone, Debug)]
pub struct WatchFilter {
    pub ty: ObjectType,
    pub id: Option<i64>,
    /// Job criteria. Empty unless `ty` is [`ObjectType::Job`].
    pub jobs: JobFilter,
    /// Runner criteria. Empty unless `ty` is [`ObjectType::Runner`]; `online` is never set,
    /// since it can't be watched.
    pub runners: RunnerFilter,
    /// Queue criteria. Empty unless `ty` is [`ObjectType::Queue`].
    pub queues: QueueFilter,
    /// Webhook criteria. Empty unless `ty` is [`ObjectType::Webhook`].
    pub webhooks: WebhookFilter,
    /// Identity provider criteria. Empty unless `ty` is [`ObjectType::IdentityProvider`].
    pub identity_providers: IdentityProviderFilter,
    /// Role binding criteria. Empty unless `ty` is [`ObjectType::RoleBinding`].
    pub role_bindings: RoleBindingFilter,
    /// Spec criteria. Empty unless `ty` is [`ObjectType::JobSpec`].
    pub job_specs: JobSpecFilter,
}

impl WatchFilter {
    /// Every event of type `T`, optionally only object `id`.
    pub fn all<T: Spec>(id: Option<i64>) -> Self {
        Self {
            ty: T::TYPE,
            id,
            jobs: JobFilter::default(),
            runners: RunnerFilter::default(),
            queues: QueueFilter::default(),
            webhooks: WebhookFilter::default(),
            identity_providers: IdentityProviderFilter::default(),
            role_bindings: RoleBindingFilter::default(),
            job_specs: JobSpecFilter::default(),
        }
    }

    /// Spec events matching `f`.
    pub fn job_specs(f: &JobSpecFilter) -> Self {
        Self {
            job_specs: f.clone(),
            ..Self::all::<metor_ci_types::spec::JobSpec>(None)
        }
    }

    /// Job events matching `f`.
    pub fn jobs(f: &JobFilter) -> Self {
        Self {
            jobs: f.clone(),
            ..Self::all::<Job>(None)
        }
    }

    /// Runner events matching `f`.
    pub fn runners(f: &RunnerFilter) -> Self {
        Self {
            runners: RunnerFilter {
                name: f.name.clone(),
                online: None,
            },
            ..Self::all::<Runner>(None)
        }
    }

    /// Queue events matching `f`.
    pub fn queues(f: &QueueFilter) -> Self {
        Self {
            queues: f.clone(),
            ..Self::all::<Queue>(None)
        }
    }

    /// Webhook events matching `f`.
    pub fn webhooks(f: &WebhookFilter) -> Self {
        Self {
            webhooks: f.clone(),
            ..Self::all::<Webhook>(None)
        }
    }

    /// Identity provider events matching `f`.
    pub fn identity_providers(f: &IdentityProviderFilter) -> Self {
        Self {
            identity_providers: f.clone(),
            ..Self::all::<IdentityProvider>(None)
        }
    }

    /// Role binding events matching `f`.
    pub fn role_bindings(f: &RoleBindingFilter) -> Self {
        Self {
            role_bindings: f.clone(),
            ..Self::all::<RoleBinding>(None)
        }
    }

    /// Whether the filter has fixed criteria.
    ///
    /// A delete event carries only `prev_state`, so [`matches`](Self::matches) can't judge fixed
    /// criteria for it and passes them. The watcher then decides from the objects it knows
    /// match.
    pub fn has_fixed(&self) -> bool {
        match self.ty {
            ObjectType::Job => {
                let f = &self.jobs;
                f.parent.is_some()
                    || f.root.is_some()
                    || f.depends_on.is_some()
                    || f.name.is_some()
                    || f.queue.is_some()
                    || f.webhook.is_some()
                    || f.ids.is_some()
                    || f.linked_to.is_some()
                    || f.spec.is_some()
                    || f.spec_run.is_some()
                    || !f.meta.is_empty()
            }
            ObjectType::Runner => self.runners.name.is_some(),
            ObjectType::Queue => self.queues.name.is_some(),
            ObjectType::Webhook => self.webhooks.name.is_some(),
            ObjectType::IdentityProvider => self.identity_providers.name.is_some(),
            ObjectType::RoleBinding => {
                self.role_bindings.name.is_some() || self.role_bindings.provider.is_some()
            }
            ObjectType::JobSpec => self.job_specs.name.is_some(),
        }
    }

    /// The objects that match the filter now.
    pub fn query(&self) -> Select<objects::Entity> {
        let q = match self.ty {
            ObjectType::Runner => list::runner_query(&self.runners, 0),
            ObjectType::Queue => list::queue_query(&self.queues),
            ObjectType::Webhook => list::webhook_query(&self.webhooks),
            ObjectType::IdentityProvider => list::identity_provider_query(&self.identity_providers),
            ObjectType::RoleBinding => list::role_binding_query(&self.role_bindings),
            ObjectType::Job => list::job_query(&self.jobs),
            ObjectType::JobSpec => list::job_spec_query(&self.job_specs),
        };
        match self.id {
            Some(id) => q.filter(objects::Column::Id.eq(id)),
            None => q,
        }
    }

    /// Whether a watch with this filter delivers `e`, judging fixed criteria as passed for
    /// deletes.
    pub fn matches(&self, e: &events::Model) -> bool {
        if ObjectType::from(e.object_type) != self.ty || self.id.is_some_and(|id| id != e.object_id)
        {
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
        let name = || object.get("name").and_then(Value::as_str);
        match self.ty {
            ObjectType::Job => {
                let f = &self.jobs;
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
                            && f.spec_run
                                .is_none_or(|n| field("number") == i64::try_from(n).ok())
                    }
                    && (f.meta.is_empty()
                        || object
                            .get("metadata")
                            .and_then(|m| {
                                serde_json::from_value::<metor_ci_types::Metadata>(m.clone()).ok()
                            })
                            .is_some_and(|m| m.matches(&f.meta)))
            }
            ObjectType::Runner => self
                .runners
                .name
                .as_deref()
                .is_none_or(|n| name() == Some(n)),
            ObjectType::Queue => self
                .queues
                .name
                .as_deref()
                .is_none_or(|n| name() == Some(n)),
            ObjectType::Webhook => self
                .webhooks
                .name
                .as_deref()
                .is_none_or(|n| name() == Some(n)),
            ObjectType::IdentityProvider => self
                .identity_providers
                .name
                .as_deref()
                .is_none_or(|n| name() == Some(n)),
            ObjectType::JobSpec => self
                .job_specs
                .name
                .as_deref()
                .is_none_or(|n| name() == Some(n)),
            ObjectType::RoleBinding => {
                let f = &self.role_bindings;
                f.name.as_deref().is_none_or(|n| name() == Some(n))
                    && f.provider
                        .is_none_or(|p| object.get("provider").and_then(Value::as_i64) == Some(p.0))
            }
        }
    }

    /// Whether one side of an event passes the state criteria. `state` is a serialized
    /// `JobState`, or `None` for objects without one.
    fn matches_state(&self, state: Option<&Value>) -> bool {
        if self.ty != ObjectType::Job {
            return true;
        }
        let f = &self.jobs;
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

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use metor_ci_types::{JobId, JobStateKind, RunnerId};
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
            // D122: by id, and by a parent or dependency in the list.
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
