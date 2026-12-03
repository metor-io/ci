//! The Graph tab: the job's whole family, each job a collapsible box with its
//! task graph inside. Job boxes are linked solid for `depends_on` and dashed from parent to
//! child.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::{
    Context, Entity, EventEmitter, IntoElement, Render, SharedString, Subscription, Task, Window,
    div, prelude::*, px,
};
use metor_ci_types::api::{JobFilter, MAX_FAMILY};
use metor_ci_types::{Job, JobId, JobSpecId, JobStateKind, Object, TaskKey, TaskStateKind};
use metor_gpui::graph::{EdgeStyle, GraphEdge, GraphEvent, GraphGroup, GraphModel, GraphView};
use metor_gpui::theme;

use crate::session::{Session, session};
use crate::store::family::{Family, Link};
use crate::store::{Scope, Store, Stores};
use crate::tone::Tone;
use crate::views::common::{button, error_message, format_duration, job_duration, message, muted};
use crate::views::job::graph::task_graph;

/// Low bits of a graph id that hold a task's index. A job is capped at 500 tasks, so the all-ones
/// value never names a task and marks the job's box instead.
const TASK_BITS: u32 = 10;
const BOX: u64 = (1 << TASK_BITS) - 1;

/// The graph id of job `job`'s box.
pub fn box_id(job: JobId) -> u64 {
    ((job.0 as u64) << TASK_BITS) | BOX
}

/// The graph id of task `index` of job `job`.
pub fn task_id(job: JobId, index: usize) -> u64 {
    ((job.0 as u64) << TASK_BITS) | index as u64
}

/// What a graph id names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node {
    Box(JobId),
    Task(JobId, usize),
}

impl From<u64> for Node {
    fn from(id: u64) -> Self {
        let job = JobId((id >> TASK_BITS) as i64);
        match id & BOX {
            BOX => Self::Box(job),
            index => Self::Task(job, index as usize),
        }
    }
}

/// Whether `job`'s box starts expanded: the job being viewed, and every job that is
/// unfinished or failed.
fn expanded_at_first(job: &Object<Job>, anchor: JobId) -> bool {
    job.id == anchor
        || !job.spec.state.is_terminal()
        || job.spec.state.kind() == JobStateKind::Failed
}

/// The family as a graph: a box per job holding its tasks, and the links between jobs.
pub fn family_model(
    family: &Family,
    anchor: JobId,
    toggled: &HashMap<JobId, bool>,
    now: DateTime<Utc>,
) -> GraphModel {
    let groups = family
        .jobs
        .values()
        .map(|job| {
            let expanded = toggled
                .get(&job.id)
                .copied()
                .unwrap_or_else(|| expanded_at_first(job, anchor));
            let done = job
                .spec
                .tasks
                .iter()
                .filter(|t| t.state.kind() == TaskStateKind::Succeeded)
                .count();
            let (nodes, edges) = task_graph(&job.spec, now, |i| task_id(job.id, i));
            let label = match job.name.as_str() {
                "" => format!("#{}", job.id),
                name => format!("#{} {name}", job.id),
            };
            GraphGroup {
                state: Some(job.spec.state.kind().tone()),
                badge: Some(format!("{done}/{}", job.spec.tasks.len()).into()),
                detail: job_duration(&job.spec, now).map(|d| format_duration(d).into()),
                collapsed: !expanded,
                nodes,
                edges,
                ..GraphGroup::new(box_id(job.id), label)
            }
        })
        .collect();
    let edges = family
        .links()
        .into_iter()
        .map(|(from, to, link)| GraphEdge {
            from: box_id(from),
            to: box_id(to),
            style: match link {
                Link::DependsOn => EdgeStyle::Solid,
                Link::Parent => EdgeStyle::Dashed,
            },
        })
        .collect();
    GraphModel {
        groups,
        edges,
        ..GraphModel::default()
    }
}

/// What the family graph tells its page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FamilyEvent {
    /// A task in some job's box was clicked: make its job the subject and open its log.
    TaskClicked(JobId, TaskKey),
    /// A job's box header was clicked: make it the subject (D173).
    JobClicked(JobId),
}

