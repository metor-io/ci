//! The pure half of a store: the ordered set of objects a query matches, and how
//! snapshots, pages and watch events change it.
//!
//! A filtered watch delivers every event whose old *or* new state matches, so an update
//! can describe an object that just left the filter. [`Items::apply`] re-checks each object
//! against the query and removes the ones that no longer match.

use std::collections::BTreeMap;

use metor_ci_types::api::Ref;
use metor_ci_types::api::{
    IdentityProviderFilter, JobFilter, Order, QueueFilter, RoleBindingFilter, RunnerFilter,
    WebhookFilter,
};
use metor_ci_types::{
    Event, IdentityProvider, Job, Object, Queue, RoleBinding, Runner, Spec, Webhook,
};

/// A query a store can check objects against on the client.
pub trait Matches<R: Spec> {
    fn matches(&self, object: &Object<R>) -> bool;
}

impl Matches<Job> for JobFilter {
    fn matches(&self, job: &Object<Job>) -> bool {
        let spec = &job.spec;
        self.state
            .as_ref()
            .is_none_or(|states| states.contains(&spec.state.kind()))
            && self.parent.is_none_or(|parent| spec.parent == Some(parent))
            && self.root.is_none_or(|root| spec.parent.is_none() == root)
            && self
                .depends_on
                .is_none_or(|dep| spec.depends_on.contains(&dep))
            && self
                .runner_id
                .is_none_or(|runner| spec.state.owner() == Some(runner))
            && self
                .ran_by
                .is_none_or(|runner| spec.state.ran_by() == Some(runner))
            && self.name.as_ref().is_none_or(|name| job.name == *name)
            && self.queue.is_none_or(|queue| spec.queue == Some(queue))
            && self.webhook.is_none_or(|hook| {
                matches!(spec.trigger, Some(metor_ci_types::Trigger::Webhook { webhook_id, .. }) if webhook_id == hook)
            })
            && self.action.is_none_or(|action| {
                spec.trigger == Some(metor_ci_types::Trigger::Action { artifact_id: action })
            })
            && self.ids.as_ref().is_none_or(|ids| ids.contains(&job.id))
            && self.linked_to.as_ref().is_none_or(|ids| {
                spec.parent.is_some_and(|p| ids.contains(&p))
                    || spec.depends_on.iter().any(|d| ids.contains(d))
            })
            && self
                .spec
                .is_none_or(|s| spec.spec_run.is_some_and(|r| r.spec == s))
            && self
                .spec_run
                .is_none_or(|n| spec.spec_run.is_some_and(|r| r.number == n))
            && spec.metadata.matches(&self.meta)
            && self.project.is_none_or(|p| job.project == Some(p))
    }
}

impl Matches<metor_ci_types::Artifact> for metor_ci_types::api::ArtifactFilter {
    fn matches(&self, a: &Object<metor_ci_types::Artifact>) -> bool {
        let spec = &a.spec;
        self.project.is_none_or(|p| a.project == Some(p))
            && self
                .job
                .as_ref()
                .is_none_or(|jobs| jobs.contains(&spec.job))
            && self
                .task
                .as_ref()
                .is_none_or(|t| spec.task.as_ref() == Some(t))
            && self
                .kind
                .as_ref()
                .is_none_or(|kinds| kinds.contains(&spec.kind_name()))
            && self
                .spec
                .is_none_or(|s| spec.spec_run.is_some_and(|r| r.spec == s))
            && self
                .spec_run
                .is_none_or(|n| spec.spec_run.is_some_and(|r| r.number == n))
    }
}

impl Matches<metor_ci_types::spec::JobSpec> for metor_ci_types::api::JobSpecFilter {
    fn matches(&self, spec: &Object<metor_ci_types::spec::JobSpec>) -> bool {
        self.name.as_ref().is_none_or(|name| spec.name == *name)
            && self.project.is_none_or(|p| spec.project == Some(p))
    }
}

impl Matches<Webhook> for WebhookFilter {
    fn matches(&self, hook: &Object<Webhook>) -> bool {
        self.name.as_ref().is_none_or(|name| hook.name == *name)
            && self.project.is_none_or(|p| hook.project == Some(p))
    }
}

