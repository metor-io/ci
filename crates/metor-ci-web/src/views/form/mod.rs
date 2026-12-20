//! A form with one control per input, checked with the server's own rules as it is filled in.
//! The Run dialog, gates and each stage of a plan use it.
//!
//! When the inputs depend on each other (D300), the form asks the server which ones there are after
//! every change. Fields are kept by name, so the one being typed in stays as it is.

mod canvas;
mod stages;

use std::collections::HashMap;
use std::time::Duration;

use gpui::{
    Anchor, App, Context, Div, Entity, EventEmitter, IntoElement, MouseButton, MouseDownEvent,
    Pixels, Point, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use metor_ci_types::api::Form;
use metor_ci_types::spec::{Input, InputKind};
use metor_gpui::menu::{floating, menu_card, menu_item};
use metor_gpui::{CONTROL_HEIGHT, Icon, Pill, StateTone, Switch, theme};
use serde_json::{Map, Value};

pub use stages::{BuilderView, StageBuilder};

use crate::session::{Session, session};
use crate::views::common::{button, muted};
use crate::views::input::{Input as TextInput, InputEvent};
use crate::views::preview::{SETTLE, Source};

/// How tall a dropdown gets before it scrolls.
const MENU_HEIGHT: f32 = 280.0;

/// What a form or a stage list tells its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormEvent {
    /// A value was picked.
    Changed,
    /// A value was typed, and may not be finished.
    Typed,
    /// `enter` was pressed in a field.
    Submitted,
    /// The server said which inputs the values call for. `changed` if those aren't the ones that
    /// showed before.
    Refreshed { changed: bool },
}

/// One input's control and its current value.
enum Control {
    Text(Entity<TextInput>),
    Boolean(bool),
    Choice(Option<String>),
    Choices(Vec<String>),
    Stages(Entity<StageBuilder>),
}

struct Field {
    input: Input,
    control: Control,
    /// Whether the value was chosen, rather than being the default.
    touched: bool,
    /// Why the current value doesn't pass, once it has been checked.
    problem: Option<String>,
    _subscription: Option<Subscription>,
}

impl Field {
    /// A field for `input` that starts at `value`, or else at its default.
    fn new(input: &Input, value: Option<&Value>, cx: &mut Context<InputForm>) -> Self {
        let start = value.or(input.default.as_ref());
        let (control, subscription) = InputForm::control(input, start, cx);
        let mut field = Self {
            input: input.clone(),
            control,
            touched: value.is_some(),
            problem: None,
            _subscription: subscription,
        };
        if field.touched {
            field.check(cx);
        }
        field
    }

    /// Makes this the field of `input`, which has the same name. A chosen value stays if the new
    /// rules leave room for it; otherwise the field goes to its new default.
    fn adapt(&mut self, input: &Input, cx: &mut Context<InputForm>) {
        if std::mem::discriminant(&self.input.kind) != std::mem::discriminant(&input.kind) {
            *self = Self::new(input, None, cx);
            return;
        }
        self.input = input.clone();
        match (&mut self.control, &input.kind) {
            (Control::Stages(list), InputKind::Stages { blocks, presets }) => {
                list.update(cx, |l, cx| {
                    l.set_palette(blocks.clone(), presets.clone(), cx)
                });
            }
            (Control::Text(text), _) if !self.touched => {
                let default = input.default.as_ref().map(field_text).unwrap_or_default();
                if text.read(cx).text() != default {
                    text.update(cx, |t, cx| t.set_text(default, cx));
                }
            }
            (Control::Choice(Some(picked)), InputKind::Choice { options })
                if self.touched && options.contains(picked) => {}
            (Control::Choices(picked), InputKind::Choices { options }) if self.touched => {
                picked.retain(|p| options.contains(p));
            }
            (Control::Text(_) | Control::Boolean(_), _) if self.touched => {}
            _ => *self = Self::new(input, None, cx),
        }
        if self.touched {
            self.check(cx);
        }
    }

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
            Control::Stages(s) => serde_json::to_value(s.read(cx).plan()).ok(),
        }
    }

    /// Why the value doesn't pass, if it doesn't.
    fn find_problem(&self, cx: &App) -> Option<String> {
        let stages = match &self.control {
            Control::Stages(s) => s.read(cx).problem(),
            _ => None,
        };
        stages.or_else(|| self.input.check(self.value(cx).as_ref()).err())
    }

    fn check(&mut self, cx: &App) {
        self.problem = self.find_problem(cx);
    }
}

