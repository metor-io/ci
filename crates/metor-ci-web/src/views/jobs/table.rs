//! The jobs table: active and finished jobs in one list, newest first, with their children
//! nested beneath, in one virtualized [`Table`].

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use gpui::{
    AnyElement, App, Context, Div, IntoElement, MouseButton, MouseDownEvent, Pixels, SharedString,
    Stateful, WeakEntity, Window, div, prelude::*, px, relative,
};
use metor_ci_types::{Job, JobId, JobStateKind, Object, RunnerId, Task, TaskCounts};
use metor_gpui::motion::SECTION_SLIDE;
use metor_gpui::row::PILL_RADIUS;
use metor_gpui::{
    CONTROL_RADIUS, Column, ColumnSort, Fade, Icon, StateTone, Table, TableDelegate, Theme,
    state_badge, theme,
};

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::session;
use crate::store::Status;
use crate::tone::Tone;
use crate::views::common::{TimeStyle, format_duration, job_duration, link, muted, pill};
use crate::views::job::graph::{task_duration, task_order};
use crate::views::jobs::JobsPage;
use crate::views::jobs::filters::Suggestion;

/// The jobs the table lists: active and finished root jobs together, newest first.
#[derive(Clone)]
pub struct JobList {
    pub status: Status,
    pub jobs: Vec<JobNode>,
    /// `Some(busy)` when more pages exist; `busy` while one is loading.
    pub more: Option<bool>,
    /// The note shown when the list is empty.
    pub empty: &'static str,
}

/// A job and, once its row is expanded, its children.
#[derive(Clone)]
pub struct JobNode {
    pub job: Object<Job>,
    pub children: Children,
}

/// The state of a row's disclosure arrow.
#[derive(Clone)]
pub enum Children {
    /// Too deep to expand; the row links to the job instead.
    None,
    Collapsed,
    Loading,
    Expanded(Vec<JobNode>),
}

/// One rendered row.
enum Row {
    Job {
        job: Box<Object<Job>>,
        depth: usize,
        /// `None` when the row has no arrow.
        expanded: Option<bool>,
    },
    /// A task of an expanded job, listed before its child jobs.
    Task {
        job: JobId,
        task: Box<Task>,
        depth: usize,
    },
    Note {
        text: SharedString,
        depth: usize,
    },
    More {
        busy: bool,
    },
}

/// Column indices.
const ARROW: usize = 0;
const STATE: usize = 1;
const ID: usize = 2;
const NAME: usize = 3;
const TASKS: usize = 4;
const RUNNER: usize = 5;
const STARTED: usize = 6;
const DURATION: usize = 7;
const ACTIONS: usize = 8;

/// The [`TableDelegate`] of the jobs table. The page hands it the job list; it flattens it into
/// rows, applying the column sort within each level.
pub struct JobRows {
    page: WeakEntity<JobsPage>,
    list: JobList,
    rows: Vec<Row>,
    dirty: bool,
    sort: Option<(usize, ColumnSort)>,
    pub runner_names: HashMap<RunnerId, String>,
    /// The selected row, moved with `j` and `k`.
    selected: Option<usize>,
    now: DateTime<Utc>,
    time: Option<TimeStyle>,
    row_height: f32,
    /// The fade-in of each child row shown, so a parent's children appear gently as it
    /// expands.
    child_fades: HashMap<JobId, Fade>,
}

impl JobRows {
    pub fn new(page: WeakEntity<JobsPage>) -> Self {
        Self {
            page,
            list: JobList {
                status: Status::Loading,
                jobs: Vec::new(),
                more: None,
                empty: "",
            },
            rows: Vec::new(),
            dirty: true,
            sort: None,
            runner_names: HashMap::new(),
            selected: None,
            now: DateTime::default(),
            time: None,
            row_height: 30.0,
            child_fades: HashMap::new(),
        }
    }

    pub fn set_list(&mut self, list: JobList) {
        self.list = list;
        self.dirty = true;
    }

    /// Moves the selection `by` job rows, skipping notes.
    pub fn select_next(&mut self, by: isize) -> Option<usize> {
        self.flatten();
        let jobs: Vec<usize> = (0..self.rows.len())
            .filter(|&ix| matches!(self.rows[ix], Row::Job { .. }))
            .collect();
        if jobs.is_empty() {
            return None;
        }
        let at = self
            .selected
            .and_then(|sel| jobs.iter().position(|&ix| ix == sel));
        let next = match at {
            None if by > 0 => 0,
            None => jobs.len() - 1,
            Some(at) => (at as isize + by).clamp(0, jobs.len() as isize - 1) as usize,
        };
        self.selected = Some(jobs[next]);
        self.selected
    }

