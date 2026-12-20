//! The job page's job list (D174): every member of the family, or the run's row and then every
//! job of the run (D192), the subject highlighted, each with its state, its subtree's task
//! progress and its duration. Picking one makes it the subject.
//!
//! The rows are the sidebar's side tabs. Beside the tab content the list collapses to a rail of
//! state badges as the sidebar does; on a narrow page it stacks under the header instead, and
//! collapses to a strip of badges.

use gpui::{AnyElement, App, Context, IntoElement, div, prelude::*, px};
use metor_ci_types::TaskCounts;
use metor_ci_types::api::MAX_FAMILY;
use metor_gpui::{
    CONTROL_HEIGHT, Icon, SIDE_TABS_GAP, SIDE_TABS_PADDING, StateTone, side_tab, side_tabs,
    state_badge, theme,
};

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::session;
use crate::store::family::Group;
use crate::views::common::{SMALL, format_duration, job_duration, muted, progress_bar};
use crate::views::job::JobPage;
use crate::views::job::header::job_label;
use crate::views::menus::{self, Target};
use crate::views::sidebar::collapse_toggle;

/// Indentation per level of nesting under a parent.
const INDENT: f32 = 12.0;

/// The size of a row's state badge, the side tabs' icon size.
const BADGE: f32 = 14.0;

/// The most a stacked list takes before it scrolls.
const STACKED_HEIGHT: f32 = 200.0;

/// Where the job list sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListLayout {
    /// A column beside the tab content, a rail of badges when collapsed.
    Side,
    /// Under the header on a narrow page, a strip of badges when collapsed.
    Stacked,
}

