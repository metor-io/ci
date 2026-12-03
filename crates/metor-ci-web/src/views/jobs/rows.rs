//! Jobs as list rows: the row a job gets in every list, its expanded detail, and the
//! jobs page's list delegate.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use gpui::{
    AnyElement, App, Context, Div, Entity, IntoElement, SharedString, Subscription, WeakEntity,
    Window, div, prelude::*, px,
};
use metor_ci_types::api::{JobSpecFilter, RunnerFilter};
use metor_ci_types::spec::{JobSpec, SpecRunRef};
use metor_ci_types::{Job, JobSpecId, Object, ProjectId, RunnerId, TaskCounts};
use metor_gpui::{CONTROL_RADIUS, List, ListDelegate, ListRow, MetaPill, state_badge, theme};

use crate::app::navigate;
use crate::project::{Here, Projects, here};
use crate::route::{JobRoute, Route, Within};
use crate::store::{Scope, Store, Stores};
use crate::tone::Tone;
use crate::views::common::{TimeStyle, button, format_duration, job_duration, muted};
use crate::views::job::graph::{task_duration, task_order};
use crate::views::jobs::JobsPage;
use crate::views::jobs::table::{Children, JobList, JobNode};
use crate::views::metadata::{nearest_repo, row_pills};

/// The Octicons folder glyph (bundled Nerd Font) a project badge leads with.
const PROJECT_GLYPH: &str = "\u{f413}";

/// The names and clock a job's row is labelled with.
#[derive(Clone)]
pub struct JobLabels {
    pub runners: HashMap<RunnerId, String>,
    pub specs: HashMap<JobSpecId, String>,
    /// Each spec's `git.repo`, so commits and PRs without one of their own still link (D151).
    pub spec_repos: HashMap<JobSpecId, String>,
    /// Each spec's project.
    pub spec_projects: HashMap<JobSpecId, ProjectId>,
    /// Project names, for the badges of the All view.
    pub projects: HashMap<ProjectId, String>,
    /// Each project's `git.repo`, the last link of the chain (plan 17 §7).
    pub project_repos: HashMap<ProjectId, String>,
    /// Whether rows carry their project's badge: in the All view, where projects mix.
    pub show_projects: bool,
    pub now: DateTime<Utc>,
    pub time: TimeStyle,
    pub theme: std::sync::Arc<metor_gpui::Theme>,
}

/// The runner and spec names a page labels its jobs with, kept live: the page re-renders when
/// either changes.
pub struct Names {
    runners: Entity<Store<metor_ci_types::Runner>>,
    specs: Entity<Store<JobSpec>>,
    _subscriptions: Vec<Subscription>,
}

impl Names {
    pub fn open<V: 'static>(cx: &mut Context<V>) -> Self {
        let runners = Stores::open(Scope::All(RunnerFilter::default()), cx);
        let specs = Stores::open(Scope::All(JobSpecFilter::default()), cx);
        let subscriptions = vec![
            cx.observe(&runners, |_, _, cx| cx.notify()),
            cx.observe(&specs, |_, _, cx| cx.notify()),
        ];
        Self {
            runners,
            specs,
            _subscriptions: subscriptions,
        }
    }

    /// Labels at the session's clock.
    pub fn labels(&self, cx: &App) -> JobLabels {
        JobLabels::new(self.runners.read(cx), self.specs.read(cx), cx)
    }
}

