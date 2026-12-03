//! The runners list: online state, name, last seen, metadata and active jobs.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use gpui::{
    AnyElement, Context, Entity, IntoElement, Pixels, Render, Subscription, Task, Window, div,
    prelude::*, px,
};
use metor_ci_types::api::RunnerFilter;
use metor_ci_types::{Job, JobId, Object, Runner, RunnerId};
use metor_gpui::{Column, ColumnSort, StateTone, Table, TableDelegate, row::tag_pill, theme};

use crate::route::{JobRoute, Route};
use crate::session::session;
use crate::settings::{ListView, settings};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::view_selector;
use crate::views::common::{TimeStyle, dot, link, message, muted};
use crate::views::items::{Item, Items, Line};
use crate::views::runners::{metadata_summary, owned_jobs, refresh_every};

struct RunnerRow {
    runner: Object<Runner>,
    jobs: Vec<JobId>,
}

/// The [`TableDelegate`] of the runners table.
pub struct RunnerRows {
    rows: Vec<RunnerRow>,
    now: DateTime<Utc>,
    time: TimeStyle,
    row_height: f32,
    sort: Option<(usize, ColumnSort)>,
}

impl RunnerRows {
    fn set_rows(&mut self, mut rows: Vec<RunnerRow>) {
        if let Some((col, dir)) = self.sort.filter(|(_, d)| *d != ColumnSort::Default) {
            rows.sort_by(|a, b| {
                let ord = match col {
                    0 => a.runner.derived.online.cmp(&b.runner.derived.online),
                    2 => a.runner.spec.last_seen.cmp(&b.runner.spec.last_seen),
                    4 => a.jobs.len().cmp(&b.jobs.len()),
                    _ => a.runner.name.cmp(&b.runner.name),
                };
                if dir == ColumnSort::Descending {
                    ord.reverse()
                } else {
                    ord
                }
            });
        }
        self.rows = rows;
    }
}