/// Where a form stands with the server, when its inputs depend on each other.
enum Asked {
    /// It may ask for something else.
    Waiting,
    /// The fields are what the values call for.
    Settled,
    Failed(SharedString),
}

/// Asks the server which inputs there are (D300).
struct Asker {
    source: Source,
    asked: Asked,
    /// Whether the fields changed since the last [`FormEvent::Refreshed`].
    changed: bool,
    _asking: Task<()>,
}

/// One control per input.
pub struct InputForm {
    fields: Vec<Field>,
    /// The chosen values of fields that don't show now, for when they do again.
    kept: Map<String, Value>,
    /// `None` when the fields never change.
    asker: Option<Asker>,
    /// The choice whose dropdown is open, with the number of this opening, which keys its fade.
    menu: Option<(String, usize)>,
    menus_opened: usize,
    /// Where a press outside the dropdown closed it, so a press on its own button doesn't open
    /// it again.
    menu_closed_at: Option<Point<Pixels>>,
}

impl EventEmitter<FormEvent> for InputForm {}

/// A value as the text a field starts with.
fn field_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

impl InputForm {
    /// A form for `inputs`. Each starts at its value in `start`, or else its default. A value
    /// from `start` that no longer passes is kept and marked.
    pub fn new(inputs: &[Input], start: &Map<String, Value>, cx: &mut Context<Self>) -> Self {
        let mut kept = start.clone();
        let fields = inputs
            .iter()
            .map(|i| Field::new(i, kept.remove(&i.name).as_ref(), cx))
            .collect();
        Self {
            fields,
            kept,
            asker: None,
            menu: None,
            menus_opened: 0,
            menu_closed_at: None,
        }
    }

    /// Asks `source` which inputs there are, now and after every change.
    pub fn asking(mut self, source: Source, cx: &mut Context<Self>) -> Self {
        self.asker = Some(Asker {
            source,
            asked: Asked::Waiting,
            changed: false,
            _asking: Task::ready(()),
        });
        self.ask(Duration::ZERO, cx);
        self
    }

