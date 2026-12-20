//! The log viewer: a virtualized list of log lines with a live tail, ANSI colors, find,
//! line links and per-chunk timestamps.

use gpui::{
    Anchor, AnyElement, App, Axis, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontStyle, FontWeight, HighlightStyle, Hsla, IntoElement, ListAlignment, ListState,
    MouseButton, MouseDownEvent, Pixels, Point, Render, ScrollEvent, Subscription, UnderlineStyle,
    Window, div, list, point, prelude::*, px,
};
use metor_ci_types::{JobId, LogStream, TaskKey};
use metor_gpui::button::{icon_button, pressable};
use metor_gpui::menu::{floating, menu_card, menu_item};
use metor_gpui::{
    CONTROL_RADIUS, Icon, Scrollbar, ScrollbarEvent, SelectableText, StateTone, Theme, lerp_color,
    theme,
};

use crate::log::ansi::{self, Color, Style};
use crate::log::search::Search;
use crate::settings::{Settings, settings};
use crate::store::logs::{FeedStatus, LogFeed};
use crate::views::common::{TEXT, TimeStyle, button, muted};
use crate::views::input::{Input, InputEvent};

/// The log's text size and line height, in pixels.
const TEXT_SIZE: f32 = TEXT;
const LINE_HEIGHT: f32 = 18.0;
/// The widths of the columns left of the text: the stream marker and the line number gutter,
/// then the optional timestamps, and the text's right padding.
const GUTTER: f32 = 2.0 + 56.0;
const STAMP: f32 = 96.0;
const TEXT_PAD: f32 = 12.0;

/// What a [`LogView`] tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogEvent {
    /// A line number was clicked; the owner may put `#L{n}` in the URL.
    LineSelected(u64),
    /// The close button of a side panel log was clicked.
    Closed,
}

/// One task's log.
pub struct LogView {
    feed: Entity<LogFeed>,
    list: ListState,
    /// Items in `list`: every kept line, or the matching lines while filtering.
    shown: usize,
    /// The feed's dropped-line count already removed from `list`.
    dropped: u64,
    /// The line count when the reader scrolled away from the tail.
    paused_at: Option<usize>,
    selected: Option<u64>,
    /// A line to scroll to once it has arrived.
    pending: Option<u64>,
    search: Search,
    find: Option<Entity<Input>>,
    /// Show only the lines that match the search.
    filter: bool,
    /// Whether the view shows a close button, as a side panel does.
    closable: bool,
    /// Where the settings menu is open.
    menu: Option<Point<Pixels>>,
    /// How many times the settings menu has opened, keying its entrance.
    menus_opened: usize,
    /// Where the press that last closed the menu from outside landed, so the same press on
    /// the menu's button doesn't reopen it.
    menu_closed_at: Option<Point<Pixels>>,
    focus: FocusHandle,
    /// How far the text is scrolled sideways while lines don't wrap.
    h_offset: f32,
    /// The longest line rendered so far, in characters, which sets how far the text scrolls
    /// sideways.
    widest: usize,
    /// One character's advance in the log's font, measured each frame.
    char_width: f32,
    find_sub: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl LogView {
    /// A viewer for `task` of `job`. It scrolls to `line` once that arrives, otherwise follows
    /// the tail while `running` and starts at the top when not.
    pub fn new(
        job: JobId,
        task: TaskKey,
        line: Option<u64>,
        running: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let feed = cx.new(|cx| LogFeed::new(job, task, cx));
        let list = ListState::new(0, ListAlignment::Top, px(400.0));
        if running && line.is_none() {
            list.set_follow_mode(gpui::FollowMode::Tail);
        }
        let subscriptions = vec![cx.observe(&feed, |this, _, cx| this.sync(cx))];
        Self {
            feed,
            list,
            shown: 0,
            dropped: 0,
            paused_at: None,
            selected: line,
            pending: line,
            search: Search::default(),
            find: None,
            filter: false,
            closable: false,
            menu: None,
            menus_opened: 0,
            menu_closed_at: None,
            focus: cx.focus_handle(),
            h_offset: 0.0,
            widest: 0,
            char_width: 7.2,
            find_sub: None,
            _subscriptions: subscriptions,
        }
    }

    /// Adds a close button, for a side panel.
    pub fn closable(mut self) -> Self {
        self.closable = true;
        self
    }

    pub fn task(&self, cx: &App) -> TaskKey {
        self.feed.read(cx).task.clone()
    }

    pub fn line_count(&self, cx: &App) -> usize {
        self.feed.read(cx).index.len()
    }

    /// Selects line `number` and scrolls to it, now or once it arrives.
    pub fn go_to_line(&mut self, number: u64, cx: &mut Context<Self>) {
        self.selected = Some(number);
        self.pending = Some(number);
        self.sync(cx);
    }

    /// Brings the list up to date with the feed.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let feed = self.feed.read(cx);
        let index = &feed.index;
        if self.filter {
            self.search.extend(index);
            let hits = self.search.hits().len();
            if hits != self.shown {
                self.list.reset(hits);
                self.shown = hits;
            }
        } else {
            let removed = (index.dropped() - self.dropped).min(self.shown as u64) as usize;
            if removed > 0 {
                self.list.splice(0..removed, 0);
                self.shown -= removed;
                self.paused_at = self.paused_at.map(|p| p.saturating_sub(removed));
            }
            self.dropped = index.dropped();
            if index.len() > self.shown {
                self.list
                    .splice(self.shown..self.shown, index.len() - self.shown);
                self.shown = index.len();
            }
            self.search.extend(index);
        }
        if let Some(number) = self.pending
            && let Some(position) = self.position_of(number, cx)
        {
            self.list.scroll_to_reveal_item(position);
            self.pending = None;
        }
        cx.notify();
    }

