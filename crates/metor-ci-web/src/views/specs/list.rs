//! The specs list: name, revision, inputs and description.

use gpui::{
    AnyElement, Context, Entity, IntoElement, Pixels, Render, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_types::Object;
use metor_ci_types::api::JobSpecFilter;
use metor_ci_types::spec::JobSpec;
use metor_gpui::{Column, ColumnSort, Table, TableDelegate, theme};

use crate::route::Route;
use crate::settings::{ListView, settings};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::view_selector;
use crate::views::common::{link, message, muted};
use crate::views::items::{Item, Items};

/// The [`TableDelegate`] of the specs table.
pub struct SpecRows {
    rows: Vec<Object<JobSpec>>,
    row_height: f32,
    sort: Option<(usize, ColumnSort)>,
}

impl SpecRows {
    fn set_rows(&mut self, mut rows: Vec<Object<JobSpec>>) {
        let (col, dir) = self.sort.unwrap_or((0, ColumnSort::Default));
        rows.sort_by(|a, b| {
            let ord = match col {
                1 => a.spec.revision.cmp(&b.spec.revision),
                _ => a.name.cmp(&b.name),
            };
            if dir == ColumnSort::Descending {
                ord.reverse()
            } else {
                ord
            }
        });
        self.rows = rows;
    }
}

impl TableDelegate for SpecRows {
    fn columns(&self) -> Vec<Column> {
        vec![
            Column::new("Name", 200.0).sortable(),
            Column::new("Revision", 90.0).sortable(),
            Column::new("Inputs", 260.0),
            Column::new("Description", 240.0).flex(),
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
        let s = &self.rows[row_ix];
        let cell = div()
            .h_full()
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden();
        match col_ix {
            0 => cell
                .child(link(
                    ("spec", row_ix),
                    s.name.clone(),
                    Route::Spec(s.name.clone()),
                    cx,
                ))
                .into_any_element(),
            1 => cell.child(s.spec.revision.to_string()).into_any_element(),
            2 => {
                let names: Vec<&str> = s.spec.inputs.iter().map(|i| i.name.as_str()).collect();
                cell.text_color(muted(cx))
                    .child(div().truncate().child(names.join(", ")))
                    .into_any_element()
            }
            _ => cell
                .text_color(muted(cx))
                .child(
                    div()
                        .truncate()
                        .child(s.spec.description.clone().unwrap_or_default()),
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

/// The specs page.
pub struct SpecsPage {
    specs: Entity<Store<JobSpec>>,
    table: Entity<Table<SpecRows>>,
    list: Entity<metor_gpui::List<Items>>,
    _subscriptions: Vec<Subscription>,
}

impl SpecsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let specs = Stores::open(
            Scope::All(JobSpecFilter {
                project: crate::project::here(cx).id(),
                ..JobSpecFilter::default()
            }),
            cx,
        );
        let table = cx.new(|_| {
            Table::new(SpecRows {
                rows: Vec::new(),
                row_height: 30.0,
                sort: None,
            })
        });
        let subscriptions = vec![cx.observe(&specs, |this, _, cx| this.sync(cx))];
        let list = cx.new(|cx| metor_gpui::List::new(Items::new("No specs yet."), cx));
        let mut page = Self {
            list,
            specs,
            table,
            _subscriptions: subscriptions,
        };
        page.sync(cx);
        page
    }

    /// Each row's spec name, in order.
    pub fn names(&self, cx: &gpui::App) -> Vec<String> {
        self.table
            .read(cx)
            .delegate()
            .rows
            .iter()
            .map(|s| s.name.clone())
            .collect()
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let rows: Vec<Object<JobSpec>> = self.specs.read(cx).items.iter().cloned().collect();
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_rows(rows);
            cx.notify();
        });
        let items: Vec<Item> = self
            .specs
            .read(cx)
            .items
            .iter()
            .map(|s| Item {
                target: None,
                within: None,
                key: s.name.clone().into(),
                route: Route::Spec(s.name.clone()),
                lines: Vec::new(),
                row: metor_gpui::ListRow {
                    subtitle: s.spec.description.clone().map(Into::into),
                    meta: (!s.spec.inputs.is_empty())
                        .then(|| {
                            let names: Vec<&str> =
                                s.spec.inputs.iter().map(|i| i.name.as_str()).collect();
                            format!("inputs: {}", names.join(", ")).into()
                        })
                        .into_iter()
                        .collect(),
                    ..metor_gpui::ListRow::new(s.name.clone())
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

impl Render for SpecsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let store = self.specs.read(cx);
        let body = match &store.status {
            Status::Failed(e) => {
                message(format!("Couldn't load specs: {e}"), cx).into_any_element()
            }
            Status::Loading => message("Loading…", cx).into_any_element(),
            _ if store.items.is_empty() => message(
                "No specs yet. An admin adds one with `metor-ci spec apply -f NAME.star`.",
                cx,
            )
            .into_any_element(),
            _ if settings(cx).view("specs") == ListView::Table => {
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
                    .child(div().flex_1().child("Specs"))
                    .child(view_selector("specs", cx)),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}
