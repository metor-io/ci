//! One queue: its config, the jobs holding its slots, the waiting entries in
//! order, and recent jobs. Users may remove entries; admins may also reorder them, pause or
//! resume the queue, change its concurrency and delete it.

use gpui::{
    App, Context, Div, Entity, IntoElement, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_client::Mutate;
use metor_ci_types::api::{JobFilter, QueueFilter, Ref};
use metor_ci_types::queue::MAX_CONCURRENCY;
use metor_ci_types::{Code, Job, JobStateKind, Object, Queue, QueueEntryId, QueueId};
use metor_gpui::{Modal, SelectableText, StateTone, theme};

use super::list::state_pill;
use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::{Session, session};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{
    TimeStyle, button, card, danger_button, error_message, field, heading, link, message, muted,
};
use crate::views::jobs::ACTIVE;
use crate::views::jobs::rows::Names;

/// A queue's page.
pub struct QueuePage {
    /// Runner and spec names for the job rows.
    names: Names,
    name: String,
    queues: Entity<Store<Queue>>,
    /// Jobs in the queue that are still going, and finished ones, once the queue's id is known.
    active: Option<Entity<Store<Job>>>,
    recent: Option<Entity<Store<Job>>>,
    confirm_delete: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl QueuePage {
    pub fn new(name: String, cx: &mut Context<Self>) -> Self {
        let queues = Stores::open(
            Scope::All(QueueFilter {
                project: crate::project::here(cx).id(),
                ..QueueFilter::default()
            }),
            cx,
        );
        let subscriptions = vec![cx.observe(&queues, |this, _, cx| this.sync(cx))];
        let mut page = Self {
            names: Names::open(cx),
            name,
            queues,
            active: None,
            recent: None,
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

    fn queue<'a>(&self, cx: &'a App) -> Option<&'a Object<Queue>> {
        self.queues
            .read(cx)
            .items
            .iter()
            .find(|q| q.name == self.name || q.id.to_string() == self.name)
    }

    /// The waiting entries' ids, in order.
    pub fn entries(&self, cx: &App) -> Vec<QueueEntryId> {
        self.queue(cx)
            .map(|q| q.spec.entries.iter().map(|e| e.id).collect())
            .unwrap_or_default()
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        if self.active.is_none()
            && let Some(id) = self.queue(cx).map(|q| q.id)
        {
            self.open_jobs(id, cx);
        }
        cx.notify();
    }

    fn open_jobs(&mut self, id: QueueId, cx: &mut Context<Self>) {
        let active = Stores::open(
            Scope::All(JobFilter {
                queue: Some(id),
                state: Some(ACTIVE.to_vec()),
                ..Default::default()
            }),
            cx,
        );
        let recent = Stores::open(
            Scope::Paged(JobFilter {
                queue: Some(id),
                state: Some(JobStateKind::TERMINAL.to_vec()),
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

    /// Applies `f` to the queue and PUTs it, retrying on conflict; errors show on the page.
    pub fn edit(&mut self, f: impl Fn(&mut Queue) + Send + 'static, cx: &mut Context<Self>) {
        let (Some(client), Some(id)) =
            (session(cx).client().cloned(), self.queue(cx).map(|q| q.id))
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client
                .queues()
                .retry_on_conflict(id, |q| {
                    let before = q.spec.clone();
                    f(&mut q.spec);
                    Ok(if q.spec == before {
                        Mutate::Skip
                    } else {
                        Mutate::Write
                    })
                })
                .await;
            this.update(cx, |this, cx| this.done(result.map(drop), cx))
                .ok();
        })
        .detach();
    }

    /// Removes a waiting entry.
    pub fn remove(&mut self, entry: QueueEntryId, cx: &mut Context<Self>) {
        let (Some(client), Some(id)) =
            (session(cx).client().cloned(), self.queue(cx).map(|q| q.id))
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client.queues().remove_entries(id, &[entry]).await;
            this.update(cx, |this, cx| this.done(result.map(drop), cx))
                .ok();
        })
        .detach();
    }

    /// Moves an entry one place up (`-1`) or down (`1`).
    fn shift(&mut self, entry: QueueEntryId, by: isize, cx: &mut Context<Self>) {
        self.edit(
            move |q| {
                let Some(from) = q.entries.iter().position(|e| e.id == entry) else {
                    return;
                };
                let to = from.saturating_add_signed(by).min(q.entries.len() - 1);
                let e = q.entries.remove(from);
                q.entries.insert(to, e);
            },
            cx,
        );
    }

    fn done(&mut self, result: Result<(), metor_ci_client::Error>, cx: &mut Context<Self>) {
        if let Err(e) = result
            && !Session::expire(&e, cx)
        {
            self.error = Some(e.to_string().into());
        }
        cx.notify();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        let (Some(client), Some(id)) =
            (session(cx).client().cloned(), self.queue(cx).map(|q| q.id))
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client.queues().delete(Ref::Id(id)).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => navigate(Route::Queues, cx),
                    Err(e) if e.is(Code::QueueBusy) => {
                        this.error = Some(
                            "Cannot delete a queue with active jobs or queued entries. Remove \
                             waiting entries and wait for active jobs to finish first."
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

    /// Handles `escape`, which closes the dialog or the error.
    pub fn key(&mut self, key: &str, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if key == "escape" && (self.confirm_delete || self.error.is_some()) {
            self.confirm_delete = false;
            self.error = None;
            cx.notify();
            return true;
        }
        false
    }

    /// The page header: the queue's name and state, and for admins pause, the concurrency
    /// stepper and Delete.
    fn header(
        &self,
        q: &Object<Queue>,
        admin: bool,
        cx: &mut Context<Self>,
    ) -> metor_gpui::PageHeader {
        let theme = theme(cx);
        let concurrency = q.spec.concurrency;
        let paused = q.spec.paused;
        let crumbs = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .child(link("crumb-queues", "Queues", Route::Queues, cx))
            .child(div().text_color(muted(cx)).child("›"))
            .child(
                div()
                    .text_color(theme.text_primary)
                    .child(SelectableText::new("queue-name", q.name.clone())),
            );
        let header = crate::views::common::page_header(crumbs, cx)
            .after_title(state_pill(q, cx))
            .after_title(div().text_color(muted(cx)).child(format!("#{}", q.id)));
        if !admin {
            return header;
        }
        let stepper = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(
                button("queue-less", "−", cx).on_click(cx.listener(|this, _, _, cx| {
                    this.edit(
                        |q| {
                            if q.concurrency > 1 {
                                q.concurrency -= 1;
                            }
                        },
                        cx,
                    );
                })),
            )
            .child(
                div()
                    .text_color(muted(cx))
                    .child(format!("Concurrency: {concurrency}")),
            )
            .child(
                button("queue-more", "+", cx).on_click(cx.listener(|this, _, _, cx| {
                    this.edit(
                        |q| {
                            if q.concurrency < MAX_CONCURRENCY {
                                q.concurrency += 1;
                            }
                        },
                        cx,
                    );
                })),
            );
        header
            .action(
                button("queue-pause", if paused { "Resume" } else { "Pause" }, cx).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.edit(move |q| q.paused = !paused, cx);
                    }),
                ),
            )
            .action(stepper)
            .action(
                danger_button("queue-delete", "Delete", cx).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.confirm_delete = true;
                        cx.notify();
                    },
                )),
            )
    }

    fn waiting(&self, q: &Object<Queue>, admin: bool, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        if q.spec.entries.is_empty() {
            return div().text_color(muted(cx)).child("No queued entries.");
        }
        let last = q.spec.entries.len() - 1;
        q.spec.entries.iter().enumerate().fold(
            div().flex().flex_col().gap(px(2.0)),
            |list, (i, e)| {
                let entry = e.id;
                let parent = e.job.parent.map(|p| {
                    link(
                        ("queue-entry-parent", i),
                        format!("child of #{p}"),
                        Route::Job(JobRoute::new(p)),
                        cx,
                    )
                });
                list.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .h(px(28.0))
                        .px(px(8.0))
                        .child(
                            div()
                                .w(px(24.0))
                                .text_color(muted(cx))
                                .child(format!("{}", i + 1)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_color(theme.text_primary)
                                .child(e.job.name.clone().unwrap_or_else(|| "job".into())),
                        )
                        .children(parent)
                        .child(
                            div()
                                .text_color(muted(cx))
                                .child(format!("waiting {}", time.format(e.enqueued_at, now))),
                        )
                        .when(admin && i > 0, |row| {
                            row.child(button(("queue-up", i), "↑", cx).on_click(
                                cx.listener(move |this, _, _, cx| this.shift(entry, -1, cx)),
                            ))
                        })
                        .when(admin && i < last, |row| {
                            row.child(button(("queue-down", i), "↓", cx).on_click(
                                cx.listener(move |this, _, _, cx| this.shift(entry, 1, cx)),
                            ))
                        })
                        .child(
                            button(("queue-remove", i), "Remove", cx).on_click(
                                cx.listener(move |this, _, _, cx| this.remove(entry, cx)),
                            ),
                        ),
                )
            },
        )
    }
}

