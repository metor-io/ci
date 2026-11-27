//! The jobs page (D71): active jobs, then recently finished ones, root jobs only, with children
//! nested under their parent.

use std::collections::HashMap;
use std::time::Duration;

use gpui::{
    App, Context, Entity, IntoElement, Render, SharedString, Subscription, Task, Window, div,
    prelude::*, px,
};
use metor_ci_types::api::{JobFilter, RunnerFilter};
use metor_ci_types::{Job, JobId, JobStateKind, Runner, RunnerId};
use metor_gpui::{Modal, StateTone, Table, theme};

use crate::actions;
use crate::app::{History, navigate, navigate_with};
use crate::route::{JobRoute, JobsFilter, Route};
use crate::session::session;
use crate::settings::{JobsView, Settings, settings};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{button, message};
use crate::views::jobs::cards::{card, grid};
use crate::views::jobs::filters::{FilterBar, FilterChanged};
use crate::views::jobs::table::{Children, JobNode, JobRows, Section};

/// The states of the active section, in lifecycle order.
pub const ACTIVE: [JobStateKind; 5] = [
    JobStateKind::Blocked,
    JobStateKind::Pending,
    JobStateKind::Claimed,
    JobStateKind::Running,
    JobStateKind::Cancelling,
];

/// How deep children nest before rows link to the job instead (plan 08 §5.1).
const MAX_DEPTH: usize = 2;

/// The two section queries for a page filter, `None` where the filter's states leave a section
/// empty. `ran_by` is the resolved runner filter.
pub fn section_filters(
    filter: &JobsFilter,
    ran_by: Option<RunnerId>,
) -> (Option<JobFilter>, Option<JobFilter>) {
    let base = JobFilter {
        parent: filter.parent,
        root: filter.parent.is_none().then_some(true),
        name: filter.name.clone(),
        ran_by,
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

/// The jobs page.
pub struct JobsPage {
    filter: JobsFilter,
    active: Option<Entity<Store<Job>>>,
    finished: Option<Entity<Store<Job>>>,
    runners: Entity<Store<Runner>>,
    /// Child stores of expanded rows, by parent.
    children: HashMap<JobId, Entity<Store<Job>>>,
    table: Entity<Table<JobRows>>,
    filter_bar: Entity<FilterBar>,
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
        let table = cx.new(|_| Table::new(JobRows::new(page)));
        // Durations of running jobs grow, so redraw once a second.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.has_running(cx) {
                        this.table.update(cx, |_, cx| cx.notify());
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        });
        let filter_bar = cx.new(|cx| FilterBar::new(filter.clone(), cx));
        let filter_changed = cx.subscribe(&filter_bar, |_, _, FilterChanged(filter), cx| {
            navigate_with(Route::Jobs(filter.clone()), History::Replace, cx);
        });
        let mut page = Self {
            filter,
            active: None,
            finished: None,
            runners,
            children: HashMap::new(),
            table,
            filter_bar,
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
        let (active, finished) = section_filters(&self.filter, ran_by);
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

    /// Rebuilds the table's sections from the stores.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let section = |title, store: &Option<Entity<Store<Job>>>, empty, cx: &Context<Self>| {
            let (status, jobs, more) = match store {
                Some(store) => {
                    let read = store.read(cx);
                    let more = read.has_more().then_some(read.busy);
                    (read.status.clone(), self.nodes(store, 0, cx), more)
                }
                None => (Status::Live, Vec::new(), None),
            };
            Section {
                title,
                status,
                jobs,
                more,
                empty,
            }
        };
        let sections = vec![
            section("Active", &self.active, "No active jobs", cx),
            section("Recently finished", &self.finished, "No finished jobs", cx),
        ];
        let names: HashMap<RunnerId, String> = self
            .runners
            .read(cx)
            .items
            .iter()
            .map(|r| (r.id, r.name.clone()))
            .collect();
        self.table.update(cx, |table, cx| {
            let rows = table.delegate_mut();
            rows.set_sections(sections);
            rows.runner_names = names;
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
        let task = actions::rerun(id, cx);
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
    /// The sections as card grids. Children don't nest in cards; their parent's page lists
    /// them.
    fn render_cards(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let now = session(cx).now();
        let runners = self.table.read(cx).delegate().runner_names.clone();
        let cards = |store: &Option<Entity<Store<Job>>>, cx: &Context<Self>| {
            store.as_ref().map_or(Vec::new(), |store| {
                store
                    .read(cx)
                    .items
                    .iter()
                    .map(|job| card(job, &runners, now, cx).into_any_element())
                    .collect()
            })
        };
        let more = self
            .finished
            .as_ref()
            .is_some_and(|store| store.read(cx).has_more());
        div()
            .id("job-cards")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(20.0))
            .p(px(16.0))
            .child(grid(
                "Active",
                cards(&self.active, cx),
                "No active jobs",
                cx,
            ))
            .child(grid(
                "Recently finished",
                cards(&self.finished, cx),
                "No finished jobs",
                cx,
            ))
            .when(more, |grid| {
                grid.child(
                    div().child(
                        button("cards-more", "Load more", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                    ),
                )
            })
    }

    /// Focuses the filter bar, for `/`.
    pub fn focus_filter(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_bar.update(cx, |bar, cx| bar.focus(window, cx));
    }
}

impl Render for JobsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let view = settings(cx).jobs_view;
        let toggle = |id: &'static str, label: &'static str, this: JobsView, cx: &App| {
            let b = button(id, label, cx).on_click(move |_, _, cx| {
                Settings::update(cx, |s| s.jobs_view = this);
            });
            if view == this {
                b.bg(theme.selection_bg)
            } else {
                b
            }
        };
        let mut page = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(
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
                    .child(div().flex_1())
                    .child(toggle("view-table", "Table", JobsView::Table, cx))
                    .child(toggle("view-cards", "Cards", JobsView::Cards, cx)),
            )
            .child(self.filter_bar.clone());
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
            JobsView::Table => page.child(div().flex_1().min_h_0().child(self.table.clone())),
            JobsView::Cards => page.child(div().flex_1().min_h_0().child(self.render_cards(cx))),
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
        let (active, finished) = section_filters(&JobsFilter::default(), None);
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
        let (active, finished) = section_filters(&failed_children, Some(RunnerId(2)));
        assert!(active.is_none());
        let finished = finished.unwrap();
        assert_eq!(finished.state.as_deref(), Some(&[JobStateKind::Failed][..]));
        assert_eq!((finished.parent, finished.root), (Some(JobId(4)), None));
        assert_eq!(finished.ran_by, Some(RunnerId(2)));
    }
}