/// One entry of the list.
enum Entry {
    /// A group heading.
    Heading(&'static str),
    /// A row: the run's or a job's.
    Row(AnyElement),
}

impl JobPage {
    /// The list in `layout`, compact (badges only) when `compact`.
    pub(super) fn render_job_list(
        &self,
        layout: ListLayout,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = theme(cx);
        let page = cx.entity().downgrade();
        let toggle = move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            page.update(cx, |page, cx| page.toggle_list(cx)).ok();
        };
        let entries = self.entries(compact, cx);
        let rows: Vec<AnyElement> = entries
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Heading(_) if compact => None,
                Entry::Heading(label) => Some(
                    div()
                        .h(px(24.0))
                        .px(px(10.0))
                        .flex()
                        .items_end()
                        .text_size(px(SMALL))
                        .text_color(theme.text_tertiary)
                        .child(label)
                        .into_any_element(),
                ),
                Entry::Row(row) if compact && layout == ListLayout::Stacked => Some(
                    div()
                        .flex_none()
                        .w(px(CONTROL_HEIGHT))
                        .child(row)
                        .into_any_element(),
                ),
                Entry::Row(row) => Some(row),
            })
            .collect();
        let truncated = self
            .family
            .read(cx)
            .family()
            .is_some_and(|f| f.truncated)
            .then(|| {
                div()
                    .px(px(10.0))
                    .pt(px(8.0))
                    .text_size(px(SMALL))
                    .text_color(muted(cx))
                    .child(format!("More jobs not loaded (limit {MAX_FAMILY})"))
            });
        let header = |icon: Icon, label: &'static str, cx: &App| {
            div()
                .flex_none()
                .h(px(28.0))
                .pl(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .text_size(px(SMALL))
                .text_color(theme.text_tertiary)
                .child(div().flex_1().child("Jobs in this run"))
                .child(collapse_toggle("job-list-toggle", icon, label, cx).on_click(toggle.clone()))
        };
        let column = || {
            div()
                .id("job-list")
                .flex()
                .flex_col()
                .gap(px(SIDE_TABS_GAP))
                .overflow_y_scroll()
        };
        match (layout, compact) {
            (ListLayout::Side, false) => side_tabs(cx)
                .size_full()
                .child(header(Icon::Outline, "Hide jobs in this run", cx))
                .child(
                    column()
                        .flex_1()
                        .min_h_0()
                        .children(rows)
                        .children(truncated),
                )
                .into_any_element(),
            (ListLayout::Side, true) => side_tabs(cx)
                .size_full()
                .child(column().flex_1().min_h_0().children(rows))
                .child(
                    div().flex().justify_center().pt(px(6.0)).child(
                        collapse_toggle(
                            "job-list-toggle",
                            Icon::Outline,
                            "Show jobs in this run",
                            cx,
                        )
                        .on_click(toggle.clone()),
                    ),
                )
                .into_any_element(),
            (ListLayout::Stacked, false) => side_tabs(cx)
                .w_full()
                .flex_none()
                .border_b_1()
                .border_color(theme.border_primary)
                .child(header(Icon::Outline, "Hide jobs in this run", cx))
                .child(
                    column()
                        .max_h(px(STACKED_HEIGHT))
                        .children(rows)
                        .children(truncated),
                )
                .into_any_element(),
            (ListLayout::Stacked, true) => div()
                .w_full()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(SIDE_TABS_GAP))
                .p(px(SIDE_TABS_PADDING))
                .bg(theme.bg_secondary)
                .border_b_1()
                .border_color(theme.border_primary)
                .child(
                    div()
                        .id("job-list")
                        .flex_1()
                        .min_w_0()
                        .overflow_x_scroll()
                        .flex()
                        .flex_row()
                        .gap(px(SIDE_TABS_GAP))
                        .children(rows),
                )
                .child(
                    collapse_toggle(
                        "job-list-toggle",
                        Icon::Outline,
                        "Show jobs in this run",
                        cx,
                    )
                    .on_click(toggle.clone()),
                )
                .into_any_element(),
        }
    }

    /// The run's row when the page holds a run, then the jobs in list order under their group
    /// headings.
    fn entries(&self, compact: bool, cx: &mut Context<Self>) -> Vec<Entry> {
        let theme = theme(cx);
        let now = session(cx).now();
        let Some(family) = self.family.read(cx).family().cloned() else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        // A run's jobs sit one level under its row.
        let run_route = self.run_key.as_ref().and(self.run_route(cx));
        let nest = usize::from(run_route.is_some());
        if let Some(route) = run_route {
            let tone = self
                .run_state(cx)
                .map_or(StateTone::Queued, |(tone, _)| tone);
            let counts = self.run_counts(cx).unwrap_or_default();
            let target = self.run.as_ref().map(|run| Target::Run {
                spec: run.spec,
                name: self.spec_name(run.spec, cx).map(str::to_owned),
                number: run.number,
                active: self.run_active(cx),
                project: self.top_level(cx).first().and_then(|j| j.project),
            });
            let row = side_tab("job-list-run", self.run_label(cx).unwrap_or_default())
                .lead(state_badge(tone, BADGE, &theme))
                .active(self.shows_run())
                .compact(compact)
                .end(trailing(&counts, None, cx))
                .on_click(move |_, _, cx| navigate(route.clone(), cx))
                .into_div(cx)
                .on_mouse_down(gpui::MouseButton::Right, move |event, _, cx| {
                    if let Some(target) = &target {
                        cx.stop_propagation();
                        menus::open(target.clone(), event.position, cx);
                    }
                });
            entries.push(Entry::Row(row.into_any_element()));
        }
        let mut group = Group::Tree;
        for (ix, place) in family.places().into_iter().enumerate() {
            let Some(job) = family.jobs.get(&place.id) else {
                continue;
            };
            if place.group != group {
                group = place.group;
                entries.push(Entry::Heading(match group {
                    Group::Tree => "Jobs",
                    Group::Dependents => "Dependents",
                    Group::Upstream => "Upstream",
                }));
            }
            let route = Route::Job(match self.route() {
                Some(route) => JobRoute {
                    id: job.id,
                    ..route.clone().with_open(None)
                },
                None => JobRoute::new(job.id),
            });
            let depth = place.depth + if group == Group::Tree { nest } else { 0 };
            let counts = family.subtree_counts(job.id);
            let target = Target::job(job);
            let row = side_tab(("job-list-row", ix), job_label(job))
                .lead(state_badge(crate::tone::job_tone(&job.spec), BADGE, &theme))
                .indent(INDENT * depth as f32)
                .active(self.id() == Some(job.id))
                .compact(compact)
                .end(trailing(&counts, job_duration(&job.spec, now), cx))
                .on_click(move |_, _, cx| navigate(route.clone(), cx))
                .into_div(cx)
                .on_mouse_down(gpui::MouseButton::Right, move |event, _, cx| {
                    cx.stop_propagation();
                    menus::open(target.clone(), event.position, cx);
                });
            entries.push(Entry::Row(row.into_any_element()));
        }
        entries
    }
}

/// A row's trailing cells: a small progress bar and its count when there are tasks, then the
/// duration.
fn trailing(counts: &TaskCounts, duration: Option<chrono::Duration>, cx: &App) -> AnyElement {
    let theme = theme(cx);
    let pulse = metor_gpui::motion::enabled(cx);
    let bar = (counts.total() > 0).then(|| progress_bar(counts, pulse));
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .text_size(px(SMALL))
        .text_color(muted(cx))
        .children(bar.map(|bar| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(bar.render(28.0, &theme))
                .child(bar.label())
        }))
        .children(duration.map(|d| {
            div()
                .w(px(44.0))
                .flex()
                .justify_end()
                .child(format_duration(d))
        }))
        .into_any_element()
}
