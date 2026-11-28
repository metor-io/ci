//! One runner (D80): its header and metadata, active and recent jobs, and admin delete.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use gpui::{
    App, Context, Div, Entity, IntoElement, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_types::api::{JobFilter, Ref, RunnerFilter};
use metor_ci_types::{Code, Job, Object, Runner, RunnerId};
use metor_gpui::{CONTROL_RADIUS, JsonTree, Modal, SelectableText, StateTone, theme};

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::{Session, session};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{
    TimeStyle, button, card, dot, error_message, field, format_duration, heading, job_duration,
    message, muted, pill,
};

/// A runner's page.
pub struct RunnerPage {
    name: String,
    runners: Entity<Store<Runner>>,
    /// Jobs it owns now, and finished jobs it ran, once the runner's id is known.
    active: Option<Entity<Store<Job>>>,
    recent: Option<Entity<Store<Job>>>,
    tree: Option<Entity<JsonTree>>,
    confirm_delete: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl RunnerPage {
    pub fn new(name: String, cx: &mut Context<Self>) -> Self {
        let runners = Stores::open(Scope::All(RunnerFilter::default()), cx);
        let subscriptions = vec![cx.observe(&runners, |this, _, cx| this.sync(cx))];
        let mut page = Self {
            name,
            runners,
            active: None,
            recent: None,
            tree: None,
            confirm_delete: false,
            error: None,
            _subscriptions: subscriptions,
        };
        page.sync(cx);
        page
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn runner<'a>(&self, cx: &'a App) -> Option<&'a Object<Runner>> {
        self.runners
            .read(cx)
            .items
            .iter()
            .find(|r| r.name == self.name)
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(runner) = self.runner(cx).cloned() else {
            cx.notify();
            return;
        };
        if self.active.is_none() {
            self.open_jobs(runner.id, cx);
        }
        let metadata = Arc::new(serde_json::to_value(&runner.spec.metadata).unwrap_or_default());
        match &self.tree {
            Some(tree) => tree.update(cx, |tree, cx| tree.set_value(metadata, cx)),
            None => self.tree = Some(cx.new(|cx| JsonTree::new(metadata, cx))),
        }
        cx.notify();
    }

    fn open_jobs(&mut self, id: RunnerId, cx: &mut Context<Self>) {
        let active = Stores::open(
            Scope::All(JobFilter {
                runner_id: Some(id),
                ..Default::default()
            }),
            cx,
        );
        let recent = Stores::open(
            Scope::Paged(JobFilter {
                ran_by: Some(id),
                state: Some(metor_ci_types::JobStateKind::TERMINAL.to_vec()),
                ..Default::default()
            }),
            cx,
        );
        self._subscriptions
            .push(cx.observe(&active, |_, _, cx| cx.notify()));
        self._subscriptions
            .push(cx.observe(&recent, |_, _, cx| cx.notify()));
        self.active = Some(active);
        self.recent = Some(recent);
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        let (Some(client), Some(id)) =
            (session(cx).client().cloned(), self.runner(cx).map(|r| r.id))
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client.runners().delete(Ref::Id(id)).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => navigate(Route::Runners, cx),
                    Err(e) if e.is(Code::RunnerBusy) => {
                        this.error = Some(
                            "The runner owns active jobs; it can be deleted once they finish."
                                .into(),
                        );
                    }
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            this.error = Some(e.to_string().into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Handles `escape`, which closes the dialog.
    pub fn key(&mut self, key: &str, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if key == "escape" && (self.confirm_delete || self.error.is_some()) {
            self.confirm_delete = false;
            self.error = None;
            cx.notify();
            return true;
        }
        false
    }
}

/// Jobs as compact rows: state, id, name and duration, each opening the job.
fn job_rows<'a>(
    jobs: impl Iterator<Item = &'a Object<Job>>,
    now: DateTime<Utc>,
    empty: &str,
    cx: &App,
) -> Div {
    let theme = theme(cx);
    let mut list = div().flex().flex_col().gap(px(2.0));
    let mut any = false;
    for job in jobs {
        any = true;
        let id = job.id;
        list = list.child(
            div()
                .id(("runner-job-row", id.0 as usize))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .h(px(28.0))
                .px(px(8.0))
                .rounded(px(CONTROL_RADIUS))
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg))
                .child(pill(job.spec.state.kind(), cx))
                .child(div().text_color(muted(cx)).child(format!("#{id}")))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_color(theme.text_primary)
                        .child(job.name.clone()),
                )
                .child(job_duration(&job.spec, now).map_or("—".to_string(), format_duration))
                .on_click(move |_, _, cx| navigate(Route::Job(JobRoute::new(id)), cx)),
        );
    }
    if any {
        list
    } else {
        div().text_color(muted(cx)).child(empty.to_string())
    }
}