    /// The ids of the top-level jobs, in order.
    pub fn job_ids(&self) -> Vec<JobId> {
        self.list.jobs.iter().map(|n| n.job.id).collect()
    }

    /// The top-level job `id`, as last listed.
    pub fn job(&self, id: JobId) -> Option<&Object<Job>> {
        self.list
            .jobs
            .iter()
            .map(|n| &n.job)
            .find(|job| job.id == id)
    }

    /// Returns the rendered job and task rows as `#id` or a task key with their indentation depth.
    pub fn rows(&self) -> Vec<(String, usize)> {
        self.rows
            .iter()
            .filter_map(|row| match row {
                Row::Job { job, depth, .. } => Some((format!("#{}", job.id), *depth)),
                Row::Task { task, depth, .. } => Some((task.id.as_str().to_string(), *depth)),
                Row::Note { .. } | Row::More { .. } => None,
            })
            .collect()
    }

    /// Returns the jobs as `(id, depth)` in pre-order, with expanded children after their parent.
    pub fn tree(&self) -> Vec<(JobId, usize)> {
        fn walk(nodes: &[JobNode], depth: usize, out: &mut Vec<(JobId, usize)>) {
            for node in nodes {
                out.push((node.job.id, depth));
                if let Children::Expanded(children) = &node.children {
                    walk(children, depth + 1, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.list.jobs, 0, &mut out);
        out
    }

    /// The selected job.
    pub fn selected_job(&self) -> Option<JobId> {
        match self.rows.get(self.selected?)? {
            Row::Job { job, .. } => Some(job.id),
            _ => None,
        }
    }

    fn flatten(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let selected = self.selected_job();
        self.rows.clear();
        let list = &self.list;
        let note = match &list.status {
            Status::Loading if list.jobs.is_empty() => Some("Loading".into()),
            Status::Failed(e) => Some(format!("Failed to load jobs: {e}").into()),
            Status::Reconnecting => Some("Reconnecting".into()),
            _ if list.jobs.is_empty() => Some(list.empty.into()),
            _ => None,
        };
        if let Some(text) = note {
            self.rows.push(Row::Note { text, depth: 0 });
        }
        push_nodes(&mut self.rows, &list.jobs, 0, self.sort, &self.runner_names);
        if let Some(busy) = list.more {
            self.rows.push(Row::More { busy });
        }
        self.selected = selected.and_then(|id| {
            self.rows
                .iter()
                .position(|row| matches!(row, Row::Job { job, .. } if job.id == id))
        });
        let children: HashSet<JobId> = self
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Job { job, depth, .. } if *depth > 0 => Some(job.id),
                _ => None,
            })
            .collect();
        self.child_fades.retain(|id, _| children.contains(id));
        for id in children {
            self.child_fades
                .entry(id)
                .or_insert_with(|| Fade::entrance(SECTION_SLIDE));
        }
    }
}

/// Appends `nodes` at `depth`, sorted by `sort`, each followed by its children.
fn push_nodes(
    rows: &mut Vec<Row>,
    nodes: &[JobNode],
    depth: usize,
    sort: Option<(usize, ColumnSort)>,
    runners: &HashMap<RunnerId, String>,
) {
    let mut order: Vec<&JobNode> = nodes.iter().collect();
    if let Some((col, dir)) = sort.filter(|(_, dir)| *dir != ColumnSort::Default) {
        order.sort_by(|a, b| {
            let (a, b) = (&a.job, &b.job);
            let ord = match col {
                STATE => a
                    .spec
                    .state
                    .kind()
                    .as_str()
                    .cmp(b.spec.state.kind().as_str()),
                NAME => a.name.cmp(&b.name),
                RUNNER => {
                    let name =
                        |j: &Object<Job>| j.spec.state.ran_by().and_then(|r| runners.get(&r));
                    name(a).cmp(&name(b))
                }
                STARTED => a.spec.state.started_at().cmp(&b.spec.state.started_at()),
                DURATION => {
                    let d = |j: &Object<Job>| {
                        j.spec.state.started_at().map(|s| {
                            j.spec
                                .state
                                .finished_at()
                                .unwrap_or(DateTime::<Utc>::MAX_UTC)
                                - s
                        })
                    };
                    d(a).cmp(&d(b))
                }
                _ => a.id.cmp(&b.id),
            };
            if dir == ColumnSort::Descending {
                ord.reverse()
            } else {
                ord
            }
        });
    }
    for node in order {
        let expanded = match &node.children {
            Children::None => None,
            Children::Collapsed => Some(false),
            Children::Loading | Children::Expanded(_) => Some(true),
        };
        rows.push(Row::Job {
            job: Box::new(node.job.clone()),
            depth,
            expanded,
        });
        if matches!(node.children, Children::Loading | Children::Expanded(_)) {
            let spec = &node.job.spec;
            rows.extend(task_order(spec).into_iter().map(|i| Row::Task {
                job: node.job.id,
                task: Box::new(spec.tasks[i].clone()),
                depth: depth + 1,
            }));
        }
        match &node.children {
            Children::Loading => rows.push(Row::Note {
                text: "Loading child jobs".into(),
                depth: depth + 1,
            }),
            Children::Expanded(children) => push_nodes(rows, children, depth + 1, sort, runners),
            Children::None | Children::Collapsed => {}
        }
    }
}

/// A cell's content box.
fn cell() -> Div {
    div()
        .h_full()
        .px(px(10.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .overflow_hidden()
}

/// Opacity of a progress segment's fill. It's stronger than an accent pill's, since a segment
/// has no border of its own to carry its color.
const SEGMENT_FILL: f32 = 0.7;

/// A task progress bar: one rounded, bordered track holding a flush segment per task state,
/// sized by its count.
///
/// Segments are flat fills with no gaps between them. gpui clips children to a rectangle, so the
/// first and last segments round their outer corners to the track's inner radius themselves.
pub fn progress_bar(counts: &TaskCounts, cx: &App) -> Div {
    let theme = theme(cx);
    let total = counts.total();
    // The order of the list's bars: finished, then running, then waiting (D178, D216).
    let segments: Vec<_> = [
        (counts.succeeded, StateTone::Success),
        (counts.allowed, StateTone::Allowed),
        (counts.failed, StateTone::Failure),
        (counts.cancelled, StateTone::Cancelled),
        (counts.skipped, StateTone::Skipped),
        (counts.running, StateTone::Active),
        (counts.pending, StateTone::Queued),
    ]
    .into_iter()
    .filter(|&(count, _)| count > 0)
    .collect();
    let inner = px(PILL_RADIUS - 1.0);
    let last = segments.len().saturating_sub(1);
    div()
        .flex()
        .flex_row()
        .w_full()
        .h(px(8.0))
        .rounded(px(PILL_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
        .bg(theme.bg_primary)
        .children(segments.into_iter().enumerate().map(|(ix, (count, tone))| {
            let mut segment = div()
                .h_full()
                .min_w(px(2.0))
                .w(relative(count as f32 / total as f32))
                .bg(Theme::dim(theme.state_color(tone), SEGMENT_FILL));
            if ix == 0 {
                segment = segment.rounded_l(inner);
            }
            if ix == last {
                segment = segment.rounded_r(inner);
            }
            segment
        }))
}

impl TableDelegate for JobRows {
    fn columns(&self) -> Vec<Column> {
        vec![
            Column::new("", 28.0).resizable(false).min_width(28.0),
            Column::new("State", 120.0).sortable().min_width(100.0),
            Column::new("#", 70.0).sortable().min_width(56.0),
            Column::new("Name", 220.0)
                .sortable()
                .flex()
                .min_width(180.0),
            Column::new("Tasks", 140.0).min_width(110.0),
            Column::new("Runner", 120.0).sortable().min_width(90.0),
            Column::new("Started", 120.0).sortable().min_width(90.0),
            Column::new("Duration", 90.0).sortable().min_width(70.0),
            Column::new("", 120.0).resizable(false),
        ]
    }

    fn rows_count(&self) -> usize {
        self.rows.len()
    }

    fn row_height(&self) -> Pixels {
        px(self.row_height)
    }

    fn before_render(&mut self, cx: &mut Context<Table<Self>>) {
        self.now = session(cx).now();
        self.time = Some(TimeStyle::from_settings(cx));
        self.row_height = crate::settings::settings(cx).density.row_height();
        self.flatten();
    }

    fn row_tint(&self, row_ix: usize, cx: &App) -> Option<gpui::Hsla> {
        let theme = theme(cx);
        match self.rows.get(row_ix)? {
            _ if self.selected == Some(row_ix) => Some(theme.selection_bg),
            _ => None,
        }
    }

    fn render_cell(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        window: &mut Window,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        match &self.rows[row_ix] {
            Row::Note { text, depth } => {
                if col_ix != NAME {
                    return cell().into_any_element();
                }
                cell()
                    .pl(px(10.0 + 16.0 * *depth as f32))
                    .text_color(muted(cx))
                    .child(text.clone())
                    .into_any_element()
            }
            Row::More { busy } => {
                if col_ix != NAME {
                    return cell().into_any_element();
                }
                let label = if *busy { "Loading" } else { "Load more" };
                let page = self.page.clone();
                cell()
                    .id(("more", row_ix))
                    .cursor_pointer()
                    .text_color(theme.state_color(StateTone::Active))
                    .hover(|s| s.underline())
                    .child(label)
                    .on_click(move |_, _, cx| {
                        if let Some(page) = page.upgrade() {
                            page.update(cx, |page, cx| page.load_more(cx));
                        }
                    })
                    .into_any_element()
            }
            Row::Task { job, task, depth } => {
                self.render_task_cell(*job, task, *depth, row_ix, col_ix, cx)
            }
            Row::Job {
                job,
                depth,
                expanded,
            } => {
                let id = job.id;
                let cell = self.render_job_cell(job, *depth, *expanded, row_ix, col_ix, cx);
                match self.child_fades.get_mut(&id) {
                    Some(fade) => div()
                        .size_full()
                        .opacity(fade.opacity(window, cx))
                        .child(cell)
                        .into_any_element(),
                    None => cell,
                }
            }
        }
    }

    fn sort_column(&mut self, col_ix: usize, sort: ColumnSort, cx: &mut Context<Table<Self>>) {
        self.sort = Some((col_ix, sort));
        self.dirty = true;
        cx.notify();
    }
}

impl JobRows {
    /// A task row: its state, key, start and duration. Every cell opens its log.
    fn render_task_cell(
        &self,
        job: JobId,
        task: &Task,
        depth: usize,
        row_ix: usize,
        col_ix: usize,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        let route = JobRoute::new(job).with_task(Some(task.id.clone()));
        let clickable = |content: Div| -> AnyElement {
            let route = route.clone();
            content
                .id(("task-cell", row_ix * 16 + col_ix))
                .cursor_pointer()
                .on_click(move |_, _, cx| navigate(Route::Job(route.clone()), cx))
                .into_any_element()
        };
        let time = self.time.unwrap_or(TimeStyle {
            relative: true,
            offset: None,
        });
        match col_ix {
            STATE => clickable(cell().child(pill(task.state.kind(), cx))),
            NAME => clickable(
                cell()
                    .pl(px(10.0 + 16.0 * depth as f32))
                    .text_color(theme(cx).text_secondary)
                    .child(div().truncate().child(task.id.as_str().to_string())),
            ),
            STARTED => {
                let text = task
                    .state
                    .started_at()
                    .map_or("—".to_string(), |at| time.format(at, self.now));
                clickable(cell().text_color(muted(cx)).child(text))
            }
            DURATION => {
                let text = task_duration(task, self.now).map_or("—".to_string(), format_duration);
                clickable(cell().child(text))
            }
            _ => cell().into_any_element(),
        }
    }

    fn render_job_cell(
        &self,
        job: &Object<Job>,
        depth: usize,
        expanded: Option<bool>,
        row_ix: usize,
        col_ix: usize,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        let id = job.id;
        let state = &job.spec.state;
        let open = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            navigate(Route::Job(JobRoute::new(id)), cx);
        };
        let clickable = |content: Div| -> Stateful<Div> {
            content
                .id(("job-cell", row_ix * 16 + col_ix))
                .cursor_pointer()
                .on_click(open)
        };
        let page = self.page.clone();
        let target = crate::views::menus::Target::job(job);
        // A right click on a value offers the row's menu (D181), then to filter by the value.
        let suggest = move |suggestion: Suggestion| {
            let page = page.clone();
            let target = target.clone();
            move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                if let Some(page) = page.upgrade() {
                    page.update(cx, |page, cx| {
                        page.open_filter_menu(
                            Some(event.position),
                            Some(suggestion.clone()),
                            Some(target.clone()),
                            cx,
                        )
                    });
                }
            }
        };
        let time = self.time.unwrap_or(TimeStyle {
            relative: true,
            offset: None,
        });
        match col_ix {
            ARROW => match expanded {
                None => cell().into_any_element(),
                Some(open) => {
                    let page = self.page.clone();
                    let icon = if open {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    };
                    cell()
                        .id(("arrow", row_ix))
                        .justify_center()
                        .px(px(0.0))
                        .cursor_pointer()
                        .child(icon.svg(12.0, theme.text_secondary))
                        .on_click(move |_, _, cx| {
                            if let Some(page) = page.upgrade() {
                                page.update(cx, |page, cx| page.toggle_children(id, cx));
                            }
                        })
                        .into_any_element()
                }
            },
            // A tile and the word: rows carry the tile (D210), and the column sorts by state.
            STATE => clickable(
                cell()
                    .gap(px(6.0))
                    .child(state_badge(crate::tone::job_tone(&job.spec), 16.0, &theme))
                    .child(
                        div()
                            .text_color(theme.text_secondary)
                            .child(state.kind().label()),
                    ),
            )
            .on_mouse_down(MouseButton::Right, suggest(Suggestion::State(state.kind())))
            .into_any_element(),
            ID => clickable(cell().text_color(muted(cx)).child(format!("#{id}")))
                .on_mouse_down(MouseButton::Right, suggest(Suggestion::Parent(id)))
                .into_any_element(),
            NAME => clickable(
                cell()
                    .pl(px(10.0 + 16.0 * depth as f32))
                    .text_color(theme.text_primary)
                    .child(div().truncate().child(job.name.clone())),
            )
            .on_mouse_down(
                MouseButton::Right,
                suggest(Suggestion::Name(job.name.clone())),
            )
            .into_any_element(),
            TASKS => {
                let counts = job.spec.task_counts();
                let total = job.spec.tasks.len();
                let done = counts.finished();
                clickable(
                    cell()
                        .child(div().flex_1().child(progress_bar(&counts, cx)))
                        .child(
                            div()
                                .flex_none()
                                .text_color(muted(cx))
                                .child(format!("{done}/{total}")),
                        ),
                )
                .into_any_element()
            }
            RUNNER => match state.ran_by() {
                Some(r) => {
                    let (label, target) = self.runner_names.get(&r).map_or_else(
                        || (format!("#{r}"), r.to_string()),
                        |n| (n.clone(), n.clone()),
                    );
                    cell()
                        .on_mouse_down(
                            MouseButton::Right,
                            suggest(Suggestion::Runner(target.clone())),
                        )
                        .child(link(("runner", row_ix), label, Route::Runner(target), cx))
                        .into_any_element()
                }
                None => cell().text_color(muted(cx)).child("—").into_any_element(),
            },
            STARTED => {
                let text = state
                    .started_at()
                    .map_or("—".to_string(), |at| time.format(at, self.now));
                clickable(cell().text_color(muted(cx)).child(text)).into_any_element()
            }
            DURATION => {
                let text =
                    job_duration(&job.spec, self.now).map_or("—".to_string(), format_duration);
                clickable(cell().child(text)).into_any_element()
            }
            ACTIONS => self.render_actions(job, row_ix, cx),
            _ => cell().into_any_element(),
        }
    }

    fn render_actions(
        &self,
        job: &Object<Job>,
        row_ix: usize,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        let id = job.id;
        let kind = job.spec.state.kind();
        let action = |name: &'static str, icon: Icon, tooltip: &'static str| {
            div()
                .id((name, row_ix))
                .size(px(22.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(CONTROL_RADIUS))
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg))
                .tooltip(move |_, cx| metor_gpui::TooltipText::build(tooltip.into(), cx))
                .child(icon.svg(13.0, theme.text_secondary))
        };
        let mut actions = cell().gap(px(2.0));
        if !kind.is_terminal() && kind != JobStateKind::Cancelling {
            let page = self.page.clone();
            actions = actions.child(action("cancel", Icon::Cancel, "Cancel").on_click(
                move |_, _, cx| {
                    if let Some(page) = page.upgrade() {
                        page.update(cx, |page, cx| page.ask_cancel(id, cx));
                    }
                },
            ));
        }
        // Only a finished job can be re-run (D221).
        if kind.is_terminal() {
            let page = self.page.clone();
            actions = actions.child(action("rerun", Icon::Rerun, "Re-run").on_click(
                move |_, _, cx| {
                    if let Some(page) = page.upgrade() {
                        page.update(cx, |page, cx| page.rerun(id, cx));
                    }
                },
            ));
        }
        actions.into_any_element()
    }
}
