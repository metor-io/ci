//! Dropdowns and context menus: which of a view's menus is open, and how it is drawn (D227).

use gpui::{
    Anchor, AnyElement, Context, Div, MouseButton, MouseDownEvent, Pixels, Point, Stateful, div,
    prelude::*, px,
};
use metor_gpui::menu::{floating, menu_card};

/// How tall a menu gets before it scrolls.
const MENU_HEIGHT: f32 = 320.0;
/// The widest a menu gets.
const MENU_WIDTH: f32 = 420.0;

/// The open menu of a view that may have several, told apart by `K`.
#[derive(Clone, Debug)]
pub struct OpenMenu<K> {
    open: Option<K>,
    /// How many menus have opened, keying each one's fade.
    opened: usize,
    /// Where a press outside the menu closed it, so a press on the menu's own button doesn't
    /// open it again.
    closed_at: Option<Point<Pixels>>,
}

impl<K> Default for OpenMenu<K> {
    fn default() -> Self {
        Self {
            open: None,
            opened: 0,
            closed_at: None,
        }
    }
}

impl<K: PartialEq + Clone + 'static> OpenMenu<K> {
    /// Opens menu `key`.
    pub fn show(&mut self, key: K) {
        self.opened += 1;
        self.open = Some(key);
    }

    /// Opens menu `key` for a press at `at` on its button, unless that press just closed it.
    pub fn press(&mut self, key: K, at: Point<Pixels>) {
        if self.closed_at.take() != Some(at) {
            self.show(key);
        }
    }

    /// Closes the menu. Returns whether one was open.
    pub fn close(&mut self) -> bool {
        self.open.take().is_some()
    }

    /// The open menu.
    pub fn current(&self) -> Option<&K> {
        self.open.as_ref()
    }

    /// `trigger` as the button of menu `key`, with the menu under it while it is open. `of`
    /// finds these menus in the view, and `rows` makes the menu's contents.
    pub fn dropdown<V: 'static>(
        &self,
        key: K,
        of: fn(&mut V) -> &mut Self,
        trigger: Stateful<Div>,
        rows: impl FnOnce(&mut Context<V>) -> Vec<AnyElement>,
        cx: &mut Context<V>,
    ) -> Div {
        let menu = self.card(&key, of, None, rows, cx);
        let trigger = trigger.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                of(view).press(key.clone(), event.position);
                cx.notify();
            }),
        );
        div()
            .flex()
            .flex_col()
            .items_start()
            .min_w_0()
            .child(trigger)
            .children(menu)
    }

    /// Menu `key` while it is open, at `at` in the window or where it is laid out.
    pub fn card<V: 'static>(
        &self,
        key: &K,
        of: fn(&mut V) -> &mut Self,
        at: Option<Point<Pixels>>,
        rows: impl FnOnce(&mut Context<V>) -> Vec<AnyElement>,
        cx: &mut Context<V>,
    ) -> Option<AnyElement> {
        self.open.as_ref().filter(|open| *open == key)?;
        let rows = rows(cx);
        let card = menu_card(cx)
            .id("dropdown-menu")
            .occlude()
            .max_w(px(MENU_WIDTH))
            .max_h(px(MENU_HEIGHT))
            .overflow_y_scroll()
            .on_mouse_down_out(cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                let menu = of(view);
                menu.open = None;
                menu.closed_at = Some(event.position);
                cx.notify();
            }))
            .children(rows);
        Some(floating(
            ("dropdown-fade", self.opened),
            at,
            Anchor::TopLeft,
            card,
            cx,
        ))
    }
}
