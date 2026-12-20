//! A single-line text input: a metor-gpui [`TextField`] with its own focus, which tells its
//! owner when the text changes or `enter` is pressed. One for numbers takes nothing else, and is a
//! slider over its range if it has one.

use std::sync::Arc;

use gpui::{
    App, Context, Div, EventEmitter, FocusHandle, Focusable, Hsla, IntoElement, KeyDownEvent,
    Render, SharedString, Stateful, Window, div, prelude::*, px,
};
use metor_gpui::scrubber::HOVER_GROUP;
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, Scrubber, TextField, TextFieldHost, theme};

use crate::views::common::TEXT;

/// What an [`Input`] tells its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    Changed,
    /// `enter`.
    Submitted,
    /// `shift-enter`, which find uses to go back.
    ShiftSubmitted,
    /// `escape`: the owner usually clears the input or hands focus back.
    Cancelled,
}

/// A bordered one-line text field.
///
/// Keys it receives stop there, so the app's single-letter shortcuts don't fire while typing.
/// The exception is cmd/ctrl shortcuts the field doesn't handle, which go on to the browser.
pub struct Input {
    field: TextField,
    placeholder: SharedString,
    focus: FocusHandle,
    number: Option<Number>,
}

/// What an [`Input`] for numbers takes.
#[derive(Clone, Debug, PartialEq)]
struct Number {
    integer: bool,
    min: Option<f64>,
    max: Option<f64>,
    /// The text before the edit being checked, to go back to.
    last: String,
}

impl Number {
    /// Whether `text` is a number or could become one.
    fn takes(&self, text: &str) -> bool {
        let signed = self.min.is_none_or(|m| m < 0.0);
        let digits = match text.strip_prefix('-') {
            Some(rest) if signed => rest,
            Some(_) => return false,
            None => text,
        };
        let points = digits.matches('.').count();
        digits.chars().all(|c| c.is_ascii_digit() || c == '.')
            && points <= usize::from(!self.integer)
    }

    /// The slider for `text`, when the number has a whole range.
    fn scrubber(&self, text: &str) -> Option<Scrubber> {
        let range = (self.min?, self.max?);
        let value = text.parse().unwrap_or(f64::NAN);
        Some(Scrubber::new(value, range, self.integer, None))
    }
}

impl Input {
    pub fn new(placeholder: impl Into<String>, cx: &mut Context<Self>) -> Self {
        let placeholder = placeholder.into();
        Self {
            field: TextField::new(placeholder.clone(), cx),
            placeholder: placeholder.into(),
            focus: cx.focus_handle(),
            number: None,
        }
    }

    /// Takes only numbers, whole ones if `integer`. With both `min` and `max` it is also a slider:
    /// dragging across it moves the value, and a click types one. Bounds don't stop a typed
    /// value, as it may not be finished; the owner checks it.
    pub fn number(mut self, integer: bool, min: Option<f64>, max: Option<f64>) -> Self {
        self.number = Some(Number {
            integer,
            min,
            max,
            last: self.field.text.clone(),
        });
        self
    }

    /// Changes the bounds of a field for numbers.
    pub fn set_bounds(&mut self, min: Option<f64>, max: Option<f64>) {
        if let Some(number) = &mut self.number {
            (number.min, number.max) = (min, max);
        }
    }

    /// Takes back an edit that left something other than a number. Returns whether the text
    /// changed.
    fn accept(&mut self) -> bool {
        let Some(number) = &mut self.number else {
            return true;
        };
        let text = self.field.text.trim().to_owned();
        if number.takes(&text) {
            let changed = text != number.last;
            if text != self.field.text {
                self.field.set_text(text.clone());
            }
            number.last = text;
            return changed;
        }
        let added = self.field.text.len().saturating_sub(number.last.len());
        let cursor = self.field.cursor.saturating_sub(added);
        self.field.set_text(number.last.clone());
        self.field.cursor = cursor.min(number.last.len());
        self.field.mark = self.field.cursor;
        false
    }

    /// Steps a number up or down, as the arrow keys do.
    fn nudge(&mut self, direction: f64, fine: bool, cx: &mut Context<Self>) {
        let Some(number) = &self.number else {
            return;
        };
        let text = match number.scrubber(&self.field.text) {
            Some(s) => {
                let next = s.nudged(direction, fine);
                s.with_value(next).text()
            }
            None => {
                let now: f64 = self.field.text.parse().unwrap_or(0.0);
                let next = (now + direction)
                    .max(number.min.unwrap_or(f64::NEG_INFINITY))
                    .min(number.max.unwrap_or(f64::INFINITY));
                next.to_string()
            }
        };
        self.change(text, cx);
    }

