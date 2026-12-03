//! The job page: a header, the family's job list on the left, then the Graph (the job's family,
//! the default), Tasks and Timeline tabs.
//!
//! The page shows one job of a family at a time, its subject (D173). Picking another member in
//! the graph or the job list makes it the subject without rebuilding the page, so the graph keeps
//! its pan, zoom and collapsed boxes.

use std::time::Duration;

use gpui::{
    AnyElement, App, Context, Entity, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_ci_types::api::{Ref, RunnerFilter};
use metor_ci_types::spec::{JobSpec, SpecRun};
use metor_ci_types::{Job, JobId, Object, Runner, TaskKey, TaskStateKind};
use metor_gpui::gantt::{Gantt, GanttEvent};
use metor_gpui::motion::SECTION_SLIDE;
use metor_gpui::{Fade, Icon, Modal, Reveal, StateTone, theme};

use crate::actions;
use crate::app::{History, navigate, navigate_with};
use crate::route::{JobRoute, JobTab, Route};
use crate::session::{Session, session};
use crate::settings::{JOB_LIST_WIDTH, Settings, settings};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{error_message, message, selector};
use crate::views::job::family::{FamilyEvent, FamilyGraph};
use crate::views::job::graph::gantt_model;
use crate::views::job::log_view::{LogEvent, LogView};

/// The side panel's width range in pixels.
const PANEL_WIDTH: std::ops::RangeInclusive<f32> = 280.0..=1000.0;

/// The tab switch's choices.
const TABS: [(&str, JobTab); 3] = [
    ("Graph", JobTab::Graph),
    ("Tasks", JobTab::Tasks),
    ("Timeline", JobTab::Timeline),
];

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

/// The job page.
pub struct JobPage {
    pub(super) route: JobRoute,
    /// The subject, kept live.
    pub(super) store: Entity<Store<Job>>,
    pub(super) runners: Entity<Store<Runner>>,
    /// Specs, to name the run a job came from.
    pub(super) specs: Entity<Store<JobSpec>>,
    /// The subject's family, which the Graph tab, the job list and the header share.
    pub(super) family: Entity<FamilyGraph>,
    /// The subject's spec run, once fetched, for its metadata.
    pub(super) run: Option<SpecRun>,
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
    pub(super) gantt: Option<Entity<Gantt>>,
    pub(super) show_links: bool,
    pub(super) confirm_cancel: bool,
    pub(super) error: Option<SharedString>,
    /// Whether the job was already finished at the last update, so the first failed task opens
    /// once per finish.
    auto_opened: bool,
    store_sub: Subscription,
    log_sub: Option<Subscription>,
    panel_sub: Option<Subscription>,
    gantt_sub: Option<Subscription>,
    _fetch_run: Task<()>,
    _subscriptions: Vec<Subscription>,
    _tick: Task<()>,
}

impl JobPage {
    pub fn new(route: JobRoute, cx: &mut Context<Self>) -> Self {
        let store = Stores::open(Scope::One(route.id), cx);
        let runners = Stores::open(Scope::All(RunnerFilter::default()), cx);
        let specs = Stores::open(
            Scope::All(metor_ci_types::api::JobSpecFilter::default()),
            cx,
        );
        let family = cx.new(|cx| FamilyGraph::new(route.id, cx));
        let subscriptions = vec![
            cx.observe(&runners, |_, _, cx| cx.notify()),
            cx.observe(&specs, |_, _, cx| cx.notify()),
            cx.observe(&family, |_, _, cx| cx.notify()),
            cx.subscribe(&family, |this, _, event: &FamilyEvent, cx| {
                let route = match event {
                    FamilyEvent::TaskClicked(job, task) => JobRoute {
                        id: *job,
                        ..this.route.clone().with_open(Some(task.clone()))
                    },
                    FamilyEvent::JobClicked(job) => JobRoute {
                        id: *job,
                        ..this.route.clone().with_open(None)
                    },
                };
                navigate(Route::Job(route), cx);
            }),
        ];
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.job(cx).is_some_and(|j| !j.spec.state.is_terminal()) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        });
        let store_sub = cx.observe(&store, |this, _, cx| this.job_changed(cx));
        let mut page = Self {
            route: route.clone(),
            store,
            runners,
            specs,
            family,
            run: None,
            log: None,
            log_reveal: Reveal::closed(),
            closing_log: None,
            panel: None,
            panel_task: None,
            panel_open: Fade::settled(0.0),
            closing_panel: None,
            panel_width: 520.0,
            dragging: None,
            gantt: None,
            show_links: true,
            confirm_cancel: false,
            error: None,
            auto_opened: false,
            store_sub,
            log_sub: None,
            panel_sub: None,
            gantt_sub: None,
            _fetch_run: Task::ready(()),
            _subscriptions: subscriptions,
            _tick: tick,
        };
        page.show_route(route, true, cx);
        page
    }

    /// The subject's id.
    pub fn id(&self) -> JobId {
        self.route.id
    }

    /// Whether `id` can become this page's subject without a new page: it is the subject or a
    /// loaded member of its family.
    pub fn holds(&self, id: JobId, cx: &App) -> bool {
        id == self.route.id || self.family.read(cx).job(id).is_some()
    }

    /// The subject, once loaded. Until its own store loads, the family's copy stands in.
    pub fn job<'a>(&self, cx: &'a App) -> Option<&'a Object<Job>> {
        self.store
            .read(cx)
            .object()
            .or_else(|| self.family.read(cx).job(self.route.id))
    }

    pub fn log(&self) -> Option<&Entity<LogView>> {
        self.log.as_ref()
    }

    /// The family view.
    pub fn family(&self) -> &Entity<FamilyGraph> {
        &self.family
    }

    /// Whose log the side panel shows.
    pub fn panel_task(&self) -> Option<&(JobId, TaskKey)> {
        self.panel_task.as_ref()
    }

    /// Shows another subject, tab, task or line.
    pub fn show(&mut self, route: JobRoute, cx: &mut Context<Self>) {
        self.show_route(route, false, cx);
    }

    fn show_route(&mut self, route: JobRoute, first: bool, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.route, route.clone());
        let subject_changed = old.id != route.id;
        if subject_changed {
            self.set_subject(route.id, cx);
        }
        match (route.tab, route.task.clone()) {
            (JobTab::Tasks, Some(task)) => {
                self.close_panel();
                let same = !first && !subject_changed && old.task.as_ref() == Some(&task);
                match &self.log {
                    Some(log) if same => {
                        if let Some(line) = route.line
                            && old.line != route.line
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
        self.ensure_tab(cx);
        cx.notify();
    }

    /// Makes `id` the subject: its own live store, the graph's highlight, and fresh tab
    /// widgets.
    fn set_subject(&mut self, id: JobId, cx: &mut Context<Self>) {
        self.store = Stores::open(Scope::One(id), cx);
        self.store_sub = cx.observe(&self.store, |this, _, cx| this.job_changed(cx));
        self.family
            .update(cx, |family, cx| family.set_subject(id, cx));
        self.gantt = None;
        self.gantt_sub = None;
        self.run = None;
        self._fetch_run = Task::ready(());
        self.confirm_cancel = false;
        self.error = None;
        self.auto_opened = false;
        self.job_changed(cx);
    }

    /// Whether `task` of job `id`, this one or a family member, is still running or waiting,
    /// so its log should follow the tail.
    fn is_live(&self, id: JobId, task: &TaskKey, cx: &App) -> bool {
        let job = if id == self.route.id {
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
                let route = JobRoute {
                    line: u32::try_from(*n).ok(),
                    ..this.route.clone()
                };
                navigate_with(Route::Job(route), History::Replace, cx);
            }
            LogEvent::Closed => {
                navigate(Route::Job(this.route.clone().with_open(None)), cx);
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
        let id = self.route.id;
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
    fn open_panel(
        &mut self,
        id: JobId,
        task: TaskKey,
        line: Option<u32>,
        cx: &mut Context<Self>,
    ) {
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
        let panel =
            cx.new(|cx| LogView::new(id, task, line.map(u64::from), live, cx).closable());
        self.panel_sub = Some(self.follow_lines(&panel, cx));
        self.panel = Some(panel);
        self.closing_panel = None;
        self.panel_open.enter(SECTION_SLIDE);
    }

    /// Creates the Timeline tab's chart once the subject has loaded.
    fn ensure_tab(&mut self, cx: &mut Context<Self>) {
        if self.route.tab != JobTab::Timeline || self.gantt.is_some() {
            return;
        }
        let Some(job) = self.job(cx).map(|j| j.spec.clone()) else {
            return;
        };
        let gantt = cx.new(|cx| Gantt::new(gantt_model(&job, self.show_links), cx));
        self.gantt_sub = Some(cx.subscribe(&gantt, |this, _, event: &GanttEvent, cx| {
            let GanttEvent::BarClicked(ix) = event;
            let key = this
                .job(cx)
                .and_then(|j| j.spec.tasks.get(*ix as usize))
                .map(|t| t.id.clone());
            if let Some(key) = key {
                navigate(Route::Job(this.route.clone().with_open(Some(key))), cx);
            }
        }));
        self.gantt = Some(gantt);
    }

    /// Updates the tab widgets after the job changed, fetches its run once, and opens the first
    /// failed task once a job has finished with failures.
    fn job_changed(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.job(cx).cloned() else {
            cx.notify();
            return;
        };
        follow_project(job.project, cx);
        self.ensure_tab(cx);
        self.fetch_run(&job, cx);
        let job = job.spec;
        if let Some(gantt) = &self.gantt {
            let show = self.show_links;
            gantt.update(cx, |g, cx| g.set_model(gantt_model(&job, show), cx));
        }
        if !self.auto_opened && job.state.is_terminal() {
            self.auto_opened = true;
            let failed = job
                .tasks
                .iter()
                .find(|t| t.state.kind() == TaskStateKind::Failed && !t.allow_failure)
                .or_else(|| {
                    job.tasks
                        .iter()
                        .find(|t| t.state.kind() == TaskStateKind::Failed)
                });
            if let Some(task) = failed
                && self.route.tab == JobTab::Tasks
                && self.route.task.is_none()
            {
                let route = self.route.clone().with_task(Some(task.id.clone()));
                navigate_with(Route::Job(route), History::Replace, cx);
            }
        } else if !job.state.is_terminal() {
            // A job seen running auto-opens its failure when it finishes.
            self.auto_opened = false;
        }
        cx.notify();
    }

    /// Fetches the subject's spec run once, for the metadata it passes down (D180). Run
    /// metadata merges aren't followed here; the run page shows them live.
    fn fetch_run(&mut self, job: &Object<Job>, cx: &mut Context<Self>) {
        let Some(run) = job.spec.spec_run else {
            return;
        };
        if self
            .run
            .as_ref()
            .is_some_and(|r| r.spec == run.spec && r.number == run.number)
        {
            return;
        }
        let Some(api) = job
            .project
            .and_then(|p| crate::project::Projects::name(p, cx))
            .and_then(|name| Some(session(cx).client()?.project(&name)))
        else {
            return;
        };
        let subject = job.id;
        self._fetch_run = cx.spawn(async move |this, cx| {
            let result = api
                .job_specs()
                .spec_run(Ref::<JobSpec>::Id(run.spec), run.number)
                .await;
            this.update(cx, |this, cx| match result {
                Ok(run) if this.route.id == subject => {
                    this.run = Some(run);
                    cx.notify();
                }
                Ok(_) => {}
                Err(e) => {
                    Session::expire(&e, cx);
                }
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
        let task = actions::cancel(self.route.id, cx);
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                this.update(cx, |this, cx| {
                    this.error = Some(format!("Couldn't cancel: {e}").into());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    /// Re-runs the job: a job from a spec run replays the whole run, or with `latest`
    /// re-evaluates the newest revision; any other job is copied.
    pub(super) fn rerun(&mut self, latest: bool, cx: &mut Context<Self>) {
        let run = self.job(cx).and_then(|j| j.spec.spec_run);
        let task = match run {
            Some(r) => actions::rerun_spec(r.spec, r.number, latest, true, cx),
            None => actions::rerun(self.route.id, true, cx),
        };
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                this.update(cx, |this, cx| {
                    this.error = Some(format!("Couldn't re-run: {e}").into());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// The tasks in display order, for `j`/`k`.
    fn step_task(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(job) = self.job(cx) else {
            return;
        };
        let order = crate::views::job::graph::task_order(&job.spec);
        let keys: Vec<TaskKey> = order
            .iter()
            .map(|&i| job.spec.tasks[i].id.clone())
            .collect();
        let at = self
            .route
            .task
            .as_ref()
            .and_then(|t| keys.iter().position(|k| k == t));
        let Some(next) = step(at, by, keys.len()) else {
            return;
        };
        let route = self.route.clone().with_task(Some(keys[next].clone()));
        navigate(Route::Job(route), cx);
    }

    /// Moves the subject through the job list, for `[`/`]`.
    fn step_job(&mut self, by: isize, cx: &mut Context<Self>) {
        let order: Vec<JobId> = match self.family.read(cx).family() {
            Some(family) => family.places().into_iter().map(|p| p.id).collect(),
            None => return,
        };
        let at = order.iter().position(|&id| id == self.route.id);
        let Some(next) = step(at, by, order.len()) else {
            return;
        };
        let route = JobRoute {
            id: order[next],
            ..self.route.clone().with_open(None)
        };
        navigate(Route::Job(route), cx);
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
                if self.confirm_cancel || self.error.is_some() {
                    self.confirm_cancel = false;
                    self.error = None;
                    cx.notify();
                } else if self.panel.is_some() {
                    navigate(Route::Job(self.route.clone().with_open(None)), cx);
                } else {
                    return false;
                }
                true
            }
            "j" | "k" if self.route.tab == JobTab::Tasks => {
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

    /// The job list toggle and the tab switch.
    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let route = self.route.clone();
        let open = settings(cx).job_list_open;
        let hover = theme.selection_bg;
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(16.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(
                metor_gpui::button::icon_button(
                    "job-list-toggle",
                    Icon::LeftSideBar,
                    if open {
                        theme.text_primary
                    } else {
                        theme.text_tertiary
                    },
                    gpui::transparent_black(),
                    if open { "Hide jobs" } else { "Show jobs" },
                    metor_gpui::CONTROL_HEIGHT - 4.0,
                )
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(|_, _, cx| {
                    Settings::update(cx, |s| s.job_list_open = !s.job_list_open)
                }),
            )
            .child(selector(
                "job-tab",
                &TABS,
                self.route.tab,
                move |tab, cx| navigate(Route::Job(route.clone().with_tab(tab)), cx),
                cx,
            ))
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
                        column.child(
                            drag_edge("panel-edge", Edge::Panel, width, cx).left(px(-3.0)),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.route.tab {
            JobTab::Tasks => self.render_tasks(window, cx).into_any_element(),
            JobTab::Graph => {
                let family = self.family.clone().into_any_element();
                self.with_panel(family, window, cx)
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
        let status = self.store.read(cx).status.clone();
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
                        Settings::update(cx, |s| s.job_list_width = width);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = None),
            );
        if self.job(cx).is_none() {
            let note = match status {
                Status::Failed(e) => error_message(format!("Job #{}: {e}", self.route.id), cx),
                _ => message("Loading…", cx),
            };
            return page.child(note.size_full());
        }
        let theme = theme(cx);
        let (list_open, list_width) = {
            let s = settings(cx);
            (s.job_list_open, s.job_list_width)
        };
        let main = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_header(window, cx))
            .child(self.render_tabs(cx))
            .child(div().flex_1().min_h_0().child(self.render_tab(window, cx)));
        let mut page = page.child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .when(list_open, |row| {
                    row.child(
                        div()
                            .relative()
                            .flex_none()
                            .w(px(list_width))
                            .h_full()
                            .border_r_1()
                            .border_color(theme.border_primary)
                            .child(self.render_job_list(cx))
                            .child(
                                drag_edge("list-edge", Edge::List, list_width, cx)
                                    .right(px(-3.0)),
                            ),
                    )
                })
                .child(main),
        );
        if self.confirm_cancel {
            let effect = self
                .job(cx)
                .map_or("", |j| actions::cancel_effect(j.spec.state.kind()));
            page = page.child(Modal::confirm(
                format!("Cancel job #{}?", self.route.id),
                effect,
                "Cancel job",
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
