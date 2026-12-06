//! The Run dialog: one control per input of a spec or an action, starting from the defaults,
//! each checked with the same rules as the server before the run is sent.
//!
//! The inputs come from the spec's or action's stored `inputs`, which the server read from its
//! program, so the GUI never runs Starlark.

use std::rc::Rc;

use futures_util::FutureExt;
use gpui::{
    App, Context, Entity, EventEmitter, IntoElement, Render, SharedString, Subscription, Window,
    div, prelude::*, px,
};
use metor_ci_types::api::RunAction;
use metor_ci_types::spec::{Input, InputKind, JobSpec};
use metor_ci_types::{ArtifactId, Object};
use metor_gpui::{CONTROL_HEIGHT, DialogButton, Modal, Pill, StateTone, Switch, theme};
use serde_json::{Map, Value};

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::{Session, session};
use crate::views::common::{button, error_message, muted};
use crate::views::input::{Input as TextInput, InputEvent};

/// What the dialog tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEvent {
    /// The spec or action ran, and the app went to what it made.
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
}

impl Runs {
    fn title(&self) -> String {
        match self {
            Self::Spec(spec) => format!("Run {}", spec.name),
            Self::Action { label, .. } => label.clone(),
        }
    }
}

/// One input's control and its current value.
enum Control {
    Text(Entity<TextInput>),
    Boolean(bool),
    Choice(Option<String>),
    Choices(Vec<String>),
}

struct Field {
    input: Input,
    control: Control,
    /// Why the current value doesn't pass, once it has been checked.
    problem: Option<String>,
}

impl Field {
    /// The value to send, or `None` to let the default apply.
    fn value(&self, cx: &App) -> Option<Value> {
        match &self.control {
            Control::Text(t) => {
                let text = t.read(cx).text();
                let is_string = matches!(self.input.kind, InputKind::String { .. });
                match (text.is_empty(), is_string) {
                    // An emptied string input that has a default asks for the empty string.
                    (true, true) if !self.input.required() => Some(Value::String(String::new())),
                    (true, _) => None,
                    _ => Some(Value::String(text.to_owned())),
                }
            }
            Control::Boolean(b) => Some(Value::Bool(*b)),
            Control::Choice(c) => c.clone().map(Value::String),
            Control::Choices(cs) => Some(Value::Array(
                cs.iter().cloned().map(Value::String).collect(),
            )),
        }
    }

    fn check(&mut self, cx: &App) {
        self.problem = self.input.check(self.value(cx).as_ref()).err();
    }
}