    /// Replaces the text and tells the owner.
    fn change(&mut self, text: String, cx: &mut Context<Self>) {
        if self.field.text != text {
            self.set_text(text, cx);
            cx.emit(InputEvent::Changed);
        }
    }

    pub fn text(&self) -> &str {
        &self.field.text
    }

    /// Replaces the text without telling the owner, with the cursor at the end.
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        let end = text.len();
        self.field.set_text(text);
        self.field.cursor = end;
        self.field.mark = end;
        if let Some(number) = &mut self.number {
            number.last.clone_from(&self.field.text);
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = &event.keystroke.modifiers;
        if mods.platform || mods.control {
            // Shortcuts the field doesn't handle go on to the browser. Paste in particular: the
            // browser reads the clipboard only for an unprevented cmd/ctrl-v, then delivers it as
            // a paste event to the field's input handler.
            if self.field.handle_key_down(event, cx) {
                cx.stop_propagation();
                if self.accept() {
                    cx.emit(InputEvent::Changed);
                }
                cx.notify();
            }
            return;
        }
        cx.stop_propagation();
        match event.keystroke.key.as_str() {
            "enter" | "return" if event.keystroke.modifiers.shift => {
                cx.emit(InputEvent::ShiftSubmitted)
            }
            "enter" | "return" => cx.emit(InputEvent::Submitted),
            "escape" => {
                // Give the keys back to the app's shortcuts.
                window.blur(cx);
                cx.emit(InputEvent::Cancelled);
            }
            key @ ("up" | "down") if self.number.is_some() => {
                let direction = if key == "up" { 1.0 } else { -1.0 };
                self.nudge(direction, mods.shift, cx);
            }
            _ => {
                if self.field.handle_key_down(event, cx) && self.accept() {
                    cx.emit(InputEvent::Changed);
                }
            }
        }
        cx.notify();
    }
}

impl TextFieldHost for Input {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(&mut self.field)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        if self.accept() {
            cx.emit(InputEvent::Changed);
        }
    }
}

impl EventEmitter<InputEvent> for Input {}

impl Focusable for Input {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Input {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let focused = self.focus.is_focused(window);
        let border = if focused {
            theme.control_active
        } else {
            theme.border_primary
        };
        // While it is typed into, it is only a field.
        let scrubber = self
            .number
            .as_ref()
            .filter(|_| !focused)
            .and_then(|n| n.scrubber(&self.field.text))
            .filter(Scrubber::ranged);
        if let Some(scrubber) = scrubber {
            return self.render_scrubber(scrubber, cx).into_any_element();
        }
        let focus = self.focus.clone();
        self.frame(border, cx)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_click(cx.listener(|this, _, window, cx| window.focus(&this.focus, cx)))
            .on_mouse_down_out(move |_, window, cx| {
                if focus.is_focused(window) {
                    window.blur(cx);
                }
            })
            .cursor_text()
            .child(div().flex_1().min_w_0().child(if focused {
                self.field
                    .input_element(&self.focus, cx.entity().downgrade())
                    .into_any_element()
            } else if self.field.text.is_empty() {
                div()
                    .text_size(px(TEXT))
                    .line_height(px(20.0))
                    .text_color(theme.text_tertiary)
                    .truncate()
                    .child(self.placeholder.clone())
                    .into_any_element()
            } else {
                div()
                    .text_size(px(TEXT))
                    .line_height(px(20.0))
                    .text_color(theme.text_primary)
                    .truncate()
                    .child(self.field.text.clone())
                    .into_any_element()
            }))
            .into_any_element()
    }
}

impl Input {
    /// The field's box, without its contents.
    fn frame(&self, border: Hsla, cx: &Context<Self>) -> Stateful<Div> {
        let theme = theme(cx);
        div()
            .id(SharedString::from(format!("input-{}", cx.entity_id())))
            .key_context("TextInput")
            .flex()
            .items_center()
            .w_full()
            .h(px(CONTROL_HEIGHT))
            .px(px(8.0))
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(border)
            // Sunk into whatever it sits on, header or card.
            .bg(theme.bg_secondary)
    }