    /// Asks which inputs there are once nothing has changed for `delay`, if they can change.
    fn ask(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let args = self.chosen(cx);
        let Some(asker) = &mut self.asker else {
            return;
        };
        let source = asker.source;
        asker.asked = Asked::Waiting;
        asker._asking = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(Some(client)) = this.update(cx, |_, cx| session(cx).client().cloned()) else {
                return;
            };
            let result = source.form(&client, args).await;
            this.update(cx, |this, cx| match result {
                Ok(form) => this.refresh(form, cx),
                Err(e) if Session::expire(&e, cx) => {}
                Err(e) => this.settle(Asked::Failed(e.to_string().into()), cx),
            })
            .ok();
        });
    }

    /// Shows what the server asked for, and asks again if that changed what was chosen.
    fn refresh(&mut self, mut form: Form, cx: &mut Context<Self>) {
        let before = self.chosen(cx);
        let mut changed = self.set_inputs(&form.inputs, cx);
        for f in &mut self.fields {
            if let Control::Stages(list) = &f.control {
                let settings = form.stages.remove(&f.input.name).unwrap_or_default();
                changed |= list.update(cx, |l, cx| l.set_settings(settings, cx));
                if f.problem.is_some() {
                    f.check(cx);
                }
            }
        }
        if let Some(asker) = &mut self.asker {
            asker.changed |= changed;
        }
        if self.chosen(cx) == before {
            self.settle(Asked::Settled, cx);
        } else {
            self.ask(Duration::ZERO, cx);
        }
        cx.notify();
    }

    fn settle(&mut self, asked: Asked, cx: &mut Context<Self>) {
        if let Some(asker) = &mut self.asker {
            asker.asked = asked;
            let changed = std::mem::take(&mut asker.changed);
            cx.emit(FormEvent::Refreshed { changed });
            cx.notify();
        }
    }

    /// Replaces the inputs. Fields that stay keep their values, and the ones that go leave
    /// theirs in case they come back. Returns whether anything changed.
    fn set_inputs(&mut self, inputs: &[Input], cx: &mut Context<Self>) -> bool {
        if self.fields.iter().map(|f| &f.input).eq(inputs) {
            return false;
        }
        let mut old = std::mem::take(&mut self.fields);
        for input in inputs {
            let field = match old.iter().position(|f| f.input.name == input.name) {
                Some(at) => {
                    let mut field = old.remove(at);
                    if field.input != *input {
                        field.adapt(input, cx);
                    }
                    field
                }
                None => Field::new(input, self.kept.remove(&input.name).as_ref(), cx),
            };
            self.fields.push(field);
        }
        for f in old.into_iter().filter(|f| f.touched) {
            if let Some(v) = f.value(cx) {
                self.kept.insert(f.input.name, v);
            }
        }
        cx.notify();
        true
    }

    /// Whether the server has yet to say which inputs the values call for.
    pub fn is_waiting(&self) -> bool {
        matches!(&self.asker, Some(a) if matches!(a.asked, Asked::Waiting))
    }

    /// Whether the fields are the ones the values call for.
    fn is_settled(&self) -> bool {
        self.asker
            .as_ref()
            .is_none_or(|a| matches!(a.asked, Asked::Settled))
    }

    fn control(
        input: &Input,
        value: Option<&Value>,
        cx: &mut Context<Self>,
    ) -> (Control, Option<Subscription>) {
        let name = input.name.clone();
        let placeholder = match &input.kind {
            InputKind::Boolean => {
                let on = value.and_then(Value::as_bool).unwrap_or(false);
                return (Control::Boolean(on), None);
            }
            InputKind::Choice { .. } => {
                let picked = value.and_then(Value::as_str).map(str::to_owned);
                return (Control::Choice(picked), None);
            }
            InputKind::Choices { .. } => {
                let picked = value.and_then(Value::as_array).map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                });
                return (Control::Choices(picked.unwrap_or_default()), None);
            }
            InputKind::Stages { blocks, presets } => {
                let plan = value
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let list =
                    cx.new(|cx| StageBuilder::new(blocks.clone(), presets.clone(), plan, cx));
                let sub = cx.subscribe(&list, move |this, _, event, cx| {
                    this.changed(&name, *event, cx)
                });
                return (Control::Stages(list), Some(sub));
            }
            InputKind::Integer { .. } => "a whole number",
            InputKind::Number { .. } => "a number",
            InputKind::String { .. } if input.required() => "required",
            InputKind::String { .. } => "",
        };
        let text = cx.new(|cx| TextInput::new(placeholder, cx));
        let start = value.map(field_text).unwrap_or_default();
        text.update(cx, |t, cx| t.set_text(start, cx));
        let sub = cx.subscribe(&text, move |this, _, event: &InputEvent, cx| match event {
            InputEvent::Changed => this.changed(&name, FormEvent::Typed, cx),
            InputEvent::Submitted => this.changed(&name, FormEvent::Submitted, cx),
            _ => {}
        });
        (Control::Text(text), Some(sub))
    }

    /// Checks field `name` after its control changed, and tells the owner.
    fn changed(&mut self, name: &str, event: FormEvent, cx: &mut Context<Self>) {
        let Some(ix) = self.position(name) else {
            return;
        };
        match event {
            FormEvent::Changed | FormEvent::Typed => {
                self.fields[ix].touched = true;
                let typed = event == FormEvent::Typed;
                self.ask(if typed { SETTLE } else { Duration::ZERO }, cx);
            }
            FormEvent::Submitted | FormEvent::Refreshed { .. } => {}
        }
        self.fields[ix].check(cx);
        cx.emit(event);
        cx.notify();
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|f| f.input.name == name)
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// Whether a person composes stages here, which needs more room.
    pub fn has_stages(&self) -> bool {
        self.fields
            .iter()
            .any(|f| matches!(f.control, Control::Stages(_)))
    }

    /// The stage list of input `name`.
    pub fn stages(&self, name: &str) -> Option<&Entity<StageBuilder>> {
        match &self.fields[self.position(name)?].control {
            Control::Stages(s) => Some(s),
            _ => None,
        }
    }

    /// Sets a text input's value, as a person typing would.
    pub fn set_text(&mut self, name: &str, text: &str, cx: &mut Context<Self>) {
        let Some(ix) = self.position(name) else {
            return;
        };
        if let Control::Text(t) = &self.fields[ix].control {
            t.update(cx, |t, cx| t.set_text(text.to_owned(), cx));
            self.changed(name, FormEvent::Typed, cx);
        }
    }

    /// Picks `option` of a choice, or toggles it in a multi-select, as a click would.
    pub fn pick(&mut self, name: &str, option: &str, cx: &mut Context<Self>) {
        let Some(ix) = self.position(name) else {
            return;
        };
        match &mut self.fields[ix].control {
            Control::Choice(c) => *c = Some(option.to_owned()),
            Control::Choices(cs) => {
                if let Some(at) = cs.iter().position(|c| c == option) {
                    cs.remove(at);
                } else {
                    cs.push(option.to_owned());
                }
            }
            Control::Boolean(b) => *b = option == "true",
            Control::Text(_) | Control::Stages(_) => return,
        }
        self.changed(name, FormEvent::Changed, cx);
    }

    /// Adds `by` to integer field `name`, within its bounds; an empty field starts at its
    /// lower bound or zero.
    fn step(&mut self, name: &str, by: i64, cx: &mut Context<Self>) {
        let Some(field) = self.position(name).map(|ix| &self.fields[ix]) else {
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
        self.set_text(name, &next.to_string(), cx);
    }

    /// The problems shown now, by input.
    pub fn problems(&self) -> Vec<(String, String)> {
        self.fields
            .iter()
            .filter_map(|f| f.problem.clone().map(|p| (f.input.name.clone(), p)))
            .collect()
    }

    /// The values as they are, passing or not. Inputs left empty are left out.
    pub fn values(&self, cx: &App) -> Map<String, Value> {
        self.fields
            .iter()
            .filter_map(|f| Some((f.input.name.clone(), f.value(cx)?)))
            .collect()
    }

    /// The values someone chose, without the defaults of the other fields, which may follow from
    /// them.
    fn chosen(&self, cx: &App) -> Map<String, Value> {
        self.fields
            .iter()
            .filter(|f| f.touched)
            .filter_map(|f| Some((f.input.name.clone(), f.value(cx)?)))
            .collect()
    }

    /// Whether every value passes, without marking those that don't.
    pub fn passes(&self, cx: &App) -> bool {
        self.is_settled() && self.fields.iter().all(|f| f.find_problem(cx).is_none())
    }

    /// Checks every field, marking the problems. Returns the arguments if they all pass and no
    /// other fields could still show.
    pub fn submit(&mut self, cx: &mut Context<Self>) -> Option<Map<String, Value>> {
        for f in &mut self.fields {
            f.check(cx);
        }
        cx.notify();
        (self.is_settled() && self.problems().is_empty()).then(|| self.values(cx))
    }

    /// Shows each stage's place in line, by stage id.
    pub fn set_places(&self, places: &HashMap<String, SharedString>, cx: &mut Context<Self>) {
        for f in &self.fields {
            if let Control::Stages(s) = &f.control {
                s.update(cx, |s, cx| s.set_places(places.clone(), cx));
            }
        }
    }

    /// The picked option of choice `ix`, opening a menu of them all.
    fn dropdown(
        &self,
        ix: usize,
        options: &[String],
        picked: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = theme(cx);
        let name = self.fields[ix].input.name.clone();
        let opens = name.clone();
        let trigger = button(("choice", ix), "", cx)
            .gap(px(8.0))
            .child(match picked {
                Some(p) => div().child(p.to_owned()),
                None => div().text_color(muted(cx)).child("Choose…"),
            })
            .child(Icon::ChevronDown.svg(10.0, theme.text_tertiary))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if this.menu_closed_at.take() != Some(event.position) {
                        this.menus_opened += 1;
                        this.menu = Some((opens.clone(), this.menus_opened));
                    }
                    cx.notify();
                }),
            );
        let menu = self
            .menu
            .as_ref()
            .filter(|(open, _)| *open == name)
            .map(|(_, opened)| {
                let items: Vec<_> = options
                    .iter()
                    .enumerate()
                    .map(|(o_ix, option)| {
                        let (name, value) = (name.clone(), option.clone());
                        menu_item(o_ix, option.clone(), picked == Some(option), cx).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.menu = None;
                                this.pick(&name, &value, cx);
                            }),
                        )
                    })
                    .collect();
                let card = menu_card(cx)
                    .id("choice-menu")
                    .occlude()
                    .max_h(px(MENU_HEIGHT))
                    .overflow_y_scroll()
                    .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        this.menu = None;
                        this.menu_closed_at = Some(event.position);
                        cx.notify();
                    }))
                    .children(items);
                floating(
                    ("choice-menu-fade", *opened),
                    None,
                    Anchor::TopLeft,
                    card,
                    cx,
                )
            });
        div()
            .flex()
            .flex_col()
            .items_start()
            .child(trigger)
            .children(menu)
    }

    /// One input: its name and description, then its control (D226): a text field, number
    /// steppers for integers, a dropdown for one choice, the switch for booleans, toggle pills for several
    /// choices, and the stage list for a plan.
    fn render_field(&self, ix: usize, f: &Field, cx: &mut Context<Self>) -> Div {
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
                div().child(self.dropdown(ix, options, picked.as_deref(), cx))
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
            Control::Stages(s) => div().child(s.clone()),
        };
        // The stage list marks the problems on its rows.
        let shown = match &f.control {
            Control::Stages(_) => None,
            _ => f.problem.clone(),
        };
        let required = f.input.required() && !matches!(f.control, Control::Stages(_));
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
                    .children(required.then(|| {
                        div()
                            .text_color(theme.state_color(StateTone::Failure))
                            .child("required")
                    })),
            )
            .children(
                f.input
                    .description
                    .clone()
                    .map(|d| div().text_color(muted(cx)).child(d)),
            )
            .child(control)
            .children(shown.map(|p| {
                div()
                    .text_color(theme.state_color(StateTone::Failure))
                    .child(format!("{} {p}", f.input.name))
            }))
    }
}

impl Render for InputForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fields: Vec<_> = self
            .fields
            .iter()
            .enumerate()
            .map(|(ix, f)| self.render_field(ix, f, cx))
            .collect();
        let failed = match &self.asker {
            Some(Asker {
                asked: Asked::Failed(why),
                ..
            }) => Some(why.clone()),
            _ => None,
        };
        let failure = theme(cx).state_color(StateTone::Failure);
        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .children(fields)
            .children(failed.map(|why| div().text_color(failure).child(why)))
    }
}