    /// The list item showing line `number`.
    fn position_of(&self, number: u64, cx: &App) -> Option<usize> {
        if self.filter {
            self.search.hits().iter().position(|&n| n == number)
        } else {
            self.feed.read(cx).index.position(number)
        }
    }

    /// Opens find, or focuses it when open.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = match &self.find {
            Some(input) => input.clone(),
            None => {
                let input = cx.new(|cx| Input::new("Find in log", cx));
                self.find_sub = Some(cx.subscribe_in(&input, window, Self::on_find_event));
                self.find = Some(input.clone());
                input
            }
        };
        let handle = input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    /// Closes find and the filter. Returns whether find was open.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.find_sub = None;
        if self.find.take().is_none() {
            return false;
        }
        self.search = Search::default();
        if self.filter {
            self.set_filter(false, cx);
        }
        window.focus(&self.focus, cx);
        cx.notify();
        true
    }

    fn on_find_event(
        &mut self,
        input: &Entity<Input>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => {
                let query = input.read(cx).text().to_string();
                self.search.set_query(&query, &self.feed.read(cx).index);
                if self.filter {
                    self.list.reset(self.search.hits().len());
                    self.shown = self.search.hits().len();
                }
                self.reveal_current(cx);
            }
            InputEvent::Submitted | InputEvent::ShiftSubmitted => {
                self.search.step(*event == InputEvent::ShiftSubmitted);
                self.reveal_current(cx);
            }
            InputEvent::Cancelled => {
                self.close_find(window, cx);
            }
        }
        cx.notify();
    }

    fn reveal_current(&mut self, cx: &mut Context<Self>) {
        if let Some(number) = self.search.current()
            && let Some(position) = self.position_of(number, cx)
        {
            self.list.scroll_to_reveal_item(position);
        }
    }

    fn set_filter(&mut self, filter: bool, cx: &mut Context<Self>) {
        self.filter = filter;
        let count = if filter {
            self.search.hits().len()
        } else {
            self.feed.read(cx).index.len()
        };
        self.dropped = self.feed.read(cx).index.dropped();
        self.list.reset(count);
        self.shown = count;
        self.reveal_current(cx);
        cx.notify();
    }

    /// The corner radius of the view's fills. An inline log sits in a rounded frame one
    /// border inside it, and gpui clips children to a rectangle, so the fills round their own
    /// corners; a side panel is square.
    /// The width the text has between its gutter and the right edge.
    fn text_viewport(&self, cx: &App) -> f32 {
        let stamps = if settings(cx).log_timestamps {
            STAMP
        } else {
            0.0
        };
        (f32::from(self.list.viewport_bounds().size.width) - GUTTER - stamps - TEXT_PAD).max(0.0)
    }

    /// How far the text can scroll sideways: none while lines wrap.
    fn max_h_offset(&self, cx: &App) -> f32 {
        if settings(cx).log_wrap {
            return 0.0;
        }
        (self.widest as f32 * self.char_width - self.text_viewport(cx)).max(0.0)
    }

    /// Scrolls the text sideways by a wheel's horizontal motion, or by its vertical motion with
    /// shift held, as browsers do.
    fn scroll_sideways(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(LINE_HEIGHT));
        let dx = if event.modifiers.shift && delta.x == px(0.0) {
            delta.y
        } else {
            delta.x
        };
        if dx == px(0.0) {
            return;
        }
        let max = self.max_h_offset(cx);
        let next = (self.h_offset - f32::from(dx)).clamp(0.0, max);
        if next != self.h_offset {
            self.h_offset = next;
            cx.notify();
        }
        if event.modifiers.shift {
            cx.stop_propagation();
        }
    }

    /// The draggable scrollbars: vertical always, horizontal while lines don't wrap.
    /// Whether the list is scrolled away from its last line.
    fn above_bottom(&self) -> bool {
        if self.shown == 0 || self.list.is_following_tail() {
            return false;
        }
        let max = f32::from(self.list.max_offset_for_scrollbar().y);
        let offset = -f32::from(self.list.scroll_px_offset_for_scrollbar().y);
        max - offset > 2.0
    }

    /// A round button that pops up while the reader is above the last line and scrolls back
    /// down, following the tail again while the log is live. It counts the lines that arrived
    /// since the reader scrolled away.
    fn render_jump(
        &self,
        new_lines: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        if !self.above_bottom() {
            return None;
        }
        let theme = theme(cx);
        let count = new_lines.filter(|&n| n > 0);
        let hover = theme.selection_bg;
        Some(
            div()
                .id("log-jump")
                .absolute()
                .bottom(px(16.0))
                .right(px(24.0))
                .h(px(28.0))
                .min_w(px(28.0))
                .px(px(if count.is_some() { 10.0 } else { 0.0 }))
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(4.0))
                .rounded(px(CONTROL_RADIUS))
                .border_1()
                .border_color(theme.border_primary)
                .bg(theme.bg_elevated)
                .shadow_md()
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tooltip(|_, cx| metor_gpui::TooltipText::build("Jump to bottom".into(), cx))
                .children(count.map(|n| {
                    div()
                        .text_size(px(TEXT))
                        .text_color(theme.text_secondary)
                        .child(match n {
                            1 => "1 new line".to_string(),
                            n => format!("{n} new lines"),
                        })
                }))
                .child(metor_gpui::Icon::ChevronDown.svg(14.0, theme.text_primary))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.list.set_follow_mode(gpui::FollowMode::Tail);
                    this.paused_at = None;
                    cx.notify();
                })),
        )
    }

    fn render_scrollbars(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let list = self.list.clone();
        let viewport = f32::from(self.list.viewport_bounds().size.height);
        let max = f32::from(self.list.max_offset_for_scrollbar().y);
        let offset = -f32::from(self.list.scroll_px_offset_for_scrollbar().y);
        let vertical = Scrollbar::new(Axis::Vertical, viewport, viewport + max, offset).on_event(
            ("log-vscroll", cx.entity_id().as_u64() as usize),
            move |event, _, cx| {
                match event {
                    ScrollbarEvent::DragStarted => list.scrollbar_drag_started(),
                    ScrollbarEvent::Scrolled(y) => {
                        list.set_offset_from_scrollbar(point(px(0.0), px(-y)));
                    }
                    ScrollbarEvent::DragEnded => list.scrollbar_drag_ended(),
                }
                view.update(cx, |_, cx| cx.notify()).ok();
            },
        );
        let max_h = self.max_h_offset(cx);
        let horizontal = (max_h > 0.0).then(|| {
            let view = cx.entity().downgrade();
            let text = self.text_viewport(cx);
            let stamps = if settings(cx).log_timestamps {
                STAMP
            } else {
                0.0
            };
            div()
                .absolute()
                .left(px(GUTTER + stamps))
                .right(px(TEXT_PAD))
                .bottom_0()
                .h(px(10.0))
                .child(
                    Scrollbar::new(Axis::Horizontal, text, text + max_h, self.h_offset).on_event(
                        ("log-hscroll", cx.entity_id().as_u64() as usize),
                        move |event, _, cx| {
                            if let ScrollbarEvent::Scrolled(x) = event {
                                view.update(cx, |this, cx| {
                                    this.h_offset = x;
                                    cx.notify();
                                })
                                .ok();
                            }
                        },
                    ),
                )
        });
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .right_0()
            .child(vertical)
            .children(horizontal)
    }

    fn frame_radius(&self) -> f32 {
        if self.closable {
            0.0
        } else {
            CONTROL_RADIUS - 1.0
        }
    }

    fn select_line(&mut self, number: u64, cx: &mut Context<Self>) {
        self.selected = Some(number);
        cx.emit(LogEvent::LineSelected(number));
        cx.notify();
    }

    fn render_line(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx);
        let feed = self.feed.read(cx);
        let index = &feed.index;
        let position = if self.filter {
            self.search
                .hits()
                .get(ix)
                .and_then(|&number| index.position(number))
        } else {
            Some(ix)
        };
        let Some(line) = position.and_then(|p| index.line(p)) else {
            return div().h(px(LINE_HEIGHT)).into_any_element();
        };
        let number = line.number;
        let (styled, _) = ansi::parse(index.text(line), line.style);
        let chars = styled.text.chars().count();
        let highlights = styled
            .spans
            .iter()
            .map(|span| (span.range.clone(), highlight(span.style, &theme)))
            .collect::<Vec<_>>();
        let settings = settings(cx);
        let wrap = settings.log_wrap;
        let timestamps = settings.log_timestamps;
        let time = TimeStyle::from_settings(cx);
        let is_current = self.search.current() == Some(number);
        let is_hit = !self.filter && self.search.hits().binary_search(&number).is_ok();
        let selected = self.selected == Some(number);
        let marker = match line.stream {
            LogStream::Stdout => None,
            LogStream::Stderr => Some(Theme::dim(theme.state_color(StateTone::Failure), 0.6)),
            LogStream::System => Some(Theme::dim(theme.state_color(StateTone::Active), 0.6)),
        };
        let bg = if selected || is_current {
            Some(theme.selection_bg)
        } else if is_hit {
            Some(Theme::dim(theme.selection_bg, 0.5))
        } else {
            None
        };
        let at = line.at;
        self.widest = self.widest.max(chars);
        let shift = if wrap { 0.0 } else { self.h_offset };
        let group = ("log-text", cx.entity_id().as_u64() as usize);
        let plain = styled.text.to_string();
        let text =
            SelectableText::line(group, number as usize, styled.text).with_highlights(highlights);
        div()
            .id(("log-line", number as usize))
            // Touch can't drag a selection, so a long press, or a secondary click, offers the
            // line itself.
            .on_mouse_down(MouseButton::Right, move |event, _, cx| {
                cx.stop_propagation();
                crate::views::menus::open_copy(
                    vec![("Copy line", plain.clone())],
                    event.position,
                    cx,
                );
            })
            .flex()
            .flex_row()
            .w_full()
            .min_h(px(LINE_HEIGHT))
            .text_size(px(TEXT_SIZE))
            .line_height(px(LINE_HEIGHT))
            .when_some(bg, |row, bg| row.bg(bg))
            .child(
                div()
                    .w(px(2.0))
                    .flex_none()
                    .when_some(marker, |m, c| m.bg(c)),
            )
            .child(
                div()
                    .id(("log-gutter", number as usize))
                    .w(px(GUTTER - 2.0))
                    .flex_none()
                    .pr(px(10.0))
                    .flex()
                    .justify_end()
                    .text_color(if selected {
                        theme.text_primary
                    } else {
                        theme.text_tertiary
                    })
                    .cursor_pointer()
                    .hover(|s| s.text_color(theme.text_primary))
                    .child(number.to_string())
                    .on_click(cx.listener(move |this, _, _, cx| this.select_line(number, cx))),
            )
            .when(timestamps, |row| {
                let stamp = match time.offset {
                    Some(offset) => at.with_timezone(&offset).format("%H:%M:%S%.3f").to_string(),
                    None => at.format("%H:%M:%S%.3f").to_string(),
                };
                row.child(
                    div()
                        .w(px(STAMP))
                        .flex_none()
                        .text_color(theme.text_tertiary)
                        .child(stamp),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pr(px(TEXT_PAD))
                    .text_color(theme.text_primary)
                    .map(|cell| {
                        if wrap {
                            cell.whitespace_normal().child(text)
                        } else {
                            // The text shifts left inside a clipped cell, so the gutter stays put.
                            cell.whitespace_nowrap()
                                .overflow_hidden()
                                .child(div().ml(px(-shift)).child(text))
                        }
                    }),
            )
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let radius = self.frame_radius();
        let feed = self.feed.read(cx);
        let status = match &feed.status {
            FeedStatus::Live => format!("{} lines · live", feed.index.len()),
            FeedStatus::Done => format!("{} lines", feed.index.len()),
            FeedStatus::Failed(e) => format!("log unavailable: {e}"),
        };
        let icon = |id: &'static str, icon: Icon, tooltip: &'static str, on: bool| {
            let bg = if on {
                theme.selection_bg
            } else {
                gpui::transparent_black()
            };
            pressable(
                icon_button(id, icon, theme.text_secondary, bg, tooltip, 22.0),
                &theme,
            )
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .h(px(36.0))
            .px(px(10.0))
            .rounded_t(px(radius))
            .border_b_1()
            .border_color(theme.border_primary)
            .bg(theme.bg_primary)
            .child(Icon::Log.svg(13.0, theme.text_tertiary))
            .child(
                div()
                    .text_color(theme.text_primary)
                    .child(feed.task.as_str().to_string()),
            )
            .child(div().text_color(muted(cx)).child(status))
            .child(div().flex_1())
            .child(
                icon("log-find", Icon::Search, "Find (/)", self.find.is_some()).on_click(
                    cx.listener(|this, _, window, cx| {
                        if this.find.is_some() {
                            this.close_find(window, cx);
                        } else {
                            this.open_find(window, cx);
                        }
                    }),
                ),
            )
            .child(
                icon(
                    "log-settings",
                    Icon::Setting,
                    "Log settings",
                    self.menu.is_some(),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if this.menu_closed_at.take() == Some(event.position) {
                            return;
                        }
                        this.menu = match this.menu {
                            Some(_) => None,
                            None => {
                                this.menus_opened += 1;
                                Some(event.position + point(px(8.0), px(14.0)))
                            }
                        };
                        cx.notify();
                    }),
                ),
            )
            .child(button("log-download", "Download raw", cx).on_click(
                cx.listener(|this, _, _, cx| this.feed.update(cx, |feed, cx| feed.download(cx))),
            ))
            .when(self.closable, |bar| {
                bar.child(
                    div()
                        .id("log-close")
                        .size(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(CONTROL_RADIUS))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.selection_bg))
                        .child(Icon::Close.svg(10.0, theme.text_secondary))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(LogEvent::Closed))),
                )
            })
    }

    /// The settings menu, while it is open: the timestamp column and line wrapping.
    fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let position = self.menu?;
        let settings = settings(cx).clone();
        let card = menu_card(cx)
            .child(
                menu_item(0, "Show timestamps", settings.log_timestamps, cx).on_click(cx.listener(
                    |_, _, _, cx| {
                        Settings::update(cx, |s| s.log_timestamps = !s.log_timestamps);
                    },
                )),
            )
            .child(
                menu_item(1, "Wrap lines", settings.log_wrap, cx).on_click(cx.listener(
                    |this, _, _, cx| {
                        Settings::update(cx, |s| s.log_wrap = !s.log_wrap);
                        this.h_offset = 0.0;
                        this.list.remeasure();
                    },
                )),
            )
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.menu = None;
                this.menu_closed_at = Some(event.position);
                cx.notify();
            }));
        Some(floating(
            ("log-menu", self.menus_opened),
            Some(position),
            Anchor::TopRight,
            card,
            cx,
        ))
    }

    fn render_find(&self, input: Entity<Input>, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let filter = self.filter;
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(10.0))
            .py(px(4.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(div().w(px(260.0)).child(input))
            .child(div().text_color(muted(cx)).child(self.search.summary()))
            .child(
                button("find-prev", "Prev", cx).on_click(cx.listener(|this, _, _, cx| {
                    this.search.step(true);
                    this.reveal_current(cx);
                    cx.notify();
                })),
            )
            .child(
                button("find-next", "Next", cx).on_click(cx.listener(|this, _, _, cx| {
                    this.search.step(false);
                    this.reveal_current(cx);
                    cx.notify();
                })),
            )
            .child({
                let b = button("find-filter", "Only matches", cx);
                let b = if filter { b.bg(theme.selection_bg) } else { b };
                b.on_click(cx.listener(move |this, _, _, cx| this.set_filter(!filter, cx)))
            })
    }
}

