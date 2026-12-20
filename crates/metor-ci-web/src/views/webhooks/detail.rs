//! One webhook: the URL to give the sender, how deliveries are verified, and tabs
//! for the delivery history, the template and the jobs it created. Deliveries have no watch, so
//! the tab loads them when the page opens and on Refresh.

use std::sync::Arc;

use gpui::{
    App, Context, Div, Entity, IntoElement, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_types::api::{Delivery, DeliveryOutcome, JobFilter, PageParams, Ref, WebhookFilter};
use metor_ci_types::{DeliveryId, Job, Object, Webhook, WebhookId};
use metor_gpui::{CONTROL_RADIUS, JsonTree, Modal, SelectableText, StateTone, theme};

use super::{verify_label, verify_pill};
use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::{Session, session};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{
    TimeStyle, button, card, danger_button, error_message, field, heading, link, message, muted,
    selector, tone_pill,
};
use crate::views::jobs::rows::Names;

/// Deliveries fetched per page.
const DELIVERY_PAGE: u32 = 50;

/// The tabs of a webhook page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Deliveries,
    Template,
    Jobs,
}

const TABS: &[(&str, Tab)] = &[
    ("Deliveries", Tab::Deliveries),
    ("Template", Tab::Template),
    ("Jobs", Tab::Jobs),
];

/// A webhook's page.
pub struct WebhookPage {
    /// Runner and spec names for the job rows.
    names: Names,
    name: String,
    hooks: Entity<Store<Webhook>>,
    tab: Tab,
    /// The loaded deliveries, newest first, and the cursor for more.
    deliveries: Vec<Delivery>,
    next_after: Option<i64>,
    loading: bool,
    loaded_for: Option<WebhookId>,
    /// The delivery open in the side panel, with its body.
    selected: Option<Delivery>,
    body_tree: Option<Entity<JsonTree>>,
    jobs: Option<Entity<Store<Job>>>,
    confirm_delete: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl WebhookPage {
    pub fn new(name: String, cx: &mut Context<Self>) -> Self {
        let hooks = Stores::open(
            Scope::All(WebhookFilter {
                project: crate::project::here(cx).id(),
                ..WebhookFilter::default()
            }),
            cx,
        );
        let subscriptions = vec![cx.observe(&hooks, |this, _, cx| this.sync(cx))];
        let mut page = Self {
            names: Names::open(cx),
            name,
            hooks,
            tab: Tab::Deliveries,
            deliveries: Vec::new(),
            next_after: None,
            loading: false,
            loaded_for: None,
            selected: None,
            body_tree: None,
            jobs: None,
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

    /// The loaded deliveries' ids, newest first.
    pub fn delivery_ids(&self) -> Vec<DeliveryId> {
        self.deliveries.iter().map(|d| d.id).collect()
    }

    /// The delivery open in the side panel.
    pub fn selected(&self) -> Option<&Delivery> {
        self.selected.as_ref()
    }

    fn hook<'a>(&self, cx: &'a App) -> Option<&'a Object<Webhook>> {
        self.hooks
            .read(cx)
            .items
            .iter()
            .find(|h| h.name == self.name || h.id.to_string() == self.name)
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.hook(cx).map(|h| h.id)
            && self.loaded_for != Some(id)
        {
            self.loaded_for = Some(id);
            let jobs = Stores::open(
                Scope::Paged(JobFilter {
                    webhook: Some(id),
                    ..Default::default()
                }),
                cx,
            );
            self._subscriptions
                .push(cx.observe(&jobs, |_, _, cx| cx.notify()));
            self.jobs = Some(jobs);
            self.refresh(cx);
        }
        cx.notify();
    }

    /// Loads the newest page of deliveries again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load(None, cx);
    }