impl Render for QueuePage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let labels = self.names.labels(cx);
        let time = TimeStyle::from_settings(cx);
        let Some(q) = self.queue(cx).cloned() else {
            let status = self.queues.read(cx).status.clone();
            return div().size_full().child(match status {
                Status::Loading => message("Loading", cx),
                _ => error_message(format!("Queue {:?} not found.", self.name), cx),
            });
        };
        let admin = session(cx).is_admin();
        let (active, recent) = match (&self.active, &self.recent) {
            (Some(active), Some(recent)) => {
                let active_rows = labels.job_rows(
                    "queue-active",
                    active.read(cx).items.iter(),
                    "No active jobs.",
                    cx,
                );
                let recent_store = recent.read(cx);
                let more = recent_store.has_more();
                let recent_rows = labels
                    .job_rows(
                        "queue-recent",
                        recent_store.items.iter(),
                        "No finished jobs.",
                        cx,
                    )
                    .when(more, |rows| {
                        rows.child(div().pt(px(6.0)).child(
                            button("queue-more-jobs", "Load more", cx).on_click(cx.listener(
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
        let header = self.header(&q, admin, cx);
        let waiting = self.waiting(&q, admin, cx);
        let content = div()
            .id("queue-page")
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
                        "Slots",
                        format!("{} of {} in use", q.spec.active.len(), q.spec.concurrency),
                        cx,
                    ))
                    .child(field(
                        "Created",
                        SelectableText::new("queue-created", time.absolute(q.created_at)),
                        cx,
                    )),
            )
            .child(
                card(cx)
                    .child(heading(format!("Waiting ({})", q.spec.entries.len()), cx))
                    .child(waiting),
            )
            .child(card(cx).child(heading("Running", cx)).child(active))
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
                format!("Delete queue {}?", q.name),
                "Only empty, idle queues can be deleted. Completed job history is preserved.",
                "Delete queue",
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
