//! The panel that slides out on the right for what is selected: a stage's settings or a gate's
//! inputs, beside a graph or a list. It moves as a job page's log does.

use gpui::{App, Context, Div, IntoElement, Render, Window, div, prelude::*, px};
use metor_gpui::button::{icon_button, pressable};
use metor_gpui::motion::SECTION_SLIDE;
use metor_gpui::{Fade, Icon, theme};

use crate::views::sidebar::{Layout, SidebarMode};

/// Width of the panel.
const WIDTH: f32 = 300.0;
/// Height of its header.
const HEADER_HEIGHT: f32 = 36.0;

/// How far a panel has slid out.
pub struct SidePanel {
    fade: Fade,
    /// Whether it last slid toward open.
    open: bool,
}

impl Default for SidePanel {
    fn default() -> Self {
        Self {
            fade: Fade::settled(0.0),
            open: false,
        }
    }
}

impl SidePanel {
    /// Slides toward `open`. Returns how far out the panel is now, from 0 to 1.
    pub fn slide(&mut self, open: bool, window: &Window, cx: &App) -> f32 {
        if open != self.open {
            self.open = open;
            if open {
                self.fade.enter(SECTION_SLIDE);
            } else {
                self.fade.exit(SECTION_SLIDE);
            }
        }
        self.fade.opacity(window, cx)
    }

    /// `main` with `panel` beside it, `slid` of the way out. On a phone the panel is a sheet over
    /// `main`, which its close button takes away.
    pub fn beside(main: impl IntoElement, panel: Option<Div>, slid: f32, cx: &App) -> Div {
        let body = div()
            .relative()
            .flex()
            .flex_row()
            .child(div().flex_1().min_w_0().h_full().child(main));
        let Some(panel) = panel.filter(|_| slid > 0.0) else {
            return body;
        };
        if Layout::get(cx).sidebar == SidebarMode::Drawer {
            let sheet = div().absolute().inset_0().opacity(slid).occlude();
            return body.child(sheet.child(panel.size_full()));
        }
        body.child(
            div()
                .relative()
                .flex_none()
                .w(px(WIDTH * slid))
                .h_full()
                .border_l_1()
                .border_color(theme(cx).border_primary)
                .child(
                    div()
                        .size_full()
                        .overflow_hidden()
                        .child(panel.absolute().top_0().bottom_0().left_0().w(px(WIDTH))),
                ),
        )
    }

    /// A panel's contents: a header of `title` and `buttons`, and `body` scrolling under it.
    pub fn frame(title: Div, buttons: Vec<gpui::Stateful<Div>>, body: Div, cx: &App) -> Div {
        let theme = theme(cx);
        div()
            .flex()
            .flex_col()
            .bg(theme.bg_secondary)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(HEADER_HEIGHT))
                    .pl(px(12.0))
                    .pr(px(8.0))
                    .border_b_1()
                    .border_color(theme.border_primary)
                    .text_color(theme.text_primary)
                    .child(title.flex_1())
                    .children(buttons),
            )
            .child(
                div()
                    .id("side-panel")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body.flex().flex_col().gap(px(14.0)).p(px(12.0))),
            )
    }

    /// A button for a panel's header.
    pub fn button<V: Render>(
        id: &'static str,
        icon: Icon,
        tooltip: &'static str,
        act: impl Fn(&mut V, &mut Context<V>) + 'static,
        cx: &Context<V>,
    ) -> gpui::Stateful<Div> {
        let theme = theme(cx);
        let clear = gpui::transparent_black();
        let button = icon_button(id, icon, theme.text_secondary, clear, tooltip, 22.0);
        pressable(button, &theme).on_click(cx.listener(move |view, _, _, cx| act(view, cx)))
    }
}
