//! The job and run page: a header, the job list on the left, then the subject's tabs.
//!
//! The page holds a job's family, or every job of its spec run, and shows one subject at a time
//! (D173, D192): a job, with Graph (the default), Tasks and Timeline tabs, or the run itself,
//! with Graph and Jobs. Picking another member in the graph or the job list, or the run's row,
//! changes the subject without rebuilding the page, so the graph keeps its pan, zoom and
//! collapsed boxes.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, Entity, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_ci_client::ProjectApi;
use metor_ci_types::api::{Ref, RunnerFilter};
use metor_ci_types::spec::{JobSpec, SpecRun};
use metor_ci_types::{
    Artifact, ArtifactId, Job, JobId, JobSpecId, Object, Runner, TaskKey, TaskStateKind,
};
use metor_gpui::gantt::{Gantt, GanttEvent};
use metor_gpui::motion::SECTION_SLIDE;
use metor_gpui::{Fade, List, Modal, Reveal, SIDE_RAIL_WIDTH, StateTone, Table, theme};

use crate::actions;
use crate::app::{History, navigate, navigate_with};
use crate::route::{JobRoute, JobTab, Route};
use crate::session::{Session, session};
use crate::settings::{JOB_LIST_WIDTH, Settings, settings};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{error_message, message, selector};
use crate::views::input::{Input, InputEvent};
use crate::views::items::Items;
use crate::views::job::family::{FamilyEvent, FamilyGraph, Members};
use crate::views::job::gate::Side;
use crate::views::job::graph::gantt_model;
use crate::views::job::job_list::ListLayout;
use crate::views::job::log_view::{LogEvent, LogView};
use crate::views::job::outputs::Cases;
use crate::views::job::tests_tab::CaseRows;
use crate::views::side_panel::SidePanel;

/// The narrowest the tab content gets beside the job list before the list stacks under the
/// header instead.
const MIN_CONTENT_WIDTH: f32 = 560.0;

/// The side panel's width range in pixels.
const PANEL_WIDTH: std::ops::RangeInclusive<f32> = 280.0..=1000.0;

/// The tab switch's choices for a job.
const TABS: [(&str, JobTab); 5] = [
    ("Graph", JobTab::Graph),
    ("Tasks", JobTab::Tasks),
    ("Timeline", JobTab::Timeline),
    ("Artifacts", JobTab::Artifacts),
    ("Tests", JobTab::Tests),
];

/// The tab switch's choices for a gate, which has no tasks to show.
const GATE_TABS: [(&str, JobTab); 3] = [
    ("Graph", JobTab::Graph),
    ("Artifacts", JobTab::Artifacts),
    ("Tests", JobTab::Tests),
];

/// The tab switch's choices for a run.
const RUN_TABS: [(&str, RunTab); 4] = [
    ("Graph", RunTab::Graph),
    ("Jobs", RunTab::Jobs),
    ("Artifacts", RunTab::Artifacts),
    ("Tests", RunTab::Tests),
];

/// What the page is about (D173, D192).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    /// One job of the family or run, with its tab and open task.
    Job(JobRoute),
    /// The spec run itself.
    Run,
}

/// The tabs shown while the run is the subject.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunTab {
    /// Every job of the run as one graph.
    Graph,
    /// The run's top-level jobs, each expanding to its tasks.
    Jobs,
    /// Every job's files and test reports.
    Artifacts,
    /// Every job's test results.
    Tests,
}

/// How the page names its run: the spec as a URL gave it, by name or id, and the number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RunKey {
    pub spec: String,
    pub number: u64,
}

/// Which edge is being dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    /// The side panel's left edge.
    Panel,
    /// The job list's right edge.
    List,
}

/// A drag of an edge: which, and where the pointer and the edge's width started.
#[derive(Clone, Copy, Debug)]
struct Drag {
    edge: Edge,
    from_x: f32,
    from_width: f32,
}

/// The job and run page.
/// A job's issued ID tokens, and when they were fetched. The list isn't evented, so an
/// active job's is fetched again on its changes and every [`ID_TOKEN_REFRESH_SECS`].
#[derive(Debug)]
pub(super) struct IdTokens {
    pub job: JobId,
    pub version: i64,
    pub fetched_at: chrono::DateTime<chrono::Utc>,
    pub items: Vec<metor_ci_types::api::IdTokenRecord>,
}

/// How often an active job's ID tokens are fetched again.
const ID_TOKEN_REFRESH_SECS: i64 = 10;

