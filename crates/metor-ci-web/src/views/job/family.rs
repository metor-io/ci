//! The Graph tab: the job's whole family, each job a collapsible box with its
//! task graph inside. Job boxes are linked solid for `depends_on` and dashed from parent to
//! child. The box of a gate that waits for someone holds the stages they plan (D301).

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::{
    App, Context, Entity, EventEmitter, IntoElement, KeyDownEvent, Pixels, Point, Render,
    SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_ci_types::api::{JobFilter, MAX_FAMILY, MAX_FILTER_IDS};
use metor_ci_types::spec::SpecRunRef;
use metor_ci_types::{Job, JobId, JobStateKind, Object, TaskKey, TaskStateKind};
use metor_gpui::graph::{
    EdgeStyle, GraphEdge, GraphEvent, GraphGroup, GraphItem, GraphModel, GraphView,
};
use metor_gpui::theme;

use crate::session::{Session, session};
use crate::store::family::{Family, Link};
use crate::store::{Scope, Store, Stores};
use crate::views::common::{button, error_message, format_duration, job_duration, message, muted};
use crate::views::form::StageBuilder;
use crate::views::job::gate::{GateAction, OpenGate, Side};
use crate::views::job::graph::task_graph;
use crate::views::run_form::RunForm;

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

/// Whether `job`'s box starts expanded: the job the page opened on, and every job that is
/// unfinished or failed.
fn expanded_at_first(job: &Object<Job>, anchor: Option<JobId>) -> bool {
    Some(job.id) == anchor
        || !job.spec.state.is_terminal()
        || job.spec.state.kind() == JobStateKind::Failed
}

/// What a gate's box says in place of a task count.
fn gate_badge(job: &Job) -> Option<&'static str> {
    let gate = job.gate.as_ref()?;
    Some(match (&gate.submission, job.state.kind()) {
        (Some(_), _) if gate.inputs.is_empty() => "approved",
        (Some(_), _) => "submitted",
        (None, JobStateKind::AwaitingInput) if gate.optional => "optional",
        (None, JobStateKind::AwaitingInput) => "awaiting input",
        (None, _) => "gate",
    })
}

/// The family as a graph: a box per job holding its tasks, and the links between jobs.
pub fn family_model(
    family: &Family,
    anchor: Option<JobId>,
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
                state: Some(crate::tone::job_tone(&job.spec)),
                badge: Some(match gate_badge(&job.spec) {
                    Some(badge) => badge.into(),
                    None => format!("{done}/{}", job.spec.tasks.len()).into(),
                }),
                detail: job_duration(&job.spec, now).map(|d| format_duration(d).into()),
                // A gate has no tasks to show. An open one gets its stages after.
                collapsed: !expanded || job.spec.gate.is_some(),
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
    /// A planned stage was selected, whose settings take the place of an open log.
    StageSelected,
}

/// Which jobs a [`FamilyGraph`] holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Members {
    /// A job's family. The job's box starts expanded (D124).
    Job(JobId),
    /// Every job of a spec run (D192).
    Run(SpecRunRef),
}

/// The Graph tab, and the jobs the job list and header read.
pub struct FamilyGraph {
    /// What the graph holds, once its page knows.
    members: Option<Members>,
    /// The job the page is about now, highlighted (D173); none while the run is.
    subject: Option<JobId>,
    family: Option<Family>,
    error: Option<SharedString>,
    /// Boxes opened or closed by hand; the rest follow [`expanded_at_first`].
    toggled: HashMap<JobId, bool>,
    graph: Option<Entity<GraphView>>,
    /// The gates that wait for someone, each with the form being filled in.
    gates: BTreeMap<JobId, OpenGate>,
    /// The gate whose side panel is open.
    side_gate: Option<JobId>,
    /// The stages edited last, which undo and redo go to.
    edited: Option<Entity<StageBuilder>>,
    /// A job to bring into view if it is an open gate, once it has loaded.
    focus_next: Option<JobId>,
    /// Every member, and jobs linked to Down members, kept live.
    watches: Vec<Entity<Store<Job>>>,
    _watching: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
    _fetch: Task<()>,
    _tick: Task<()>,
}

impl EventEmitter<FamilyEvent> for FamilyGraph {}

