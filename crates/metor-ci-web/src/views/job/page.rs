//! The job page: a header, then the Graph (the job's family, the default), Tasks
//! and Timeline tabs.

use std::time::Duration;

use gpui::{
    AnyElement, Context, Entity, IntoElement, MouseButton, MouseMoveEvent, Render, SharedString,
    Subscription, Task, Window, div, prelude::*, px,
};
use metor_ci_types::api::{JobFilter, Order, PageParams, RunnerFilter};
use metor_ci_types::{Job, JobId, Object, Runner, TaskKey, TaskStateKind};
use metor_gpui::gantt::{Gantt, GanttEvent};
use metor_gpui::motion::SECTION_SLIDE;
use metor_gpui::{Fade, Modal, Reveal, StateTone, theme};

use crate::actions;
use crate::app::{History, navigate, navigate_with};
use crate::route::{JobRoute, JobTab, Route};
use crate::session::session;
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{error_message, message};
use crate::views::job::family::{FamilyEvent, FamilyGraph};
use crate::views::job::graph::gantt_model;
use crate::views::job::log_view::{LogEvent, LogView};

/// The side panel's width range in pixels.
const PANEL_WIDTH: std::ops::RangeInclusive<f32> = 280.0..=1000.0;

/// The job page.
pub struct JobPage {
    pub(super) route: JobRoute,
    pub(super) store: Entity<Store<Job>>,
    pub(super) runners: Entity<Store<Runner>>,
    /// Specs, to name the run a job came from.
    pub(super) specs: Entity<Store<metor_ci_types::spec::JobSpec>>,
    /// The Tasks tab's expanded log.
    pub(super) log: Option<Entity<LogView>>,
    /// How far the expanded log has slid open.
    pub(super) log_reveal: Reveal,
    /// A log that was expanded and is sliding shut, with its task.
    pub(super) closing_log: Option<(TaskKey, Entity<LogView>, Reveal)>,
    /// The Graph and Timeline tabs' side panel log, and whose task it is: on Graph, any family
    /// member's.
    pub(super) panel: Option<Entity<LogView>>,
    panel_task: Option<(JobId, TaskKey)>,
    /// How far the side panel has slid in.
    panel_open: Fade,
    /// A side panel log sliding out after it was closed.
    closing_panel: Option<Entity<LogView>>,
    pub(super) panel_width: f32,
    resizing: bool,
    pub(super) family: Option<Entity<FamilyGraph>>,
    pub(super) gantt: Option<Entity<Gantt>>,
    pub(super) show_links: bool,
    /// How many children the job has, and whether there are more than counted.
    pub(super) children: Option<(usize, bool)>,
    pub(super) confirm_cancel: bool,
    pub(super) error: Option<SharedString>,
    /// Whether the job was already finished at the last update, so the first failed task opens
    /// once per finish.
    auto_opened: bool,
    log_sub: Option<Subscription>,
    panel_sub: Option<Subscription>,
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
        let subscriptions = vec![
            cx.observe(&store, |this, _, cx| this.job_changed(cx)),
            cx.observe(&runners, |_, _, cx| cx.notify()),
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
        let mut page = Self {
            route: route.clone(),
            store,
            runners,
            specs,
            log: None,
            log_reveal: Reveal::closed(),
            closing_log: None,
            panel: None,
            panel_task: None,
            panel_open: Fade::settled(0.0),
            closing_panel: None,
            panel_width: 520.0,
            resizing: false,
            family: None,
            gantt: None,
            show_links: true,
            children: None,
            confirm_cancel: false,
            error: None,
            auto_opened: false,
            log_sub: None,
            panel_sub: None,
            _subscriptions: subscriptions,
            _tick: tick,
        };
        page.count_children(cx);
        page.show(route, cx);
        page
    }

    pub fn id(&self) -> JobId {
        self.route.id
    }