impl JobLabels {
    /// Jobs as row cards that each open the job, inside a page that scrolls; `empty` when
    /// there are none.
    pub fn job_rows<'a>(
        &self,
        id_prefix: &'static str,
        jobs: impl Iterator<Item = &'a Object<Job>>,
        empty: &str,
        cx: &App,
    ) -> Div {
        let theme = theme(cx);
        let cards: Vec<_> = jobs
            .map(|job| {
                let id = job.id;
                self.row(job)
                    .card((id_prefix, id.0 as usize), false, None, &theme)
                    .on_click(move |_, _, cx| navigate(Route::Job(JobRoute::new(id)), cx))
            })
            .collect();
        if cards.is_empty() && !empty.is_empty() {
            return div().text_color(muted(cx)).child(empty.to_owned());
        }
        div().flex().flex_col().gap(px(4.0)).children(cards)
    }

    /// Labels from the runners and specs stores, at the session's clock.
    pub fn new(runners: &Store<metor_ci_types::Runner>, specs: &Store<JobSpec>, cx: &App) -> Self {
        Self {
            runners: runners
                .items
                .iter()
                .map(|r| (r.id, r.name.clone()))
                .collect(),
            specs: specs.items.iter().map(|s| (s.id, s.name.clone())).collect(),
            spec_repos: specs
                .items
                .iter()
                .filter_map(|s| Some((s.id, nearest_repo([&s.spec.metadata])?)))
                .collect(),
            spec_projects: specs
                .items
                .iter()
                .filter_map(|s| Some((s.id, s.project?)))
                .collect(),
            projects: Projects::list(cx)
                .into_iter()
                .map(|p| (p.id, p.name))
                .collect(),
            project_repos: Projects::list(cx)
                .iter()
                .filter_map(|p| Some((p.id, nearest_repo([&p.spec.metadata])?)))
                .collect(),
            show_projects: *here(cx) == Here::All,
            now: crate::session::session(cx).now(),
            time: TimeStyle::from_settings(cx),
            theme: theme(cx),
        }
    }

    /// The repository an object's links use: its own `git.repo`, else its spec's, else its
    /// project's.
    pub fn repo(
        &self,
        metadata: &metor_ci_types::Metadata,
        run: Option<&SpecRunRef>,
        project: Option<ProjectId>,
    ) -> Option<String> {
        let project = project.or_else(|| self.spec_projects.get(&run?.spec).copied());
        nearest_repo([metadata])
            .or_else(|| self.spec_repos.get(&run?.spec).cloned())
            .or_else(|| self.project_repos.get(&project?).cloned())
    }

    /// The project badge rows carry in the All view (D166), first among their pills.
    pub fn project_pill(&self, project: Option<ProjectId>) -> Option<MetaPill> {
        if !self.show_projects {
            return None;
        }
        let id = project?;
        Some(MetaPill {
            glyph: Some(PROJECT_GLYPH.into()),
            text: self
                .projects
                .get(&id)
                .cloned()
                .unwrap_or_else(|| format!("project {id}"))
                .into(),
            accent: None,
            href: None,
            tooltip: Some("project".into()),
        })
    }

    /// Where the All view opens an object of `project`: in that project (D166). `None` keeps
    /// the page's projects.
    pub fn within(&self, project: Option<ProjectId>) -> Option<Within> {
        if !self.show_projects {
            return None;
        }
        Some(Within::Project(self.projects.get(&project?)?.clone()))
    }

    /// The project of a spec run, from its spec.
    pub fn run_project(&self, run: &SpecRunRef) -> Option<ProjectId> {
        self.spec_projects.get(&run.spec).copied()
    }

    /// A spec run as `release #3`, or `spec 4 #3` before the spec's name is known.
    pub fn run_label(&self, run: &SpecRunRef) -> String {
        match self.specs.get(&run.spec) {
            Some(name) => format!("{name} #{}", run.number),
            None => format!("spec {} #{}", run.spec, run.number),
        }
    }

    /// The row a job gets in a list: its state, name and run, its id and task progress, then
    /// its runner, duration and age.
    pub fn row(&self, job: &Object<Job>) -> ListRow {
        self.row_at(job, self.now)
    }

    /// Like [`row`](Self::row), computed against `now` instead of the snapshot clock.
    pub fn row_at(&self, job: &Object<Job>, now: DateTime<Utc>) -> ListRow {
        let kind = job.spec.state.kind();
        let mut meta = Vec::new();
        if let Some(r) = job.spec.state.ran_by() {
            meta.push(
                self.runners
                    .get(&r)
                    .cloned()
                    .unwrap_or_else(|| format!("runner #{r}"))
                    .into(),
            );
        }
        if let Some(d) = job_duration(&job.spec, now) {
            meta.push(format_duration(d).into());
        }
        let at = job.spec.state.finished_at().unwrap_or(job.created_at);
        meta.push(self.time.format(at, now).into());
        ListRow {
            state: Some(kind.tone()),
            tags: self
                .project_pill(job.project)
                .into_iter()
                .chain(row_pills(
                    &job.spec.metadata,
                    self.repo(&job.spec.metadata, job.spec.spec_run.as_ref(), job.project)
                        .as_deref(),
                    &self.theme,
                ))
                .collect(),
            badge: job.spec.spec_run.as_ref().map(|r| self.run_label(r).into()),
            subtitle: Some(
                format!(
                    "#{} · {} · {}",
                    job.id,
                    kind.label(),
                    progress(&job.spec.task_counts())
                )
                .into(),
            ),
            progress: job
                .spec
                .subtree
                .as_ref()
                .map(crate::views::common::progress_bar),
            meta,
            ..ListRow::new(job.name.clone())
        }
    }
}

/// Task counts as "2 running, 3 succeeded".
pub fn progress(counts: &TaskCounts) -> String {
    let parts: Vec<String> = [
        (counts.running, "running"),
        (counts.failed, "failed"),
        (counts.succeeded, "succeeded"),
        (counts.cancelled, "cancelled"),
        (counts.skipped, "skipped"),
        (counts.pending, "pending"),
    ]
    .into_iter()
    .filter(|&(n, _)| n > 0)
    .map(|(n, label)| format!("{n} {label}"))
    .collect();
    if parts.is_empty() {
        "no tasks".into()
    } else {
        parts.join(", ")
    }
}

