//! The sidebar: the project selector, then the project's Home, Jobs, Specs, Webhooks and Queues,
//! then the server's Runners, Access and Settings, as metor-gpui side tabs. Collapsed, it is a
//! rail of icons.

use gpui::{App, Div, ElementId, Entity, IntoElement, Stateful, div, prelude::*, px};
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, Icon, TooltipText, side_tab, side_tabs, theme};

use crate::app::navigate;
use crate::route::{AccessTab, Route, Section};
use crate::settings::Settings;
use crate::views::common::SMALL;
use crate::views::project::ProjectPicker;

/// Window width below which the sidebar is an icon rail whatever the setting (D214).
pub const RAIL_BELOW: f32 = 1100.0;
/// Window width below which the sidebar hides behind a menu button and opens as a drawer.
pub const DRAWER_BELOW: f32 = 700.0;
/// Window width below which rows and headers wrap their right-hand parts under the title.
pub const NARROW_BELOW: f32 = 600.0;

/// How the sidebar shows at the window's width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidebarMode {
    /// Expanded or collapsed, as the setting says.
    #[default]
    Full,
    /// Always the icon rail.
    Rail,
    /// Hidden; a menu button in the page header opens it over the page.
    Drawer,
}

impl SidebarMode {
    /// The mode for a window `width` pixels wide.
    pub fn for_width(width: f32) -> Self {
        if width < DRAWER_BELOW {
            Self::Drawer
        } else if width < RAIL_BELOW {
            Self::Rail
        } else {
            Self::Full
        }
    }
}

/// The window's layout, set by the root on every frame for pages to read.
#[derive(Clone, Copy, Debug, Default)]
pub struct Layout {
    pub sidebar: SidebarMode,
    /// Narrower than [`NARROW_BELOW`].
    pub narrow: bool,
    /// Whether the drawer is open, in [`SidebarMode::Drawer`].
    pub drawer_open: bool,
    /// Whether the sidebar has finished sliding to its icon rail, so the project picker stays
    /// in step with the slide animation.
    pub sidebar_compact: bool,
}

impl gpui::Global for Layout {}

impl Layout {
    /// The layout of the window being drawn, or the wide one before the root has measured.
    pub fn get(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    /// Opens or closes the drawer.
    pub fn set_drawer(open: bool, cx: &mut App) {
        let mut layout = Self::get(cx);
        if layout.drawer_open != open {
            layout.drawer_open = open;
            cx.set_global(layout);
            cx.refresh_windows();
        }
    }
}

/// The button that opens the sidebar drawer, at the start of a page header; only when the
/// sidebar is a drawer.
pub fn menu_button(cx: &App) -> Option<Stateful<Div>> {
    (Layout::get(cx).sidebar == SidebarMode::Drawer).then(|| {
        collapse_toggle("open-drawer", Icon::LeftSideBar, "Menu", cx)
            .size(px(CONTROL_HEIGHT))
            .on_click(|_, _, cx| Layout::set_drawer(true, cx))
    })
}

/// The sidebar column with `active` highlighted, as an icon rail when `compact`. `toggle`
/// shows the collapse button, which only means something when the width leaves the choice to
/// the setting.
pub fn sidebar(
    active: Section,
    compact: bool,
    toggle_shown: bool,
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
                .when(!compact && toggle_shown, |header| header.child(toggle())),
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
                    .text_size(px(SMALL))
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
        .when(compact && toggle_shown, |tabs| {
            tabs.child(div().flex().justify_center().pt(px(6.0)).child(toggle()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sidebar_steps_down_as_the_window_narrows() {
        let modes = [1400.0, RAIL_BELOW, 900.0, DRAWER_BELOW, 400.0].map(SidebarMode::for_width);
        use SidebarMode::*;
        assert_eq!(modes, [Full, Full, Rail, Rail, Drawer]);
    }
}