    /// The field as a slider. It takes no focus on a press, which may begin a drag; a click
    /// starts typing over the value.
    fn render_scrubber(&self, scrubber: Scrubber, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = theme(cx);
        let this = cx.entity().downgrade();
        let shown = scrubber.clone();
        // The scrubber's handler type is an `Arc`, as metor-panel's rows need.
        #[allow(clippy::arc_with_non_send_sync)]
        let scrubber = scrubber.on_change(Arc::new(move |value, _, cx| {
            let text = shown.with_value(value).text();
            this.update(cx, |this, cx| this.change(text, cx)).ok();
        }));
        let input = self
            .frame(theme.border_primary, cx)
            .group(HOVER_GROUP)
            .relative()
            .child(scrubber.fill(&theme))
            .child(scrubber.handle(&theme))
            .child(
                div()
                    .relative()
                    .text_color(theme.text_primary)
                    .child(self.field.text.clone()),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                (this.field.mark, this.field.cursor) = (0, this.field.text.len());
                window.focus(&this.focus, cx);
                cx.notify();
            }));
        scrubber.attach(input)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, point};

    use super::*;

    /// A field for numbers starting at `text`, and how often it said it changed.
    fn number<'a>(
        text: &'static str,
        integer: bool,
        range: (Option<f64>, Option<f64>),
        cx: &'a mut TestAppContext,
    ) -> (Entity<Input>, Rc<RefCell<usize>>, &'a mut VisualTestContext) {
        cx.update(metor_gpui::init);
        let (input, cx) = cx.add_window_view(|_, cx| {
            let mut input = Input::new("", cx).number(integer, range.0, range.1);
            input.set_text(text, cx);
            input
        });
        let changes = Rc::new(RefCell::new(0));
        let count = changes.clone();
        cx.update(|_, cx| {
            cx.subscribe(&input, move |_, event: &InputEvent, _| {
                *count.borrow_mut() += usize::from(*event == InputEvent::Changed);
            })
            .detach()
        });
        cx.run_until_parked();
        (input, changes, cx)
    }

    fn text(input: &Entity<Input>, cx: &mut VisualTestContext) -> String {
        cx.run_until_parked();
        input.read_with(cx, |i, _| i.text().to_owned())
    }

    #[gpui::test]
    fn only_numbers_can_be_typed(cx: &mut TestAppContext) {
        let (input, changes, cx) = number("20", true, (Some(0.0), None), cx);
        cx.update(|window, cx| window.focus(&input.focus_handle(cx), cx));
        cx.run_until_parked();
        cx.simulate_input("x");
        cx.simulate_input(".");
        assert_eq!((text(&input, cx).as_str(), *changes.borrow()), ("20", 0));
        cx.simulate_input("5");
        assert_eq!((text(&input, cx).as_str(), *changes.borrow()), ("205", 1));
        cx.simulate_keystrokes("home");
        cx.simulate_input("-");
        assert_eq!(text(&input, cx), "205", "below its lower bound");
        cx.simulate_keystrokes("up up down");
        assert_eq!(text(&input, cx), "206");
    }

    #[test]
    fn a_number_can_be_unfinished() {
        let number = |integer, min| Number {
            integer,
            min,
            max: None,
            last: String::new(),
        };
        for text in ["", "-", "-.5", "3.", "10"] {
            assert!(number(false, None).takes(text), "{text}");
        }
        for text in ["1.2.3", "1-", "1e5", "٣"] {
            assert!(!number(false, None).takes(text), "{text}");
        }
        assert!(!number(true, None).takes("1.5"));
        assert!(!number(true, Some(1.0)).takes("-1"));
    }

    /// With a range it is a slider until it is clicked.
    #[gpui::test]
    fn a_range_makes_it_a_slider(cx: &mut TestAppContext) {
        let (input, changes, cx) = number("20", true, (Some(0.0), Some(100.0)), cx);
        let at = |x: f32| point(px(x), px(CONTROL_HEIGHT / 2.0));
        cx.simulate_mouse_down(at(100.0), MouseButton::Left, Modifiers::default());
        for x in [105.0, 400.0] {
            cx.simulate_mouse_move(at(x), MouseButton::Left, Modifiers::default());
        }
        cx.simulate_mouse_up(at(400.0), MouseButton::Left, Modifiers::default());
        let dragged: i64 = text(&input, cx).parse().unwrap();
        assert!((21..=100).contains(&dragged), "{dragged}");
        assert!(*changes.borrow() > 0);

        cx.simulate_click(at(100.0), Modifiers::default());
        cx.run_until_parked();
        cx.simulate_input("7");
        assert_eq!(text(&input, cx), "7", "typing replaces the value");
    }
}