/// The highlight for an ANSI style, with colors from the theme.
fn highlight(style: Style, theme: &Theme) -> HighlightStyle {
    let (fg, bg) = if style.inverse {
        (style.bg, style.fg)
    } else {
        (style.fg, style.bg)
    };
    let mut color = ansi_color(fg, theme);
    if style.inverse && color.is_none() {
        color = Some(theme.bg_primary);
    }
    let mut background = ansi_color(bg, theme);
    if style.inverse && background.is_none() {
        background = Some(theme.text_primary);
    }
    if style.dim {
        color = Some(Theme::dim(color.unwrap_or(theme.text_primary), 0.6));
    }
    HighlightStyle {
        color,
        background_color: background,
        font_weight: style.bold.then_some(FontWeight::BOLD),
        font_style: style.italic.then_some(FontStyle::Italic),
        underline: style.underline.then(|| UnderlineStyle {
            thickness: px(1.0),
            color: None,
            wavy: false,
        }),
        ..HighlightStyle::default()
    }
}

/// The theme color for an ANSI color. The 16 basic colors come from the theme's state and line
/// colors, so logs follow the palette; the 256-color cube and truecolor are shown as given.
fn ansi_color(color: Color, theme: &Theme) -> Option<Hsla> {
    let base = |n: u8| match n {
        0 => theme.text_tertiary,
        1 => theme.state_color(StateTone::Failure),
        2 => theme.state_color(StateTone::Success),
        3 => theme.line_colors[6],
        4 => theme.line_colors[1],
        5 => theme.line_colors[4],
        6 => theme.line_colors[5],
        _ => theme.text_secondary,
    };
    match color {
        Color::Default => None,
        Color::Indexed(n @ 0..=7) => Some(base(n)),
        Color::Indexed(15) => Some(theme.text_primary),
        Color::Indexed(n @ 8..=14) => Some(lerp_color(base(n - 8), theme.text_primary, 0.3)),
        other => other
            .rgb()
            .map(|(r, g, b)| gpui::rgb(u32::from_be_bytes([0, r, g, b])).into()),
    }
}

