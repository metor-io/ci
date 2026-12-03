//! The queues list: name, occupancy, waiting entries and whether the queue is paused.

use gpui::{
    AnyElement, Context, Entity, IntoElement, Pixels, Render, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_types::api::QueueFilter;
use metor_ci_types::{Object, Queue};
use metor_gpui::{Column, ColumnSort, StateTone, Table, TableDelegate, theme};

use crate::route::Route;
use crate::settings::{ListView, settings};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::view_selector;
use crate::views::common::{link, message, muted, tone_pill};
use crate::views::items::{Item, Items, Line};

/// The [`TableDelegate`] of the queues table.
pub struct QueueRows {
    rows: Vec<Object<Queue>>,
    row_height: f32,
    sort: Option<(usize, ColumnSort)>,
}

impl QueueRows {
    fn set_rows(&mut self, mut rows: Vec<Object<Queue>>) {
        if let Some((col, dir)) = self.sort.filter(|(_, d)| *d != ColumnSort::Default) {
            rows.sort_by(|a, b| {
                let ord = match col {
                    1 => a.spec.active.len().cmp(&b.spec.active.len()),
                    2 => a.spec.entries.len().cmp(&b.spec.entries.len()),
                    _ => a.name.cmp(&b.name),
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

impl TableDelegate for QueueRows {
    fn columns(&self) -> Vec<Column> {
        vec![
            Column::new("Name", 220.0).sortable(),
            Column::new("Active", 120.0).sortable(),
            Column::new("Waiting", 120.0).sortable(),
            Column::new("State", 160.0).flex(),
        ]
    }

    fn rows_count(&self) -> usize {
        self.rows.len()
    }

    fn row_height(&self) -> Pixels {
        px(self.row_height)
    }

    fn before_render(&mut self, cx: &mut Context<Table<Self>>) {
        self.row_height = crate::settings::settings(cx).density.row_height();
    }

    fn render_cell(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        let q = &self.rows[row_ix];
        let cell = div()
            .h_full()
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .overflow_hidden();
        match col_ix {
            0 => cell
                .child(link(
                    ("queue", row_ix),
                    q.name.clone(),
                    Route::Queue(q.name.clone()),
                    cx,
                ))
                .into_any_element(),
            1 => cell
                .child(format!("{}/{}", q.spec.active.len(), q.spec.concurrency))
                .into_any_element(),
            2 if q.spec.entries.is_empty() => {
                cell.text_color(muted(cx)).child("0").into_any_element()
            }
            2 => cell
                .child(q.spec.entries.len().to_string())
                .into_any_element(),
            _ => cell.child(state_pill(q, cx)).into_any_element(),
        }
    }

    fn sort_column(&mut self, col_ix: usize, sort: ColumnSort, cx: &mut Context<Table<Self>>) {
        self.sort = Some((col_ix, sort));
        let rows = std::mem::take(&mut self.rows);
        self.set_rows(rows);
        cx.notify();
    }
}

/// `paused`, `running` (something active), or `idle`.
pub(super) fn state_pill(q: &Object<Queue>, cx: &gpui::App) -> gpui::Div {
    let (tone, label) = if q.spec.paused {
        (StateTone::Queued, "paused")
    } else if q.spec.active.is_empty() {
        (StateTone::Idle, "idle")
    } else {
        (StateTone::Active, "running")
    };
    tone_pill(tone, label, cx)
}

/// The queues page.
pub struct QueuesPage {
    queues: Entity<Store<Queue>>,
    table: Entity<Table<QueueRows>>,
    list: Entity<metor_gpui::List<Items>>,
    _subscriptions: Vec<Subscription>,
}

impl QueuesPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let queues = Stores::open(
            Scope::All(QueueFilter {
                project: crate::project::here(cx).id(),
                ..QueueFilter::default()
            }),
            cx,
        );
        let table = cx.new(|_| {
            Table::new(QueueRows {
                rows: Vec::new(),
                row_height: 30.0,
                sort: None,
            })
        });
        let subscriptions = vec![cx.observe(&queues, |this, _, cx| this.sync(cx))];
        let list = cx.new(|cx| metor_gpui::List::new(Items::new("No queues yet."), cx));
        let mut page = Self {
            list,
            queues,
            table,
            _subscriptions: subscriptions,
        };
        page.sync(cx);
        page
    }

    /// Each row's queue name, active count and waiting count.
    pub fn rows(&self, cx: &gpui::App) -> Vec<(String, usize, usize)> {
        self.table
            .read(cx)
            .delegate()
            .rows
            .iter()
            .map(|q| (q.name.clone(), q.spec.active.len(), q.spec.entries.len()))
            .collect()
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let rows: Vec<Object<Queue>> = self.queues.read(cx).items.iter().cloned().collect();
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_rows(rows);
            cx.notify();
        });
        let items: Vec<Item> = self
            .queues
            .read(cx)
            .items
            .iter()
            .map(|q| {
                let tone = if q.spec.paused {
                    metor_gpui::StateTone::Queued
                } else if q.spec.active.is_empty() {
                    metor_gpui::StateTone::Idle
                } else {
                    metor_gpui::StateTone::Active
                };
                Item {
                    target: None,
                    within: None,
                    key: q.name.clone().into(),
                    route: Route::Queue(q.name.clone()),
                    lines: q
                        .spec
                        .entries
                        .iter()
                        .enumerate()
                        .map(|(n, e)| {
                            Line::new(
                                e.job
                                    .name
                                    .clone()
                                    .unwrap_or_else(|| format!("entry {}", e.id)),
                            )
                            .with_tone(metor_gpui::StateTone::Queued)
                            .with_note(format!("waiting · position {}", n + 1))
                            .with_route(Route::Queue(q.name.clone()))
                        })
                        .collect(),
                    row: metor_gpui::ListRow {
                        state: Some(tone),
                        badge: q.spec.paused.then(|| "paused".into()),
                        subtitle: Some(
                            format!(
                                "{}/{} active · {} waiting",
                                q.spec.active.len(),
                                q.spec.concurrency,
                                q.spec.entries.len()
                            )
                            .into(),
                        ),
                        ..metor_gpui::ListRow::new(q.name.clone())
                    },
                }
            })
            .collect();
        self.list.update(cx, |list, cx| {
            list.delegate_mut().set_items(items);
            cx.notify();
        });
        cx.notify();
    }
}

impl Render for QueuesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let store = self.queues.read(cx);
        let body = match &store.status {
            Status::Failed(e) => {
                message(format!("Couldn't load queues: {e}"), cx).into_any_element()
            }
            Status::Loading => message("Loading…", cx).into_any_element(),
            _ if store.items.is_empty() => message(
                "No queues yet. An admin creates one with `metor-ci queue create NAME`.",
                cx,
            )
            .into_any_element(),
            _ if settings(cx).view("queues") == ListView::Table => {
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
                    .child(div().flex_1().child("Queues"))
                    .child(view_selector("queues", cx)),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}
