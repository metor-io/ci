//! The jobs list as cards (D71): the table's data as a grid, one card per root job.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use gpui::{
    App, Div, IntoElement, MouseButton, MouseDownEvent, WeakEntity, Window, div, prelude::*, px,
};
use metor_ci_types::{Job, Object, RunnerId};
use metor_gpui::theme;

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::tone::Tone;
use crate::views::common::{CARD_RADIUS, format_duration, job_duration, muted};
use crate::views::jobs::JobsPage;
use crate::views::jobs::filters::Suggestion;
use crate::views::jobs::table::progress_bar;

/// One job's card: a state bar, name and id, a task strip, runner and duration.
///
/// Right-clicking the name, id, state or runner opens `page`'s filter inspector, offering to
/// filter by that value, as the table's cells do.
pub fn card(
    job: &Object<Job>,
    page: WeakEntity<JobsPage>,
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
    let suggest = move |suggestion: Suggestion| {
        let page = page.clone();
        move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            if let Some(page) = page.upgrade() {
                page.update(cx, |page, cx| {
                    page.open_filter_menu(Some(event.position), Some(suggestion.clone()), cx)
                });
            }
        }
    };
    div()
        .id(("job-card", id.0 as usize))
        .w(px(250.0))
        .flex()
        .flex_row()
        .rounded(px(CARD_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
        .bg(theme.bg_secondary)
        .cursor_pointer()
        .hover(|s| s.border_color(theme.text_tertiary))
        // An inset bar rather than a full-height edge: gpui clips children to a rectangle, so an
        // edge flush with the card would square off its rounded corners.
        .child(
            div()
                .flex_none()
                .w(px(3.0))
                .my(px(8.0))
                .ml(px(6.0))
                .rounded(px(1.5))
                .bg(theme.state_color(kind.tone())),
        )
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
                                .child(job.name.clone())
                                .on_mouse_down(
                                    MouseButton::Right,
                                    suggest(Suggestion::Name(job.name.clone())),
                                ),
                        )
                        .child(
                            div()
                                .text_color(muted(cx))
                                .child(format!("#{id}"))
                                .on_mouse_down(MouseButton::Right, suggest(Suggestion::Parent(id))),
                        ),
                )
                .child(progress_bar(&job.spec.task_counts(), cx))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .text_color(muted(cx))
                        .child(
                            div().child(kind.label()).on_mouse_down(
                                MouseButton::Right,
                                suggest(Suggestion::State(kind)),
                            ),
                        )
                        .child(div().flex_1())
                        .children(runner.map(|name| {
                            div().child(name.clone()).on_mouse_down(
                                MouseButton::Right,
                                suggest(Suggestion::Runner(name)),
                            )
                        }))
                        .children(duration.map(|d| format!("· {d}"))),
                ),
        )
        .on_click(move |_, _, cx| navigate(Route::Job(JobRoute::new(id)), cx))
}

/// A grid of cards, or `empty` when there are none.
pub fn grid(cards: Vec<gpui::AnyElement>, empty: &str, cx: &App) -> Div {
    if cards.is_empty() {
        return div().text_color(muted(cx)).child(empty.to_string());
    }
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(10.0))
        .children(cards)
}