impl FamilyGraph {
    /// An empty graph, until [`load`](Self::load) says what it holds.
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            members: None,
            subject: None,
            family: None,
            error: None,
            toggled: HashMap::new(),
            graph: None,
            gates: BTreeMap::new(),
            side_gate: None,
            edited: None,
            focus_next: None,
            watches: Vec::new(),
            _watching: Vec::new(),
            _subscriptions: Vec::new(),
            _fetch: Task::ready(()),
            _tick: Self::tick(cx),
        }
    }

    /// What the graph holds, once loading has started.
    pub fn members(&self) -> Option<Members> {
        self.members
    }

    /// Loads `members` and keeps them live.
    pub fn load(&mut self, members: Members, cx: &mut Context<Self>) {
        if self.members == Some(members) {
            return;
        }
        self.members = Some(members);
        self.family = None;
        self.graph = None;
        self._subscriptions.clear();
        match members {
            Members::Job(_) => self.fetch(cx),
            Members::Run(run) => self.watch_run(run, cx),
        }
    }

    /// Watches every job of `run`, which children join since they inherit their parent's run.
    fn watch_run(&mut self, run: SpecRunRef, cx: &mut Context<Self>) {
        let store = Stores::open(
            Scope::All(JobFilter {
                spec: Some(run.spec),
                spec_run: Some(run.number),
                ..JobFilter::default()
            }),
            cx,
        );
        self._watching = vec![cx.observe(&store, move |this, _, cx| this.sync_run(run, cx))];
        self.watches = vec![store];
    }

    /// Rebuilds the run's graph from its jobs and the optional gates on them, which are outside
    /// the run (D288), with the jobs those made.
    fn sync_run(&mut self, run: SpecRunRef, cx: &mut Context<Self>) {
        let mut jobs: BTreeMap<JobId, Object<Job>> = self.watches[0]
            .read(cx)
            .items
            .iter()
            .map(|j| (j.id, j.clone()))
            .collect();
        let Some(&root) = jobs.keys().next() else {
            return;
        };
        // Kept from before, so a watch that was just reopened doesn't blank them.
        if let Some(old) = &self.family {
            let outside = old.jobs.values().filter(|j| !old.in_run(&j.spec));
            jobs.extend(outside.map(|j| (j.id, j.clone())));
        }
        if let Some(linked) = self.watches.get(1) {
            let mut linked: Vec<Object<Job>> = linked.read(cx).items.iter().cloned().collect();
            // Oldest first, so a gate comes before its jobs.
            linked.sort_by_key(|j| j.id);
            for job in linked.into_iter().filter(|j| j.spec.spec_run.is_none()) {
                let of_gate = job.spec.parent.is_some_and(|p| jobs.contains_key(&p));
                let newer = jobs.get(&job.id).is_none_or(|j| j.version < job.version);
                if (job.spec.is_optional_gate() || of_gate) && newer {
                    jobs.insert(job.id, job);
                }
            }
        }
        let family = Family {
            root,
            down: jobs.keys().copied().collect(),
            jobs,
            truncated: false,
            run: Some(run),
        };
        let filter = JobFilter {
            linked_to: Some(family.down.iter().copied().take(MAX_FILTER_IDS).collect()),
            ..JobFilter::default()
        };
        self.family = Some(family);
        let current = self
            .watches
            .get(1)
            .is_some_and(|s| matches!(s.read(cx).scope(), Scope::All(f) if *f == filter));
        if !current {
            let store = Stores::open(Scope::All(filter), cx);
            self._watching.truncate(1);
            self._watching
                .push(cx.observe(&store, move |this, _, cx| this.sync_run(run, cx)));
            self.watches.truncate(1);
            self.watches.push(store);
        }
        self.rebuild(cx);
    }

    /// The job the page opened on, whose box starts expanded.
    fn anchor(&self) -> Option<JobId> {
        match self.members? {
            Members::Job(id) => Some(id),
            Members::Run(_) => None,
        }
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

    /// Makes `job` the highlighted subject, expanding its box, or highlights none while the
    /// run is the subject. The other boxes keep their state, since expansion follows the job
    /// the page opened on.
    pub fn set_subject(&mut self, job: Option<JobId>, cx: &mut Context<Self>) {
        if job != self.subject {
            self.side_gate = job;
            self.focus_next = job;
        }
        self.subject = job;
        if let Some(job) = job
            && !self.expanded(job)
        {
            self.toggled.insert(job, true);
        }
        if let Some(graph) = &self.graph {
            graph.update(cx, |g, cx| g.highlight(job.map(box_id), cx));
        }
        self.rebuild(cx);
    }

    /// Whether `job`'s box is expanded.
    pub fn expanded(&self, job: JobId) -> bool {
        self.toggled.get(&job).copied().unwrap_or_else(|| {
            self.job(job)
                .is_some_and(|j| expanded_at_first(j, self.anchor()))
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
        let Some(anchor) = self.anchor() else {
            return;
        };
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
        let mut model = family_model(family, self.anchor(), &self.toggled, session(cx).now());
        let open: Vec<Object<Job>> = family.open_gates().into_iter().cloned().collect();
        self.sync_gates(&open, cx);
        for group in &mut model.groups {
            if let Node::Box(job) = Node::from(group.id)
                && let Some(gate) = self.gates.get(&job)
            {
                group.collapsed = !self.expanded(job);
                gate.fill(group, |n| task_id(job, n), cx);
            }
        }
        match self.graph.clone() {
            Some(graph) => {
                graph.update(cx, |g, cx| {
                    // Stages are numbered by their place in the plan, so a selected connection
                    // may be another one once there are more or fewer.
                    let nodes = |m: &GraphModel| m.groups.iter().map(|g| g.nodes.len()).sum();
                    let (old, new): (usize, usize) = (nodes(g.model()), nodes(&model));
                    if old != new && matches!(g.selection(), Some(GraphItem::Edge { .. })) {
                        g.select_item(None, cx);
                    }
                    if *g.model() != model {
                        g.set_model(model, cx);
                    }
                });
                self.sync_selection(&graph, cx);
            }
            None => {
                let subject = self.subject.map(box_id);
                let graph = cx.new(|cx| {
                    let mut view = GraphView::new(model, cx);
                    view.highlight(subject, cx);
                    view
                });
                let subscription = cx.subscribe(&graph, Self::on_graph);
                self._subscriptions.push(subscription);
                self.graph = Some(graph);
            }
        }
        if let (Some(id), Some(graph)) = (self.focus_next, &self.graph)
            && self.job(id).is_some()
        {
            if self.gates.contains_key(&id) {
                graph.update(cx, |g, cx| g.focus_on(box_id(id), cx));
            }
            self.focus_next = None;
        }
        cx.notify();
    }

    /// Opens a form for each gate of `open` that has none, and drops those of the others.
    fn sync_gates(&mut self, open: &[Object<Job>], cx: &mut Context<Self>) {
        self.gates.retain(|id, _| open.iter().any(|j| j.id == *id));
        for job in open {
            if let (Entry::Vacant(entry), Some(gate)) = (self.gates.entry(job.id), &job.spec.gate) {
                let form = cx.new(|cx| RunForm::for_gate(job, gate, cx));
                let subscription = cx.observe(&form, |this, _, cx| this.rebuild(cx));
                entry.insert(OpenGate {
                    form,
                    _subscription: subscription,
                });
            }
        }
    }

    /// Selects in the graph the stage that its plan has selected.
    fn sync_selection(&self, graph: &Entity<GraphView>, cx: &mut Context<Self>) {
        let selected = self.gates.iter().find_map(|(job, gate)| {
            let mut first = 0;
            for stages in gate.stages(cx) {
                let stages = stages.read(cx);
                if let Some(GraphItem::Node(node)) = stages.selected_item() {
                    return Some(GraphItem::Node(task_id(*job, first + node as usize)));
                }
                first += stages.plan().stages.len();
            }
            None
        });
        let shown = graph.read(cx).selection();
        let was_stage =
            matches!(shown, Some(GraphItem::Node(id)) if self.stage_at(id, cx).is_some());
        if selected != shown && (selected.is_some() || was_stage) {
            graph.update(cx, |g, cx| g.select_item(selected, cx));
        }
    }

    /// Open gate `id`.
    pub fn gate(&self, id: JobId) -> Option<&OpenGate> {
        self.gates.get(&id)
    }

    /// The stage lists of every open gate.
    pub fn all_stages(&self, cx: &App) -> Vec<Entity<StageBuilder>> {
        self.gates.values().flat_map(|g| g.stages(cx)).collect()
    }

    /// The list that the stage drawn as node `id` is in, and its place there.
    fn stage_at(&self, id: u64, cx: &App) -> Option<(Entity<StageBuilder>, u64)> {
        let Node::Task(job, mut index) = Node::from(id) else {
            return None;
        };
        for stages in self.gates.get(&job)?.stages(cx) {
            let count = stages.read(cx).plan().stages.len();
            if index < count {
                return Some((stages, index as u64));
            }
            index -= count;
        }
        None
    }

    /// The list that a stage or connection is in, and the item as that list knows it.
    fn item_at(&self, item: GraphItem, cx: &App) -> Option<(Entity<StageBuilder>, GraphItem)> {
        match item {
            GraphItem::Node(id) => {
                let (stages, node) = self.stage_at(id, cx)?;
                Some((stages, GraphItem::Node(node)))
            }
            GraphItem::Edge { from, to } => {
                let (stages, from) = self.stage_at(from, cx)?;
                let (other, to) = self.stage_at(to, cx)?;
                (stages == other).then_some((stages, GraphItem::Edge { from, to }))
            }
        }
    }

    /// Passes an edit of a gate's stages to their list.
    fn edit_stages(&mut self, item: GraphItem, event: &GraphEvent, cx: &mut Context<Self>) {
        let Some((stages, item)) = self.item_at(item, cx) else {
            return;
        };
        let event = match (*event, item) {
            (GraphEvent::Connect { .. }, GraphItem::Edge { from, to }) => {
                GraphEvent::Connect { from, to }
            }
            (GraphEvent::ItemMenu(_, at), item) => GraphEvent::ItemMenu(item, at),
            (GraphEvent::Delete(_), item) => GraphEvent::Delete(item),
            _ => return,
        };
        self.edited = Some(stages.clone());
        stages.update(cx, |s, cx| s.apply(&event, cx));
    }

    /// Selects `item` in the list it belongs to, and nothing in the others.
    fn select(&mut self, item: Option<GraphItem>, cx: &mut Context<Self>) {
        let target = item.and_then(|i| self.item_at(i, cx));
        for stages in self.all_stages(cx) {
            let item = target
                .as_ref()
                .filter(|(list, _)| *list == stages)
                .map(|(_, item)| *item);
            if item.is_some() || stages.read(cx).edit().selected().is_some() {
                stages.update(cx, |s, cx| s.select(item, cx));
            }
        }
        // A click on its own box opens it again.
        self.side_gate = None;
        if let Some((stages, GraphItem::Node(_))) = target {
            self.edited = Some(stages);
            cx.emit(FamilyEvent::StageSelected);
        }
        cx.notify();
    }

    /// Does what a button of open gate `id` says, pressed at `at`.
    pub(super) fn gate_action(
        &mut self,
        id: JobId,
        action: GateAction,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(gate) = self.gates.get(&id) else {
            return;
        };
        let stages = |n: usize| gate.stages(cx).get(n).cloned();
        match action {
            GateAction::Submit if gate.has_panel(cx) => {
                // What there is to fill in or read comes first.
                self.select(None, cx);
                self.side_gate = Some(id);
                cx.notify();
            }
            GateAction::Submit => {
                let form = gate.form.clone();
                self.side_gate = None;
                form.update(cx, |f, cx| f.run(cx));
            }
            GateAction::Add(n) => {
                let Some(stages) = stages(n) else { return };
                stages.update(cx, |s, cx| s.open_add(at, cx));
                self.edited = Some(stages);
            }
            GateAction::Presets(n) => {
                let Some(stages) = stages(n) else { return };
                stages.update(cx, |s, cx| s.open_presets(at, cx));
                self.edited = Some(stages);
            }
        }
    }

    /// What the side panel shows, if anything.
    pub fn side(&self, cx: &App) -> Option<Side> {
        let selected = self
            .all_stages(cx)
            .into_iter()
            .find(|s| s.read(cx).edit().selected().is_some());
        selected.map(Side::Stage).or_else(|| {
            let id = self.side_gate?;
            let shows = match (self.gates.get(&id), self.job(id)) {
                (Some(gate), _) => gate.has_panel(cx),
                (None, Some(job)) => {
                    let gate = job.spec.gate.as_ref();
                    gate.is_some_and(|g| g.submission.is_some())
                }
                (None, None) => false,
            };
            shows.then_some(Side::Gate(id))
        })
    }

    /// Closes the side panel. Returns whether it was open.
    pub fn close_side(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.side(cx).is_some();
        if open {
            self.select(None, cx);
        }
        open
    }

    /// Handles a key pressed beside the stages. Returns whether it did something.
    pub(super) fn stages_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let lists = self.all_stages(cx);
        let edited = self.edited.clone().filter(|s| lists.contains(s));
        let Some(stages) = edited.or_else(|| lists.into_iter().next()) else {
            return false;
        };
        stages.update(cx, |s, cx| s.key(event, cx))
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
                if let Node::Box(job) = Node::from(id) {
                    if Some(job) != self.subject {
                        cx.emit(FamilyEvent::JobClicked(job));
                    } else {
                        self.side_gate = Some(job);
                        cx.notify();
                    }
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
            GraphEvent::GroupAction { group, action, at } => {
                if let Node::Box(job) = Node::from(group) {
                    self.gate_action(job, action.into(), at, cx);
                }
            }
            GraphEvent::Selected(item) => self.select(item, cx),
            GraphEvent::Connect { from, to } => {
                self.edit_stages(GraphItem::Edge { from, to }, event, cx);
            }
            GraphEvent::ItemMenu(item, _) | GraphEvent::Delete(item) => {
                self.edit_stages(item, event, cx);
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