pub struct JobPage {
    pub(super) subject: Subject,
    /// The job subject, kept live.
    store: Option<Entity<Store<Job>>>,
    pub(super) runners: Entity<Store<Runner>>,
    /// Specs, to name the run a job came from.
    pub(super) specs: Entity<Store<JobSpec>>,
    /// The family or run, which the Graph tab, the job list and the header share.
    pub(super) family: Entity<FamilyGraph>,
    /// The run the page holds, when it holds one.
    pub(super) run_key: Option<RunKey>,
    /// That run, once fetched, for its header and metadata.
    pub(super) run: Option<SpecRun>,
    /// Why the run couldn't be fetched.
    run_error: Option<SharedString>,
    /// The run's tab while the run is the subject.
    run_tab: RunTab,
    /// The run's Jobs tab.
    pub(super) run_list: Entity<List<Items>>,
    /// The sum of the run's job versions when it was last fetched. Jobs merging into the run's
    /// metadata change it (plan 16 §8), so a change fetches the run again.
    run_versions: i64,
    /// The Tasks tab's expanded log.
    pub(super) log: Option<Entity<LogView>>,
    /// How far the expanded log has slid open.
    pub(super) log_reveal: Reveal,
    /// A log that was expanded and is sliding shut, with its task.
    pub(super) closing_log: Option<(TaskKey, Entity<LogView>, Reveal)>,
    /// The Graph and Timeline tabs' side panel log, and whose task it is.
    pub(super) panel: Option<Entity<LogView>>,
    panel_task: Option<(JobId, TaskKey)>,
    /// How far the side panel has slid in.
    panel_open: Fade,
    /// A side panel log sliding out after it was closed.
    closing_panel: Option<Entity<LogView>>,
    pub(super) panel_width: f32,
    dragging: Option<Drag>,
    /// Live job-list width while its edge is dragged, persisted once on mouse-up.
    resizing_list: Option<f32>,
    /// How far the job list is expanded from its rail, sliding when it is toggled.
    list_open: Fade,
    /// Whether the job list is expanded. Each page starts with it collapsed.
    list_expanded: bool,
    pub(super) gantt: Option<Entity<Gantt>>,
    /// The artifacts of every job the page holds, kept live (plan 20 §9).
    pub(super) outputs: Option<Entity<Store<Artifact>>>,
    pub(super) outputs_sub: Option<Subscription>,
    /// Whether a job subject's Artifacts and Tests tabs include its child jobs' outputs.
    pub(super) with_children: bool,
    /// Test reports' cases, fetched from the store when the Tests tab first needs them.
    pub(super) cases: HashMap<ArtifactId, Cases>,
    /// Failed cases expanded on the Tests tab, by report and index.
    pub(super) expanded_cases: HashSet<(ArtifactId, usize)>,
    /// The Tests tab's table of every case and its search field.
    pub(super) case_table: Entity<Table<CaseRows>>,
    pub(super) case_search: Entity<Input>,
    /// The held jobs' annotation cards, oldest first, each parsed once per version.
    pub(super) cards: Vec<(Object<Artifact>, metor_gpui::Markdown)>,
    /// Whether every card shows, when there are more than fit collapsed.
    pub(super) cards_expanded: bool,
    /// The panel for a planned stage or a gate, beside the graph or the list.
    pub(super) side_panel: SidePanel,
    /// What it shows, kept while it slides out.
    pub(super) side: Option<Side>,
    /// The open gates whose rows the Jobs tab has expanded, which it does once.
    pub(super) expanded_gates: HashSet<JobId>,
    /// What the case table was last filled from, so it is only refilled when that changes.
    pub(super) case_rows_key: Option<String>,
    pub(super) show_links: bool,
    pub(super) confirm_cancel: bool,
    /// Whether the job was already finished at the last update, so the first failed task opens
    /// once per finish.
    auto_opened: bool,
    /// Whether the reader just arrived on the Tasks tab, so the running task opens as soon as
    /// there is one.
    open_running: bool,
    /// The subject's issued ID tokens (plan 23).
    pub(super) id_tokens: Option<IdTokens>,
    _fetch_id_tokens: Task<()>,
    store_sub: Option<Subscription>,
    log_sub: Option<Subscription>,
    panel_sub: Option<Subscription>,
    gantt_sub: Option<Subscription>,
    _fetch_run: Task<()>,
    _subscriptions: Vec<Subscription>,
    _tick: Task<()>,
}

impl JobPage {
    /// The page with job `route.id` as its subject.
    pub fn new(route: JobRoute, cx: &mut Context<Self>) -> Self {
        let mut page = Self::empty(Subject::Job(route.clone()), cx);
        page.show_route(route, true, cx);
        page
    }

    /// The page with run `number` of `spec`, a name or id, as its subject.
    pub fn for_run(spec: String, number: u64, cx: &mut Context<Self>) -> Self {
        let mut page = Self::empty(Subject::Run, cx);
        page.run_key = Some(RunKey { spec, number });
        page.fetch_run(cx);
        page
    }

