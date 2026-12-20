//! The jobs filter inspector: states, name, runner and parent, in a popover
//! opened from the Filter button or a right click on a value. The filters live in the URL query;
//! the inspector edits them and the page follows the URL.

use gpui::{
    Context, Entity, EventEmitter, Focusable, IntoElement, Render, Subscription, Window, div,
    prelude::*, px,
};
use metor_ci_types::{JobId, JobStateKind};
use metor_gpui::menu::menu_heading;
use metor_gpui::{Pill, theme};

use crate::route::JobsFilter;
use crate::tone::Tone;
use crate::views::common::{button, primary_button};
use crate::views::input::{Input, InputEvent};

/// The filter popover's state groups (D227).
const ACTIVE: &[JobStateKind] = &[
    JobStateKind::Claimed,
    JobStateKind::Running,
    JobStateKind::Cancelling,
];
const WAITING: &[JobStateKind] = &[
    JobStateKind::Blocked,
    JobStateKind::Pending,
    JobStateKind::AwaitingInput,
    JobStateKind::Waiting,
];
const FINISHED: &[JobStateKind] = &[
    JobStateKind::Succeeded,
    JobStateKind::Failed,
    JobStateKind::Cancelled,
    JobStateKind::Skipped,
];

/// A changed filter, for the page to put in the URL.
pub struct FilterChanged(pub JobsFilter);

/// The filter bar.
pub struct FilterBar {
    filter: JobsFilter,
    name: Entity<Input>,
    runner: Entity<Input>,
    parent: Entity<Input>,
    /// `key=value` pairs, space separated (D156).
    meta: Entity<Input>,
    _subscriptions: Vec<Subscription>,
}

/// `key=value key2=value2` as metadata filter entries; words without `=` are ignored.
pub fn parse_meta(text: &str) -> std::collections::BTreeMap<String, String> {
    text.split_whitespace()
        .filter_map(|w| w.split_once('='))
        .filter(|(k, _)| !k.is_empty())
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

impl FilterBar {
    pub fn new(filter: JobsFilter, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| Input::new("Name (exact)", cx));
        let runner = cx.new(|cx| Input::new("Runner", cx));
        let parent = cx.new(|cx| Input::new("Parent #", cx));
        let meta = cx.new(|cx| Input::new("git.branch=main team=ci", cx));
        let on_input =
            |this: &mut Self, _: Entity<Input>, event: &InputEvent, cx: &mut Context<Self>| {
                if matches!(event, InputEvent::Submitted | InputEvent::ShiftSubmitted) {
                    this.apply_inputs(cx);
                }
            };
        let subscriptions = vec![
            cx.subscribe(&name, on_input),
            cx.subscribe(&runner, on_input),
            cx.subscribe(&parent, on_input),
            cx.subscribe(&meta, on_input),
        ];
        let mut bar = Self {
            filter: JobsFilter::default(),
            name,
            runner,
            parent,
            meta,
            _subscriptions: subscriptions,
        };
        bar.set_filter(filter, cx);
        bar
    }

    /// Shows `filter`, as the URL changed it.
    pub fn set_filter(&mut self, filter: JobsFilter, cx: &mut Context<Self>) {
        if filter == self.filter {
            return;
        }
        let text = |value: Option<String>| value.unwrap_or_default();
        self.name
            .update(cx, |i, cx| i.set_text(text(filter.name.clone()), cx));
        self.runner
            .update(cx, |i, cx| i.set_text(text(filter.runner.clone()), cx));
        self.parent.update(cx, |i, cx| {
            i.set_text(text(filter.parent.map(|p| p.to_string())), cx)
        });
        let pairs: Vec<String> = filter
            .meta
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        self.meta
            .update(cx, |i, cx| i.set_text(pairs.join(" "), cx));
        self.filter = filter;
        cx.notify();
    }

    /// Focuses the name field, for `/`.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.name.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn apply_inputs(&mut self, cx: &mut Context<Self>) {
        let read = |input: &Entity<Input>, cx: &Context<Self>| {
            Some(input.read(cx).text().trim().to_string()).filter(|s| !s.is_empty())
        };
        let mut filter = self.filter.clone();
        filter.name = read(&self.name, cx);
        filter.runner = read(&self.runner, cx);
        filter.parent = read(&self.parent, cx)
            .and_then(|p| p.trim_start_matches('#').parse::<i64>().ok())
            .map(metor_ci_types::JobId);
        filter.meta = parse_meta(self.meta.read(cx).text());
        self.emit(filter, cx);
    }

    fn toggle_state(&mut self, state: JobStateKind, cx: &mut Context<Self>) {
        let mut filter = self.filter.clone();
        match filter.states.iter().position(|s| *s == state) {
            Some(at) => {
                filter.states.remove(at);
            }
            None => {
                filter.states.push(state);
                // Keep lifecycle order, so the URL is stable.
                filter
                    .states
                    .sort_by_key(|s| JobStateKind::ALL.iter().position(|k| k == s));
            }
        }
        self.emit(filter, cx);
    }

    /// Turns on every state of a group, or turns them all off when they all are on.
    fn toggle_group(&mut self, members: &[JobStateKind], cx: &mut Context<Self>) {
        let mut filter = self.filter.clone();
        if members.iter().all(|s| filter.states.contains(s)) {
            filter.states.retain(|s| !members.contains(s));
        } else {
            filter
                .states
                .extend(members.iter().filter(|s| !self.filter.states.contains(s)));
            filter
                .states
                .sort_by_key(|s| JobStateKind::ALL.iter().position(|k| k == s));
        }
        self.emit(filter, cx);
    }

    fn emit(&mut self, filter: JobsFilter, cx: &mut Context<Self>) {
        if filter != self.filter {
            self.filter = filter.clone();
            cx.emit(FilterChanged(filter));
            cx.notify();
        }
    }
}