impl Matches<Queue> for QueueFilter {
    fn matches(&self, queue: &Object<Queue>) -> bool {
        self.name.as_ref().is_none_or(|name| queue.name == *name)
            && self.project.is_none_or(|p| queue.project == Some(p))
    }
}

impl Matches<metor_ci_types::Project> for metor_ci_types::api::ProjectFilter {
    fn matches(&self, p: &Object<metor_ci_types::Project>) -> bool {
        self.name.as_ref().is_none_or(|name| p.name == *name)
    }
}

impl Matches<IdentityProvider> for IdentityProviderFilter {
    fn matches(&self, p: &Object<IdentityProvider>) -> bool {
        self.name.as_ref().is_none_or(|name| p.name == *name)
    }
}

impl Matches<RoleBinding> for RoleBindingFilter {
    fn matches(&self, b: &Object<RoleBinding>) -> bool {
        self.name.as_ref().is_none_or(|name| b.name == *name)
            && self.provider.is_none_or(|p| b.spec.provider == Ref::Id(p))
    }
}

impl Matches<Runner> for RunnerFilter {
    fn matches(&self, runner: &Object<Runner>) -> bool {
        self.name.as_ref().is_none_or(|name| runner.name == *name)
    }
}

/// The objects one query matches, kept in id order.
///
/// A paged list (newest first, "load more") has only loaded the ids up to its `edge`. An object
/// beyond the edge that shows up in an event is left out: it belongs to a page not loaded yet,
/// and loading that page brings it in.
#[derive(Clone, Debug)]
pub struct Items<R: Spec> {
    map: BTreeMap<R::Id, Object<R>>,
    order: Order,
    /// The last loaded id while more pages exist; `None` once everything is loaded.
    edge: Option<R::Id>,
}

