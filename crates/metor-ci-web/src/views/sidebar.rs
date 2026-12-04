//! The sidebar: the project selector, then the project's Home, Jobs, Specs, Webhooks and Queues,
//! then the server's Runners, Access and Settings, as metor-gpui side tabs. Collapsed, it is a
//! rail of icons.

use gpui::{App, Div, ElementId, Entity, IntoElement, Stateful, div, prelude::*, px};
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, Icon, TooltipText, side_tab, side_tabs, theme};

use crate::app::navigate;
use crate::route::{AccessTab, Route, Section};
use crate::settings::Settings;
use crate::views::project::ProjectPicker;

/// The sidebar column with `active` highlighted, as an icon rail when `compact`.
pub fn sidebar(
    active: Section,
    compact: bool,
    picker: &Entity<ProjectPicker>,
    cx: &App,
) -> impl IntoElement {
    let theme = theme(cx);
    let tab = |label: &'static str, icon: Icon| side_tab(label, label).icon(icon).compact(compact);
    let page = |label: &'static str, icon: Icon, section: Section, route: Route| {
        tab(label, icon)
            .active(active == section)
            .on_click(move |_, _, cx| navigate(route.clone(), cx))
    };
    let toggle = || {
        let (icon, label) = if compact {
            (Icon::ChevronRight, "Expand sidebar ([)")
        } else {
            (Icon::ChevronLeft, "Collapse sidebar ([)")
        };
        collapse_toggle("sidebar-toggle", icon, label, cx).on_click(|_, _, cx| toggle_sidebar(cx))
    };
    side_tabs(cx)
        .size_full()
        .child(
            div()
                .h(px(32.0))
                .flex()
                .items_center()
                .gap(px(4.0))
                .map(|header| {
                    if compact {
                        header.flex_col().justify_center()
                    } else {
                        header.pl(px(4.0))
                    }
                })
                .child(div().flex_1().min_w_0().child(picker.clone()))
                .when(!compact, |header| header.child(toggle())),
        )
        .child(page("Home", Icon::Dashboard, Section::Home, Route::Home))
        .child(page("Jobs", Icon::Job, Section::Jobs, Route::jobs()))
        .child(page("Specs", Icon::Play, Section::Specs, Route::Specs))
        .child(page(
            "Webhooks",
            Icon::Webhook,
            Section::Webhooks,
            Route::Webhooks,
        ))
        .child(page("Queues", Icon::Queue, Section::Queues, Route::Queues))
        .child(div().flex_1())
        .when(!compact, |tabs| {
            tabs.child(
                div()
                    .h(px(24.0))
                    .px(px(10.0))
                    .flex()
                    .items_end()
                    .text_size(px(11.0))
                    .text_color(theme.text_tertiary)
                    .child("Server"),
            )
        })
        .child(page(
            "Runners",
            Icon::Runner,
            Section::Runners,
            Route::Runners,
        ))
        .child(page(
            "Access",
            Icon::Lock,
            Section::Access,
            Route::Access(AccessTab::Providers),
        ))
        .child(page(
            "Settings",
            Icon::Setting,
            Section::Settings,
            Route::Settings,
        ))
        .when(compact, |tabs| {
            tabs.child(div().flex().justify_center().pb(px(6.0)).child(toggle()))
        })
}

/// Collapses the sidebar to its icon rail, or expands it again, and remembers the choice.
pub fn toggle_sidebar(cx: &mut App) {
    Settings::update(cx, |s| s.sidebar_collapsed = !s.sidebar_collapsed);
}

/// The small chevron button that collapses or expands a column, as the sidebar's does, with
/// `label` as its tooltip. The caller adds the click.
pub fn collapse_toggle(
    id: impl Into<ElementId>,
    icon: Icon,
    label: &'static str,
    cx: &App,
) -> Stateful<Div> {
    let theme = theme(cx);
    let hover = theme.bg_primary;
    div()
        .id(id)
        .flex_none()
        .size(px(CONTROL_HEIGHT - 6.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(CONTROL_RADIUS))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .tooltip(move |_, cx| TooltipText::build(label.into(), cx))
        .child(icon.svg(12.0, theme.text_secondary))
}