/// A job's tasks as a wrapping strip of chips, each opening its log.
pub fn task_strip(job: &Object<Job>, now: DateTime<Utc>, cx: &App) -> Div {
    let theme = theme(cx);
    let id = job.id;
    task_order(&job.spec).into_iter().fold(
        div().flex().flex_row().flex_wrap().gap(px(6.0)),
        |strip, ix| {
            let task = &job.spec.tasks[ix];
            let tone = task.state.kind().tone();
            let route = Route::Job(JobRoute::new(id).with_task(Some(task.id.clone())));
            strip.child(
                div()
                    .id(SharedString::from(format!("task-{id}-{}", task.id)))
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(theme.bg_primary)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.selection_bg))
                    .child(state_badge(tone, 16.0, &theme))
                    .child(
                        div()
                            .text_color(theme.text_primary)
                            .child(task.display_name().to_owned()),
                    )
                    .children(
                        task_duration(task, now)
                            .map(|d| div().text_color(muted(cx)).child(format_duration(d))),
                    )
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        navigate(route.clone(), cx)
                    }),
            )
        },
    )
}

/// What an expanded job row shows: its tasks, then its child jobs.
pub fn job_detail(
    job: &Object<Job>,
    children: &Children,
    labels: &JobLabels,
    cx: &App,
) -> AnyElement {
    let now = labels.now;
    let kids = match children {
        Children::Loading => Some(div().text_color(muted(cx)).child("Loading child jobs…")),
        Children::Expanded(nodes) if !nodes.is_empty() => {
            Some(labels.job_rows("child-job", nodes.iter().map(|n| &n.job), "", cx))
        }
        _ => None,
    };
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(task_strip(job, now, cx))
        .children(kids)
        .into_any_element()
}

/// The jobs page's [`ListDelegate`]: the same job list as the table, as row cards.
pub struct JobListRows {
    page: WeakEntity<JobsPage>,
    list: JobList,
    labels: Option<JobLabels>,
}

impl JobListRows {
    pub fn new(page: WeakEntity<JobsPage>) -> Self {
        Self {
            page,
            list: JobList {
                status: crate::store::Status::Loading,
                jobs: Vec::new(),
                more: None,
                empty: "",
            },
            labels: None,
        }
    }

    pub fn set_list(&mut self, list: JobList, labels: JobLabels) {
        self.list = list;
        self.labels = Some(labels);
    }

    /// Opens row `ix`'s job, as `enter` does.
    pub fn open_row(&self, ix: usize, cx: &mut App) {
        if let Some(node) = self.list.jobs.get(ix) {
            navigate(Route::Job(JobRoute::new(node.job.id)), cx);
        }
    }

    fn node(&self, ix: usize) -> &JobNode {
        &self.list.jobs[ix]
    }
}

impl ListDelegate for JobListRows {
    fn rows_count(&self) -> usize {
        self.list.jobs.len()
    }

    fn menu(
        &mut self,
        ix: usize,
        position: gpui::Point<gpui::Pixels>,
        _window: &mut Window,
        cx: &mut Context<List<Self>>,
    ) {
        let target = crate::views::menus::Target::job(&self.node(ix).job);
        crate::views::menus::open(target, position, cx);
    }

    fn actions(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<List<Self>>,
    ) -> Option<AnyElement> {
        let job = &self.node(ix).job;
        let key = format!("job-actions-{}", job.id);
        Some(crate::views::menus::row_actions(
            &key,
            crate::views::menus::Target::job(job),
            cx,
        ))
    }

    fn row(&self, ix: usize, cx: &App) -> ListRow {
        let node = self.node(ix);
        let Some(labels) = &self.labels else {
            return ListRow::new(node.job.name.clone());
        };
        let now = crate::session::session(cx).now();
        ListRow {
            expanded: Some(matches!(
                node.children,
                Children::Loading | Children::Expanded(_)
            )),
            ..labels.row_at(&node.job, now)
        }
    }

    fn detail(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<List<Self>>,
    ) -> Option<AnyElement> {
        let mut labels = self.labels.clone()?;
        labels.now = crate::session::session(cx).now();
        let node = &self.list.jobs[ix];
        Some(job_detail(&node.job, &node.children, &labels, cx))
    }

    fn open(&mut self, ix: usize, _window: &mut Window, cx: &mut Context<List<Self>>) {
        navigate(Route::Job(JobRoute::new(self.node(ix).job.id)), cx);
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<List<Self>>) {
        let id = self.node(ix).job.id;
        if let Some(page) = self.page.upgrade() {
            page.update(cx, |page, cx| page.toggle_children(id, cx));
        }
    }

    fn empty(&self) -> Option<SharedString> {
        match self.list.status {
            crate::store::Status::Loading => Some("Loading…".into()),
            _ => Some(self.list.empty.into()),
        }
    }

    fn footer(&mut self, _window: &mut Window, cx: &mut Context<List<Self>>) -> Option<AnyElement> {
        let busy = self.list.more?;
        let page = self.page.clone();
        let label = if busy { "Loading…" } else { "Load more" };
        Some(
            div()
                .child(button("list-more", label, cx).on_click(move |_, _, cx| {
                    if let Some(page) = page.upgrade() {
                        page.update(cx, |page, cx| page.load_more(cx));
                    }
                }))
                .into_any_element(),
        )
    }
}