/// The Graph tab.
pub struct FamilyGraph {
    /// The job the page opened on, which decides which boxes start expanded (D124); none for a
    /// run.
    anchor: JobId,
    /// The job the page is about now, highlighted (D173).
    subject: JobId,
    family: Option<Family>,
    error: Option<SharedString>,
    /// Boxes opened or closed by hand; the rest follow [`expanded_at_first`].
    toggled: HashMap<JobId, bool>,
    graph: Option<Entity<GraphView>>,
    /// Every member, and jobs linked to Down members, kept live.
    watches: Vec<Entity<Store<Job>>>,
    _watching: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
    _fetch: Task<()>,
    _tick: Task<()>,
}

impl EventEmitter<FamilyEvent> for FamilyGraph {}

impl FamilyGraph {
    /// The graph of every job of run `number` of `spec`, kept live.
    pub fn for_run(spec: JobSpecId, number: u64, cx: &mut Context<Self>) -> Self {
        let store = Stores::open(
            Scope::All(JobFilter {
                spec: Some(spec),
                spec_run: Some(number),
                ..JobFilter::default()
            }),
            cx,
        );
        let watching = vec![cx.observe(&store, |this, store, cx| {
            let jobs: std::collections::BTreeMap<JobId, Object<Job>> = store
                .read(cx)
                .items
                .iter()
                .map(|j| (j.id, j.clone()))
                .collect();
            if jobs.is_empty() {
                return;
            }
            this.family = Some(Family {
                root: *jobs.keys().next().expect("a job"),
                down: jobs.keys().copied().collect(),
                jobs,
                truncated: false,
            });
            this.rebuild(cx);
        })];
        Self {
            anchor: JobId(0),
            subject: JobId(0),
            family: None,
            error: None,
            toggled: HashMap::new(),
            graph: None,
            watches: vec![store],
            _watching: watching,
            _subscriptions: Vec::new(),
            _fetch: Task::ready(()),
            _tick: Self::tick(cx),
        }
    }

