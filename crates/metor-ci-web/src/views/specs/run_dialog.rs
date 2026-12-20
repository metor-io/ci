//! The Run dialog: a form for the inputs of a spec, an action or a gate, with a preview of the
//! jobs it would create, checked with the same rules as the server before it is sent.
//!
//! The inputs are the stored ones, which the server read from the program, so the GUI never
//! runs Starlark. An open gate's page shows the same thing in place of a dialog.

use futures_util::FutureExt;
use gpui::{
    Context, Div, Entity, EventEmitter, IntoElement, Render, SharedString, Subscription, Window,
    div, prelude::*, px,
};
use metor_ci_types::api::RunAction;
use metor_ci_types::gate::Gate;
use metor_ci_types::spec::{Input, JobSpec};
use metor_ci_types::{ArtifactId, Job, JobId, Object};
use metor_gpui::{DialogButton, Modal, StateTone};
use serde_json::Map;

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::{Session, session};
use crate::views::common::{error_message, link, muted, primary_button};
use crate::views::form::{FormEvent, InputForm};
use crate::views::preview::{PreviewPane, Previewed, Source};

/// What the dialog tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEvent {
    /// It ran or was answered, and the app went to what it made.
    Ran,
    Closed,
}

/// What the dialog runs.
enum Runs {
    Spec(Object<JobSpec>),
    /// An action (plan 20 §8): its jobs are plain root jobs, and the first one opens.
    Action {
        id: ArtifactId,
        label: String,
    },
    /// A gate (plan 26): its jobs become its children.
    Gate {
        id: JobId,
        name: String,
        /// The gate whose answer the form opened on.
        from: Option<JobId>,
        /// Shown on the gate's own page instead of as a dialog.
        inline: bool,
    },
}

impl Runs {
    fn title(&self) -> String {
        match self {
            Self::Spec(spec) => format!("Run {}", spec.name),
            Self::Action { label, .. } => label.clone(),
            Self::Gate { name, .. } => name.clone(),
        }
    }
}

/// Runs one spec or action, or answers one gate, with arguments picked from its inputs.
pub struct RunDialog {
    runs: Runs,
    form: Entity<InputForm>,
    /// `None` for an action, which has no preview.
    preview: Option<Entity<PreviewPane>>,
    error: Option<SharedString>,
    running: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RunEvent> for RunDialog {}

impl RunDialog {
    pub fn new(spec: Object<JobSpec>, cx: &mut Context<Self>) -> Self {
        let form = cx.new(|cx| InputForm::new(&spec.spec.inputs, &Map::new(), cx));
        let source = Source::Spec(spec.id);
        Self::with_form(Runs::Spec(spec), form, Some(source), cx)
    }

    /// The dialog for action `id`, labelled `label`, with its inputs.
    pub fn for_action(
        id: ArtifactId,
        label: String,
        inputs: &[Input],
        cx: &mut Context<Self>,
    ) -> Self {
        let form = cx.new(|cx| InputForm::new(inputs, &Map::new(), cx));
        Self::with_form(Runs::Action { id, label }, form, None, cx)
    }

    /// The form that answers `gate`, the gate of `job`, opened on the earlier answer if it was
    /// asked again (D290). `inline` draws it on a page instead of as a dialog.
    pub fn for_gate(job: &Object<Job>, gate: &Gate, inline: bool, cx: &mut Context<Self>) -> Self {
        let empty = Map::new();
        let start = gate.prefill.as_ref().map_or(&empty, |p| &p.args);
        let form = cx.new(|cx| InputForm::new(&gate.inputs, start, cx));
        let runs = Runs::Gate {
            id: job.id,
            name: job.name.clone(),
            from: gate.prefill.as_ref().map(|p| p.from),
            inline,
        };
        Self::with_form(runs, form, Some(Source::Gate(job.id)), cx)
    }

    fn with_form(
        runs: Runs,
        form: Entity<InputForm>,
        source: Option<Source>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![cx.subscribe(&form, |this, _, event, cx| match event {
            FormEvent::Changed => this.ask_preview(cx),
            FormEvent::Submitted => this.run(cx),
        })];
        let preview = source.map(|s| cx.new(|_| PreviewPane::new(s)));
        if let Some(preview) = &preview {
            subscriptions.push(cx.subscribe(preview, |this, pane, _: &Previewed, cx| {
                let places = pane.read(cx).stage_places();
                this.form.update(cx, |f, cx| f.set_places(&places, cx));
            }));
        }
        let mut this = Self {
            runs,
            form,
            preview,
            error: None,
            running: false,
            _subscriptions: subscriptions,
        };
        this.ask_preview(cx);
        this
    }

    fn ask_preview(&mut self, cx: &mut Context<Self>) {
        let form = self.form.read(cx);
        let args = form.passes(cx).then(|| form.values(cx));
        if let Some(preview) = &self.preview {
            preview.update(cx, |p, cx| p.ask(args, cx));
        }
    }

    pub fn form(&self) -> &Entity<InputForm> {
        &self.form
    }

