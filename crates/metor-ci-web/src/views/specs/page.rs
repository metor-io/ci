//! One spec's page: its description and inputs, its runs newest first, its program, and its
//! saved revisions. **Run** opens the dialog built from its inputs.

use gpui::{
    App, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div, prelude::*,
    px,
};
use metor_ci_types::Object;
use metor_ci_types::api::{JobSpecFilter, RunPage};
use metor_ci_types::spec::{JobSpec, RunTrigger, SpecRevision, SpecRun};
use metor_gpui::{SelectableText, theme};

use super::run_dialog::{RunDialog, RunEvent};
use crate::route::Route;
use crate::session::{Session, session};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{
    TimeStyle, button, card, error_message, heading, link, message, muted, primary_button,
};

/// The page's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Runs,
    Program,
    Revisions,
}

/// One spec's page.
pub struct SpecPage {
    name: String,
    specs: Entity<Store<JobSpec>>,
    tab: Tab,
    runs: Option<Vec<SpecRun>>,
    revisions: Option<Vec<SpecRevision>>,
    /// The revision whose program the Revisions tab shows.
    shown: Option<u32>,
    dialog: Option<Entity<RunDialog>>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl SpecPage {
    pub fn new(name: String, cx: &mut Context<Self>) -> Self {
        let specs = Stores::open(Scope::All(JobSpecFilter::default()), cx);
        let subscriptions = vec![cx.observe(&specs, |_, _, cx| cx.notify())];
        let mut page = Self {
            name,
            specs,
            tab: Tab::Runs,
            runs: None,
            revisions: None,
            shown: None,
            dialog: None,
            error: None,
            _subscriptions: subscriptions,
        };
        page.load_runs(cx);
        page
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn spec<'a>(&self, cx: &'a App) -> Option<&'a Object<JobSpec>> {
        self.specs
            .read(cx)
            .items
            .iter()
            .find(|s| s.name == self.name || s.id.to_string() == self.name)
    }

    /// The run numbers listed, newest first.
    pub fn run_numbers(&self) -> Vec<u64> {
        self.runs.iter().flatten().map(|r| r.number).collect()
    }

    /// The open Run dialog.
    pub fn dialog(&self) -> Option<&Entity<RunDialog>> {
        self.dialog.as_ref()
    }