impl TableDelegate for RunnerRows {
    fn columns(&self) -> Vec<Column> {
        vec![
            Column::new("Online", 80.0).sortable(),
            Column::new("Name", 180.0).sortable(),
            Column::new("Last seen", 160.0).sortable(),
            Column::new("Metadata", 320.0).flex(),
            Column::new("Active jobs", 200.0).sortable(),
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
        self.time = TimeStyle::from_settings(cx);
        self.row_height = crate::settings::settings(cx).density.row_height();
    }

    fn render_cell(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        let row = &self.rows[row_ix];
        let runner = &row.runner;
        let cell = div()
            .h_full()
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .overflow_hidden();
        match col_ix {
            0 => {
                let (tone, label) = if runner.derived.online {
                    (StateTone::Success, "online")
                } else {
                    (StateTone::Idle, "stale")
                };
                cell.child(dot(tone, cx)).child(label).into_any_element()
            }
            1 => cell
                .child(link(
                    ("runner", row_ix),
                    runner.name.clone(),
                    Route::Runner(runner.name.clone()),
                    cx,
                ))
                .into_any_element(),
            2 => cell
                .text_color(muted(cx))
                .child(self.time.format(runner.spec.last_seen, self.now))
                .into_any_element(),
            3 => metadata_summary(&runner.spec.metadata)
                .into_iter()
                .fold(cell, |cell, chip| cell.child(tag_pill(chip.into(), cx)))
                .into_any_element(),
            _ if row.jobs.is_empty() => cell.text_color(muted(cx)).child("none").into_any_element(),
            _ => row
                .jobs
                .iter()
                .take(4)
                .enumerate()
                .fold(
                    cell.child(
                        div()
                            .text_color(theme.text_primary)
                            .child(row.jobs.len().to_string()),
                    ),
                    |cell, (i, id)| {
                        cell.child(link(
                            ("runner-job", row_ix * 8 + i),
                            format!("#{id}"),
                            Route::Job(JobRoute::new(*id)),
                            cx,
                        ))
                    },
                )
                .into_any_element(),
        }
    }

    fn sort_column(&mut self, col_ix: usize, sort: ColumnSort, cx: &mut Context<Table<Self>>) {
        self.sort = Some((col_ix, sort));
        let rows = std::mem::take(&mut self.rows);
        self.set_rows(rows);
        cx.notify();
    }
}

/// The runners page.
pub struct RunnersPage {
    runners: Entity<Store<Runner>>,
    jobs: Entity<Store<Job>>,
    table: Entity<Table<RunnerRows>>,
    list: Entity<metor_gpui::List<Items>>,
    _subscriptions: Vec<Subscription>,
    _refresh: Task<()>,
}

impl RunnersPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let runners = Stores::open(Scope::All(RunnerFilter::default()), cx);
        let jobs = Stores::open(Scope::All(owned_jobs()), cx);
        let table = cx.new(|_| {
            Table::new(RunnerRows {
                rows: Vec::new(),
                now: DateTime::default(),
                time: TimeStyle {
                    relative: true,
                    offset: None,
                },
                row_height: 30.0,
                sort: None,
            })
        });
        let subscriptions = vec![
            cx.observe(&runners, |this, _, cx| this.sync(cx)),
            cx.observe(&jobs, |this, _, cx| this.sync(cx)),
        ];
        let stale = session(cx)
            .info
            .as_ref()
            .map_or(60, |i| i.runner_stale_after_secs);
        let refresh = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(refresh_every(stale)).await;
                let alive = this.update(cx, |this, cx| {
                    this.runners.update(cx, |store, cx| store.refresh(cx));
                });
                if alive.is_err() {
                    return;
                }
            }
        });
        let list =
            cx.new(|cx| metor_gpui::List::new(Items::new("No runners have registered yet."), cx));
        let mut page = Self {
            list,
            runners,
            jobs,
            table,
            _subscriptions: subscriptions,
            _refresh: refresh,
        };
        page.sync(cx);
        page
    }

    /// Each row's runner name and the jobs it owns.
    pub fn rows(&self, cx: &gpui::App) -> Vec<(String, Vec<JobId>)> {
        self.table
            .read(cx)
            .delegate()
            .rows
            .iter()
            .map(|row| (row.runner.name.clone(), row.jobs.clone()))
            .collect()
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let mut owned: BTreeMap<RunnerId, Vec<JobId>> = BTreeMap::new();
        for job in self.jobs.read(cx).items.iter() {
            if let Some(owner) = job.spec.state.owner() {
                owned.entry(owner).or_default().push(job.id);
            }
        }
        let rows: Vec<RunnerRow> = self
            .runners
            .read(cx)
            .items
            .iter()
            .map(|runner| RunnerRow {
                jobs: owned.get(&runner.id).cloned().unwrap_or_default(),
                runner: runner.clone(),
            })
            .collect();
        let jobs = self.jobs.read(cx);
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let items: Vec<Item> = rows
            .iter()
            .map(|row| {
                let r = &row.runner;
                let tone = if r.derived.online {
                    StateTone::Success
                } else {
                    StateTone::Idle
                };
                let tags = metadata_summary(&r.spec.metadata);
                Item {
                    target: None,
                    within: None,
                    key: r.name.clone().into(),
                    route: Route::Runner(r.name.clone()),
                    lines: row
                        .jobs
                        .iter()
                        .map(|id| {
                            let name = jobs
                                .items
                                .iter()
                                .find(|j| j.id == *id)
                                .map(|j| j.name.clone());
                            Line::new(format!("#{id} {}", name.unwrap_or_default()))
                                .with_tone(StateTone::Active)
                                .with_route(Route::Job(JobRoute::new(*id)))
                        })
                        .collect(),
                    row: metor_gpui::ListRow {
                        state: Some(tone),
                        badge: Some(if r.derived.online { "online" } else { "stale" }.into()),
                        subtitle: (!tags.is_empty()).then(|| tags.join(" · ").into()),
                        meta: vec![
                            match row.jobs.len() {
                                0 => "idle".into(),
                                1 => "1 job".into(),
                                n => format!("{n} jobs").into(),
                            },
                            format!("seen {}", time.format(r.spec.last_seen, now)).into(),
                        ],
                        ..metor_gpui::ListRow::new(r.name.clone())
                    },
                }
            })
            .collect();
        self.list.update(cx, |list, cx| {
            list.delegate_mut().set_items(items);
            cx.notify();
        });
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_rows(rows);
            cx.notify();
        });
        cx.notify();
    }
}

impl Render for RunnersPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let store = self.runners.read(cx);
        let body = match &store.status {
            Status::Failed(e) => {
                message(format!("Couldn't load runners: {e}"), cx).into_any_element()
            }
            Status::Loading => message("Loading…", cx).into_any_element(),
            _ if store.items.is_empty() => {
                message("No runners have registered yet.", cx).into_any_element()
            }
            _ if settings(cx).view("runners") == ListView::Table => {
                self.table.clone().into_any_element()
            }
            _ => self.list.clone().into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(44.0))
                    .px(px(16.0))
                    .border_b_1()
                    .border_color(theme.border_primary)
                    .text_size(px(15.0))
                    .text_color(theme.text_primary)
                    .gap(px(6.0))
                    .child(div().flex_1().child("Runners"))
                    .child(view_selector("runners", cx)),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}
