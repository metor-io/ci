//! The jobs page: active and finished root jobs in one list, newest first, with children
//! nested under their parent.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{
    Anchor, AnyElement, Context, Entity, IntoElement, MouseButton, MouseDownEvent, Pixels, Point,
    Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_ci_types::api::{JobFilter, RunnerFilter};
use metor_ci_types::{Job, JobId, JobStateKind, Object, Runner, RunnerId};
use metor_gpui::menu::{floating, menu_card, menu_heading, menu_item, menu_separator};
use metor_gpui::row::PILL_RADIUS;
use metor_gpui::{Icon, List, Modal, StateTone, Table, theme};

use crate::actions;
use crate::app::{History, navigate, navigate_with};
use crate::route::{JobRoute, JobsFilter, Route};
use crate::settings::{ListView, settings};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{button, message, view_selector};
use crate::views::jobs::filters::{FilterBar, FilterChanged, Suggestion, active_filters};
use crate::views::jobs::rows::{JobLabels, JobListRows};
use crate::views::jobs::table::{Children, JobList, JobNode, JobRows};

/// The states of the active section, in lifecycle order.
pub const ACTIVE: [JobStateKind; 6] = [
    JobStateKind::Blocked,
    JobStateKind::Pending,
    JobStateKind::Claimed,
    JobStateKind::Running,
    JobStateKind::Cancelling,
    JobStateKind::Waiting,
];

/// How deep children nest before rows link to the job instead.
const MAX_DEPTH: usize = 2;

/// The two section queries for a page filter, `None` where the filter's states leave a section
/// empty. `ran_by` is the resolved runner filter.
pub fn section_filters(
    filter: &JobsFilter,
    ran_by: Option<RunnerId>,
    project: Option<metor_ci_types::ProjectId>,
) -> (Option<JobFilter>, Option<JobFilter>) {
    let base = JobFilter {
        project,
        parent: filter.parent,
        root: filter.parent.is_none().then_some(true),
        name: filter.name.clone(),
        ran_by,
        meta: filter.meta.clone().into_iter().collect(),
        ..Default::default()
    };
    let section = |states: &[JobStateKind]| {
        let states: Vec<JobStateKind> = states
            .iter()
            .copied()
            .filter(|s| filter.states.is_empty() || filter.states.contains(s))
            .collect();
        (!states.is_empty()).then(|| JobFilter {
            state: Some(states),
            ..base.clone()
        })
    };
    (section(&ACTIVE), section(JobStateKind::TERMINAL))
}

/// An open filter inspector.
struct FilterMenu {
    /// Where a right click opened it; `None` under the Filter button.
    at: Option<Point<Pixels>>,
    /// The filter offered for the right-clicked value.
    suggestion: Option<Suggestion>,
    /// The right-clicked row's job, whose menu items come first (D181).
    job: Option<crate::views::menus::Target>,
}

/// The jobs page.
pub struct JobsPage {
    filter: JobsFilter,
    active: Option<Entity<Store<Job>>>,
    finished: Option<Entity<Store<Job>>>,
    runners: Entity<Store<Runner>>,
    /// Spec names, for the run badges.
    specs: Entity<Store<metor_ci_types::spec::JobSpec>>,
    /// Child stores of expanded rows, by parent.
    children: HashMap<JobId, Entity<Store<Job>>>,
    table: Entity<Table<JobRows>>,
    list: Entity<List<JobListRows>>,
    filter_bar: Entity<FilterBar>,
    /// The filter inspector, while it is open.
    filter_menu: Option<FilterMenu>,
    /// How many times the filter inspector has opened, keying its entrance.
    filter_menus: usize,
    /// Where the press that last closed the inspector from outside landed, so the same press
    /// on the Filter button doesn't reopen it.
    filter_closed_at: Option<Point<Pixels>>,
    /// A runner filter naming no runner.
    unknown_runner: bool,
    /// The job a cancel is being confirmed for.
    confirm: Option<JobId>,
    error: Option<SharedString>,
    subscriptions: Vec<Subscription>,
    _filter_changed: Subscription,
    _tick: Task<()>,
}

