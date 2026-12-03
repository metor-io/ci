//! The webhooks list: name, how deliveries are verified, and `when`.

use gpui::{
    AnyElement, Context, Entity, IntoElement, Pixels, Render, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_types::api::WebhookFilter;
use metor_ci_types::{Object, Webhook};
use metor_gpui::{Column, ColumnSort, Table, TableDelegate, theme};

use super::verify_pill;
use crate::route::Route;
use crate::settings::{ListView, settings};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::view_selector;
use crate::views::common::{link, message, muted};
use crate::views::items::{Item, Items};

/// The [`TableDelegate`] of the webhooks table.
pub struct WebhookRows {
    rows: Vec<Object<Webhook>>,
    row_height: f32,
    sort: Option<(usize, ColumnSort)>,
}

impl WebhookRows {
    fn set_rows(&mut self, mut rows: Vec<Object<Webhook>>) {
        if let Some((_, dir)) = self.sort.filter(|(_, d)| *d != ColumnSort::Default) {
            rows.sort_by(|a, b| a.name.cmp(&b.name));
            if dir == ColumnSort::Descending {
                rows.reverse();
            }
        }
        self.rows = rows;
    }
}

impl TableDelegate for WebhookRows {
    fn columns(&self) -> Vec<Column> {
        vec![
            Column::new("Name", 220.0).sortable(),
            Column::new("Verify", 240.0),
            Column::new("When", 320.0).flex(),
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
        let h = &self.rows[row_ix];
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
                    ("webhook", row_ix),
                    h.name.clone(),
                    Route::Webhook(h.name.clone()),
                    cx,
                ))
                .into_any_element(),
            1 => cell.child(verify_pill(h, cx)).into_any_element(),
            _ => match &h.spec.when {
                Some(when) => cell.truncate().child(when.clone()).into_any_element(),
                None => cell
                    .text_color(muted(cx))
                    .child("always")
                    .into_any_element(),
            },
        }
    }

    fn sort_column(&mut self, col_ix: usize, sort: ColumnSort, cx: &mut Context<Table<Self>>) {
        self.sort = Some((col_ix, sort));
        let rows = std::mem::take(&mut self.rows);
        self.set_rows(rows);
        cx.notify();
    }
}

/// The webhooks page.
pub struct WebhooksPage {
    hooks: Entity<Store<Webhook>>,
    table: Entity<Table<WebhookRows>>,
    list: Entity<metor_gpui::List<Items>>,
    _subscriptions: Vec<Subscription>,
}

impl WebhooksPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let hooks = Stores::open(
            Scope::All(WebhookFilter {
                project: crate::project::here(cx).id(),
                ..WebhookFilter::default()
            }),
            cx,
        );
        let table = cx.new(|_| {
            Table::new(WebhookRows {
                rows: Vec::new(),
                row_height: 30.0,
                sort: None,
            })
        });
        let subscriptions = vec![cx.observe(&hooks, |this, _, cx| this.sync(cx))];
        let list = cx.new(|cx| metor_gpui::List::new(Items::new("No webhooks yet."), cx));
        let mut page = Self {
            list,
            hooks,
            table,
            _subscriptions: subscriptions,
        };
        page.sync(cx);
        page
    }

    /// Each row's webhook name and whether it has a secret.
    pub fn rows(&self, cx: &gpui::App) -> Vec<(String, bool)> {
        self.table
            .read(cx)
            .delegate()
            .rows
            .iter()
            .map(|h| (h.name.clone(), h.spec.secret_set_at.is_some()))
            .collect()
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let rows: Vec<Object<Webhook>> = self.hooks.read(cx).items.iter().cloned().collect();
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_rows(rows);
            cx.notify();
        });
        let items: Vec<Item> = self
            .hooks
            .read(cx)
            .items
            .iter()
            .map(|h| Item {
                target: None,
                within: None,
                key: h.name.clone().into(),
                route: Route::Webhook(h.name.clone()),
                lines: Vec::new(),
                row: metor_gpui::ListRow {
                    badge: Some(match (&h.spec.verify, h.spec.secret_set_at) {
                        (metor_ci_types::Verify::None, _) => "open to anyone".into(),
                        (v, None) => format!("{} · no secret", super::verify_label(v)).into(),
                        (v, Some(_)) => super::verify_label(v).into(),
                    }),
                    subtitle: Some(match &h.spec.when {
                        Some(when) => format!("when {when}").into(),
                        None => "runs on every delivery".into(),
                    }),
                    ..metor_gpui::ListRow::new(h.name.clone())
                },
            })
            .collect();
        self.list.update(cx, |list, cx| {
            list.delegate_mut().set_items(items);
            cx.notify();
        });
        cx.notify();
    }
}

impl Render for WebhooksPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let store = self.hooks.read(cx);
        let body = match &store.status {
            Status::Failed(e) => {
                message(format!("Couldn't load webhooks: {e}"), cx).into_any_element()
            }
            Status::Loading => message("Loading…", cx).into_any_element(),
            _ if store.items.is_empty() => message(
                "No webhooks yet. An admin creates one with `metor-ci webhook create -f FILE`.",
                cx,
            )
            .into_any_element(),
            _ if settings(cx).view("webhooks") == ListView::Table => {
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
                    .child(div().flex_1().child("Webhooks"))
                    .child(view_selector("webhooks", cx)),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}
