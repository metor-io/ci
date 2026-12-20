//! One spec's page: its description and inputs, its runs newest first, its program, and its
//! saved revisions. **Run** opens the dialog built from its inputs.

use gpui::{
    App, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div, prelude::*,
    px,
};
use metor_ci_types::api::{JobFilter, JobSpecFilter, MAX_FILTER_IDS, RunPage};
use metor_ci_types::spec::{JobSpec, RunTrigger, SpecRevision, SpecRun};
use metor_ci_types::{Job, JobId, Object};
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
    /// Whether a load of the runs is in flight.
    loading_runs: bool,
    /// The listed runs' top-level jobs, watched, for each row's status and progress (D223).
    run_jobs: Option<Entity<Store<Job>>>,
    run_jobs_sub: Option<Subscription>,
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
        // A new run moves the spec's `last_run` (D224), so the list reloads to show it.
        let subscriptions = vec![cx.observe(&specs, |this: &mut Self, _, cx| {
            let newest = this.runs.as_ref().and_then(|r| r.first()).map(|r| r.number);
            let last = this
                .spec(cx)
                .and_then(|s| s.spec.last_run)
                .map(|r| r.number);
            if !this.loading_runs && this.runs.is_some() && last > newest {
                this.load_runs(cx);
            }
            cx.notify();
        })];
        let mut page = Self {
            name,
            specs,
            tab: Tab::Runs,
            runs: None,
            loading_runs: false,
            run_jobs: None,
            run_jobs_sub: None,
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
        self.loading_runs = true;
        cx.spawn(async move |this, cx| {
            let page = RunPage {
                limit: Some(50),
                before: None,
                meta: Default::default(),
            };
            let result = client.job_specs().runs(name.as_str(), &page).await;
            this.update(cx, |this, cx| {
                this.loading_runs = false;
                match result {
                    Ok(list) => {
                        this.runs = Some(list.items);
                        this.watch_run_jobs(cx);
                    }
                    Err(e) => {
                        if !Session::expire(&e, cx) {
                            this.error = Some(format!("Failed to load runs: {e}").into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Watches the listed runs' top-level jobs.
    fn watch_run_jobs(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<JobId> = self
            .runs
            .iter()
            .flatten()
            .flat_map(|r| r.jobs.iter().copied())
            .take(MAX_FILTER_IDS)
            .collect();
        if ids.is_empty() {
            self.run_jobs = None;
            self.run_jobs_sub = None;
            return;
        }
        let store = Stores::open(
            Scope::All(JobFilter {
                project: crate::project::here(cx).id(),
                ids: Some(ids),
                ..JobFilter::default()
            }),
            cx,
        );
        self.run_jobs_sub = Some(cx.observe(&store, |_, _, cx| cx.notify()));
        self.run_jobs = Some(store);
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
                    Err(e) => this.error = Some(format!("Failed to load revisions: {e}").into()),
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
            if let RunEvent::Ran = event {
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
            return message("Loading", cx);
        };
        if runs.is_empty() {
            return message("No runs yet. Select Run to start one.", cx);
        }
        let theme = theme(cx);
        let name = self.name.clone();
        let spec_meta = self
            .spec(cx)
            .map(|s| s.spec.metadata.clone())
            .unwrap_or_default();
        let jobs: Vec<Object<Job>> = self
            .run_jobs
            .as_ref()
            .map(|s| s.read(cx).items.iter().cloned().collect())
            .unwrap_or_default();
        let pulse = metor_gpui::motion::enabled(cx);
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
                    subtitle.push_str(&format!(" · re-run of #{n}"));
                }
                let route = Route::SpecRun(name.clone(), r.number);
                let mine: Vec<&Object<Job>> =
                    jobs.iter().filter(|j| r.jobs.contains(&j.id)).collect();
                // Until its jobs load, a run counts as active, so Cancel is offered; the server
                // cancels whatever is still unfinished.
                let active = mine.is_empty() || mine.iter().any(|j| !j.spec.state.is_terminal());
                let target = crate::views::menus::Target::Run {
                    spec: r.spec,
                    name: Some(name.clone()),
                    number: r.number,
                    active,
                    project: crate::project::here(cx).id(),
                };
                // The status tile and bar of a run, as on Home (D223).
                let state = mine
                    .iter()
                    .map(|j| crate::tone::job_tone(&j.spec))
                    .min_by_key(|&t| crate::views::home::severity(t));
                let progress = mine.iter().any(|j| j.spec.subtree.is_some()).then(|| {
                    crate::views::common::progress_bar(
                        &mine.iter().filter_map(|j| j.spec.subtree).sum(),
                        pulse,
                    )
                });
                list.child(
                    ListRow {
                        state,
                        progress,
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
            return message("Loading", cx);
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
        card(cx).child(list).child(crate::views::menus::copyable(
            div().child(SelectableText::new("spec-revision", program.clone())),
            "Copy program",
            program,
        ))
    }
}

impl Render for SpecPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.specs.read(cx).status.clone();
        let Some(spec) = self.spec(cx).cloned() else {
            let note = match status {
                Status::Failed(e) => error_message(format!("Failed to load specs: {e}"), cx),
                Status::Loading => message("Loading", cx),
                _ => message(format!("Spec {:?} not found.", self.name), cx),
            };
            return div().size_full().child(note);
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
        let entity = cx.entity().downgrade();
        let tabs = crate::views::common::selector(
            "spec-tabs",
            &[
                ("Runs", Tab::Runs),
                ("Program", Tab::Program),
                ("Revisions", Tab::Revisions),
            ],
            self.tab,
            move |t, cx| {
                entity.update(cx, |this, cx| this.set_tab(t, cx)).ok();
            },
            cx,
        );
        let meta = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_x(px(12.0))
            .children(spec.spec.description.clone().map(|d| div().child(d)))
            .child(div().text_color(muted(cx)).child(if inputs.is_empty() {
                "No inputs".into()
            } else {
                format!("Inputs: {inputs}")
            }));
        let header = crate::views::common::page_header(spec.name.clone(), cx)
            .after_title(
                div()
                    .text_color(muted(cx))
                    .child(format!("revision {}", spec.spec.revision)),
            )
            .action(
                primary_button("spec-run", "Run", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.open_run(cx))),
            )
            .meta(Some(meta))
            .tabs(Some(tabs));
        let meta_card = {
            use crate::views::metadata::{Level, card};
            let mut levels = vec![Level::own(&spec.spec.metadata)];
            levels.extend(
                crate::project::here(cx)
                    .metadata()
                    .map(|m| Level::from("project", m)),
            );
            card("spec-meta", &levels, &[], cx)
        };
        let body = match self.tab {
            Tab::Runs => self.runs_tab(cx),
            Tab::Program => card(cx)
                .child(heading("Program", cx))
                .child(crate::views::menus::copyable(
                    div().child(SelectableText::new(
                        "spec-program",
                        spec.spec.program.clone(),
                    )),
                    "Copy program",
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
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .children(meta_card)
                    .child(body),
            )
            .children(self.dialog.clone())
    }
}
