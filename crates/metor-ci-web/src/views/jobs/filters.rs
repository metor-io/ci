//! The jobs filter bar (plan 08 §5.1): states, name, runner and parent. The filters live in the
//! URL query; the bar edits them and the page follows the URL.

use gpui::{
    Context, Entity, EventEmitter, Focusable, IntoElement, Render, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_types::JobStateKind;
use metor_gpui::{Theme, theme};

use crate::route::JobsFilter;
use crate::tone::Tone;
use crate::views::common::button;
use crate::views::input::{Input, InputEvent};

/// A changed filter, for the page to put in the URL.
pub struct FilterChanged(pub JobsFilter);

/// The filter bar.
pub struct FilterBar {
    filter: JobsFilter,
    name: Entity<Input>,
    runner: Entity<Input>,
    parent: Entity<Input>,
    _subscriptions: Vec<Subscription>,
}

impl FilterBar {
    pub fn new(filter: JobsFilter, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| Input::new("Name (exact)", cx));
        let runner = cx.new(|cx| Input::new("Runner", cx));
        let parent = cx.new(|cx| Input::new("Parent #", cx));
        let on_input =
            |this: &mut Self, _: Entity<Input>, event: &InputEvent, cx: &mut Context<Self>| {
                if matches!(event, InputEvent::Submitted | InputEvent::ShiftSubmitted) {
                    this.apply_inputs(cx);
                }
            };
        let subscriptions = vec![
            cx.subscribe(&name, on_input),
            cx.subscribe(&runner, on_input),
            cx.subscribe(&parent, on_input),
        ];
        let mut bar = Self {
            filter: JobsFilter::default(),
            name,
            runner,
            parent,
            _subscriptions: subscriptions,
        };
        bar.set_filter(filter, cx);
        bar
    }

    /// Shows `filter`, as the URL changed it.
    pub fn set_filter(&mut self, filter: JobsFilter, cx: &mut Context<Self>) {
        if filter == self.filter {
            return;
        }
        let text = |value: Option<String>| value.unwrap_or_default();
        self.name
            .update(cx, |i, cx| i.set_text(text(filter.name.clone()), cx));
        self.runner
            .update(cx, |i, cx| i.set_text(text(filter.runner.clone()), cx));
        self.parent.update(cx, |i, cx| {
            i.set_text(text(filter.parent.map(|p| p.to_string())), cx)
        });
        self.filter = filter;
        cx.notify();
    }

    /// Focuses the name field, for `/`.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.name.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn apply_inputs(&mut self, cx: &mut Context<Self>) {
        let read = |input: &Entity<Input>, cx: &Context<Self>| {
            Some(input.read(cx).text().trim().to_string()).filter(|s| !s.is_empty())
        };
        let mut filter = self.filter.clone();
        filter.name = read(&self.name, cx);
        filter.runner = read(&self.runner, cx);
        filter.parent = read(&self.parent, cx)
            .and_then(|p| p.trim_start_matches('#').parse::<i64>().ok())
            .map(metor_ci_types::JobId);
        self.emit(filter, cx);
    }

    fn toggle_state(&mut self, state: JobStateKind, cx: &mut Context<Self>) {
        let mut filter = self.filter.clone();
        match filter.states.iter().position(|s| *s == state) {
            Some(at) => {
                filter.states.remove(at);
            }
            None => {
                filter.states.push(state);
                // Keep lifecycle order, so the URL is stable.
                filter
                    .states
                    .sort_by_key(|s| JobStateKind::ALL.iter().position(|k| k == s));
            }
        }
        self.emit(filter, cx);
    }

    fn emit(&mut self, filter: JobsFilter, cx: &mut Context<Self>) {
        if filter != self.filter {
            self.filter = filter.clone();
            cx.emit(FilterChanged(filter));
            cx.notify();
        }
    }
}

impl EventEmitter<FilterChanged> for FilterBar {}

impl Render for FilterBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let mut states = div().flex().flex_row().flex_wrap().gap(px(4.0));
        for &state in JobStateKind::ALL {
            let on = self.filter.states.contains(&state);
            let color = theme.state_color(state.tone());
            states = states.child(
                div()
                    .id(state.as_str())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .h(px(22.0))
                    .px(px(7.0))
                    .rounded(px(11.0))
                    .border_1()
                    .border_color(if on { color } else { theme.border_primary })
                    .bg(if on {
                        Theme::dim(color, 0.18)
                    } else {
                        theme.bg_primary
                    })
                    .text_size(px(11.0))
                    .text_color(if on {
                        theme.text_primary
                    } else {
                        theme.text_secondary
                    })
                    .cursor_pointer()
                    .child(div().size(px(6.0)).rounded_full().bg(color))
                    .child(state.label())
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_state(state, cx))),
            );
        }
        let has_filter = !self.filter.is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .px(px(16.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(states)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().w(px(220.0)).child(self.name.clone()))
                    .child(div().w(px(160.0)).child(self.runner.clone()))
                    .child(div().w(px(110.0)).child(self.parent.clone()))
                    .child(
                        button("filters-apply", "Apply", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.apply_inputs(cx))),
                    )
                    .when(has_filter, |row| {
                        row.child(button("filters-clear", "Clear", cx).on_click(
                            cx.listener(|this, _, _, cx| this.emit(JobsFilter::default(), cx)),
                        ))
                    }),
            )
    }
}
