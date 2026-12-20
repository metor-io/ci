//! A list of prepared rows: the [`ListDelegate`] of every list page whose rows are
//! plain data, such as specs, webhooks, queues, runners and Home.

use std::collections::HashSet;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, IntoElement, Pixels, Point, SharedString, Window, div, prelude::*, px,
};
use metor_gpui::{
    CONTROL_RADIUS, Icon, List, ListDelegate, ListRow, StateTone, state_badge, theme,
};

use crate::app::{navigate, navigate_in};
use crate::route::{Route, Within};
use crate::views::common::{button, muted};

/// One line of an expanded row, such as a run's job or a queue's entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub tone: Option<StateTone>,
    pub text: SharedString,
    /// Muted text after `text`, such as a duration.
    pub note: Option<SharedString>,
    /// Where clicking the line goes.
    pub route: Option<Route>,
    /// Shown instead of a state, for a line that is a button.
    pub icon: Option<Icon>,
    /// What clicking the line does, instead of going to `route`.
    pub act: Option<LineAction>,
}

/// What to do for a click at a window position.
type OnLine = Rc<dyn Fn(Point<Pixels>, &mut App)>;

/// What a line does when it is clicked.
#[derive(Clone)]
pub struct LineAction(OnLine);

impl PartialEq for LineAction {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for LineAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LineAction").finish_non_exhaustive()
    }
}

impl Line {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            tone: None,
            text: text.into(),
            note: None,
            route: None,
            icon: None,
            act: None,
        }
    }

    pub fn with_tone(mut self, tone: StateTone) -> Self {
        self.tone = Some(tone);
        self
    }

    pub fn with_note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn with_icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn with_action(mut self, act: impl Fn(Point<Pixels>, &mut App) + 'static) -> Self {
        self.act = Some(LineAction(Rc::new(act)));
        self
    }

    pub fn with_route(mut self, route: Route) -> Self {
        self.route = Some(route);
        self
    }
}

/// One row: what it shows, where it leads and what it expands to.
#[derive(Clone, Debug)]
pub struct Item {
    /// Identifies the row across updates, so it stays expanded while its data changes.
    pub key: SharedString,
    pub row: ListRow,
    pub route: Route,
    /// The projects to open `route` in, when the row's object belongs to another project than
    /// the page's, as in the All view (D166).
    pub within: Option<Within>,
    /// The expanded row's lines; a row without lines has no chevron.
    pub lines: Vec<Line>,
    /// The job or run the row stands for, which gets the row menu and hover actions (D181).
    pub target: Option<crate::views::menus::Target>,
    /// A button the row shows on hover when it has no target, such as a spec's Run… (D223).
    pub hover: Option<HoverAction>,
}

/// A labelled button a row shows on hover.
#[derive(Clone)]
pub struct HoverAction {
    pub label: SharedString,
    pub act: Rc<dyn Fn(&mut App)>,
}

impl std::fmt::Debug for HoverAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HoverAction")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl Item {
    /// Opens the row's page, in its own project when it names one.
    pub fn open(&self, cx: &mut App) {
        match &self.within {
            Some(within) => navigate_in(within.clone(), self.route.clone(), cx),
            None => navigate(self.route.clone(), cx),
        }
    }
}

/// A "Load more" button under the last row.
#[derive(Clone)]
pub struct More {
    /// A page is loading.
    pub busy: bool,
    pub load: Rc<dyn Fn(&mut App)>,
}

/// The [`ListDelegate`] of a list of [`Item`]s.
#[derive(Default)]
pub struct Items {
    items: Vec<Item>,
    expanded: HashSet<SharedString>,
    empty: SharedString,
    more: Option<More>,
}

impl Items {
    pub fn new(empty: impl Into<SharedString>) -> Self {
        Self {
            empty: empty.into(),
            ..Self::default()
        }
    }

    pub fn set_items(&mut self, items: Vec<Item>) {
        self.items = items;
    }