impl EventEmitter<FilterChanged> for FilterBar {}

impl Render for FilterBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        // States in three groups, each with a toggle for the whole group (D227).
        let groups: [(&str, &[JobStateKind]); 3] = [
            ("Active", ACTIVE),
            ("Waiting", WAITING),
            ("Finished", FINISHED),
        ];
        let states = groups.into_iter().enumerate().fold(
            div().flex().flex_col().gap(px(6.0)).px(px(12.0)),
            |col, (g, (label, members))| {
                let all = members.iter().all(|s| self.filter.states.contains(s));
                let group = Pill::toggle(all, label)
                    .render(("state-group", g), &theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(members, cx)));
                let chips = members.iter().map(|&state| {
                    Pill::toggle(self.filter.states.contains(&state), state.label())
                        .render(state.as_str(), &theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_state(state, cx)))
                });
                col.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.0))
                        .child(group)
                        .child(div().w(px(1.0)).h(px(14.0)).bg(theme.border_primary))
                        .children(chips),
                )
            },
        );
        let has_filter = !self.filter.is_empty();
        let input = |input: &Entity<Input>| div().px(px(12.0)).child(input.clone());
        div()
            .w(px(320.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .pb(px(10.0))
            .child(menu_heading("State", cx))
            .child(states)
            .child(menu_heading("Name", cx))
            .child(input(&self.name))
            .child(menu_heading("Ran by", cx))
            .child(input(&self.runner))
            .child(menu_heading("Parent", cx))
            .child(input(&self.parent))
            .child(menu_heading("Metadata", cx))
            .child(input(&self.meta))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .px(px(12.0))
                    .pt(px(8.0))
                    .child(div().flex_1())
                    .when(has_filter, |row| {
                        row.child(button("filters-clear", "Clear", cx).on_click(
                            cx.listener(|this, _, _, cx| this.emit(JobsFilter::default(), cx)),
                        ))
                    })
                    .child(
                        primary_button("filters-apply", "Apply", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.apply_inputs(cx))),
                    ),
            )
    }
}

/// A filter offered for the value under a right click in the jobs table.
#[derive(Clone, Debug, PartialEq)]
pub enum Suggestion {
    State(JobStateKind),
    Name(String),
    Runner(String),
    Parent(JobId),
}

impl Suggestion {
    /// The menu row offering it.
    pub fn label(&self) -> String {
        match self {
            Self::State(state) => format!("Only {} jobs", state.label().to_lowercase()),
            Self::Name(name) => format!("Only jobs named {name}"),
            Self::Runner(runner) => format!("Only jobs run by {runner}"),
            Self::Parent(id) => format!("Children of #{id}"),
        }
    }

    /// `filter` narrowed to it.
    pub fn apply(&self, mut filter: JobsFilter) -> JobsFilter {
        match self {
            Self::State(state) => filter.states = vec![*state],
            Self::Name(name) => filter.name = Some(name.clone()),
            Self::Runner(runner) => filter.runner = Some(runner.clone()),
            Self::Parent(id) => filter.parent = Some(*id),
        }
        filter
    }
}

/// The filters set in `filter`, each with `filter` less it: what the removable chips show.
pub fn active_filters(filter: &JobsFilter) -> Vec<(String, JobsFilter)> {
    let mut chips = Vec::new();
    for (ix, state) in filter.states.iter().enumerate() {
        let mut rest = filter.clone();
        rest.states.remove(ix);
        chips.push((format!("state: {}", state.label().to_lowercase()), rest));
    }
    if let Some(name) = &filter.name {
        chips.push((
            format!("name: {name}"),
            JobsFilter {
                name: None,
                ..filter.clone()
            },
        ));
    }
    if let Some(runner) = &filter.runner {
        chips.push((
            format!("ran by: {runner}"),
            JobsFilter {
                runner: None,
                ..filter.clone()
            },
        ));
    }
    if let Some(parent) = filter.parent {
        chips.push((
            format!("parent: #{parent}"),
            JobsFilter {
                parent: None,
                ..filter.clone()
            },
        ));
    }
    for (k, v) in &filter.meta {
        let mut rest = filter.clone();
        rest.meta.remove(k);
        chips.push((format!("{k}: {v}"), rest));
    }
    chips
}