    /// The preview of the jobs it would create.
    pub fn preview(&self) -> Option<&Entity<PreviewPane>> {
        self.preview.as_ref()
    }

    /// Why the last attempt failed.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Sets a text input's value, as a person typing would.
    pub fn set_text(&mut self, name: &str, text: &str, cx: &mut Context<Self>) {
        self.form.update(cx, |f, cx| f.set_text(name, text, cx));
    }

    /// Picks `option` of a choice, or toggles it in a multi-select, as a click would.
    pub fn pick(&mut self, name: &str, option: &str, cx: &mut Context<Self>) {
        self.form.update(cx, |f, cx| f.pick(name, option, cx));
    }

    /// The problems shown now, by input.
    pub fn problems(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.form.read(cx).problems()
    }

    /// Checks every field and, if they all pass, runs the spec or action or answers the gate.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        let args = self.form.update(cx, |f, cx| f.submit(cx));
        cx.notify();
        let Some(args) = args.filter(|_| !self.running) else {
            return;
        };
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        self.running = true;
        self.error = None;
        let run = match &self.runs {
            Runs::Spec(spec) => {
                let (id, name) = (spec.id, spec.name.clone());
                let api = client.job_specs();
                async move {
                    let created = api.run(id, args).await?;
                    Ok(Some(Route::SpecRun(name, created.run.number)))
                }
                .boxed_local()
            }
            Runs::Action { id, .. } => {
                let (id, api) = (*id, client.artifacts());
                async move {
                    let ran = api.run(id, &RunAction { args }).await?;
                    Ok(ran.jobs.first().map(|j| Route::Job(JobRoute::new(*j))))
                }
                .boxed_local()
            }
            Runs::Gate { id, .. } => {
                let (id, api) = (*id, client.jobs());
                async move {
                    let made = api.answer(id, args).await?;
                    // The gate's graph shows the jobs it made, if any.
                    Ok((!made.jobs.is_empty()).then(|| Route::Job(JobRoute::new(id))))
                }
                .boxed_local()
            }
        };
        cx.spawn(async move |this, cx| {
            let result: Result<Option<Route>, metor_ci_client::Error> = run.await;
            this.update(cx, |this, cx| {
                this.running = false;
                match result {
                    Ok(route) => {
                        cx.emit(RunEvent::Ran);
                        if let Some(route) = route {
                            navigate(route, cx);
                        }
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
    }

    /// The form, where its values came from, the preview and the last error.
    fn body(&self, cx: &mut Context<Self>) -> Div {
        let empty = self.form.read(cx).is_empty();
        let nothing = match self.runs {
            Runs::Gate { .. } => "Approve it to go on, or cancel the job to decline.",
            _ => "This takes no inputs.",
        };
        let from = match &self.runs {
            Runs::Gate { from, .. } => *from,
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .children(from.map(|id| {
                div()
                    .flex()
                    .flex_row()
                    .gap(px(4.0))
                    .text_color(muted(cx))
                    .child("Starts from the answer to")
                    .child(link(
                        "prefilled-from",
                        format!("#{id}"),
                        Route::Job(JobRoute::new(id)),
                        cx,
                    ))
            }))
            .when(empty, |b| {
                b.child(div().text_color(muted(cx)).child(nothing))
            })
            .child(self.form.clone())
            .children(self.preview.clone())
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))))
    }

    fn label(&self, cx: &gpui::App) -> &'static str {
        match (&self.runs, self.running) {
            (Runs::Gate { .. }, true) => "Submitting…",
            (Runs::Gate { .. }, false) if self.form.read(cx).is_empty() => "Approve",
            (Runs::Gate { .. }, false) => "Submit",
            (_, true) => "Running…",
            (_, false) => "Run",
        }
    }
}

impl Render for RunDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = self.form.read(cx).has_stages();
        let label = self.label(cx);
        let body = self.body(cx);
        if matches!(self.runs, Runs::Gate { inline: true, .. }) {
            let submit = primary_button("gate-submit", label, cx)
                .on_click(cx.listener(|this, _, _, cx| this.run(cx)));
            return div()
                .id("gate-form")
                .size_full()
                .overflow_y_scroll()
                .child(
                    body.max_w(px(if wide { 860.0 } else { 560.0 }))
                        .px(px(16.0))
                        .py(px(14.0))
                        .child(div().flex().flex_row().child(submit)),
                )
                .into_any_element();
        }
        let width = if wide { 720.0 } else { 460.0 };
        let body = div()
            .id("run-dialog")
            .w(crate::views::common::dialog_width(width, window))
            .max_h(px(520.0))
            .overflow_y_scroll()
            .child(body);
        Modal::new(self.runs.title())
            .child(body)
            .action(
                DialogButton::new("run-cancel", "Cancel", None)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(RunEvent::Closed))),
            )
            .action(
                DialogButton::new("run-go", label, Some(StateTone::Active))
                    .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
            )
            .on_dismiss(cx.listener(|_, _, _, cx| cx.emit(RunEvent::Closed)))
            .into_any_element()
    }
}