    /// The job, once loaded.
    pub fn job<'a>(&self, cx: &'a gpui::App) -> Option<&'a Object<Job>> {
        self.store.read(cx).object()
    }

    pub fn log(&self) -> Option<&Entity<LogView>> {
        self.log.as_ref()
    }

    /// The Graph tab's family view, once the tab has opened.
    pub fn family(&self) -> Option<&Entity<FamilyGraph>> {
        self.family.as_ref()
    }

    /// Whose log the side panel shows.
    pub fn panel_task(&self) -> Option<&(JobId, TaskKey)> {
        self.panel_task.as_ref()
    }

    /// Shows another tab, task or line of the same job.
    pub fn show(&mut self, route: JobRoute, cx: &mut Context<Self>) {
        let task_changed = route.task != self.route.task || self.log.is_none();
        if route.tab != JobTab::Tasks || route.task.is_none() {
            self.close_log(cx);
        } else if task_changed {
            self.close_log(cx);
            self.open_log(route.task.clone().unwrap(), route.line, cx);
        } else if let (Some(line), Some(log)) = (route.line, &self.log)
            && route.line != self.route.line
        {
            log.update(cx, |log, cx| log.go_to_line(line.into(), cx));
        }
        if route.tab != self.route.tab {
            self.panel = None;
            self.panel_task = None;
            self.closing_panel = None;
            self.panel_open = Fade::settled(0.0);
        }
        self.route = route;
        self.ensure_tab(cx);
        cx.notify();
    }

    /// Whether `task` of job `id`, this one or a family member, is still running or waiting,
    /// so its log should follow the tail.
    fn is_live(&self, id: JobId, task: &TaskKey, cx: &gpui::App) -> bool {
        let job = if id == self.route.id {
            self.job(cx)
        } else {
            self.family.as_ref().and_then(|f| f.read(cx).job(id))
        };
        job.is_none_or(|job| {
            !job.spec.state.is_terminal()
                && job
                    .spec
                    .task(task.as_str())
                    .is_none_or(|t| !t.state.is_terminal())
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
        let subscription = cx.subscribe(&log, |this, _, event: &LogEvent, cx| {
            if let LogEvent::LineSelected(n) = event {
                let route = JobRoute {
                    line: u32::try_from(*n).ok(),
                    ..this.route.clone()
                };
                navigate_with(Route::Job(route), History::Replace, cx);
            }
        });
        self.log_sub = Some(subscription);
        self.log = Some(log);
        self.log_reveal = Reveal::opening();
    }

    /// Starts the expanded log sliding shut.
    fn close_log(&mut self, cx: &gpui::App) {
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

    /// Opens the log of `task` of job `id` in the side panel.
    pub(super) fn open_panel(&mut self, id: JobId, task: TaskKey, cx: &mut Context<Self>) {
        let which = (id, task);
        if self.panel.is_some() && self.panel_task.as_ref() == Some(&which) {
            return;
        }
        let (id, task) = which;
        let live = self.is_live(id, &task, cx);
        self.panel_task = Some((id, task.clone()));
        let panel = cx.new(|cx| LogView::new(id, task, None, live, cx).closable());
        let subscription = cx.subscribe(&panel, |this, _, event: &LogEvent, cx| {
            if *event == LogEvent::Closed {
                this.close_panel();
                cx.notify();
            }
        });
        self.panel_sub = Some(subscription);
        self.panel = Some(panel);
        self.closing_panel = None;
        self.panel_open.enter(SECTION_SLIDE);
        cx.notify();
    }

    /// Creates the widget the current tab needs.
    fn ensure_tab(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.job(cx).map(|j| j.spec.clone()) else {
            return;
        };
        match self.route.tab {
            JobTab::Graph if self.family.is_none() => {
                let id = self.route.id;
                let family = cx.new(|cx| FamilyGraph::new(id, cx));
                let subscription = cx.subscribe(&family, |this, _, event: &FamilyEvent, cx| {
                    let FamilyEvent::TaskClicked(job, task) = event;
                    this.open_panel(*job, task.clone(), cx);
                });
                self._subscriptions.push(subscription);
                self.family = Some(family);
            }
            JobTab::Timeline if self.gantt.is_none() => {
                let gantt = cx.new(|cx| Gantt::new(gantt_model(&job, self.show_links), cx));
                let subscription = cx.subscribe(&gantt, |this, _, event: &GanttEvent, cx| {
                    let GanttEvent::BarClicked(ix) = event;
                    let key = this
                        .job(cx)
                        .and_then(|j| j.spec.tasks.get(*ix as usize))
                        .map(|t| t.id.clone());
                    if let Some(key) = key {
                        let id = this.route.id;
                        this.open_panel(id, key, cx);
                    }
                });
                self._subscriptions.push(subscription);
                self.gantt = Some(gantt);
            }
            _ => {}
        }
    }

    /// Updates the tab widgets after the job changed, and opens the first failed task once a
    /// job has finished with failures.
    fn job_changed(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.job(cx).map(|j| j.project) else {
            cx.notify();
            return;
        };
        follow_project(project, cx);
        let Some(job) = self.job(cx).map(|j| j.spec.clone()) else {
            cx.notify();
            return;
        };
        self.ensure_tab(cx);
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

    /// Counts the job's children with one list call; the count isn't kept live.
    fn count_children(&mut self, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        let filter = JobFilter {
            parent: Some(self.route.id),
            ..Default::default()
        };
        let page = PageParams {
            limit: Some(metor_ci_types::api::list::MAX_LIMIT),
            after: None,
            order: Some(Order::Desc),
        };
        cx.spawn(async move |this, cx| {
            let Ok(list) = client.jobs().list(&filter, &page).await else {
                return;
            };
            this.update(cx, |this, cx| {
                this.children = Some((list.items.len(), list.next_after.is_some()));
                cx.notify();
            })
            .ok();
        })
        .detach();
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
            Some(r) => actions::rerun_spec(r.spec, r.number, latest, cx),
            None => actions::rerun(self.route.id, cx),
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
        if keys.is_empty() {
            return;
        }
        let at = self
            .route
            .task
            .as_ref()
            .and_then(|t| keys.iter().position(|k| k == t));
        let next = match at {
            None if by > 0 => 0,
            None => keys.len() - 1,
            Some(at) => (at as isize + by).clamp(0, keys.len() as isize - 1) as usize,
        };
        let route = self.route.clone().with_task(Some(keys[next].clone()));
        navigate(Route::Job(route), cx);
    }

    /// Handles a page key. `/` opens find in the open log, `escape` closes find, then the side
    /// panel, then a dialog, and `j`/`k` move between tasks on the Tasks tab.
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
                } else if !self.close_panel() {
                    return false;
                }
                cx.notify();
                true
            }
            "j" | "k" if self.route.tab == JobTab::Tasks => {
                self.step_task(if key == "j" { 1 } else { -1 }, cx);
                true
            }
            _ => false,
        }
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let mut bar = div()
            .flex()
            .flex_row()
            .items_end()
            .gap(px(2.0))
            .h(px(34.0))
            .px(px(16.0))
            .border_b_1()
            .border_color(theme.border_primary);
        for tab in JobTab::ALL {
            let active = self.route.tab == tab;
            let route = self.route.clone().with_tab(tab);
            bar = bar.child(
                div()
                    .id(tab.as_str())
                    .px(px(12.0))
                    .h(px(30.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .border_b_2()
                    .border_color(if active {
                        theme.state_color(StateTone::Active)
                    } else {
                        gpui::transparent_black()
                    })
                    .text_color(if active {
                        theme.text_primary
                    } else {
                        theme.text_secondary
                    })
                    .hover(|s| s.text_color(theme.text_primary))
                    .child(tab.label())
                    .on_click(move |_, _, cx| navigate(Route::Job(route.clone()), cx)),
            );
        }
        bar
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
        div()
            .size_full()
            .flex()
            .flex_row()
            .child(div().flex_1().min_w_0().h_full().child(content))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(self.panel_width * open))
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
                                .w(px(self.panel_width))
                                .child(panel),
                        ),
                    )
                    .when(resizable, |column| {
                        column.child(
                            div()
                                .id("panel-edge")
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(px(-3.0))
                                .w(px(6.0))
                                .cursor_col_resize()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.resizing = true;
                                        cx.stop_propagation();
                                    }),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.route.tab {
            JobTab::Tasks => self.render_tasks(window, cx).into_any_element(),
            JobTab::Graph => match self.family.clone() {
                Some(family) => self.with_panel(family.into_any_element(), window, cx),
                None => message("Loading…", cx).into_any_element(),
            },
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

impl Render for JobPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.store.read(cx).status.clone();
        let page = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if this.resizing {
                    let right = f32::from(window.viewport_size().width);
                    let width = right - f32::from(event.position.x);
                    this.panel_width = width.clamp(*PANEL_WIDTH.start(), *PANEL_WIDTH.end());
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.resizing = false),
            );
        if self.job(cx).is_none() {
            let note = match status {
                Status::Failed(e) => error_message(format!("Job #{}: {e}", self.route.id), cx),
                _ => message("Loading…", cx),
            };
            return page.child(note.size_full());
        }
        let mut page = page
            .child(self.render_header(window, cx))
            .child(self.render_tabs(cx))
            .child(div().flex_1().min_h_0().child(self.render_tab(window, cx)));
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