    pub fn set_more(&mut self, more: Option<More>) {
        self.more = more;
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// Opens row `ix`'s page, as `enter` does.
    pub fn open_row(&self, ix: usize, cx: &mut App) {
        if let Some(item) = self.items.get(ix) {
            item.open(cx);
        }
    }

    /// Expands the row with `key`.
    pub fn expand(&mut self, key: SharedString) {
        self.expanded.insert(key);
    }

    /// Expands or collapses the row with `key`, as its chevron does.
    pub fn toggle_key(&mut self, key: &str) {
        if !self.expanded.remove(key) {
            self.expanded.insert(SharedString::from(key.to_owned()));
        }
    }
}

impl ListDelegate for Items {
    fn rows_count(&self) -> usize {
        self.items.len()
    }

    fn menu(
        &mut self,
        ix: usize,
        position: gpui::Point<gpui::Pixels>,
        _window: &mut Window,
        cx: &mut Context<List<Self>>,
    ) {
        if let Some(target) = self.items[ix].target.clone() {
            crate::views::menus::open(target, position, cx);
        }
    }

    fn actions(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<List<Self>>,
    ) -> Option<AnyElement> {
        let item = &self.items[ix];
        if let Some(target) = item.target.clone() {
            return Some(crate::views::menus::row_actions(&item.key, target, cx));
        }
        let hover = item.hover.clone()?;
        Some(
            button(
                SharedString::from(format!("{}-hover", item.key)),
                hover.label,
                cx,
            )
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                (hover.act)(cx);
            })
            .into_any_element(),
        )
    }

    fn row(&self, ix: usize, _cx: &App) -> ListRow {
        let item = &self.items[ix];
        ListRow {
            expanded: (!item.lines.is_empty()).then(|| self.expanded.contains(&item.key)),
            ..item.row.clone()
        }
    }

    fn detail(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<List<Self>>,
    ) -> Option<AnyElement> {
        let theme = theme(cx);
        let lines = self.items[ix].lines.iter().enumerate().map(|(n, line)| {
            let (route, act) = (line.route.clone(), line.act.clone());
            div()
                .id(SharedString::from(format!(
                    "{}-line-{n}",
                    self.items[ix].key
                )))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .h(px(24.0))
                .px(px(6.0))
                .rounded(px(CONTROL_RADIUS))
                .when(route.is_some() || act.is_some(), |d| {
                    d.cursor_pointer().hover(|s| s.bg(theme.selection_bg))
                })
                .children(line.icon.map(|i| {
                    div()
                        .w(px(16.0))
                        .flex()
                        .justify_center()
                        .child(i.svg(12.0, theme.text_secondary))
                }))
                .children(line.tone.map(|t| state_badge(t, 16.0, &theme)))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.text_primary)
                        .child(line.text.clone()),
                )
                .children(
                    line.note
                        .clone()
                        .map(|n| div().text_color(muted(cx)).child(n)),
                )
                .on_click(move |event, _, cx| {
                    cx.stop_propagation();
                    if let Some(act) = &act {
                        (act.0)(event.position(), cx);
                    } else if let Some(route) = &route {
                        navigate(route.clone(), cx);
                    }
                })
        });
        Some(div().flex().flex_col().children(lines).into_any_element())
    }

    fn open(&mut self, ix: usize, _window: &mut Window, cx: &mut Context<List<Self>>) {
        self.open_row(ix, cx);
    }

    fn toggle(&mut self, ix: usize, _cx: &mut Context<List<Self>>) {
        let key = self.items[ix].key.clone();
        self.toggle_key(&key);
    }

    fn empty(&self) -> Option<SharedString> {
        Some(self.empty.clone())
    }

    fn footer(&mut self, _window: &mut Window, cx: &mut Context<List<Self>>) -> Option<AnyElement> {
        let more = self.more.clone()?;
        let label = if more.busy { "Loading…" } else { "Load more" };
        Some(
            div()
                .child(button("items-more", label, cx).on_click(move |_, _, cx| (more.load)(cx)))
                .into_any_element(),
        )
    }
}
