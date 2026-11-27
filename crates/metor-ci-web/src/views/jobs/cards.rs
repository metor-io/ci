//! The jobs list as cards (D71): the table's data as a grid, one card per root job.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use gpui::{App, Div, IntoElement, div, prelude::*, px};
use metor_ci_types::{Job, Object, RunnerId};
use metor_gpui::theme;

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::tone::Tone;
use crate::views::common::{format_duration, job_duration, muted};
use crate::views::jobs::table::progress_bar;

/// One job's card: a state stripe, name and id, a task strip, runner and duration.
pub fn card(
    job: &Object<Job>,
    runners: &HashMap<RunnerId, String>,
    now: DateTime<Utc>,
    cx: &App,
) -> impl IntoElement {
    let theme = theme(cx);
    let id = job.id;
    let kind = job.spec.state.kind();
    let runner = job
        .spec
        .state
        .ran_by()
        .map(|r| runners.get(&r).cloned().unwrap_or_else(|| format!("#{r}")));
    let duration = job_duration(&job.spec, now).map(format_duration);
    div()
        .id(("job-card", id.0 as usize))
        .w(px(250.0))
        .flex()
        .flex_row()
        .rounded(px(6.0))
        .overflow_hidden()
        .border_1()
        .border_color(theme.border_primary)
        .bg(theme.bg_secondary)
        .cursor_pointer()
        .hover(|s| s.border_color(theme.text_tertiary))
        .child(div().w(px(4.0)).bg(theme.state_color(kind.tone())))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(theme.text_primary)
                                .child(job.name.clone()),
                        )
                        .child(div().text_color(muted(cx)).child(format!("#{id}"))),
                )
                .child(progress_bar(&job.spec.task_counts(), cx))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .text_color(muted(cx))
                        .child(kind.label())
                        .child(div().flex_1())
                        .children(runner)
                        .children(duration.map(|d| format!("· {d}"))),
                ),
        )
        .on_click(move |_, _, cx| navigate(Route::Job(JobRoute::new(id)), cx))
}

/// A titled grid of cards.
pub fn grid(title: &str, cards: Vec<gpui::AnyElement>, empty: &str, cx: &App) -> Div {
    let theme = theme(cx);
    let body = if cards.is_empty() {
        div().text_color(muted(cx)).child(empty.to_string())
    } else {
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(10.0))
            .children(cards)
    };
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_color(theme.text_primary)
                .child(title.to_string()),
        )
        .child(body)
}