impl EventEmitter<LogEvent> for LogView {}

impl Render for LogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let font = window
            .text_system()
            .resolve_font(&window.text_style().font());
        if let Ok(size) = window.text_system().advance(font, px(TEXT_SIZE), 'm') {
            self.char_width = f32::from(size.width);
        }
        self.h_offset = self.h_offset.min(self.max_h_offset(cx));
        let following = self.list.is_following_tail();
        let live = self.feed.read(cx).status == FeedStatus::Live;
        if following {
            self.paused_at = None;
        } else if live && self.paused_at.is_none() && self.pending.is_none() {
            self.paused_at = Some(self.shown);
        }
        let new_lines = self
            .paused_at
            .map(|at| self.shown.saturating_sub(at))
            .filter(|_| live && !self.filter);
        let dropped = self.feed.read(cx).index.dropped();
        let empty = self.shown == 0;
        let lines = list(
            self.list.clone(),
            cx.processor(|this, ix, _window, cx| this.render_line(ix, cx)),
        )
        .size_full();
        div()
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(self.frame_radius()))
            .bg(theme.bg_primary)
            .child(self.render_toolbar(cx))
            .children(self.render_menu(cx))
            .children(self.find.clone().map(|input| self.render_find(input, cx)))
            .when(dropped > 0, |view| {
                view.child(
                    div()
                        .px(px(10.0))
                        .py(px(2.0))
                        .text_color(muted(cx))
                        .child(format!(
                            "{dropped} earlier lines truncated (64 MiB limit). Download the raw \
                             log to view everything."
                        )),
                )
            })
            .child(
                div()
                    .id("log-lines")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .py(px(4.0))
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                        this.scroll_sideways(event, cx)
                    }))
                    .child(lines)
                    .child(self.render_scrollbars(cx))
                    .when(empty, |area| {
                        let note = match &self.feed.read(cx).status {
                            FeedStatus::Live => "Waiting for output",
                            FeedStatus::Done => "No output.",
                            FeedStatus::Failed(_) => "",
                        };
                        area.child(div().absolute().top(px(8.0)).left(px(64.0)).text_color(muted(cx)).child(note))
                    })
                    .children(self.render_jump(new_lines, cx)),
            )
    }
}
