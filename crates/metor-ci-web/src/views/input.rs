//! A single-line text input: a metor-gpui [`TextField`] with its own focus, which tells its
//! owner when the text changes or `enter` is pressed.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent, Render,
    SharedString, Window, div, prelude::*, px,
};
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, TextField, TextFieldHost, theme};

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
}

impl Input {
    pub fn new(placeholder: impl Into<String>, cx: &mut Context<Self>) -> Self {
        let placeholder = placeholder.into();
        Self {
            field: TextField::new(placeholder.clone(), cx),
            placeholder: placeholder.into(),
            focus: cx.focus_handle(),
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
                cx.emit(InputEvent::Changed);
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
            _ => {
                if self.field.handle_key_down(event, cx) {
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
        cx.emit(InputEvent::Changed);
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
        let focus = self.focus.clone();
        div()
            .id(SharedString::from(format!("input-{}", cx.entity_id())))
            .key_context("TextInput")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_click(cx.listener(|this, _, window, cx| window.focus(&this.focus, cx)))
            .on_mouse_down_out(move |_, window, cx| {
                if focus.is_focused(window) {
                    window.blur(cx);
                }
            })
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
    }
}