    fn load(&mut self, after: Option<i64>, cx: &mut Context<Self>) {
        let (Some(client), Some(id)) = (session(cx).client().cloned(), self.hook(cx).map(|h| h.id))
        else {
            return;
        };
        self.loading = true;
        cx.notify();
        let page = PageParams {
            limit: Some(DELIVERY_PAGE),
            after,
            order: None,
        };
        cx.spawn(async move |this, cx| {
            let result = client.webhooks().deliveries(id, &page).await;
            this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(list) => {
                        if after.is_none() {
                            this.deliveries.clear();
                        }
                        this.deliveries.extend(list.items);
                        this.next_after = list.next_after;
                    }
                    Err(e) => this.fail(&e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens a delivery, with its body, in the side panel.
    pub fn select(&mut self, delivery: DeliveryId, cx: &mut Context<Self>) {
        let (Some(client), Some(id)) = (session(cx).client().cloned(), self.hook(cx).map(|h| h.id))
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client.webhooks().delivery(id, delivery).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(d) => {
                        let json = d
                            .body
                            .as_deref()
                            .and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok());
                        this.body_tree = json.map(|v| cx.new(|cx| JsonTree::new(Arc::new(v), cx)));
                        this.selected = Some(d);
                    }
                    Err(e) => this.fail(&e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn fail(&mut self, e: &metor_ci_client::Error, cx: &mut Context<Self>) {
        if !Session::expire(e, cx) {
            self.error = Some(e.to_string().into());
        }
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        let (Some(client), Some(id)) = (session(cx).client().cloned(), self.hook(cx).map(|h| h.id))
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client.webhooks().delete(Ref::Id(id)).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => navigate(Route::Webhooks, cx),
                    Err(e) => this.fail(&e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Handles `escape`, which closes the dialog, the error or the side panel.
    pub fn key(&mut self, key: &str, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if key != "escape" {
            return false;
        }
        if self.confirm_delete || self.error.is_some() {
            self.confirm_delete = false;
            self.error = None;
        } else if self.selected.is_some() {
            self.selected = None;
            self.body_tree = None;
        } else {
            return false;
        }
        cx.notify();
        true
    }

    fn deliveries_tab(&self, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                button("deliveries-refresh", "Refresh", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
            .when(self.loading, |row| {
                row.child(div().text_color(muted(cx)).child("Loading"))
            });
        let list = if self.deliveries.is_empty() && !self.loading {
            div().text_color(muted(cx)).child("No deliveries yet.")
        } else {
            self.deliveries.iter().enumerate().fold(
                div().flex().flex_col().gap(px(2.0)),
                |list, (i, d)| {
                    let id = d.id;
                    let chosen = self.selected.as_ref().is_some_and(|s| s.id == id);
                    let job = d.job_id.map(|j| {
                        link(
                            ("delivery-job", i),
                            format!("#{j}"),
                            Route::Job(JobRoute::new(j)),
                            cx,
                        )
                    });
                    list.child(
                        div()
                            .id(("delivery-row", i))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .h(px(28.0))
                            .px(px(8.0))
                            .rounded(px(CONTROL_RADIUS))
                            .cursor_pointer()
                            .when(chosen, |row| row.bg(theme.selection_bg))
                            .hover(|s| s.bg(theme.selection_bg))
                            .child(
                                div()
                                    .w(px(56.0))
                                    .text_color(muted(cx))
                                    .child(format!("{id}")),
                            )
                            .child(outcome_pill(d, cx))
                            .children(job)
                            .child(div().flex_1())
                            .child(
                                div()
                                    .text_color(muted(cx))
                                    .child(time.format(d.received_at, now)),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx))),
                    )
                },
            )
        };
        let more = self.next_after.map(|after| {
            button("deliveries-more", "Load more", cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.load(Some(after), cx);
                },
            ))
        });
        let mut row = div().flex().flex_row().gap(px(16.0)).child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(toolbar)
                .child(list)
                .children(more),
        );
        if let Some(d) = &self.selected {
            row = row.child(self.delivery_panel(d, cx));
        }
        row
    }

    fn delivery_panel(&self, d: &Delivery, cx: &mut Context<Self>) -> Div {
        let time = TimeStyle::from_settings(cx);
        let mut panel = card(cx)
            .w(px(420.0))
            .flex_none()
            .child(heading(format!("Delivery {}", d.id), cx))
            .child(field("Outcome", outcome_pill(d, cx), cx))
            .child(field(
                "Received",
                SelectableText::new("delivery-received", time.absolute(d.received_at)),
                cx,
            ));
        if let DeliveryOutcome::RenderFailed { message } = &d.outcome {
            panel = panel.child(error_message(message.clone(), cx).p(px(0.0)));
        }
        if let DeliveryOutcome::Invalid { violations } = &d.outcome {
            for (i, v) in violations.iter().enumerate() {
                panel = panel.child(
                    error_message(v.to_string(), cx)
                        .id(("delivery-violation", i))
                        .p(px(0.0)),
                );
            }
        }
        panel = panel.child(heading("Headers", cx));
        for (i, (k, v)) in d.headers.iter().enumerate() {
            panel = panel.child(field(
                k.clone(),
                SelectableText::new(("delivery-header", i), v.clone()),
                cx,
            ));
        }
        panel = panel.child(heading("Body", cx));
        match (&self.body_tree, &d.body) {
            (Some(tree), _) => panel.child(div().h(px(320.0)).child(tree.clone())),
            (None, Some(body)) => panel.child(SelectableText::new("delivery-body", body.clone())),
            (None, None) => panel.child(div().text_color(muted(cx)).child("Body not stored.")),
        }
    }
}

/// A delivery's outcome as a state pill.
fn outcome_pill(d: &Delivery, cx: &App) -> Div {
    let (tone, label) = match &d.outcome {
        DeliveryOutcome::Created => (StateTone::Success, "created".to_string()),
        DeliveryOutcome::Enqueued => (StateTone::Queued, "enqueued".to_string()),
        DeliveryOutcome::Skipped => (StateTone::Skipped, "skipped".to_string()),
        DeliveryOutcome::Rejected { code } => (StateTone::Failure, format!("rejected {code}")),
        DeliveryOutcome::RenderFailed { .. } => (StateTone::Failure, "render failed".to_string()),
        DeliveryOutcome::Invalid { .. } => (StateTone::Failure, "invalid job".to_string()),
    };
    tone_pill(tone, label, cx)
}

impl Render for WebhookPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let now = session(cx).now();
        let labels = self.names.labels(cx);
        let time = TimeStyle::from_settings(cx);
        let Some(h) = self.hook(cx).cloned() else {
            let status = self.hooks.read(cx).status.clone();
            return div().size_full().child(match status {
                Status::Loading => message("Loading", cx),
                _ => error_message(format!("Webhook {:?} not found.", self.name), cx),
            });
        };
        let admin = session(cx).is_admin();
        let url = session(cx)
            .client()
            .zip(crate::project::here(cx).name())
            .map(|(c, project)| c.hook_url(project, &h.name))
            .unwrap_or_default();
        let secret = match h.spec.secret_set_at {
            Some(t) => time.format(t, now),
            None => format!("Not set (run `metor-ci webhook secret set {}`)", h.name),
        };
        let summary = card(cx)
            .child(field("URL", SelectableText::new("webhook-url", url), cx))
            .child(field("Verify", verify_label(&h.spec.verify), cx))
            .child(field(
                "Secret set",
                SelectableText::new("webhook-secret", secret),
                cx,
            ))
            .child(field(
                "When",
                SelectableText::new(
                    "webhook-when",
                    h.spec.when.clone().unwrap_or_else(|| "always".into()),
                ),
                cx,
            ));
        let this = cx.entity().downgrade();
        let tabs = selector(
            "webhook-tabs",
            TABS,
            self.tab,
            move |tab, cx| {
                this.update(cx, |this, cx| {
                    this.tab = tab;
                    cx.notify();
                })
                .ok();
            },
            cx,
        );
        let crumbs = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .child(link("crumb-webhooks", "Webhooks", Route::Webhooks, cx))
            .child(div().text_color(muted(cx)).child("›"))
            .child(
                div()
                    .text_color(theme.text_primary)
                    .child(SelectableText::new("webhook-name", h.name.clone())),
            );
        let header = crate::views::common::page_header(crumbs, cx)
            .after_title(verify_pill(&h, cx))
            .after_title(div().text_color(muted(cx)).child(format!("#{}", h.id)))
            .actions(admin.then(|| {
                danger_button("webhook-delete", "Delete", cx).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.confirm_delete = true;
                        cx.notify();
                    },
                ))
            }))
            .tabs(Some(tabs));
        let body = match self.tab {
            Tab::Deliveries => self.deliveries_tab(cx),
            Tab::Template => {
                let args = h
                    .spec
                    .args
                    .clone()
                    .unwrap_or_else(|| "Default spec arguments".into());
                card(cx)
                    .child(heading("Spec", cx))
                    .child(SelectableText::new("webhook-spec", h.spec.spec.to_string()))
                    .child(heading("Args", cx))
                    .child(SelectableText::new("webhook-args", args))
            }
            Tab::Jobs => match &self.jobs {
                Some(jobs) => {
                    let store = jobs.read(cx);
                    let more = store.has_more();
                    labels
                        .job_rows("webhook-job", store.items.iter(), "No jobs yet", cx)
                        .when(more, |rows| {
                            rows.child(div().pt(px(6.0)).child(
                                button("webhook-more-jobs", "Load more", cx).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        if let Some(jobs) = &this.jobs {
                                            jobs.update(cx, |s, cx| s.load_more(cx));
                                        }
                                    },
                                )),
                            ))
                        })
                }
                None => message("Loading", cx),
            },
        };
        let content = div()
            .id("webhook-page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(16.0))
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))))
            .child(summary)
            .child(body);
        let mut page = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(content);
        if self.confirm_delete {
            page = page.child(Modal::confirm(
                format!("Delete webhook {}?", h.name),
                "This deletes the webhook secret and delivery history. Jobs created by this \
                 webhook are preserved.",
                "Delete webhook",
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
