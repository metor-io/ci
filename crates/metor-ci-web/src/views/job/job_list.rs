//! The job page's job list (D174): every member of the family, or the run's row and then every
//! job of the run (D192), the subject highlighted, each with its state, its subtree's task
//! progress and its duration. Picking one makes it the subject.

use gpui::{AnyElement, Context, Div, ElementId, IntoElement, Stateful, div, prelude::*, px};
use metor_ci_types::TaskCounts;
use metor_ci_types::api::MAX_FAMILY;
use metor_gpui::{StateTone, Theme, state_badge, theme};

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::session;
use crate::store::family::Group;
use crate::tone::Tone;
use crate::views::common::{format_duration, job_duration, message, muted, progress_bar};
use crate::views::job::JobPage;
use crate::views::job::header::job_label;
use crate::views::menus::{self, Target};

/// Indentation per level of nesting under a parent.
const INDENT: f32 = 12.0;

impl JobPage {
    pub(super) fn render_job_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let now = session(cx).now();
        let Some(family) = self.family.read(cx).family().cloned() else {
            return div()
                .size_full()
                .child(message("Loading…", cx))
                .into_any_element();
        };
        let mut list = div()
            .id("job-list")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .py(px(6.0));
        // A run's jobs sit one level under its row.
        let run_row = self.run_key.as_ref().zip(self.run_route(cx));
        let nest = usize::from(run_row.is_some());
        if run_row.is_some() {
            let tone = self
                .run_state(cx)
                .map_or(StateTone::Queued, |(tone, _)| tone);
            let label = self.run_label(cx).unwrap_or_default();
            let counts = self.run_counts(cx).unwrap_or_default();
            let route = self.run_route(cx).expect("a run route");
            let target = self.run.as_ref().map(|run| Target::Run {
                spec: run.spec,
                name: self.spec_name(run.spec, cx).map(str::to_owned),
                number: run.number,
                active: self.run_active(cx),
                project: self.top_level(cx).first().and_then(|j| j.project),
            });
            list = list.child(
                row("job-list-run", 0, self.shows_run(), &theme)
                    .child(state_badge(tone, 16.0, &theme))
                    .child(label_cell(label, self.shows_run(), &theme))
                    .children(progress_cell(&counts, cx))
                    .on_mouse_down(gpui::MouseButton::Right, move |event, _, cx| {
                        if let Some(target) = &target {
                            cx.stop_propagation();
                            menus::open(target.clone(), event.position, cx);
                        }
                    })
                    .on_click(move |_, _, cx| navigate(route.clone(), cx)),
            );
        }
        let mut group = Group::Tree;
        for (ix, place) in family.places().into_iter().enumerate() {
            let Some(job) = family.jobs.get(&place.id) else {
                continue;
            };
            if place.group != group {
                group = place.group;
                list = list.child(
                    div()
                        .px(px(12.0))
                        .pt(px(10.0))
                        .pb(px(2.0))
                        .text_size(px(11.0))
                        .text_color(theme.text_tertiary)
                        .child(match group {
                            Group::Tree => "Jobs",
                            Group::Dependents => "Dependents",
                            Group::Upstream => "Upstream",
                        }),
                );
            }
            let subject = self.id() == Some(job.id);
            let counts = family.subtree_counts(job.id);
            let route = Route::Job(match self.route() {
                Some(route) => JobRoute {
                    id: job.id,
                    ..route.clone().with_open(None)
                },
                None => JobRoute::new(job.id),
            });
            let depth = place.depth + if group == Group::Tree { nest } else { 0 };
            let target = Target::job(job);
            list = list.child(
                row(("job-list-row", ix), depth, subject, &theme)
                    .child(state_badge(job.spec.state.kind().tone(), 16.0, &theme))
                    .child(label_cell(job_label(job), subject, &theme))
                    .children(progress_cell(&counts, cx))
                    .children(job_duration(&job.spec, now).map(|d| {
                        div()
                            .flex_none()
                            .w(px(52.0))
                            .flex()
                            .justify_end()
                            .text_size(px(11.0))
                            .text_color(muted(cx))
                            .child(format_duration(d))
                    }))
                    .on_mouse_down(gpui::MouseButton::Right, move |event, _, cx| {
                        cx.stop_propagation();
                        menus::open(target.clone(), event.position, cx);
                    })
                    .on_click(move |_, _, cx| navigate(route.clone(), cx)),
            );
        }
        if family.truncated {
            list = list.child(
                div()
                    .px(px(12.0))
                    .pt(px(8.0))
                    .text_size(px(11.0))
                    .text_color(muted(cx))
                    .child(format!("More jobs not loaded (limit {MAX_FAMILY})")),
            );
        }
        list.into_any_element()
    }
}

/// One row of the list, `depth` levels in, tinted when it is the subject.
fn row(id: impl Into<ElementId>, depth: usize, subject: bool, theme: &Theme) -> Stateful<Div> {
    let selected = theme.selection_bg;
    div()
        .id(id)
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .h(px(28.0))
        .pl(px(10.0 + INDENT * depth as f32))
        .pr(px(10.0))
        .cursor_pointer()
        .when(subject, |row| row.bg(selected))
        .hover(move |s| s.bg(selected))
}

/// A row's label, in primary text for the subject.
fn label_cell(label: String, subject: bool, theme: &Theme) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_color(if subject {
            theme.text_primary
        } else {
            theme.text_secondary
        })
        .child(label)
}

/// A small progress bar and its count, when there are tasks to count.
fn progress_cell(counts: &TaskCounts, cx: &gpui::App) -> Option<AnyElement> {
    if counts.total() == 0 {
        return None;
    }
    let theme = theme(cx);
    let bar = progress_bar(counts);
    Some(
        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .child(bar.render(32.0, &theme))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(muted(cx))
                    .child(bar.label()),
            )
            .into_any_element(),
    )
}
