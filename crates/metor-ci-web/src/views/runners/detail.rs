//! One runner: its header and metadata, active and recent jobs, and admin delete.

use std::sync::Arc;

use gpui::{
    App, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div, prelude::*,
    px,
};
use metor_ci_types::api::{JobFilter, Ref, RunnerFilter};
use metor_ci_types::{Code, Job, Object, Runner, RunnerId};
use metor_gpui::{JsonTree, Modal, SelectableText, StateTone, theme};

use crate::app::navigate;
use crate::route::Route;
use crate::session::{Session, session};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{
    TimeStyle, button, card, danger_button, error_message, field, heading, link, message, muted,
    tone_pill,
};
use crate::views::jobs::rows::{JobLabels, Names};

/// A runner's page.
pub struct RunnerPage {
    /// Runner and spec names for the job rows.
    names: Names,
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
            names: Names::open(cx),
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
                            "Cannot delete a runner with active jobs. Wait for them to finish \
                             first."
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

impl Render for RunnerPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let now = session(cx).now();
        let labels = self.names.labels(cx);
        let time = TimeStyle::from_settings(cx);
        let Some(runner) = self.runner(cx).cloned() else {
            let status = self.runners.read(cx).status.clone();
            return div().size_full().child(match status {
                Status::Loading => message("Loading", cx),
                _ => error_message(format!("Runner {:?} not found.", self.name), cx),
            });
        };
        let (tone, state) = if runner.derived.online {
            (StateTone::Success, "online")
        } else {
            (StateTone::Idle, "stale")
        };
        let admin = session(cx).is_admin();
        let crumbs = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .child(link("crumb-runners", "Runners", Route::Runners, cx))
            .child(div().text_color(muted(cx)).child("›"))
            .child(
                div()
                    .text_color(theme.text_primary)
                    .child(SelectableText::new("runner-name", runner.name.clone())),
            );
        let header = crate::views::common::page_header(crumbs, cx)
            .after_title(tone_pill(tone, state, cx))
            .after_title(
                div()
                    .text_color(muted(cx))
                    .child(SelectableText::new("runner-id", format!("#{}", runner.id))),
            )
            .actions(admin.then(|| {
                danger_button("runner-delete", "Delete", cx).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.confirm_delete = true;
                        cx.notify();
                    },
                ))
            }));
        // Every job here ran on this runner, so rows don't repeat its name.
        let labels = JobLabels {
            show_runner: false,
            ..labels
        };
        let (active, recent) = match (&self.active, &self.recent) {
            (Some(active), Some(recent)) => {
                let active_rows = labels.job_rows(
                    "runner-active",
                    active.read(cx).items.iter(),
                    "No active jobs",
                    cx,
                );
                let recent_store = recent.read(cx);
                let more = recent_store.has_more();
                let recent_rows = labels
                    .job_rows(
                        "runner-recent",
                        recent_store.items.iter(),
                        "No finished jobs",
                        cx,
                    )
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
            _ => (message("Loading", cx), message("Loading", cx)),
        };
        let content = div()
            .id("runner-page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(16.0))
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
        let mut page = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(content);
        if self.confirm_delete {
            page = page.child(Modal::confirm(
                format!("Delete runner {}?", runner.name),
                "This removes the runner record. If the runner is still active, it will \
                 re-register on its next start.",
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