    fn empty(subject: Subject, cx: &mut Context<Self>) -> Self {
        let runners = Stores::open(Scope::All(RunnerFilter::default()), cx);
        let specs = Stores::open(
            Scope::All(metor_ci_types::api::JobSpecFilter::default()),
            cx,
        );
        let family = cx.new(FamilyGraph::new);
        let run_list = cx.new(|cx| List::new(Items::new("This run made no jobs."), cx));
        let case_table = cx.new(|_| Table::new(CaseRows::default()));
        let case_search = cx.new(|cx| Input::new("Search tests", cx));
        let subscriptions = vec![
            cx.observe(&runners, |_, _, cx| cx.notify()),
            cx.observe(&specs, |_, _, cx| cx.notify()),
            cx.observe(&family, |this, _, cx| this.family_changed(cx)),
            cx.subscribe(&case_search, |_, _, _: &InputEvent, cx| cx.notify()),
            cx.subscribe(&family, |this, _, event: &FamilyEvent, cx| {
                if *event == FamilyEvent::StageSelected {
                    if let Some(route) = this.route().filter(|r| r.task.is_some()) {
                        navigate(Route::Job(route.clone().with_open(None)), cx);
                    }
                    return;
                }
                // From the run, a job opens on its graph; from a job, on the same tab.
                let base = |id| match &this.subject {
                    Subject::Job(route) => JobRoute {
                        id,
                        ..route.clone()
                    },
                    Subject::Run => JobRoute::new(id),
                };
                let route = match event {
                    FamilyEvent::TaskClicked(job, task) => base(*job).with_open(Some(task.clone())),
                    FamilyEvent::JobClicked(job) => base(*job).with_open(None),
                    FamilyEvent::StageSelected => return,
                };
                navigate(Route::Job(route), cx);
            }),
        ];
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if let Some(job) = this.job(cx).filter(|j| !j.spec.state.is_terminal()) {
                        let job = job.clone();
                        this.fetch_id_tokens(&job, cx);
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        });
        Self {
            subject,
            store: None,
            runners,
            specs,
            family,
            run_key: None,
            run: None,
            run_error: None,
            run_tab: RunTab::Graph,
            run_list,
            run_versions: 0,
            log: None,
            log_reveal: Reveal::closed(),
            closing_log: None,
            panel: None,
            panel_task: None,
            panel_open: Fade::settled(0.0),
            closing_panel: None,
            panel_width: 520.0,
            dragging: None,
            resizing_list: None,
            list_open: Fade::settled(0.0),
            list_expanded: false,
            gantt: None,
            outputs: None,
            outputs_sub: None,
            with_children: false,
            cases: HashMap::new(),
            expanded_cases: HashSet::new(),
            case_table,
            case_search,
            case_rows_key: None,
            cards: Vec::new(),
            cards_expanded: false,
            side_panel: SidePanel::default(),
            side: None,
            expanded_gates: HashSet::new(),
            show_links: true,
            confirm_cancel: false,
            auto_opened: false,
            open_running: false,
            id_tokens: None,
            _fetch_id_tokens: Task::ready(()),
            store_sub: None,
            log_sub: None,
            panel_sub: None,
            gantt_sub: None,
            _fetch_run: Task::ready(()),
            _subscriptions: subscriptions,
            _tick: tick,
        }
    }

    /// The job subject's route, while a job is the subject.
    pub fn route(&self) -> Option<&JobRoute> {
        match &self.subject {
            Subject::Job(route) => Some(route),
            Subject::Run => None,
        }
    }

    /// The job subject's id, while a job is the subject.
    pub fn id(&self) -> Option<JobId> {
        self.route().map(|r| r.id)
    }

    /// Whether the run is the subject.
    pub fn shows_run(&self) -> bool {
        self.subject == Subject::Run
    }

    /// Whether `id` can become this page's subject without a new page: it is the subject or a
    /// loaded member of its family or run.
    pub fn holds(&self, id: JobId, cx: &App) -> bool {
        self.id() == Some(id) || self.family.read(cx).job(id).is_some()
    }

    /// Whether this page holds run `number` of `spec`, a name or id.
    pub fn holds_run(&self, spec: &str, number: u64, cx: &App) -> bool {
        if self
            .run_key
            .as_ref()
            .is_some_and(|k| k.spec == spec && k.number == number)
        {
            return true;
        }
        let Some(Members::Run(run)) = self.family.read(cx).members() else {
            return false;
        };
        run.number == number
            && (run.spec.to_string() == spec || self.spec_name(run.spec, cx) == Some(spec))
    }

    /// A spec's name, once the specs have loaded.
    pub(super) fn spec_name<'a>(&self, id: JobSpecId, cx: &'a App) -> Option<&'a str> {
        self.specs
            .read(cx)
            .items
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.name.as_str())
    }

    /// The route of the page's run, by its spec's name once known.
    pub(super) fn run_route(&self, cx: &App) -> Option<Route> {
        let key = self.run_key.as_ref()?;
        let spec = self
            .run
            .as_ref()
            .and_then(|r| self.spec_name(r.spec, cx))
            .map_or_else(|| key.spec.clone(), str::to_owned);
        Some(Route::SpecRun(spec, key.number))
    }

    /// The run's spec as the page names it: its name once known, else its id.
    pub(super) fn run_label(&self, cx: &App) -> Option<String> {
        let key = self.run_key.as_ref()?;
        let name = self
            .run
            .as_ref()
            .and_then(|r| self.spec_name(r.spec, cx))
            .unwrap_or(&key.spec);
        Some(format!("{name} #{}", key.number))
    }

    /// The subject, once loaded. Until its own store loads, the family's copy stands in.
    pub fn job<'a>(&self, cx: &'a App) -> Option<&'a Object<Job>> {
        let id = self.id()?;
        self.store
            .as_ref()
            .and_then(|s| s.read(cx).object())
            .or_else(|| self.family.read(cx).job(id))
    }

    /// The run, once loaded.
    pub fn run(&self) -> Option<&SpecRun> {
        self.run.as_ref()
    }

    /// The run's Jobs tab.
    pub fn run_list(&self) -> &Entity<List<Items>> {
        &self.run_list
    }

    pub fn log(&self) -> Option<&Entity<LogView>> {
        self.log.as_ref()
    }

    /// The Tests tab's table of every case.
    pub fn case_table(&self) -> &Entity<Table<CaseRows>> {
        &self.case_table
    }

    /// The family view.
    pub fn family(&self) -> &Entity<FamilyGraph> {
        &self.family
    }

    /// Whose log the side panel shows.
    pub fn panel_task(&self) -> Option<&(JobId, TaskKey)> {
        self.panel_task.as_ref()
    }

    /// Shows another job subject, tab, task or line.
    pub fn show(&mut self, route: JobRoute, cx: &mut Context<Self>) {
        self.show_route(route, false, cx);
    }

    /// Makes the run the subject.
    pub fn show_run(&mut self, cx: &mut Context<Self>) {
        if self.shows_run() {
            return;
        }
        self.subject = Subject::Run;
        self.store = None;
        self.store_sub = None;
        self.close_log(cx);
        self.close_panel();
        self.gantt = None;
        self.gantt_sub = None;
        self.confirm_cancel = false;
        self.family
            .update(cx, |family, cx| family.set_subject(None, cx));
        cx.notify();
    }

    fn show_route(&mut self, route: JobRoute, first: bool, cx: &mut Context<Self>) {
        let old = match std::mem::replace(&mut self.subject, Subject::Job(route.clone())) {
            Subject::Job(old) if !first => Some(old),
            _ => None,
        };
        let subject_changed = old.as_ref().is_none_or(|o| o.id != route.id);
        if subject_changed {
            self.set_subject(route.id, cx);
        }
        if route.task.is_some() {
            self.open_running = false;
        } else if route.tab == JobTab::Tasks
            && (subject_changed || old.as_ref().is_some_and(|o| o.tab != JobTab::Tasks))
        {
            self.open_running = true;
        }
        match (route.tab, route.task.clone()) {
            (JobTab::Tasks, Some(task)) => {
                self.close_panel();
                let same =
                    !subject_changed && old.as_ref().and_then(|o| o.task.as_ref()) == Some(&task);
                match &self.log {
                    Some(log) if same => {
                        if let Some(line) = route.line
                            && old.as_ref().and_then(|o| o.line) != route.line
                        {
                            log.update(cx, |log, cx| log.go_to_line(line.into(), cx));
                        }
                    }
                    _ => {
                        self.close_log(cx);
                        self.open_log(task, route.line, cx);
                    }
                }
            }
            (JobTab::Tasks, None) => {
                self.close_panel();
                self.close_log(cx);
            }
            (_, Some(task)) => {
                self.close_log(cx);
                self.open_panel(route.id, task, route.line, cx);
            }
            (_, None) => {
                self.close_log(cx);
                self.close_panel();
            }
        }
        if route.tab != JobTab::Timeline {
            self.gantt = None;
            self.gantt_sub = None;
        }
        self.leave_tasks(cx);
        self.ensure_tab(cx);
        self.auto_open(cx);
        cx.notify();
    }

    /// Makes `id` the subject: its own live store, the graph's highlight, and fresh tab
    /// widgets.
    fn set_subject(&mut self, id: JobId, cx: &mut Context<Self>) {
        let store = Stores::open(Scope::One(id), cx);
        self.store_sub = Some(cx.observe(&store, |this, _, cx| this.job_changed(cx)));
        self.store = Some(store);
        self.family
            .update(cx, |family, cx| family.set_subject(Some(id), cx));
        self.gantt = None;
        self.gantt_sub = None;
        self.confirm_cancel = false;
        self.auto_opened = false;
        self.sync_outputs(cx);
        self.job_changed(cx);
    }

    /// Whether `task` of job `id`, this one or a family member, is still running or waiting,
    /// so its log should follow the tail.
    fn is_live(&self, id: JobId, task: &TaskKey, cx: &App) -> bool {
        let job = if self.id() == Some(id) {
            self.job(cx)
        } else {
            self.family.read(cx).job(id)
        };
        job.is_none_or(|job| {
            !job.spec.state.is_terminal()
                && job
                    .spec
                    .task(task.as_str())
                    .is_none_or(|t| !t.state.is_terminal())
        })
    }

    /// Puts the line clicked in `log` into the URL, and closes the log when it asks.
    fn follow_lines(&self, log: &Entity<LogView>, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe(log, |this, _, event: &LogEvent, cx| match event {
            LogEvent::LineSelected(n) => {
                if let Some(route) = this.route() {
                    let route = JobRoute {
                        line: u32::try_from(*n).ok(),
                        ..route.clone()
                    };
                    navigate_with(Route::Job(route), History::Replace, cx);
                }
            }
            LogEvent::Closed => {
                if let Some(route) = this.route() {
                    navigate(Route::Job(route.clone().with_open(None)), cx);
                }
            }
        })
    }

    fn open_log(&mut self, task: TaskKey, line: Option<u32>, cx: &mut Context<Self>) {
        if self
            .closing_log
            .as_ref()
            .is_some_and(|(closing, ..)| *closing == task)
        {
            self.closing_log = None;
        }
        let Some(id) = self.id() else {
            return;
        };
        let live = self.is_live(id, &task, cx);
        let log = cx.new(|cx| LogView::new(id, task, line.map(u64::from), live, cx));
        self.log_sub = Some(self.follow_lines(&log, cx));
        self.log = Some(log);
        self.log_reveal = Reveal::opening();
    }

    /// Starts the expanded log sliding shut.
    fn close_log(&mut self, cx: &App) {
        self.log_sub = None;
        let Some(log) = self.log.take() else {
            return;
        };
        let mut reveal = std::mem::replace(&mut self.log_reveal, Reveal::closed());
        reveal.set_open(false);
        self.closing_log = Some((log.read(cx).task(cx), log, reveal));
    }

    /// Starts the side panel sliding out. Returns whether one was open.
    fn close_panel(&mut self) -> bool {
        self.panel_sub = None;
        let Some(panel) = self.panel.take() else {
            return false;
        };
        self.panel_task = None;
        self.closing_panel = Some(panel);
        self.panel_open.exit(SECTION_SLIDE);
        true
    }

    /// Opens the log of `task` of job `id` in the side panel, or moves the open one to `line`.
    fn open_panel(&mut self, id: JobId, task: TaskKey, line: Option<u32>, cx: &mut Context<Self>) {
        let which = (id, task);
        if let Some(panel) = &self.panel
            && self.panel_task.as_ref() == Some(&which)
        {
            if let Some(line) = line {
                panel.update(cx, |log, cx| log.go_to_line(line.into(), cx));
            }
            return;
        }
        let (id, task) = which;
        let live = self.is_live(id, &task, cx);
        self.panel_task = Some((id, task.clone()));
        let panel = cx.new(|cx| LogView::new(id, task, line.map(u64::from), live, cx).closable());
        self.panel_sub = Some(self.follow_lines(&panel, cx));
        self.panel = Some(panel);
        self.closing_panel = None;
        self.panel_open.enter(SECTION_SLIDE);
    }

    /// Creates the Timeline tab's chart once the subject has loaded.
    fn ensure_tab(&mut self, cx: &mut Context<Self>) {
        if self.route().is_none_or(|r| r.tab != JobTab::Timeline) || self.gantt.is_some() {
            return;
        }
        let Some(job) = self.job(cx).map(|j| j.spec.clone()) else {
            return;
        };
        let utc = settings(cx).utc;
        let gantt = cx.new(|cx| {
            let mut gantt = Gantt::new(gantt_model(&job, self.show_links), cx);
            // Offsets from the job's start, its wall-clock start once in the corner (D222).
            gantt.set_elapsed(true, cx);
            gantt.set_timezone(if utc { "UTC" } else { "local" }, cx);
            gantt
        });
        self.gantt_sub = Some(cx.subscribe(&gantt, |this, _, event: &GanttEvent, cx| {
            let GanttEvent::BarClicked(ix) = event;
            let key = this
                .job(cx)
                .and_then(|j| j.spec.tasks.get(*ix as usize))
                .map(|t| t.id.clone());
            if let (Some(key), Some(route)) = (key, this.route()) {
                navigate(Route::Job(route.clone().with_open(Some(key))), cx);
            }
        }));
        self.gantt = Some(gantt);
    }

    /// Updates the tab widgets after the job changed, decides what the page holds once the
    /// first job loads, and opens the task worth reading.
    fn job_changed(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.job(cx).cloned() else {
            cx.notify();
            return;
        };
        follow_project(job.project, cx);
        self.fetch_id_tokens(&job, cx);
        self.hold(&job, cx);
        self.leave_tasks(cx);
        self.ensure_tab(cx);
        let spec = &job.spec;
        if let Some(gantt) = &self.gantt {
            let show = self.show_links;
            gantt.update(cx, |g, cx| g.set_model(gantt_model(spec, show), cx));
        }
        if !self.auto_opened && spec.state.is_terminal() {
            self.auto_opened = true;
            let failed = spec
                .tasks
                .iter()
                .find(|t| t.state.kind() == TaskStateKind::Failed && !t.allow_failure)
                .or_else(|| {
                    spec.tasks
                        .iter()
                        .find(|t| t.state.kind() == TaskStateKind::Failed)
                });
            if let Some(task) = failed {
                self.open_task(task.id.clone(), cx);
            }
        } else if !spec.state.is_terminal() {
            // A job seen running auto-opens its failure when it finishes.
            self.auto_opened = false;
        }
        self.auto_open(cx);
        cx.notify();
    }

    /// Opens the running task on the Tasks tab, once a reader who just arrived has one to
    /// read.
    fn auto_open(&mut self, cx: &mut Context<Self>) {
        if !self.open_running {
            return;
        }
        let Some(job) = self.job(cx) else {
            return;
        };
        let running = crate::views::job::graph::task_order(&job.spec)
            .into_iter()
            .map(|ix| &job.spec.tasks[ix])
            .find(|t| t.state.kind() == TaskStateKind::Running)
            .map(|t| t.id.clone());
        if let Some(task) = running {
            self.open_running = false;
            self.open_task(task, cx);
        } else if job.spec.state.is_terminal() {
            self.open_running = false;
        }
    }

    /// Opens `task` on the Tasks tab, in place of the current history entry, unless another
    /// is open or the tab isn't showing.
    fn open_task(&mut self, task: TaskKey, cx: &mut Context<Self>) {
        let Some(route) = self.route() else {
            return;
        };
        if route.tab != JobTab::Tasks || route.task.is_some() {
            return;
        }
        let route = route.clone().with_task(Some(task));
        navigate_with(Route::Job(route), History::Replace, cx);
    }

    /// Decides what the graph holds once the first job loads: its run's jobs when it came
    /// from a run (D192), else its family.
    fn hold(&mut self, job: &Object<Job>, cx: &mut Context<Self>) {
        if self.family.read(cx).members().is_some() {
            return;
        }
        let members = match job.spec.spec_run {
            Some(run) => {
                self.run_key = Some(RunKey {
                    spec: run.spec.to_string(),
                    number: run.number,
                });
                self.fetch_run(cx);
                Members::Run(run)
            }
            None => Members::Job(job.id),
        };
        self.family
            .update(cx, |family, cx| family.load(members, cx));
    }

    /// Follows the family: fetches the run again when its jobs changed, and refreshes the
    /// run's Jobs tab.
    fn family_changed(&mut self, cx: &mut Context<Self>) {
        self.sync_outputs(cx);
        let Some(family) = self.family.read(cx).family() else {
            cx.notify();
            return;
        };
        if family.run.is_some() {
            let version: i64 = family.jobs.values().map(|j| j.version).sum();
            if std::mem::replace(&mut self.run_versions, version) != version {
                if self.run.is_some() {
                    self.fetch_run(cx);
                }
                self.sync_run_list(cx);
            } else if self
                .top_level(cx)
                .iter()
                .any(|j| self.family.read(cx).gate(j.id).is_some())
            {
                // A gate's row follows its plan.
                self.sync_run_list(cx);
            }
        }
        cx.notify();
    }

    /// The API of the project the page's jobs belong to.
    fn api(&self, cx: &App) -> Option<ProjectApi> {
        let project = self
            .job(cx)
            .or_else(|| self.family.read(cx).family()?.jobs.values().next())
            .and_then(|j| j.project);
        match project.and_then(|p| crate::project::Projects::name(p, cx)) {
            Some(name) => Some(session(cx).client()?.project(&name)),
            None => crate::project::here(cx).api(cx),
        }
    }

    /// Fetches the page's run, for its header and the metadata it passes down (D180), then
    /// holds its jobs if nothing else is held yet.
    /// Fetches the subject's ID tokens when the subject changed, or, while it is active, when its
    /// version changed or the last fetch is [`ID_TOKEN_REFRESH_SECS`] old. Tokens are only issued
    /// to active jobs, so one fetch after a job finishes is the last.
    fn fetch_id_tokens(&mut self, job: &Object<Job>, cx: &mut Context<Self>) {
        let now = chrono::Utc::now();
        let stale = match &self.id_tokens {
            Some(t) if t.job != job.id => {
                self.id_tokens = None;
                true
            }
            Some(t) if job.spec.state.is_terminal() => t.version != job.version,
            Some(t) => {
                t.version != job.version
                    || now - t.fetched_at >= chrono::TimeDelta::seconds(ID_TOKEN_REFRESH_SECS)
            }
            None => true,
        };
        let Some(api) = self.api(cx).filter(|_| stale) else {
            return;
        };
        let (id, version) = (job.id, job.version);
        // Marks the fetch as started, so the tick and job changes don't pile up requests.
        let items = self.id_tokens.take().map(|t| t.items).unwrap_or_default();
        self.id_tokens = Some(IdTokens {
            job: id,
            version,
            fetched_at: now,
            items,
        });
        self._fetch_id_tokens = cx.spawn(async move |this, cx| {
            // An older server has no list; the block just stays hidden.
            let Ok(list) = api.jobs().id_tokens(id).await else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(t) = this.id_tokens.as_mut().filter(|t| t.job == id) {
                    t.items = list.items;
                    cx.notify();
                }
            })
            .ok();
        });
    }

    /// The audiences of the subject's issued ID tokens, oldest first (the header shows them newest
    /// first).
    pub fn id_token_audiences(&self) -> Vec<String> {
        self.id_tokens
            .iter()
            .flat_map(|t| t.items.iter().map(|i| i.audience.clone()))
            .collect()
    }

    fn fetch_run(&mut self, cx: &mut Context<Self>) {
        let (Some(key), Some(api)) = (self.run_key.clone(), self.api(cx)) else {
            return;
        };
        self._fetch_run = cx.spawn(async move |this, cx| {
            let result = api
                .job_specs()
                .spec_run(Ref::<JobSpec>::parse(&key.spec), key.number)
                .await;
            this.update(cx, |this, cx| {
                if this.run_key.as_ref() != Some(&key) {
                    return;
                }
                match result {
                    Ok(run) => {
                        let members = Members::Run(metor_ci_types::spec::SpecRunRef {
                            spec: run.spec,
                            revision: run.revision,
                            number: run.number,
                        });
                        this.family.update(cx, |family, cx| {
                            if family.members().is_none() {
                                family.load(members, cx);
                            }
                        });
                        this.run = Some(run);
                        this.run_error = None;
                    }
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            this.run_error = Some(e.to_string().into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        });
    }

    pub(super) fn set_show_links(&mut self, show: bool, cx: &mut Context<Self>) {
        self.show_links = show;
        if let (Some(gantt), Some(job)) = (&self.gantt, self.job(cx).map(|j| j.spec.clone())) {
            gantt.update(cx, |g, cx| g.set_model(gantt_model(&job, show), cx));
        }
        cx.notify();
    }

    pub(super) fn confirm_cancel(&mut self, cx: &mut Context<Self>) {
        self.confirm_cancel = false;
        let task = match self.id() {
            Some(id) => actions::cancel(id, cx),
            None => match &self.run {
                Some(run) => actions::cancel_run(run.spec, run.number, cx),
                None => return,
            },
        };
        cx.spawn(async move |_, cx| {
            if let Err(e) = task.await {
                cx.update(|cx| {
                    metor_gpui::Toasts::push(
                        StateTone::Failure,
                        format!("Couldn't cancel: {e}"),
                        cx,
                    );
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Re-runs the job: a job from a spec run replays the whole run, or with `latest`
    /// re-evaluates the newest revision; any other job is copied.
    pub(super) fn rerun(&mut self, latest: bool, cx: &mut Context<Self>) {
        let run = match self.id() {
            Some(_) => self
                .job(cx)
                .and_then(|j| j.spec.spec_run)
                .map(|r| (r.spec, r.number)),
            None => self.run.as_ref().map(|r| (r.spec, r.number)),
        };
        let task = match (run, self.id()) {
            (Some((spec, number)), _) => actions::rerun_spec(spec, number, latest, true, cx),
            (None, Some(id)) => actions::rerun(id, true, cx),
            (None, None) => return,
        };
        cx.spawn(async move |_, cx| {
            if let Err(e) = task.await {
                cx.update(|cx| {
                    metor_gpui::Toasts::push(
                        StateTone::Failure,
                        format!("Couldn't re-run: {e}"),
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    /// The tasks in display order, for `j`/`k`.
    fn step_task(&mut self, by: isize, cx: &mut Context<Self>) {
        let (Some(job), Some(route)) = (self.job(cx), self.route()) else {
            return;
        };
        let order = crate::views::job::graph::task_order(&job.spec);
        let keys: Vec<TaskKey> = order
            .iter()
            .map(|&i| job.spec.tasks[i].id.clone())
            .collect();
        let at = route
            .task
            .as_ref()
            .and_then(|t| keys.iter().position(|k| k == t));
        let Some(next) = step(at, by, keys.len()) else {
            return;
        };
        let route = route.clone().with_task(Some(keys[next].clone()));
        navigate(Route::Job(route), cx);
    }

    /// Moves the subject through the job list, the run's row first, for `[`/`]`.
    fn step_job(&mut self, by: isize, cx: &mut Context<Self>) {
        let mut order: Vec<Option<JobId>> = match self.family.read(cx).family() {
            Some(family) => family.places().into_iter().map(|p| Some(p.id)).collect(),
            None => return,
        };
        if self.run_key.is_some() {
            order.insert(0, None);
        }
        let at = order.iter().position(|&id| id == self.id());
        let Some(next) = step(at, by, order.len()) else {
            return;
        };
        let route = match order[next] {
            Some(id) => Route::Job(match self.route() {
                Some(route) => JobRoute {
                    id,
                    ..route.clone().with_open(None)
                },
                None => JobRoute::new(id),
            }),
            None => match self.run_route(cx) {
                Some(route) => route,
                None => return,
            },
        };
        navigate(route, cx);
    }

    /// Handles a page key. `/` opens find in the open log, `escape` closes find, then the side
    /// panel, then a dialog, `j`/`k` move between tasks on the Tasks tab, and `[`/`]` between
    /// jobs.
    pub fn key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let log = self.panel.clone().or_else(|| self.log.clone());
        match key {
            "/" => match log {
                Some(log) => {
                    log.update(cx, |log, cx| log.open_find(window, cx));
                    true
                }
                None => false,
            },
            "escape" => {
                if let Some(log) = log
                    && log.update(cx, |log, cx| log.close_find(window, cx))
                {
                    return true;
                }
                if self.confirm_cancel {
                    self.confirm_cancel = false;
                    cx.notify();
                } else if let (Some(_), Some(route)) = (&self.panel, self.route()) {
                    navigate(Route::Job(route.clone().with_open(None)), cx);
                } else if !self.family.update(cx, |f, cx| f.close_side(cx)) {
                    return false;
                }
                true
            }
            "j" | "k" if self.route().is_some_and(|r| r.tab == JobTab::Tasks) => {
                self.step_task(if key == "j" { 1 } else { -1 }, cx);
                true
            }
            "[" | "]" => {
                self.step_job(if key == "]" { 1 } else { -1 }, cx);
                true
            }
            _ => false,
        }
    }

    /// The subject's tab switch.
    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        // The strip scrolls sideways when the tabs don't fit (D212).
        div()
            .id("job-tabs")
            .overflow_x_scroll()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(16.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .bg(theme.bg_primary)
            .child(match self.route().cloned() {
                Some(route) => selector(
                    "job-tab",
                    if self.job(cx).is_some_and(|j| j.spec.gate.is_some()) {
                        &GATE_TABS[..]
                    } else {
                        &TABS[..]
                    },
                    route.tab,
                    move |tab, cx| navigate(Route::Job(route.clone().with_tab(tab)), cx),
                    cx,
                )
                .into_any_element(),
                None => {
                    let page = cx.entity().downgrade();
                    selector(
                        "run-tab",
                        &RUN_TABS,
                        self.run_tab,
                        move |tab, cx| {
                            page.update(cx, |page, cx| {
                                page.run_tab = tab;
                                cx.notify();
                            })
                            .ok();
                        },
                        cx,
                    )
                    .into_any_element()
                }
            })
    }

    /// `content` with the side panel log beside it, when one is open.
    ///
    /// The panel slides in from the right edge as it opens and back out as it closes.
    fn with_panel(
        &mut self,
        content: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = theme(cx);
        let open = self.panel_open.opacity(window, cx);
        if open == 0.0 && self.panel.is_none() {
            self.closing_panel = None;
        }
        let Some(panel) = self.panel.clone().or_else(|| self.closing_panel.clone()) else {
            return content;
        };
        let resizable = self.panel.is_some();
        // On a phone the log is a sheet over the whole page; its own close button goes back
        // (D213).
        if crate::views::sidebar::Layout::get(cx).sidebar
            == crate::views::sidebar::SidebarMode::Drawer
        {
            return div()
                .relative()
                .size_full()
                .child(content)
                .when(open > 0.0, |page| {
                    page.child(
                        div()
                            .absolute()
                            .inset_0()
                            .opacity(open)
                            .bg(theme.bg_secondary)
                            .occlude()
                            .child(panel),
                    )
                })
                .into_any_element();
        }
        let width = self.panel_width;
        div()
            .size_full()
            .flex()
            .flex_row()
            .child(div().flex_1().min_w_0().h_full().child(content))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(width * open))
                    .h_full()
                    .border_l_1()
                    .border_color(theme.border_primary)
                    .child(
                        div().size_full().overflow_hidden().child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .w(px(width))
                                .child(panel),
                        ),
                    )
                    .when(resizable, |column| {
                        column.child(drag_edge("panel-edge", Edge::Panel, width, cx).left(px(-3.0)))
                    }),
            )
            .into_any_element()
    }

    /// Expands the job list, or collapses it to its rail.
    pub(super) fn toggle_list(&mut self, cx: &mut Context<Self>) {
        self.list_expanded = !self.list_expanded;
        if self.list_expanded {
            self.list_open.enter(SECTION_SLIDE);
        } else {
            self.list_open.exit(SECTION_SLIDE);
        }
        cx.notify();
    }

    /// Whether the job list stacks under the header because the page is too narrow for it
    /// beside the content, and its width when it doesn't.
    fn list_layout(&self, window: &Window, cx: &App) -> (bool, f32) {
        use crate::views::sidebar::{Layout, SidebarMode};
        let s = settings(cx);
        let list_width = self.resizing_list.unwrap_or(s.job_list_width);
        let sidebar = match Layout::get(cx).sidebar {
            SidebarMode::Drawer => 0.0,
            SidebarMode::Full if !s.sidebar_collapsed => s.sidebar_width,
            _ => SIDE_RAIL_WIDTH,
        };
        let page = f32::from(window.viewport_size().width) - sidebar;
        (page < list_width + MIN_CONTENT_WIDTH, list_width)
    }

    fn render_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.route().map(|r| r.tab) else {
            return match self.run_tab {
                RunTab::Graph => {
                    let family = self.family.clone().into_any_element();
                    self.with_side(family, window, cx)
                }
                RunTab::Jobs => {
                    let list = self.run_list.clone().into_any_element();
                    self.with_side(list, window, cx)
                }
                RunTab::Artifacts => self.render_artifacts(cx).into_any_element(),
                RunTab::Tests => self.render_tests(cx).into_any_element(),
            };
        };
        match tab {
            JobTab::Tasks => self.render_tasks(window, cx).into_any_element(),
            JobTab::Graph => {
                let family = self.family.clone().into_any_element();
                let family = self.with_panel(family, window, cx);
                self.with_side(family, window, cx)
            }
            JobTab::Artifacts => {
                let content = self.render_artifacts(cx).into_any_element();
                self.with_panel(content, window, cx)
            }
            JobTab::Tests => {
                let content = self.render_tests(cx).into_any_element();
                self.with_panel(content, window, cx)
            }
            JobTab::Timeline => match self.gantt.clone() {
                Some(gantt) => {
                    let show = self.show_links;
                    let content =
                        div()
                            .size_full()
                            .flex()
                            .flex_col()
                            .child(
                                div().flex().flex_row().px(px(16.0)).py(px(6.0)).child(
                                    crate::views::common::button(
                                        "toggle-links",
                                        if show {
                                            "Hide dependencies"
                                        } else {
                                            "Show dependencies"
                                        },
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| this.set_show_links(!show, cx),
                                    )),
                                ),
                            )
                            .child(div().flex_1().min_h_0().child(gantt))
                            .into_any_element();
                    self.with_panel(content, window, cx)
                }
                None => message("Loading…", cx).into_any_element(),
            },
        }
    }
}

/// A thin invisible handle that starts dragging `edge`, now `width` wide.
fn drag_edge(
    id: &'static str,
    edge: Edge,
    width: f32,
    cx: &mut Context<JobPage>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .absolute()
        .top_0()
        .bottom_0()
        .w(px(6.0))
        .cursor_col_resize()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                this.dragging = Some(Drag {
                    edge,
                    from_x: f32::from(event.position.x),
                    from_width: width,
                });
                cx.stop_propagation();
            }),
        )
}

/// The index `by` steps from `at` in a list of `len`, clamped; from nothing, the first or last.
fn step(at: Option<usize>, by: isize, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match at {
        None if by > 0 => 0,
        None => len - 1,
        Some(at) => (at as isize + by).clamp(0, len as isize - 1) as usize,
    })
}

impl Render for JobPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.store.as_ref().map(|s| s.read(cx).status.clone());
        let page = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some(drag) = this.dragging else {
                    return;
                };
                let moved = f32::from(event.position.x) - drag.from_x;
                match drag.edge {
                    // The panel's edge is on its left, so dragging left widens it.
                    Edge::Panel => {
                        this.panel_width = (drag.from_width - moved)
                            .clamp(*PANEL_WIDTH.start(), *PANEL_WIDTH.end());
                        cx.notify();
                    }
                    Edge::List => {
                        let width = (drag.from_width + moved)
                            .clamp(*JOB_LIST_WIDTH.start(), *JOB_LIST_WIDTH.end());
                        this.resizing_list = Some(width);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.dragging = None;
                    if let Some(width) = this.resizing_list.take() {
                        Settings::update(cx, |s| s.job_list_width = width);
                    }
                }),
            );
        let theme = theme(cx);
        let (stacked, list_width) = self.list_layout(window, cx);
        let expanded = self.list_expanded;
        let open = self.list_open.opacity(window, cx);
        let rail = SIDE_RAIL_WIDTH;
        let shown = rail + (list_width - rail) * open;
        let compact = if stacked {
            !expanded
        } else {
            !expanded && open == 0.0
        };
        let layout = if stacked {
            ListLayout::Stacked
        } else {
            ListLayout::Side
        };
        // The header once the subject has loaded, then the content or why it is missing.
        let (top, content): (Vec<AnyElement>, AnyElement) = match (&self.subject, status) {
            (Subject::Job(route), status) if self.job(cx).is_none() => {
                let note = match status {
                    Some(Status::Failed(e)) => error_message(format!("Job #{}: {e}", route.id), cx),
                    _ => message("Loading…", cx),
                };
                (Vec::new(), note.size_full().into_any_element())
            }
            (Subject::Job(_), _) => (
                vec![self.render_header(window, cx).into_any_element()],
                self.render_tab(window, cx),
            ),
            (Subject::Run, _) => match self.run.clone() {
                Some(run) => (
                    vec![self.render_run_header(&run, cx).into_any_element()],
                    self.render_tab(window, cx),
                ),
                None => (
                    Vec::new(),
                    match self.run_error.clone() {
                        Some(e) => error_message(e, cx),
                        None => message("Loading…", cx),
                    }
                    .size_full()
                    .into_any_element(),
                ),
            },
        };
        let loaded = !top.is_empty();
        let mut page = page
            .children(top)
            .when(stacked, |page| {
                page.child(self.render_job_list(layout, compact, cx))
            })
            .when(loaded, |page| page.child(self.render_tabs(cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .when(!stacked, |row| {
                        let inner_width = if compact { rail } else { list_width };
                        row.child(
                            div()
                                .relative()
                                .flex_none()
                                .w(px(shown))
                                .h_full()
                                .border_r_1()
                                .border_color(theme.border_primary)
                                .child(
                                    div().size_full().overflow_hidden().child(
                                        div()
                                            .w(px(inner_width))
                                            .h_full()
                                            .child(self.render_job_list(layout, compact, cx)),
                                    ),
                                )
                                .when(expanded, |column| {
                                    column.child(
                                        drag_edge("list-edge", Edge::List, list_width, cx)
                                            .right(px(-3.0)),
                                    )
                                }),
                        )
                    })
                    .child(div().flex_1().min_w_0().h_full().child(content)),
            );
        if self.confirm_cancel {
            let (title, effect, action) = match (self.id(), &self.run) {
                (Some(id), _) => (
                    format!("Cancel job #{id}?"),
                    self.job(cx)
                        .map_or("", |j| actions::cancel_effect(j.spec.state.kind())),
                    "Cancel job",
                ),
                (None, _) => (
                    format!("Cancel {}?", self.run_label(cx).unwrap_or_default()),
                    "Every unfinished job of the run is cancelled, with its child jobs, and its \
                     entries still waiting in queues are removed.",
                    "Cancel run",
                ),
            };
            page = page.child(Modal::confirm(
                title,
                effect,
                action,
                StateTone::Failure,
                cx.listener(|this, _, _, cx| this.confirm_cancel(cx)),
                cx.listener(|this, _, _, cx| {
                    this.confirm_cancel = false;
                    cx.notify();
                }),
            ));
        }
        page
    }
}

/// Moves a job page opened under another project's prefix to its own project's, since a job
/// has one (D166). The All view shows any job where it is.
fn follow_project(project: Option<metor_ci_types::ProjectId>, cx: &mut gpui::App) {
    let (Some(project), Some(here)) = (project, crate::project::here(cx).id()) else {
        return;
    };
    if project == here {
        return;
    }
    let Some(name) = crate::project::Projects::name(project, cx) else {
        return;
    };
    if let Some((route, _)) = crate::app::current(cx) {
        crate::app::redirect_in(crate::route::Within::Project(name), route, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::step;

    #[test]
    fn steps_clamp_and_start_from_either_end() {
        assert_eq!(step(None, 1, 3), Some(0));
        assert_eq!(step(None, -1, 3), Some(2));
        assert_eq!(step(Some(2), 1, 3), Some(2));
        assert_eq!(step(Some(0), -1, 3), Some(0));
        assert_eq!(step(Some(1), 1, 3), Some(2));
        assert_eq!(step(Some(0), 1, 0), None);
    }
}