impl JobsPage {
    pub fn new(filter: JobsFilter, cx: &mut Context<Self>) -> Self {
        let runners = Stores::open(Scope::All(RunnerFilter::default()), cx);
        let page = cx.entity().downgrade();
        let specs = Stores::open(
            Scope::All(metor_ci_types::api::JobSpecFilter::default()),
            cx,
        );
        let table = cx.new(|_| Table::new(JobRows::new(page.clone())));
        let list = cx.new(|cx| List::new(JobListRows::new(page), cx));
        // Durations of running jobs grow, so redraw once a second.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.has_running(cx) {
                        this.table.update(cx, |_, cx| cx.notify());
                        this.list.update(cx, |_, cx| cx.notify());
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        });
        let filter_bar = cx.new(|cx| FilterBar::new(filter.clone(), cx));
        let filter_changed = cx.subscribe(&filter_bar, |this, _, FilterChanged(filter), cx| {
            this.filter_menu = None;
            navigate_with(Route::Jobs(filter.clone()), History::Replace, cx);
        });
        let mut page = Self {
            filter,
            active: None,
            finished: None,
            runners,
            specs,
            children: HashMap::new(),
            table,
            list,
            filter_bar,
            filter_menu: None,
            filter_menus: 0,
            filter_closed_at: None,
            unknown_runner: false,
            confirm: None,
            error: None,
            subscriptions: Vec::new(),
            _filter_changed: filter_changed,
            _tick: tick,
        };
        page.open_sections(cx);
        page
    }

    pub fn filter(&self) -> &JobsFilter {
        &self.filter
    }

    /// Shows `filter`, reopening the section stores when it changed.
    pub fn set_filter(&mut self, filter: JobsFilter, cx: &mut Context<Self>) {
        if self.filter == filter {
            return;
        }
        self.filter_bar
            .update(cx, |bar, cx| bar.set_filter(filter.clone(), cx));
        self.filter = filter;
        self.children.clear();
        self.open_sections(cx);
    }

    fn open_sections(&mut self, cx: &mut Context<Self>) {
        let ran_by = match &self.filter.runner {
            None => None,
            Some(name) => {
                let runners = self.runners.read(cx);
                let found = runners.items.iter().find(|r| r.name == *name).map(|r| r.id);
                let loading = runners.status == Status::Loading;
                if found.is_none() {
                    // Before the runner list loads, the runner's observer retries.
                    self.unknown_runner = !loading;
                    self.active = None;
                    self.finished = None;
                    self.resubscribe(cx);
                    return;
                }
                found
            }
        };
        self.unknown_runner = false;
        let (active, finished) =
            section_filters(&self.filter, ran_by, crate::project::here(cx).id());
        self.active = active.map(|f| Stores::open(Scope::All(f), cx));
        self.finished = finished.map(|f| Stores::open(Scope::Paged(f), cx));
        self.resubscribe(cx);
    }

    fn resubscribe(&mut self, cx: &mut Context<Self>) {
        let mut subscriptions = vec![cx.observe(&self.runners, |this, _, cx| {
            if this.filter.runner.is_some() && this.active.is_none() && this.finished.is_none() {
                this.open_sections(cx);
            }
            this.sync(cx);
        })];
        subscriptions.push(cx.observe(&self.specs, |this, _, cx| this.sync(cx)));
        let stores = self
            .active
            .iter()
            .chain(&self.finished)
            .chain(self.children.values());
        for store in stores {
            subscriptions.push(cx.observe(store, |this, _, cx| this.sync(cx)));
        }
        self.subscriptions = subscriptions;
        self.sync(cx);
    }

    fn has_running(&self, cx: &Context<Self>) -> bool {
        self.active.as_ref().is_some_and(|store| {
            store
                .read(cx)
                .items
                .iter()
                .any(|j| j.spec.state.started_at().is_some())
        })
    }

    /// The nodes of `store`'s jobs at `depth`, with expanded children filled in.
    fn nodes(&self, store: &Entity<Store<Job>>, depth: usize, cx: &Context<Self>) -> Vec<JobNode> {
        store
            .read(cx)
            .items
            .iter()
            .map(|job| JobNode {
                children: self.children_of(job.id, depth, cx),
                job: job.clone(),
            })
            .collect()
    }

    fn children_of(&self, id: JobId, depth: usize, cx: &Context<Self>) -> Children {
        if depth >= MAX_DEPTH {
            return Children::None;
        }
        match self.children.get(&id) {
            None => Children::Collapsed,
            Some(store) if store.read(cx).status == Status::Loading => Children::Loading,
            Some(store) => Children::Expanded(self.nodes(store, depth + 1, cx)),
        }
    }

    /// The root jobs of both stores, newest first. A job moving from active to finished can
    /// sit in both stores for a moment; the finished copy is the newer one.
    fn merged_jobs(&self, cx: &Context<Self>) -> Vec<Object<Job>> {
        let mut jobs: Vec<Object<Job>> = Vec::new();
        let mut seen = HashSet::new();
        for store in self.finished.iter().chain(&self.active) {
            for job in store.read(cx).items.iter() {
                if seen.insert(job.id) {
                    jobs.push(job.clone());
                }
            }
        }
        jobs.sort_by_key(|job| std::cmp::Reverse(job.id));
        jobs
    }

    /// The table's list: the merged jobs, the stores' combined status, and whether the finished
    /// store has more pages.
    fn job_list(&self, cx: &Context<Self>) -> JobList {
        let statuses: Vec<Status> = self
            .active
            .iter()
            .chain(&self.finished)
            .map(|store| store.read(cx).status.clone())
            .collect();
        let status = statuses
            .iter()
            .find(|s| matches!(s, Status::Failed(_)))
            .or_else(|| statuses.iter().find(|s| **s == Status::Loading))
            .or_else(|| statuses.iter().find(|s| **s == Status::Reconnecting))
            .cloned()
            .unwrap_or(Status::Live);
        let more = self.finished.as_ref().and_then(|store| {
            let store = store.read(cx);
            store.has_more().then_some(store.busy)
        });
        let jobs = self
            .merged_jobs(cx)
            .into_iter()
            .map(|job| JobNode {
                children: self.children_of(job.id, 0, cx),
                job,
            })
            .collect();
        JobList {
            status,
            jobs,
            more,
            empty: "No jobs",
        }
    }

    /// Rebuilds the table and list views from the stores.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let list = self.job_list(cx);
        let labels = JobLabels::new(self.runners.read(cx), self.specs.read(cx), cx);
        let names = labels.runners.clone();
        self.table.update(cx, |table, cx| {
            let rows = table.delegate_mut();
            rows.set_list(list.clone());
            rows.runner_names = names;
            cx.notify();
        });
        self.list.update(cx, |l, cx| {
            l.delegate_mut().set_list(list, labels);
            cx.notify();
        });
        cx.notify();
    }

    /// Expands or collapses `id`'s children.
    pub fn toggle_children(&mut self, id: JobId, cx: &mut Context<Self>) {
        match self.children.remove(&id) {
            // Collapsing a parent also closes its expanded children.
            Some(store) => {
                let children: Vec<JobId> = store.read(cx).items.iter().map(|j| j.id).collect();
                for child in children {
                    self.children.remove(&child);
                }
            }
            None => {
                let filter = JobFilter {
                    parent: Some(id),
                    ..Default::default()
                };
                self.children
                    .insert(id, Stores::open(Scope::All(filter), cx));
            }
        }
        self.resubscribe(cx);
    }

    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = &self.finished {
            store.update(cx, |store, cx| store.load_more(cx));
        }
    }

    pub fn ask_cancel(&mut self, id: JobId, cx: &mut Context<Self>) {
        self.confirm = Some(id);
        cx.notify();
    }

    fn job_state(&self, id: JobId, cx: &Context<Self>) -> Option<JobStateKind> {
        self.active
            .iter()
            .chain(&self.finished)
            .chain(self.children.values())
            .find_map(|store| store.read(cx).items.get(id).map(|j| j.spec.state.kind()))
    }

    fn confirm_cancel(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.confirm.take() else {
            return;
        };
        let task = actions::cancel(id, cx);
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                this.update(cx, |this, cx| {
                    this.error = Some(format!("Couldn't cancel #{id}: {e}").into());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    pub fn rerun(&mut self, id: JobId, cx: &mut Context<Self>) {
        let task = actions::rerun(id, true, cx);
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                this.update(cx, |this, cx| {
                    this.error = Some(format!("Couldn't re-run #{id}: {e}").into());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Handles a page key: `/` focuses the filters, `j`/`k` move the selection, `enter` opens
    /// it, `escape` closes the dialog.
    pub fn key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match key {
            "/" => {
                self.focus_filter(window, cx);
                true
            }
            "j" | "k" if settings(cx).view("jobs") == ListView::List => {
                let by = if key == "j" { 1 } else { -1 };
                self.list.update(cx, |list, cx| list.select_next(by, cx));
                true
            }
            "enter" if settings(cx).view("jobs") == ListView::List => {
                let list = self.list.clone();
                let selected = list.read(cx).selected();
                if let Some(ix) = selected {
                    list.update(cx, |list, cx| list.delegate_mut().open_row(ix, cx));
                }
                selected.is_some()
            }
            "j" | "k" => {
                let by = if key == "j" { 1 } else { -1 };
                self.table.update(cx, |table, cx| {
                    if let Some(row) = table.delegate_mut().select_next(by) {
                        table.scroll_to_row(row);
                    }
                    cx.notify();
                });
                true
            }
            "enter" => {
                let selected = self.table.read(cx).delegate().selected_job();
                if let Some(id) = selected {
                    navigate(Route::Job(JobRoute::new(id)), cx);
                }
                selected.is_some()
            }
            "escape" if self.filter_menu.is_some() => {
                self.filter_menu = None;
                cx.notify();
                true
            }
            "escape" if self.confirm.is_some() || self.error.is_some() => {
                self.confirm = None;
                self.error = None;
                cx.notify();
                true
            }
            _ => false,
        }
    }

    pub fn table(&self) -> &Entity<Table<JobRows>> {
        &self.table
    }
}

impl JobsPage {
    /// Focuses the filter bar, for `/`.
    pub fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter_menu.is_none() {
            self.open_filter_menu(None, None, None, cx);
        }
        self.filter_bar.update(cx, |bar, cx| bar.focus(window, cx));
    }

    /// Opens the filter inspector at `at`, or under the Filter button, offering `suggestion`
    /// first.
    pub fn open_filter_menu(
        &mut self,
        at: Option<Point<Pixels>>,
        suggestion: Option<Suggestion>,
        job: Option<crate::views::menus::Target>,
        cx: &mut Context<Self>,
    ) {
        self.filter_menus += 1;
        self.filter_menu = Some(FilterMenu {
            at,
            suggestion,
            job,
        });
        cx.notify();
    }

    /// The filter inspector, while it is open: the suggestion for a right-clicked value, then
    /// every filter.
    fn render_filter_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.filter_menu.as_ref()?;
        let page = cx.entity().downgrade();
        let close: std::rc::Rc<dyn Fn(&mut gpui::App)> = std::rc::Rc::new(move |cx| {
            page.update(cx, |page, cx| {
                page.filter_menu = None;
                cx.notify();
            })
            .ok();
        });
        let row_items = menu
            .job
            .as_ref()
            .map(|job| crate::views::menus::items(job, close, cx));
        let card = menu_card(cx)
            .when_some(row_items, |card, items| {
                card.children(items).child(menu_separator(cx))
            })
            .when_some(menu.suggestion.clone(), |card, suggestion| {
                let filter = suggestion.apply(self.filter.clone());
                card.child(menu_heading("Filter by this value", cx))
                    .child(
                        menu_item(0, suggestion.label(), false, cx).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.filter_menu = None;
                                navigate_with(Route::Jobs(filter.clone()), History::Replace, cx);
                            },
                        )),
                    )
                    .child(menu_separator(cx))
            })
            .child(self.filter_bar.clone())
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.filter_menu = None;
                this.filter_closed_at = Some(event.position);
                cx.notify();
            }));
        Some(floating(
            ("filter-menu", self.filter_menus),
            menu.at,
            Anchor::TopLeft,
            card,
            cx,
        ))
    }

    /// The Filter button, with the inspector under it when it opened from there, and a
    /// removable chip per active filter.
    fn render_filter_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let chips = active_filters(&self.filter);
        let label = match chips.len() {
            0 => "Filter".to_string(),
            n => format!("Filter · {n}"),
        };
        let open_here = self.filter_menu.as_ref().is_some_and(|m| m.at.is_none());
        let button = div()
            .flex()
            .flex_col()
            .child(
                button("jobs-filter", label, cx)
                    .when(!chips.is_empty() || self.filter_menu.is_some(), |b| {
                        b.bg(theme.selection_bg)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if this.filter_closed_at.take() == Some(event.position) {
                                return;
                            }
                            if this.filter_menu.take().is_none() {
                                this.open_filter_menu(None, None, None, cx);
                            }
                            cx.notify();
                        }),
                    ),
            )
            .when(open_here, |b| b.children(self.render_filter_menu(cx)));
        let pill_bg = theme.pill_bg;
        let pill_border = theme.pill_border;
        let chips = chips.into_iter().enumerate().map(|(ix, (label, rest))| {
            div()
                .id(("filter-chip", ix))
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(4.0))
                .h(px(22.0))
                .pl(px(7.0))
                .pr(px(5.0))
                .rounded(px(PILL_RADIUS))
                .border_1()
                .border_color(pill_border)
                .bg(pill_bg)
                .text_size(px(11.0))
                .text_color(theme.text_primary)
                .cursor_pointer()
                .hover(|s| s.border_color(theme.text_tertiary))
                .child(label)
                .child(Icon::Close.svg(8.0, theme.text_tertiary))
                .on_click(move |_, _, cx| {
                    navigate_with(Route::Jobs(rest.clone()), History::Replace, cx)
                })
        });
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(button)
            .children(chips)
    }
}

