//! One spec's page: its description and inputs, its runs newest first, its program, and its
//! saved revisions. **Run** opens the dialog built from its inputs.

use gpui::{
    App, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div, prelude::*,
    px,
};
use metor_ci_types::Object;
use metor_ci_types::api::{JobSpecFilter, RunPage};
use metor_ci_types::spec::{JobSpec, RunTrigger, SpecRevision, SpecRun};
use metor_gpui::{ListRow, SelectableText, theme};

use super::run_dialog::{RunDialog, RunEvent};
use crate::app::navigate;
use crate::route::Route;
use crate::session::{Session, session};
use crate::store::{Scope, Status, Store, Stores};
use crate::views::common::{
    TimeStyle, button, card, error_message, heading, message, muted, primary_button,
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
    dialog_sub: Option<Subscription>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl SpecPage {
    pub fn new(name: String, cx: &mut Context<Self>) -> Self {
        let specs = Stores::open(
            Scope::All(JobSpecFilter {
                project: crate::project::here(cx).id(),
                ..JobSpecFilter::default()
            }),
            cx,
        );
        let subscriptions = vec![cx.observe(&specs, |_, _, cx| cx.notify())];
        let mut page = Self {
            name,
            specs,
            tab: Tab::Runs,
            runs: None,
            revisions: None,
            shown: None,
            dialog: None,
            dialog_sub: None,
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
        let Some(client) = crate::project::here(cx).api(cx) else {
            return;
        };
        let name = self.name.clone();
        cx.spawn(async move |this, cx| {
            let page = RunPage {
                limit: Some(50),
                before: None,
                meta: Default::default(),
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
        let Some(client) = crate::project::here(cx).api(cx) else {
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
            this.dialog_sub = None;
            if let RunEvent::Ran(_) = event {
                this.load_runs(cx);
            }
            cx.notify();
        });
        self.dialog_sub = Some(sub);
        self.dialog = Some(dialog);
        cx.notify();
    }

    /// `escape` closes the dialog.
    pub fn key(&mut self, key: &str, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if key == "escape" && self.dialog.take().is_some() {
            self.dialog_sub = None;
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
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let Some(runs) = &self.runs else {
            return message("Loading…", cx);
        };
        if runs.is_empty() {
            return message("No runs yet. Run it with the button above.", cx);
        }
        let theme = theme(cx);
        let name = self.name.clone();
        let spec_meta = self
            .spec(cx)
            .map(|s| s.spec.metadata.clone())
            .unwrap_or_default();
        runs.iter()
            .fold(div().flex().flex_col().gap(px(4.0)), |list, r| {
                let trigger = match &r.trigger {
                    RunTrigger::Manual => {
                        r.created_by.as_ref().map_or("manual".into(), |p| p.label())
                    }
                    RunTrigger::Webhook { delivery_id, .. } => {
                        format!("webhook delivery {delivery_id}")
                    }
                    RunTrigger::Job { job_id } => format!("job #{job_id}"),
                };
                let mut subtitle = match r.jobs.len() {
                    1 => format!("{trigger} · 1 job"),
                    n => format!("{trigger} · {n} jobs"),
                };
                if let Some(n) = r.rerun_of {
                    subtitle.push_str(&format!(" · rerun of #{n}"));
                }
                let route = Route::SpecRun(name.clone(), r.number);
                // A run's jobs aren't loaded here, so Cancel is always offered; the server
                // cancels whatever is still unfinished.
                let target = crate::views::menus::Target::Run {
                    spec: r.spec,
                    name: Some(name.clone()),
                    number: r.number,
                    active: true,
                    project: crate::project::here(cx).id(),
                };
                list.child(
                    ListRow {
                        subtitle: Some(subtitle.into()),
                        tags: {
                            let repo = crate::views::metadata::nearest_repo(
                                std::iter::once(&r.metadata)
                                    .chain(std::iter::once(&spec_meta))
                                    .chain(crate::project::here(cx).metadata()),
                            );
                            let mut pills = crate::views::metadata::row_pills(
                                &r.metadata,
                                repo.as_deref(),
                                &theme,
                            );
                            pills.extend(crate::views::common::args_pill(&r.args));
                            pills
                        },
                        meta: vec![time.format(r.created_at, now).into()],
                        ..ListRow::new(format!("#{}", r.number))
                    }
                    .card(
                        ("spec-run", r.number as usize),
                        false,
                        Some(crate::views::menus::more_button(
                            ("spec-run-more", r.number as usize),
                            target.clone(),
                            cx,
                        )),
                        &theme,
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        move |event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            crate::views::menus::open(target.clone(), event.position, cx);
                        },
                    )
                    .on_click(move |_, _, cx| navigate(route.clone(), cx)),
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
            .children({
                use crate::views::metadata::{Level, card};
                let mut levels = vec![Level::own(&spec.spec.metadata)];
                levels.extend(
                    crate::project::here(cx)
                        .metadata()
                        .map(|m| Level::from("project", m)),
                );
                card("spec-meta", &levels, cx)
            })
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
