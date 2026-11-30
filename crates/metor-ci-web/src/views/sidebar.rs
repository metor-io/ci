//! The sidebar: Home, Jobs, Specs, Runners, Webhooks, Queues, Access, and Settings as metor-gpui side tabs. Collapsed, it is a rail of icons.

use gpui::{App, IntoElement, div, prelude::*, px};
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, Icon, TooltipText, side_tab, side_tabs, theme};

use crate::app::navigate;
use crate::route::{AccessTab, Route, Section};
use crate::settings::Settings;

/// The sidebar column with `active` highlighted, as an icon rail when `compact`.
pub fn sidebar(active: Section, compact: bool, cx: &App) -> impl IntoElement {
    let theme = theme(cx);
    let tab = |label: &'static str, icon: Icon| side_tab(label, label).icon(icon).compact(compact);
    let page = |label: &'static str, icon: Icon, section: Section, route: Route| {
        tab(label, icon)
            .active(active == section)
            .on_click(move |_, _, cx| navigate(route.clone(), cx))
    };
    let hover = theme.bg_primary;
    let toggle = div()
        .id("sidebar-toggle")
        .flex_none()
        .size(px(CONTROL_HEIGHT - 6.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(CONTROL_RADIUS))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .tooltip(move |_, cx| {
            let label = if compact {
                "Expand sidebar ([)"
            } else {
                "Collapse sidebar ([)"
            };
            TooltipText::build(label.into(), cx)
        })
        .child(
            if compact {
                Icon::ChevronRight
            } else {
                Icon::ChevronLeft
            }
            .svg(12.0, theme.text_secondary),
        )
        .on_click(|_, _, cx| toggle_sidebar(cx));
    side_tabs(cx)
        .size_full()
        .child(
            div()
                .h(px(32.0))
                .flex()
                .items_center()
                .map(|header| {
                    if compact {
                        header.justify_center()
                    } else {
                        header
                            .pl(px(8.0))
                            .text_size(px(13.0))
                            .text_color(theme.text_primary)
                            .child(div().flex_1().min_w_0().truncate().child("metor-ci"))
                    }
                })
                .child(toggle),
        )
        .child(page("Home", Icon::Dashboard, Section::Home, Route::Home))
        .child(page("Jobs", Icon::Job, Section::Jobs, Route::jobs()))
        .child(page("Specs", Icon::Play, Section::Specs, Route::Specs))
        .child(page(
            "Runners",
            Icon::Runner,
            Section::Runners,
            Route::Runners,
        ))
        .child(page(
            "Webhooks",
            Icon::Webhook,
            Section::Webhooks,
            Route::Webhooks,
        ))
        .child(page("Queues", Icon::Queue, Section::Queues, Route::Queues))
        .child(page(
            "Access",
            Icon::Lock,
            Section::Access,
            Route::Access(AccessTab::Providers),
        ))
        .child(div().flex_1())
        .child(page(
            "Settings",
            Icon::Setting,
            Section::Settings,
            Route::Settings,
        ))
}

/// Collapses the sidebar to its icon rail, or expands it again, and remembers the choice.
pub fn toggle_sidebar(cx: &mut App) {
    Settings::update(cx, |s| s.sidebar_collapsed = !s.sidebar_collapsed);
}