impl Render for JobsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let view = settings(cx).view("jobs");
        let mut page = div().relative().size_full().flex().flex_col().child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .h(px(44.0))
                .px(px(16.0))
                .border_b_1()
                .border_color(theme.border_primary)
                .child(
                    div()
                        .text_size(px(15.0))
                        .text_color(theme.text_primary)
                        .child("Jobs"),
                )
                .child(self.render_filter_controls(cx))
                .child(view_selector("jobs", cx)),
        );
        if self.filter_menu.as_ref().is_some_and(|m| m.at.is_some()) {
            page = page.children(self.render_filter_menu(cx));
        }
        if let Some(error) = self.error.clone() {
            page = page.child(metor_gpui::Banner::new(StateTone::Failure, error).end(
                button("dismiss-error", "Dismiss", cx).on_click(cx.listener(|this, _, _, cx| {
                    this.error = None;
                    cx.notify();
                })),
            ));
        }
        if self.unknown_runner {
            page = page.child(message(
                format!(
                    "No runner is named {:?}.",
                    self.filter.runner.as_deref().unwrap_or_default()
                ),
                cx,
            ));
        }
        page = match view {
            ListView::Table => page.child(div().flex_1().min_h_0().child(self.table.clone())),
            ListView::List => page.child(div().flex_1().min_h_0().child(self.list.clone())),
        };
        if let Some(id) = self.confirm {
            let effect = self.job_state(id, cx).map_or("", actions::cancel_effect);
            page = page.child(Modal::confirm(
                format!("Cancel job #{id}?"),
                effect,
                "Cancel job",
                StateTone::Failure,
                cx.listener(|this, _, _, cx| this.confirm_cancel(cx)),
                cx.listener(|this, _, _, cx| {
                    this.confirm = None;
                    cx.notify();
                }),
            ));
        }
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_filters_split_states_and_keep_roots() {
        let (active, finished) = section_filters(&JobsFilter::default(), None, None);
        let active = active.unwrap();
        assert_eq!(active.state.as_deref(), Some(&ACTIVE[..]));
        assert_eq!(active.root, Some(true));
        assert_eq!(
            finished.unwrap().state.as_deref(),
            Some(JobStateKind::TERMINAL)
        );

        let failed_children = JobsFilter {
            states: vec![JobStateKind::Failed],
            parent: Some(JobId(4)),
            ..Default::default()
        };
        let (active, finished) = section_filters(&failed_children, Some(RunnerId(2)), None);
        assert!(active.is_none());
        let finished = finished.unwrap();
        assert_eq!(finished.state.as_deref(), Some(&[JobStateKind::Failed][..]));
        assert_eq!((finished.parent, finished.root), (Some(JobId(4)), None));
        assert_eq!(finished.ran_by, Some(RunnerId(2)));
    }
}