impl Render for RunnerPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let Some(runner) = self.runner(cx).cloned() else {
            let status = self.runners.read(cx).status.clone();
            return div().size_full().child(match status {
                Status::Loading => message("Loading…", cx),
                _ => error_message(format!("No runner is named {:?}.", self.name), cx),
            });
        };
        let (tone, state) = if runner.derived.online {
            (StateTone::Success, "online")
        } else {
            (StateTone::Idle, "stale")
        };
        let admin = session(cx).is_admin();
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(dot(tone, cx))
            .child(
                div()
                    .text_size(px(16.0))
                    .text_color(theme.text_primary)
                    .child(SelectableText::new("runner-name", runner.name.clone())),
            )
            .child(div().text_color(muted(cx)).child(SelectableText::new(
                "runner-id",
                format!("#{} · {state}", runner.id),
            )))
            .child(div().flex_1())
            .when(admin, |row| {
                row.child(button("runner-delete", "Delete", cx).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.confirm_delete = true;
                        cx.notify();
                    },
                )))
            });
        let (active, recent) = match (&self.active, &self.recent) {
            (Some(active), Some(recent)) => {
                let active_rows = job_rows(active.read(cx).items.iter(), now, "No active jobs", cx);
                let recent_store = recent.read(cx);
                let more = recent_store.has_more();
                let recent_rows = job_rows(recent_store.items.iter(), now, "No finished jobs", cx)
                    .when(more, |rows| {
                        rows.child(div().pt(px(6.0)).child(
                            button("runner-more", "Load more", cx).on_click(cx.listener(
                                |this, _, _, cx| {
                                    if let Some(recent) = &this.recent {
                                        recent.update(cx, |s, cx| s.load_more(cx));
                                    }
                                },
                            )),
                        ))
                    });
                (active_rows, recent_rows)
            }
            _ => (message("Loading…", cx), message("Loading…", cx)),
        };
        let content = div()
            .id("runner-page")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(16.0))
            .child(header)
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))))
            .child(
                card(cx)
                    .child(field(
                        "Last seen",
                        SelectableText::new("runner-seen", time.format(runner.spec.last_seen, now)),
                        cx,
                    ))
                    .child(field(
                        "Registered",
                        SelectableText::new("runner-registered", time.absolute(runner.created_at)),
                        cx,
                    )),
            )
            .child(
                card(cx)
                    .child(heading("Metadata", cx))
                    .child(div().h(px(220.0)).children(self.tree.clone())),
            )
            .child(card(cx).child(heading("Active jobs", cx)).child(active))
            .child(card(cx).child(heading("Recent jobs", cx)).child(recent));
        let mut page = div().relative().size_full().child(content);
        if self.confirm_delete {
            page = page.child(Modal::confirm(
                format!("Delete runner {}?", runner.name),
                "The runner's object is removed. A running runner registers again on its next start.",
                "Delete runner",
                StateTone::Failure,
                cx.listener(|this, _, _, cx| this.delete(cx)),
                cx.listener(|this, _, _, cx| {
                    this.confirm_delete = false;
                    cx.notify();
                }),
            ));
        }
        page
    }
}