impl<R: Spec> Items<R> {
    /// An empty set iterated in `order`.
    pub fn new(order: Order) -> Self {
        Self {
            map: BTreeMap::new(),
            order,
            edge: None,
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get(&self, id: R::Id) -> Option<&Object<R>> {
        self.map.get(&id)
    }

    /// The objects in the set's order.
    pub fn iter(&self) -> Box<dyn DoubleEndedIterator<Item = &Object<R>> + '_> {
        match self.order {
            Order::Asc => Box::new(self.map.values()),
            Order::Desc => Box::new(self.map.values().rev()),
        }
    }

    /// The cursor of the next page, or `None` when everything is loaded.
    pub fn edge(&self) -> Option<R::Id> {
        self.edge
    }

    /// Replaces everything with a fresh snapshot or first page. `next` is the page cursor when
    /// more pages exist.
    pub fn reset(&mut self, items: Vec<Object<R>>, next: Option<i64>) {
        self.map = items.into_iter().map(|o| (o.id, o)).collect();
        self.edge = next.map(R::Id::from);
    }

    /// Adds the next page. Objects already present keep whichever version is newer.
    pub fn extend_page(&mut self, items: Vec<Object<R>>, next: Option<i64>) {
        self.edge = next.map(R::Id::from);
        for object in items {
            self.upsert(object);
        }
    }

    /// Replaces everything with a fresh full listing taken while watching.
    ///
    /// Unlike [`apply`](Self::apply), an object at the same version replaces the held one, since
    /// a runner heartbeat changes `last_seen` without a new version. Objects the watch has
    /// already moved past keep their newer version.
    pub fn refresh(&mut self, items: Vec<Object<R>>) {
        let mut map: BTreeMap<R::Id, Object<R>> = BTreeMap::new();
        for object in items {
            let newer = self
                .map
                .remove(&object.id)
                .filter(|held| held.version > object.version);
            map.insert(object.id, newer.unwrap_or(object));
        }
        self.map = map;
    }

    /// Applies one watch event, keeping only objects for which `keep` holds.
    ///
    /// Events older than the object already held are ignored, so a page loaded after the event
    /// arrived can't be overwritten by it, and the other way round.
    pub fn apply(&mut self, event: Event<R>, keep: impl Fn(&Object<R>) -> bool) {
        match event {
            Event::Create { object, .. } | Event::Update { object, .. } => {
                if keep(&object) {
                    if self.map.contains_key(&object.id) || self.is_loaded(object.id) {
                        self.upsert(object);
                    }
                } else if self
                    .map
                    .get(&object.id)
                    .is_some_and(|held| held.version <= object.version)
                {
                    self.map.remove(&object.id);
                }
            }
            Event::Delete { id, .. } => {
                self.map.remove(&id);
            }
        }
    }

    /// Whether `id` falls in the loaded range of a paged list.
    fn is_loaded(&self, id: R::Id) -> bool {
        match (self.edge, self.order) {
            (None, _) => true,
            (Some(edge), Order::Desc) => id >= edge,
            (Some(edge), Order::Asc) => id <= edge,
        }
    }

    fn upsert(&mut self, object: Object<R>) {
        match self.map.get(&object.id) {
            Some(held) if held.version >= object.version => {}
            _ => {
                self.map.insert(object.id, object);
            }
        }
    }

    /// Mutable access to every object, for recomputing derived fields.
    pub fn for_each_mut(&mut self, f: impl FnMut(&mut Object<R>)) {
        self.map.values_mut().for_each(f);
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use metor_ci_types::{JobId, JobState, JobStateKind, RunnerId, Task, TaskKey, TaskState};

    use super::*;

    fn job(id: i64, version: i64, state: JobState) -> Object<Job> {
        Object {
            project: None,
            id: JobId(id),
            name: format!("job-{id}"),
            version,
            created_at: DateTime::default(),
            updated_at: DateTime::default(),
            derived: Default::default(),
            spec: Job {
                gate: None,
                metadata: Default::default(),
                subtree: None,
                tasks: vec![Task {
                    metadata: Default::default(),
                    id: TaskKey::new("a").unwrap(),
                    name: None,
                    env_vars: Default::default(),
                    cmds: vec!["true".into()],
                    depends_on: vec![],
                    timeout_secs: None,
                    allow_failure: false,
                    artifacts: Vec::new(),
                    junit: Vec::new(),
                    state: TaskState::Pending,
                }],
                state,
                depends_on: vec![],
                parent: None,
                queue: None,
                queue_entry: None,
                enqueued_at: None,
                trigger: None,
                created_by: None,
                spec_run: None,
                runner_selector: Default::default(),
                allow_failure: false,
            },
        }
    }

    fn running() -> JobState {
        JobState::Running {
            runner_id: RunnerId(1),
            started_at: DateTime::default(),
        }
    }

    fn succeeded() -> JobState {
        JobState::Succeeded {
            runner_id: Some(RunnerId(1)),
            started_at: None,
            finished_at: DateTime::default(),
        }
    }

    fn update(object: Object<Job>) -> Event<Job> {
        Event::Update {
            seq: object.version,
            object,
        }
    }

    fn ids(items: &Items<Job>) -> Vec<i64> {
        items.iter().map(|j| j.id.0).collect()
    }

    fn active() -> JobFilter {
        JobFilter {
            state: Some(vec![
                JobStateKind::Pending,
                JobStateKind::Running,
                JobStateKind::Claimed,
            ]),
            root: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn a_job_leaves_the_active_list_when_it_finishes() {
        let filter = active();
        let mut items = Items::new(Order::Asc);
        items.reset(
            vec![job(1, 10, JobState::Pending), job(2, 11, running())],
            None,
        );
        let keep = |o: &Object<Job>| filter.matches(o);

        items.apply(update(job(1, 12, running())), keep);
        assert_eq!(ids(&items), [1, 2]);
        assert!(items.get(JobId(1)).unwrap().spec.state.kind() == JobStateKind::Running);

        // The event is delivered because the old state matched; the new one doesn't.
        items.apply(update(job(2, 13, succeeded())), keep);
        assert_eq!(ids(&items), [1]);
    }

    #[test]
    fn a_job_enters_the_finished_list_newest_first() {
        let filter = JobFilter {
            state: Some(JobStateKind::TERMINAL.to_vec()),
            ..Default::default()
        };
        let keep = |o: &Object<Job>| filter.matches(o);
        let mut items = Items::new(Order::Desc);
        items.reset(vec![job(3, 5, succeeded()), job(1, 4, succeeded())], None);
        items.apply(update(job(2, 6, running())), keep);
        assert_eq!(ids(&items), [3, 1]);
        items.apply(update(job(2, 7, succeeded())), keep);
        assert_eq!(ids(&items), [3, 2, 1]);
        items.apply(
            Event::Create {
                seq: 8,
                object: job(9, 8, succeeded()),
            },
            keep,
        );
        assert_eq!(ids(&items), [9, 3, 2, 1]);
    }

    #[test]
    fn deletes_remove_and_stale_events_are_ignored() {
        let mut items = Items::new(Order::Asc);
        items.reset(vec![job(1, 10, running())], None);
        // An older version of a held job changes nothing, in or out of the filter.
        items.apply(update(job(1, 9, JobState::Pending)), |_| true);
        assert_eq!(items.get(JobId(1)).unwrap().version, 10);
        items.apply(update(job(1, 9, JobState::Pending)), |_| false);
        assert_eq!(items.len(), 1);
        items.apply(
            Event::Delete {
                seq: 11,
                id: JobId(1),
            },
            |_| true,
        );
        assert!(items.is_empty());
        // Deleting what isn't held is harmless.
        items.apply(
            Event::Delete {
                seq: 12,
                id: JobId(5),
            },
            |_| true,
        );
        assert!(items.is_empty());
    }

    #[test]
    fn a_paged_list_skips_events_beyond_its_edge_until_that_page_loads() {
        let mut items = Items::new(Order::Desc);
        items.reset(
            vec![job(10, 30, succeeded()), job(9, 29, succeeded())],
            Some(9),
        );
        assert_eq!(items.edge(), Some(JobId(9)));

        // Job 4 finishes, but the page holding ids below 9 hasn't loaded.
        items.apply(update(job(4, 31, succeeded())), |_| true);
        assert_eq!(ids(&items), [10, 9]);
        // Newer ids always land.
        items.apply(update(job(11, 32, succeeded())), |_| true);
        assert_eq!(ids(&items), [11, 10, 9]);

        // The next page brings job 4 at its newest version, and is the last.
        items.extend_page(vec![job(8, 20, succeeded()), job(4, 31, succeeded())], None);
        assert_eq!(ids(&items), [11, 10, 9, 8, 4]);
        assert_eq!(items.edge(), None);
        items.apply(update(job(2, 33, succeeded())), |_| true);
        assert_eq!(ids(&items), [11, 10, 9, 8, 4, 2]);
    }

    #[test]
    fn a_page_never_rolls_back_a_newer_event() {
        let mut items = Items::new(Order::Desc);
        items.reset(vec![job(5, 40, succeeded())], Some(5));
        items.extend_page(vec![job(5, 30, running())], None);
        assert_eq!(items.get(JobId(5)).unwrap().version, 40);
    }

    #[test]
    fn a_resync_replaces_everything() {
        let mut items = Items::new(Order::Asc);
        items.reset(vec![job(1, 1, running()), job(2, 2, running())], None);
        items.reset(vec![job(3, 9, running())], None);
        assert_eq!(ids(&items), [3]);
    }

    #[test]
    fn job_filters_match_like_the_server() {
        let mut child = job(2, 1, JobState::Pending);
        child.spec.parent = Some(JobId(1));
        child.spec.depends_on = vec![JobId(7)];
        let root = job(1, 1, running());

        let roots = JobFilter {
            root: Some(true),
            ..Default::default()
        };
        assert!(roots.matches(&root) && !roots.matches(&child));
        let children = JobFilter {
            parent: Some(JobId(1)),
            ..Default::default()
        };
        assert!(children.matches(&child) && !children.matches(&root));
        let dependents = JobFilter {
            depends_on: Some(JobId(7)),
            ..Default::default()
        };
        assert!(dependents.matches(&child) && !dependents.matches(&root));

        // `runner_id` is the current owner; `ran_by` also covers finished jobs.
        let owner = JobFilter {
            runner_id: Some(RunnerId(1)),
            ..Default::default()
        };
        let ran_by = JobFilter {
            ran_by: Some(RunnerId(1)),
            ..Default::default()
        };
        let done = job(3, 1, succeeded());
        assert!(owner.matches(&root) && !owner.matches(&done));
        assert!(ran_by.matches(&root) && ran_by.matches(&done));
        assert!(!ran_by.matches(&child));

        let named = JobFilter {
            name: Some("job-3".into()),
            ..Default::default()
        };
        assert!(named.matches(&done) && !named.matches(&root));
    }
}
