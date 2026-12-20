//! The Run dialog: a form for the inputs of a spec or a gate, with a preview of the
//! jobs it would create, checked with the same rules as the server before it is sent.
//!
//! The inputs are the ones the server read from the program, stored or, where they depend on each
//! other, asked for again after each change (D300), so the GUI never runs Starlark. An open gate's page shows the same thing in place of a dialog.

use futures_util::FutureExt;
use gpui::{
    Context, Div, Entity, EventEmitter, IntoElement, Render, SharedString, Subscription, Window,
    div, prelude::*, px,
};
use metor_ci_types::gate::Gate;
use metor_ci_types::spec::{Input, JobSpec};
use metor_ci_types::{Job, JobId, Object};
use metor_gpui::{DialogButton, Modal, StateTone};
use serde_json::{Map, Value};

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::{Session, session};
use crate::views::common::{error_message, link, muted, primary_button};
use crate::views::form::{FormEvent, InputForm};
use crate::views::preview::{PreviewPane, Previewed, Source};

/// What the dialog tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEvent {
    /// It ran or was submitted, and the app went to what it made.
    Ran,
    Closed,
}

/// What the dialog runs.
enum Runs {
    Spec(Object<JobSpec>),
    /// A gate (plan 26): its jobs become its children.
    Gate {
        id: JobId,
        name: String,
        /// The gate whose submission the form opened on.
        from: Option<JobId>,
        /// Shown on the gate's own page instead of as a dialog.
        inline: bool,
    },
}

impl Runs {
    fn title(&self) -> String {
        match self {
            Self::Spec(spec) => format!("Run {}", spec.name),
            Self::Gate { name, .. } => name.clone(),
        }
    }
}

/// Runs one spec, or submits one gate, with arguments picked from its inputs.
pub struct RunDialog {
    runs: Runs,
    form: Entity<InputForm>,
    preview: Entity<PreviewPane>,
    error: Option<SharedString>,
    running: bool,
    /// Whether to run once the server has said that no other fields follow from the values.
    queued: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RunEvent> for RunDialog {}

impl RunDialog {
    pub fn new(spec: Object<JobSpec>, cx: &mut Context<Self>) -> Self {
        let source = Source::Spec(spec.id);
        let (inputs, dynamic) = (&spec.spec.inputs, spec.spec.dynamic);
        let form = Self::form_for(inputs, dynamic, &Map::new(), source, cx);
        Self::with_form(Runs::Spec(spec), form, source, cx)
    }

    /// The form that submits `gate`, the gate of `job`, opened on the earlier submission if it was
    /// asked again (D290). `inline` draws it on a page instead of as a dialog.
    pub fn for_gate(job: &Object<Job>, gate: &Gate, inline: bool, cx: &mut Context<Self>) -> Self {
        let empty = Map::new();
        let start = gate.prefill.as_ref().map_or(&empty, |p| &p.args);
        let source = Source::Gate(job.id);
        let form = Self::form_for(&gate.inputs, gate.dynamic, start, source, cx);
        let runs = Runs::Gate {
            id: job.id,
            name: job.name.clone(),
            from: gate.prefill.as_ref().map(|p| p.from),
            inline,
        };
        Self::with_form(runs, form, source, cx)
    }

    /// The form for `inputs`, starting at `start`. It asks `source` for the rest if they, or the
    /// settings of a stage, depend on each other.
    fn form_for(
        inputs: &[Input],
        dynamic: bool,
        start: &Map<String, Value>,
        source: Source,
        cx: &mut Context<Self>,
    ) -> Entity<InputForm> {
        cx.new(|cx| {
            let form = InputForm::new(inputs, start, cx);
            match dynamic || inputs.iter().any(Input::has_dynamic_blocks) {
                true => form.asking(source, cx),
                false => form,
            }
        })
    }

    fn with_form(
        runs: Runs,
        form: Entity<InputForm>,
        source: Source,
        cx: &mut Context<Self>,
    ) -> Self {
        let preview = cx.new(|_| PreviewPane::new(source));
        let subscriptions = vec![
            cx.subscribe(&form, |this, _, event, cx| match event {
                FormEvent::Changed | FormEvent::Typed => {
                    this.queued = false;
                    this.ask_preview(cx);
                }
                FormEvent::Submitted => this.run(cx),
                FormEvent::Refreshed { changed } => {
                    this.ask_preview(cx);
                    // Fields that nobody has seen yet are for them to look at first.
                    if std::mem::take(&mut this.queued) && !changed {
                        this.run(cx);
                    }
                    cx.notify();
                }
            }),
            cx.subscribe(&preview, |this, pane, _: &Previewed, cx| {
                let places = pane.read(cx).stage_places();
                this.form.update(cx, |f, cx| f.set_places(&places, cx));
            }),
        ];
        let mut this = Self {
            runs,
            form,
            preview,
            error: None,
            running: false,
            queued: false,
            _subscriptions: subscriptions,
        };
        this.ask_preview(cx);
        this
    }

    fn ask_preview(&mut self, cx: &mut Context<Self>) {
        let form = self.form.read(cx);
        let args = form.passes(cx).then(|| form.values(cx));
        self.preview.update(cx, |p, cx| p.ask(args, cx));
    }

    pub fn form(&self) -> &Entity<InputForm> {
        &self.form
    }

    /// The preview of the jobs it would create.
    pub fn preview(&self) -> &Entity<PreviewPane> {
        &self.preview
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

    /// Checks every field and, if they all pass, runs the spec or submits the gate.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        let args = self.form.update(cx, |f, cx| f.submit(cx));
        self.queued = self.form.read(cx).is_waiting();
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
            Runs::Gate { id, .. } => {
                let (id, api) = (*id, client.jobs());
                async move {
                    let made = api.submit_gate(id, args).await?;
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
                    .child("Starts from what was submitted to")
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
            .child(self.preview.clone())
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))))
    }

    fn label(&self, cx: &gpui::App) -> &'static str {
        match (&self.runs, self.running || self.queued) {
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
                    body.max_w(px(if wide { 1100.0 } else { 560.0 }))
                        .px(px(16.0))
                        .py(px(14.0))
                        .child(div().flex().flex_row().child(submit)),
                )
                .into_any_element();
        }
        // The stage builder's canvas takes what room there is.
        let (width, height) = if wide {
            (1000.0, f32::from(window.viewport_size().height) - 180.0)
        } else {
            (460.0, 520.0)
        };
        let body = div()
            .id("run-dialog")
            .w(crate::views::common::dialog_width(width, window))
            .max_h(px(height.max(240.0)))
            .overflow_y_scroll()
            .child(body);
        Modal::new(self.runs.title())
            .max_width(width + 34.0)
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