/// Runs one spec or action with arguments picked from its inputs.
pub struct RunDialog {
    runs: Runs,
    fields: Vec<Field>,
    error: Option<SharedString>,
    running: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RunEvent> for RunDialog {}

/// A default as the text a field starts with.
fn default_text(v: &Option<Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

impl RunDialog {
    pub fn new(spec: Object<JobSpec>, cx: &mut Context<Self>) -> Self {
        let inputs = spec.spec.inputs.clone();
        Self::with_inputs(Runs::Spec(spec), &inputs, cx)
    }

    /// The dialog for action `id`, labelled `label`, with its inputs.
    pub fn for_action(
        id: ArtifactId,
        label: String,
        inputs: &[Input],
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_inputs(Runs::Action { id, label }, inputs, cx)
    }

    fn with_inputs(runs: Runs, inputs: &[Input], cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        let fields = inputs
            .iter()
            .enumerate()
            .map(|(i, input)| {
                let control = match &input.kind {
                    InputKind::Boolean => Control::Boolean(
                        input
                            .default
                            .as_ref()
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    ),
                    InputKind::Choice { .. } => Control::Choice(
                        input
                            .default
                            .as_ref()
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    ),
                    InputKind::Choices { .. } => Control::Choices(
                        input
                            .default
                            .as_ref()
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(|v| v.as_str().map(str::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default(),
                    ),
                    _ => {
                        let placeholder = match &input.kind {
                            InputKind::Integer { .. } => "a whole number",
                            InputKind::Number { .. } => "a number",
                            _ if input.required() => "required",
                            _ => "",
                        };
                        let text = cx.new(|cx| TextInput::new(placeholder, cx));
                        let start = default_text(&input.default);
                        text.update(cx, |t, cx| t.set_text(start, cx));
                        subscriptions.push(cx.subscribe(
                            &text,
                            move |this, _, event: &InputEvent, cx| match event {
                                InputEvent::Changed => {
                                    this.fields[i].check(cx);
                                    cx.notify();
                                }
                                InputEvent::Submitted => this.run(cx),
                                _ => {}
                            },
                        ));
                        Control::Text(text)
                    }
                };
                Field {
                    input: input.clone(),
                    control,
                    problem: None,
                }
            })
            .collect();
        Self {
            runs,
            fields,
            error: None,
            running: false,
            _subscriptions: subscriptions,
        }
    }

    /// Sets a text input's value, as a person typing would.
    pub fn set_text(&mut self, name: &str, text: &str, cx: &mut Context<Self>) {
        if let Some(Field {
            control: Control::Text(t),
            ..
        }) = self.fields.iter().find(|f| f.input.name == name)
        {
            t.update(cx, |t, cx| t.set_text(text.to_owned(), cx));
        }
    }

    /// Picks `option` of a choice, or toggles it in a multi-select, as a click would.
    pub fn pick(&mut self, name: &str, option: &str, cx: &mut Context<Self>) {
        let Some(field) = self.fields.iter_mut().find(|f| f.input.name == name) else {
            return;
        };
        match &mut field.control {
            Control::Choice(c) => *c = Some(option.to_owned()),
            Control::Choices(cs) => {
                if let Some(at) = cs.iter().position(|c| c == option) {
                    cs.remove(at);
                } else {
                    cs.push(option.to_owned());
                }
            }
            Control::Boolean(b) => *b = option == "true",
            Control::Text(_) => {}
        }
        field.check(cx);
        cx.notify();
    }

    /// The problems shown now, by input.
    pub fn problems(&self) -> Vec<(String, String)> {
        self.fields
            .iter()
            .filter_map(|f| f.problem.clone().map(|p| (f.input.name.clone(), p)))
            .collect()
    }

    /// Checks every field and, if they all pass, runs the spec.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        let mut args = Map::new();
        for f in &mut self.fields {
            f.check(cx);
            if let Some(v) = f.value(cx) {
                args.insert(f.input.name.clone(), v);
            }
        }
        cx.notify();
        if self.running || self.fields.iter().any(|f| f.problem.is_some()) {
            return;
        }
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

    /// Adds `by` to integer field `name`, within its bounds; an empty field starts at its
    /// lower bound or zero.
    fn step(&mut self, name: &str, by: i64, cx: &mut Context<Self>) {
        let Some(field) = self.fields.iter_mut().find(|f| f.input.name == name) else {
            return;
        };
        let (Control::Text(text), InputKind::Integer { min, max }) =
            (&field.control, &field.input.kind)
        else {
            return;
        };
        let now = text.read(cx).text().trim().parse::<i64>().ok();
        let next = now.map_or(min.unwrap_or(0), |n| n.saturating_add(by));
        let next = next
            .max(min.unwrap_or(i64::MIN))
            .min(max.unwrap_or(i64::MAX));
        text.update(cx, |t, cx| t.set_text(next.to_string(), cx));
        field.check(cx);
        cx.notify();
    }

    /// One input: its name and description, then its control (D226): a text field, number
    /// steppers for integers, the sliding switch for one choice and for booleans, and toggle
    /// pills for several choices.
    fn render_field(&self, ix: usize, f: &Field, cx: &mut Context<Self>) -> gpui::Div {
        let theme = theme(cx);
        let name = f.input.name.clone();
        let control = match &f.control {
            Control::Text(t) if matches!(f.input.kind, InputKind::Integer { .. }) => {
                let stepper =
                    |id: &'static str, label: &'static str, by: i64, cx: &mut Context<Self>| {
                        let name = name.clone();
                        button((id, ix), label, cx)
                            .on_click(cx.listener(move |this, _, _, cx| this.step(&name, by, cx)))
                    };
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(stepper("int-less", "−", -1, cx))
                    .child(div().w(px(120.0)).child(t.clone()))
                    .child(stepper("int-more", "+", 1, cx))
            }
            Control::Text(t) => div().child(t.clone()),
            Control::Boolean(b) => {
                let (on, name) = (*b, name.clone());
                div().child(
                    Switch::new(on, CONTROL_HEIGHT - 8.0, cx)
                        .apply(div().id(("bool", ix)).cursor_pointer(), &theme)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.pick(&name, if on { "false" } else { "true" }, cx)
                        })),
                )
            }
            Control::Choice(picked) => {
                let InputKind::Choice { options } = &f.input.kind else {
                    return div();
                };
                let labels = options
                    .iter()
                    .map(|o| SharedString::from(o.clone()))
                    .collect();
                let chosen = options
                    .iter()
                    .position(|o| picked.as_deref() == Some(o.as_str()));
                let options = options.clone();
                let this = cx.entity().downgrade();
                // Scrolls sideways when the options don't fit.
                div().child(
                    div().id(("choice-scroll", ix)).overflow_x_scroll().child(
                        Switch::choice(labels, chosen, CONTROL_HEIGHT - 4.0, cx)
                            .fit()
                            .on_pick(Rc::new(move |o, _, cx| {
                                this.update(cx, |this, cx| this.pick(&name, &options[o], cx))
                                    .ok();
                            }))
                            .apply(div().id(("choice", ix)), &theme),
                    ),
                )
            }
            Control::Choices(picked) => {
                let InputKind::Choices { options } = &f.input.kind else {
                    return div();
                };
                options.iter().enumerate().fold(
                    div().flex().flex_row().flex_wrap().gap(px(6.0)),
                    |row, (o_ix, o)| {
                        let (name, value) = (name.clone(), o.clone());
                        row.child(
                            Pill::toggle(picked.contains(o), o.clone())
                                .render(("choices", ix * 64 + o_ix), &theme)
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.pick(&name, &value, cx)),
                                ),
                        )
                    },
                )
            }
        };
        let required = if f.input.required() {
            div()
                .text_color(theme.state_color(StateTone::Failure))
                .child("required")
        } else {
            div()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_color(theme.text_primary)
                            .child(f.input.name.clone()),
                    )
                    .child(required),
            )
            .children(
                f.input
                    .description
                    .clone()
                    .map(|d| div().text_color(muted(cx)).child(d)),
            )
            .child(control)
            .children(f.problem.clone().map(|p| {
                div()
                    .text_color(theme.state_color(StateTone::Failure))
                    .child(format!("{} {p}", f.input.name))
            }))
    }
}

impl Render for RunDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fields: Vec<_> = self
            .fields
            .iter()
            .enumerate()
            .map(|(ix, f)| self.render_field(ix, f, cx))
            .collect();
        let body = div()
            .id("run-dialog")
            .w(crate::views::common::dialog_width(460.0, window))
            .max_h(px(520.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .when(fields.is_empty(), |b| {
                b.child(div().text_color(muted(cx)).child("This takes no inputs."))
            })
            .children(fields)
            .children(self.error.clone().map(|e| error_message(e, cx).p(px(0.0))));
        let label = if self.running { "Running…" } else { "Run" };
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
    }
}
