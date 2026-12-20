//! A form with one control per input, checked with the server's own rules as it is filled in.
//! The Run dialog, gates and each stage of a plan use it.

mod stages;

use std::collections::HashMap;

use gpui::{
    Anchor, App, Context, Div, Entity, EventEmitter, IntoElement, MouseButton, MouseDownEvent,
    Pixels, Point, Render, SharedString, Subscription, Window, div, prelude::*, px,
};
use metor_ci_types::spec::{Input, InputKind};
use metor_gpui::menu::{floating, menu_card, menu_item};
use metor_gpui::{CONTROL_HEIGHT, Icon, Pill, StateTone, Switch, theme};
use serde_json::{Map, Value};

pub use stages::StageList;

use crate::views::common::{button, muted};
use crate::views::input::{Input as TextInput, InputEvent};

/// How tall a dropdown gets before it scrolls.
const MENU_HEIGHT: f32 = 280.0;

/// What a form or a stage list tells its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormEvent {
    /// A value changed.
    Changed,
    /// `enter` was pressed in a field.
    Submitted,
}

/// One input's control and its current value.
enum Control {
    Text(Entity<TextInput>),
    Boolean(bool),
    Choice(Option<String>),
    Choices(Vec<String>),
    Stages(Entity<StageList>),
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
            Control::Stages(s) => serde_json::to_value(s.read(cx).plan()).ok(),
        }
    }

    fn check(&mut self, cx: &App) {
        self.problem = self.input.check(self.value(cx).as_ref()).err();
    }
}

/// One control per input.
pub struct InputForm {
    fields: Vec<Field>,
    /// The choice whose dropdown is open, with the number of this opening, which keys its fade.
    menu: Option<(usize, usize)>,
    menus_opened: usize,
    /// Where a press outside the dropdown closed it, so a press on its own button doesn't open
    /// it again.
    menu_closed_at: Option<Point<Pixels>>,
    _subscriptions: Vec<Subscription>,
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
        let mut subscriptions = Vec::new();
        let mut fields: Vec<Field> = inputs
            .iter()
            .enumerate()
            .map(|(i, input)| {
                let value = start.get(&input.name).or(input.default.as_ref());
                Field {
                    input: input.clone(),
                    control: Self::control(i, input, value, &mut subscriptions, cx),
                    problem: None,
                }
            })
            .collect();
        for f in &mut fields {
            if start.contains_key(&f.input.name) {
                f.check(cx);
            }
        }
        Self {
            fields,
            menu: None,
            menus_opened: 0,
            menu_closed_at: None,
            _subscriptions: subscriptions,
        }
    }

    fn control(
        ix: usize,
        input: &Input,
        value: Option<&Value>,
        subscriptions: &mut Vec<Subscription>,
        cx: &mut Context<Self>,
    ) -> Control {
        let placeholder = match &input.kind {
            InputKind::Boolean => {
                return Control::Boolean(value.and_then(Value::as_bool).unwrap_or(false));
            }
            InputKind::Choice { .. } => {
                return Control::Choice(value.and_then(Value::as_str).map(str::to_owned));
            }
            InputKind::Choices { .. } => {
                let picked = value.and_then(Value::as_array).map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                });
                return Control::Choices(picked.unwrap_or_default());
            }
            InputKind::Stages { blocks, presets } => {
                let plan = value
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let list = cx.new(|cx| StageList::new(blocks.clone(), presets.clone(), plan, cx));
                subscriptions.push(cx.subscribe(&list, move |this, _, event, cx| {
                    this.changed(ix, *event, cx)
                }));
                return Control::Stages(list);
            }
            InputKind::Integer { .. } => "a whole number",
            InputKind::Number { .. } => "a number",
            InputKind::String { .. } if input.required() => "required",
            InputKind::String { .. } => "",
        };
        let text = cx.new(|cx| TextInput::new(placeholder, cx));
        let start = value.map(field_text).unwrap_or_default();
        text.update(cx, |t, cx| t.set_text(start, cx));
        subscriptions.push(cx.subscribe(
            &text,
            move |this, _, event: &InputEvent, cx| match event {
                InputEvent::Changed => this.changed(ix, FormEvent::Changed, cx),
                InputEvent::Submitted => this.changed(ix, FormEvent::Submitted, cx),
                _ => {}
            },
        ));
        Control::Text(text)
    }

    /// Checks field `ix` after its control changed, and tells the owner.
    fn changed(&mut self, ix: usize, event: FormEvent, cx: &mut Context<Self>) {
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
    pub fn stages(&self, name: &str) -> Option<&Entity<StageList>> {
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
            self.changed(ix, FormEvent::Changed, cx);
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
        self.changed(ix, FormEvent::Changed, cx);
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

    /// Whether every value passes, without marking those that don't.
    pub fn passes(&self, cx: &App) -> bool {
        self.fields
            .iter()
            .all(|f| f.input.check(f.value(cx).as_ref()).is_ok())
    }

    /// Checks every field, marking the problems. Returns the arguments if they all pass.
    pub fn submit(&mut self, cx: &mut Context<Self>) -> Option<Map<String, Value>> {
        for f in &mut self.fields {
            f.check(cx);
        }
        cx.notify();
        self.problems().is_empty().then(|| self.values(cx))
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
                        this.menu = Some((ix, this.menus_opened));
                    }
                    cx.notify();
                }),
            );
        let menu = self
            .menu
            .filter(|(open, _)| *open == ix)
            .map(|(_, opened)| {
                let items: Vec<_> = options
                    .iter()
                    .enumerate()
                    .map(|(o_ix, option)| {
                        let name = self.fields[ix].input.name.clone();
                        let value = option.clone();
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
                    ("choice-menu-fade", opened),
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
        div().flex().flex_col().gap(px(14.0)).children(fields)
    }
}
