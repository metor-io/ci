//! The sidebar (D70): Jobs, Runners, Webhooks, Queues and Settings as metor-gpui side tabs.
//! Webhooks and Queues are disabled until the API has them.

use gpui::{App, IntoElement, div, prelude::*, px};
use metor_gpui::{Icon, side_tab, side_tabs, theme};

use crate::app::navigate;
use crate::route::{Route, Section};

/// The sidebar column with `active` highlighted.
pub fn sidebar(active: Section, cx: &App) -> impl IntoElement {
    let theme = theme(cx);
    let tab = |label: &'static str, icon: Icon, section: Section, route: Route| {
        side_tab(label, label)
            .icon(icon)
            .active(active == section)
            .on_click(move |_, _, cx| navigate(route.clone(), cx))
    };
    side_tabs(cx)
        .size_full()
        .child(
            div()
                .h(px(32.0))
                .flex()
                .items_center()
                .px(px(8.0))
                .text_size(px(13.0))
                .text_color(theme.text_primary)
                .child("metor-ci"),
        )
        .child(tab("Jobs", Icon::Job, Section::Jobs, Route::jobs()))
        .child(tab(
            "Runners",
            Icon::Runner,
            Section::Runners,
            Route::Runners,
        ))
        .child(
            side_tab("Webhooks", "Webhooks")
                .icon(Icon::Webhook)
                .disabled(true),
        )
        .child(
            side_tab("Queues", "Queues")
                .icon(Icon::Queue)
                .disabled(true),
        )
        .child(div().flex_1())
        .child(tab(
            "Settings",
            Icon::Setting,
            Section::Settings,
            Route::Settings,
        ))
}