    fn load_runs(&mut self, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        let name = self.name.clone();
        cx.spawn(async move |this, cx| {
            let page = RunPage {
                limit: Some(50),
                before: None,
            };
            let result = client.job_specs().runs(name.as_str(), &page).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(list) => this.runs = Some(list.items),
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            this.error = Some(format!("Couldn't load runs: {e}").into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn load_revisions(&mut self, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        let name = self.name.clone();
        cx.spawn(async move |this, cx| {
            let result = client.job_specs().revisions(name.as_str()).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(list) => {
                        this.shown = list.items.first().map(|r| r.revision);
                        this.revisions = Some(list.items);
                    }
                    Err(e) => this.error = Some(format!("Couldn't load revisions: {e}").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens the Run dialog.
    pub fn open_run(&mut self, cx: &mut Context<Self>) {
        let Some(spec) = self.spec(cx).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| RunDialog::new(spec, cx));
        let sub = cx.subscribe(&dialog, |this, _, event: &RunEvent, cx| {
            this.dialog = None;
            if let RunEvent::Ran(_) = event {
                this.load_runs(cx);
            }
            cx.notify();
        });
        self._subscriptions.push(sub);
        self.dialog = Some(dialog);
        cx.notify();
    }

    /// `escape` closes the dialog.
    pub fn key(&mut self, key: &str, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if key == "escape" && self.dialog.take().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab == Tab::Revisions && self.revisions.is_none() {
            self.load_revisions(cx);
        }
        cx.notify();
    }

    fn runs_tab(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = theme(cx);
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let Some(runs) = &self.runs else {
            return message("Loading…", cx);
        };
        if runs.is_empty() {
            return message("No runs yet. Run it with the button above.", cx);
        }
        runs.iter().fold(card(cx).gap(px(2.0)), |list, r| {
            let trigger = match &r.trigger {
                RunTrigger::Manual => r.created_by.as_ref().map_or("manual".into(), |p| p.label()),
                RunTrigger::Webhook { delivery_id, .. } => {
                    format!("webhook delivery {delivery_id}")
                }
                RunTrigger::Job { job_id } => format!("job #{job_id}"),
            };
            let title = link(
                ("spec-run", r.number as usize),
                format!("#{}", r.number),
                Route::SpecRun(self.name.clone(), r.number),
                cx,
            );
            let again = r
                .rerun_of
                .map(|n| format!("again of #{n}"))
                .unwrap_or_default();
            list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .h(px(28.0))
                    .child(div().w(px(60.0)).child(title))
                    .child(
                        div()
                            .w(px(110.0))
                            .text_color(muted(cx))
                            .child(time.format(r.created_at, now)),
                    )
                    .child(
                        div()
                            .w(px(70.0))
                            .text_color(muted(cx))
                            .child(format!("rev {}", r.revision)),
                    )
                    .child(div().w(px(180.0)).truncate().child(trigger))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.text_secondary)
                            .child(serde_json::to_string(&r.args).unwrap_or_default()),
                    )
                    .child(
                        div()
                            .text_color(muted(cx))
                            .child(format!("{} jobs {again}", r.jobs.len())),
                    ),
            )
        })
    }

    fn revisions_tab(&self, cx: &mut Context<Self>) -> gpui::Div {
        let Some(revisions) = &self.revisions else {
            return message("Loading…", cx);
        };
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let list = revisions.iter().fold(
            div().flex().flex_row().flex_wrap().gap(px(6.0)),
            |row, r| {
                let n = r.revision;
                let label = format!("rev {n} · {}", time.format(r.saved_at, now));
                let b = if self.shown == Some(n) {
                    primary_button(("rev", n as usize), label, cx)
                } else {
                    button(("rev", n as usize), label, cx)
                };
                row.child(b.on_click(cx.listener(move |this, _, _, cx| {
                    this.shown = Some(n);
                    cx.notify();
                })))
            },
        );
        let program = revisions
            .iter()
            .find(|r| Some(r.revision) == self.shown)
            .map(|r| r.program.clone())
            .unwrap_or_default();
        card(cx)
            .child(list)
            .child(SelectableText::new("spec-revision", program))
    }
}

impl Render for SpecPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let status = self.specs.read(cx).status.clone();
        let Some(spec) = self.spec(cx).cloned() else {
            let note = match status {
                Status::Failed(e) => error_message(format!("Couldn't load specs: {e}"), cx),
                Status::Loading => message("Loading…", cx),
                _ => message(format!("No spec {}", self.name), cx),
            };
            return div().size_full().child(note);
        };
        let tab = |label: &'static str, t: Tab, cx: &mut Context<Self>| {
            let b = if self.tab == t {
                primary_button(label, label, cx)
            } else {
                button(label, label, cx)
            };
            b.on_click(cx.listener(move |this, _, _, cx| this.set_tab(t, cx)))
        };
        let inputs = spec
            .spec
            .inputs
            .iter()
            .map(|i| {
                if i.required() {
                    format!("{}*", i.name)
                } else {
                    i.name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let header = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(16.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .text_color(theme.text_primary)
                            .child(spec.name.clone()),
                    )
                    .child(
                        div()
                            .text_color(muted(cx))
                            .child(format!("revision {}", spec.spec.revision)),
                    )
                    .child(div().flex_1())
                    .child(
                        primary_button("spec-run", "Run…", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.open_run(cx))),
                    ),
            )
            .children(spec.spec.description.clone().map(|d| div().child(d)))
            .child(div().text_color(muted(cx)).child(if inputs.is_empty() {
                "No inputs".into()
            } else {
                format!("Inputs: {inputs}")
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .pt(px(6.0))
                    .child(tab("Runs", Tab::Runs, cx))
                    .child(tab("Program", Tab::Program, cx))
                    .child(tab("Revisions", Tab::Revisions, cx)),
            );
        let body = match self.tab {
            Tab::Runs => self.runs_tab(cx),
            Tab::Program => card(cx)
                .child(heading("Program", cx))
                .child(SelectableText::new(
                    "spec-program",
                    spec.spec.program.clone(),
                )),
            Tab::Revisions => self.revisions_tab(cx),
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .children(self.error.clone().map(|e| error_message(e, cx)))
            .child(
                div()
                    .id("spec-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(16.0))
                    .child(body),
            )
            .children(self.dialog.clone())
    }
}