    pub fn new(anchor: JobId, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            anchor,
            subject: anchor,
            family: None,
            error: None,
            toggled: HashMap::new(),
            graph: None,
            watches: Vec::new(),
            _watching: Vec::new(),
            _subscriptions: Vec::new(),
            _fetch: Task::ready(()),
            _tick: Self::tick(cx),
        };
        view.fetch(cx);
        view
    }

    /// The family, once loaded.
    pub fn family(&self) -> Option<&Family> {
        self.family.as_ref()
    }

    /// The graph widget, once the family has loaded.
    pub fn graph(&self) -> Option<&Entity<GraphView>> {
        self.graph.as_ref()
    }

    /// A member job, once loaded.
    pub fn job(&self, id: JobId) -> Option<&Object<Job>> {
        self.family.as_ref()?.jobs.get(&id)
    }

    /// Makes `job` the highlighted subject, expanding its box. The other boxes keep their
    /// state, since expansion follows the job the page opened on.
    pub fn set_subject(&mut self, job: JobId, cx: &mut Context<Self>) {
        self.subject = job;
        if !self.expanded(job) {
            self.toggled.insert(job, true);
        }
        if let Some(graph) = &self.graph {
            graph.update(cx, |g, cx| g.highlight(Some(box_id(job)), cx));
        }
        self.rebuild(cx);
    }

    /// Whether `job`'s box is expanded.
    pub fn expanded(&self, job: JobId) -> bool {
        self.toggled.get(&job).copied().unwrap_or_else(|| {
            self.job(job)
                .is_some_and(|j| expanded_at_first(j, self.anchor))
        })
    }

    /// Redraws every second while some job is unfinished, so durations count up between
    /// updates.
    fn tick(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    let running = this
                        .family
                        .as_ref()
                        .is_some_and(|f| f.jobs.values().any(|j| !j.spec.state.is_terminal()));
                    if running {
                        this.rebuild(cx);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
    }

    /// Fetches the family; the watches keep it live from then on.
    fn fetch(&mut self, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        let anchor = self.anchor;
        self.error = None;
        self._fetch = cx.spawn(async move |this, cx| {
            let result = client.jobs().family(anchor).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(f) => {
                        this.family = Some(Family::from(f));
                        this.watch(cx);
                        this.rebuild(cx);
                    }
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            this.error = Some(e.to_string().into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    /// Opens the two watches for the current membership.
    fn watch(&mut self, cx: &mut Context<Self>) {
        let Some(family) = &self.family else {
            return;
        };
        let watches = vec![
            Stores::open(Scope::All(family.members_filter()), cx),
            Stores::open(Scope::All(family.linked_filter()), cx),
        ];
        self._watching = watches
            .iter()
            .map(|store| cx.observe(store, |this, store, cx| this.merge(&store, cx)))
            .collect();
        self.watches = watches;
    }

    fn merge(&mut self, store: &Entity<Store<Job>>, cx: &mut Context<Self>) {
        let Some(family) = &mut self.family else {
            return;
        };
        let joined = family.merge(store.read(cx).items.iter().cloned());
        if joined {
            self.watch(cx);
        }
        self.rebuild(cx);
    }

    /// Flips `job`'s box.
    pub fn toggle(&mut self, job: JobId, cx: &mut Context<Self>) {
        let expanded = self.expanded(job);
        self.toggled.insert(job, !expanded);
        self.rebuild(cx);
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let Some(family) = &self.family else {
            return;
        };
        let model = family_model(family, self.anchor, &self.toggled, session(cx).now());
        match &self.graph {
            Some(graph) => graph.update(cx, |g, cx| g.set_model(model, cx)),
            None => {
                let subject = box_id(self.subject);
                let graph = cx.new(|cx| {
                    let mut view = GraphView::new(model, cx);
                    view.highlight(Some(subject), cx);
                    view
                });
                let subscription = cx.subscribe(&graph, Self::on_graph);
                self._subscriptions.push(subscription);
                self.graph = Some(graph);
            }
        }
        cx.notify();
    }

    fn on_graph(&mut self, _: Entity<GraphView>, event: &GraphEvent, cx: &mut Context<Self>) {
        match *event {
            GraphEvent::NodeClicked(id) => {
                if let Node::Task(job, index) = Node::from(id)
                    && let Some(task) = self.job(job).and_then(|j| j.spec.tasks.get(index))
                {
                    cx.emit(FamilyEvent::TaskClicked(job, task.id.clone()));
                }
            }
            GraphEvent::GroupClicked(id) => {
                if let Node::Box(job) = Node::from(id)
                    && job != self.subject
                {
                    cx.emit(FamilyEvent::JobClicked(job));
                }
            }
            GraphEvent::GroupToggled(id) => {
                if let Node::Box(job) = Node::from(id) {
                    self.toggle(job, cx);
                }
            }
            GraphEvent::GroupMenu(id, at) => {
                if let Node::Box(job) = Node::from(id)
                    && let Some(job) = self.job(job)
                {
                    let target = crate::views::menus::Target::job(job);
                    crate::views::menus::open(target, at, cx);
                }
            }
            GraphEvent::NodeHovered(_) => {}
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let note = match &self.family {
            Some(f) if f.truncated => format!("{} jobs · truncated at {MAX_FAMILY}", f.jobs.len()),
            Some(f) if f.jobs.len() == 1 => "1 job".to_string(),
            Some(f) => format!("{} jobs", f.jobs.len()),
            None => String::new(),
        };
        let graph = self.graph.clone();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(16.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(div().text_color(muted(cx)).child(note))
            .child(div().flex_1())
            .child(button("family-fit", "Fit", cx).on_click(move |_, _, cx| {
                if let Some(graph) = &graph {
                    graph.update(cx, |g, cx| g.fit(cx));
                }
            }))
    }
}

impl Render for FamilyGraph {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match (&self.error, &self.graph) {
            (Some(error), _) => error_message(error.clone(), cx).into_any_element(),
            (None, Some(graph)) => graph.clone().into_any_element(),
            (None, None) => message("Loading…", cx).into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.toolbar(cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_name_boxes_and_tasks_without_colliding() {
        for job in [JobId(1), JobId(1023), JobId(1 << 40)] {
            assert_eq!(Node::from(box_id(job)), Node::Box(job));
            for index in [0, 1, 499] {
                assert_eq!(Node::from(task_id(job, index)), Node::Task(job, index));
                assert_ne!(task_id(job, index), box_id(job));
            }
        }
        assert_ne!(box_id(JobId(1)), task_id(JobId(2), 0));
    }
}
