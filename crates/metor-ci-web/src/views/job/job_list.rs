//! The job page's job list (D174): every member of the family, the subject highlighted, each
//! with its state, its subtree's task progress and its duration. Picking one makes it the
//! subject.

use gpui::{Context, IntoElement, div, prelude::*, px};
use metor_ci_types::api::MAX_FAMILY;
use metor_gpui::{state_badge, theme};

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::session;
use crate::store::family::Group;
use crate::tone::Tone;
use crate::views::common::{format_duration, job_duration, message, muted, progress_bar};
use crate::views::job::JobPage;
use crate::views::job::header::job_label;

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
            let subject = job.id == self.route.id;
            let counts = family.subtree_counts(job.id);
            let route = Route::Job(JobRoute {
                id: job.id,
                ..self.route.clone().with_open(None)
            });
            let selected = theme.selection_bg;
            list = list.child(
                div()
                    .id(("job-list-row", ix))
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(28.0))
                    .pl(px(10.0 + INDENT * place.depth as f32))
                    .pr(px(10.0))
                    .cursor_pointer()
                    .when(subject, |row| row.bg(selected))
                    .hover(move |s| s.bg(selected))
                    .child(state_badge(job.spec.state.kind().tone(), 16.0, &theme))
                    .child(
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
                            .child(job_label(job)),
                    )
                    .children((counts.total() > 0).then(|| {
                        let bar = progress_bar(&counts);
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
                    }))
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
                    .on_mouse_down(gpui::MouseButton::Right, {
                        let target = crate::views::menus::Target::job(job);
                        move |event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            crate::views::menus::open(target.clone(), event.position, cx);
                        }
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
