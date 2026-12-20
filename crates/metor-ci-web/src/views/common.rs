//! Small pieces every page uses: state pills, buttons, links, durations, timestamps and empty
//! or error states.

use std::rc::Rc;

use chrono::{DateTime, FixedOffset, TimeDelta, Utc};
use gpui::{App, Div, ElementId, Hsla, IntoElement, SharedString, Stateful, div, prelude::*, px};
use metor_ci_types::{Job, JobState};
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, Icon, StateTone, Switch, Theme, theme};

use crate::app::navigate;
use crate::platform;
use crate::route::Route;
use crate::settings::settings;
use crate::tone::Tone;

/// Secondary text: hints, counts, timestamps, headings and pills.
pub const SMALL: f32 = 11.0;
/// Body text: rows, table cells, buttons, fields and menus, matching Circular's `TEXT`.
pub const TEXT: f32 = 12.0;
/// Section headings and glyph accents.
pub const HEADING: f32 = 14.0;
/// Detail page and login titles.
pub const H2: f32 = 16.0;
/// Large display titles.
pub const TITLE: f32 = 20.0;

/// Task counts as a progress bar: finished states first, then running, then waiting (D178).
/// Allowed failures are hatched and count as done (D216); running tasks pulse when `pulse`
/// is set (D218).
pub fn progress_bar(c: &metor_ci_types::TaskCounts, pulse: bool) -> metor_gpui::ProgressBar {
    let mut bar = metor_gpui::ProgressBar::new(vec![
        (StateTone::Success, c.succeeded),
        (StateTone::Allowed, c.allowed),
        (StateTone::Failure, c.failed),
        (StateTone::Cancelled, c.cancelled),
        (StateTone::Skipped, c.skipped),
        (StateTone::Active, c.running),
        (StateTone::Queued, c.pending),
    ]);
    bar.pulse = pulse;
    bar
}

/// What a row says about its tasks beyond its status glyph (D219): the share that failed or
/// is running, or allowed failures, and nothing when the glyph says it all, as for one task.
pub fn task_summary(c: &metor_ci_types::TaskCounts) -> Option<String> {
    let total = c.total();
    let allowed = (c.allowed > 0).then(|| format!("{} failed (allowed)", c.allowed));
    if total <= 1 {
        return allowed;
    }
    let share = if c.failed > 0 {
        Some(format!("{} of {total} failed", c.failed))
    } else if c.running > 0 {
        Some(format!("{} of {total} running", c.running))
    } else if c.cancelled > 0 {
        Some(format!("{} of {total} cancelled", c.cancelled))
    } else {
        None
    };
    match (share, allowed) {
        (Some(s), Some(a)) => Some(format!("{s}, {a}")),
        (s, a) => s.or(a),
    }
}

/// A progress bar `width` wide with its `finished/total`, or nothing when there are no tasks.
pub fn progress(c: &metor_ci_types::TaskCounts, width: f32, cx: &App) -> Option<Div> {
    let bar = progress_bar(c, metor_gpui::motion::enabled(cx));
    if bar.total() == 0 {
        return None;
    }
    let theme = theme(cx);
    Some(
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(bar.render(width, &theme))
            .child(div().text_color(muted(cx)).child(bar.label())),
    )
}

/// A state pill: a dot in the state's color and its label.
pub fn pill(state: impl Tone, cx: &App) -> Div {
    tone_pill(state.tone(), state.label(), cx)
}

/// A state pill in `tone` labelled `label` (D209). It has no hover or click of its own, so
/// pills with the same label share an element id harmlessly.
pub fn tone_pill(tone: StateTone, label: impl Into<SharedString>, cx: &App) -> Div {
    let label = label.into();
    div().flex_none().child(
        metor_gpui::Pill::state(tone, label.clone())
            .render(ElementId::Name(format!("pill-{label}").into()), &theme(cx)),
    )
}

/// A small rounded-square indicator in `tone`'s color.
pub fn dot(tone: StateTone, cx: &App) -> Div {
    div()
        .size(px(8.0))
        .flex_none()
        .rounded(px(2.0))
        .bg(theme(cx).state_color(tone))
}

/// A text button.
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    button_frame(id, cx).child(label.into())
}

/// A [`button`] led by a glyph of the bundled Nerd Font, such as a provider's logo. The glyph
/// keeps that font even when the UI uses another, which may not have it.
pub fn glyph_button(
    id: impl Into<ElementId>,
    glyph: &'static str,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    button_frame(id, cx)
        .gap(px(8.0))
        .child(
            div()
                .font_family(metor_gpui::BUNDLED_FAMILY)
                .text_size(px(HEADING))
                .child(glyph),
        )
        .child(label.into())
}

/// A square [`button`] with only an icon. `tooltip` says what it does.
pub fn icon_only_button(
    id: impl Into<ElementId>,
    icon: Icon,
    tooltip: &'static str,
    cx: &App,
) -> Stateful<Div> {
    button_frame(id, cx)
        .w(px(CONTROL_HEIGHT - 4.0))
        .px(px(0.0))
        .child(icon.svg(12.0, theme(cx).text_secondary))
        .tooltip(move |_, cx| metor_gpui::TooltipText::build(tooltip.into(), cx))
}

/// A [`button`] that opens a menu: `label`, led by `icon` if there is one, then a chevron.
pub fn menu_button(
    id: impl Into<ElementId>,
    icon: Option<Icon>,
    label: impl IntoElement,
    cx: &App,
) -> Stateful<Div> {
    let theme = theme(cx);
    button_frame(id, cx)
        .gap(px(8.0))
        .children(icon.map(|i| i.svg(12.0, theme.text_secondary)))
        .child(label)
        .child(Icon::ChevronDown.svg(10.0, theme.text_tertiary))
}

fn button_frame(id: impl Into<ElementId>, cx: &App) -> Stateful<Div> {
    let hover = theme(cx).selection_bg;
    still_frame(id, cx)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
}

/// A button's frame without the pointer and hover, for a disabled button: gpui allows one hover
/// style per element, so this can't be layered over [`button_frame`].
fn still_frame(id: impl Into<ElementId>, cx: &App) -> Stateful<Div> {
    let theme = theme(cx);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(CONTROL_HEIGHT - 4.0))
        .px(px(10.0))
        .rounded(px(CONTROL_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
        .bg(theme.bg_elevated)
        .text_size(px(TEXT))
        .text_color(theme.text_primary)
}

/// Formats a run's arguments as name/value pairs: bare strings, comma-joined string lists, and
/// JSON for all other values.
pub fn arg_pairs(
    args: &serde_json::Map<String, serde_json::Value>,
) -> Vec<(SharedString, SharedString)> {
    use serde_json::Value;
    args.iter()
        .map(|(k, v)| {
            let value = match v {
                Value::String(s) => s.clone(),
                Value::Array(items) if items.iter().all(Value::is_string) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
                v => v.to_string(),
            };
            (k.clone().into(), value.into())
        })
        .collect()
}

/// A short, stable hash of a run's arguments: FNV-1a over their canonical JSON, six hex
/// digits, so runs with the same arguments show the same pill (D177).
pub fn args_hash(args: &serde_json::Map<String, serde_json::Value>) -> String {
    /// JSON text with every object's keys sorted, whatever map type serde_json was built with.
    fn canonical(v: &serde_json::Value, out: &mut String) {
        use serde_json::Value;
        match v {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    canonical(&map[k], out);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    canonical(item, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut text = String::new();
    canonical(&serde_json::Value::Object(args.clone()), &mut text);
    format!("{:06x}", fnv(text.as_bytes()) >> 40)
}

/// A run's arguments as one row pill, `args 3f9a1c`, listing them on hover; none when the run
/// took none (D177).
pub fn args_pill(args: &serde_json::Map<String, serde_json::Value>) -> Option<metor_gpui::Pill> {
    if args.is_empty() {
        return None;
    }
    let listing = arg_pairs(args)
        .into_iter()
        .map(|(k, v)| format!("{k} = {v}"))
        .collect::<Vec<_>>()
        .join("\n");
    Some(
        metor_gpui::Pill::new(args_hash(args))
            .key("args")
            .tooltip(listing),
    )
}

/// The List/Table switch of a list page, saved per page.
pub fn view_selector(page: &'static str, cx: &App) -> Stateful<Div> {
    let chosen = crate::settings::settings(cx).view(page);
    selector(
        (page, 0usize),
        &[
            ("List", crate::settings::ListView::List),
            ("Table", crate::settings::ListView::Table),
        ],
        chosen,
        move |view, cx| {
            crate::settings::Settings::update(cx, |s| {
                s.views.insert(page.to_string(), view);
            })
        },
        cx,
    )
}

pub fn selector<T: Copy + PartialEq + 'static>(
    id: impl Into<ElementId>,
    options: &'static [(&'static str, T)],
    chosen: T,
    pick: impl Fn(T, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let labels = options.iter().map(|&(label, _)| label.into()).collect();
    let chosen = options.iter().position(|&(_, value)| value == chosen);
    // Fitted, so short and long labels get the same padding (D212).
    // Sunk into the header, with the chosen option raised the way a selected sidebar item is.
    Switch::choice(labels, chosen, CONTROL_HEIGHT - 4.0, cx)
        .fit()
        .track(theme(cx).bg_secondary)
        .knob(theme(cx).bg_primary, theme(cx).text_primary)
        .on_pick(Rc::new(move |ix, _, cx| pick(options[ix].1, cx)))
        .apply(div().id(id), &theme(cx))
}

/// A button for the main action of a form, filled in the active tone.
pub fn primary_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let color = theme(cx).state_color(StateTone::Active);
    button(id, label, cx)
        .bg(Theme::dim(color, 0.25))
        .border_color(color)
}

/// A button for a destructive action, such as deleting a runner: failure-toned text and
/// border, so it never reads as the primary action (D211).
pub fn danger_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let color = theme(cx).state_color(StateTone::Failure);
    button(id, label, cx)
        .text_color(color)
        .border_color(Theme::dim(color, 0.6))
}

/// A button that does nothing, for an action not available now.
pub fn disabled_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    still_frame(id, cx)
        .text_color(theme(cx).text_tertiary)
        .child(label.into())
}

/// Text that opens `route` when clicked, in the link role: primary text, underlined on hover
/// (D207).
pub fn link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    route: Route,
    cx: &App,
) -> Stateful<Div> {
    let color = theme(cx).link();
    div()
        .id(id)
        .flex_none()
        .text_color(color)
        .cursor_pointer()
        .hover(|s| s.underline())
        .child(label.into())
        .on_click(move |_, _, cx| navigate(route.clone(), cx))
}

/// The header a page starts with (D211): `title`, with the drawer's menu button before it when
/// the sidebar is hidden (D214).
pub fn page_header(title: impl IntoElement, cx: &App) -> metor_gpui::PageHeader {
    metor_gpui::PageHeader::new(title).leading(crate::views::sidebar::menu_button(cx))
}

/// A dialog body's width: `width`, or less on a window too narrow for it, leaving room for the
/// dialog's padding and margin (D213).
pub fn dialog_width(width: f32, window: &gpui::Window) -> gpui::Pixels {
    px(width.min(f32::from(window.viewport_size().width) - 64.0))
}

/// The longest a line of prose runs, in pixels: about 70 characters.
pub const PROSE_WIDTH: f32 = 520.0;

/// A centered note for an empty or failed page section, as prose (D220): secondary text at a
/// readable line length. Backticked commands become code spans.
///
/// The text sits in a block that shrinks with the pane, so it wraps when the pane is narrower
/// than the line rather than overflowing into the sidebar.
pub fn message(text: impl Into<SharedString>, cx: &App) -> Div {
    let text = text.into();
    let body = if text.contains('`') {
        let id = format!("message-{:x}", fnv(text.as_bytes()));
        metor_gpui::Markdown::parse(&text)
            .render(id, cx)
            .into_any_element()
    } else {
        div().child(text).into_any_element()
    };
    div()
        .flex()
        .items_center()
        .justify_center()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .p(px(24.0))
        .text_size(px(TEXT))
        .text_color(theme(cx).text_secondary)
        .child(
            div()
                .w_full()
                .max_w(px(PROSE_WIDTH))
                .min_w_0()
                .text_center()
                .child(body),
        )
}

/// FNV-1a over `bytes`, for stable ids and short hashes.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// An error note, tinted as a failure.
pub fn error_message(text: impl Into<SharedString>, cx: &App) -> Div {
    message(text, cx).text_color(theme(cx).state_color(StateTone::Failure))
}

/// Corner radius of cards, the same as a dialog's.
pub const CARD_RADIUS: f32 = 6.0;

/// A bordered card on the secondary background.
pub fn card(cx: &App) -> Div {
    let theme = theme(cx);
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .rounded(px(CARD_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
        .bg(theme.bg_primary)
}

/// A small uppercase heading over a block of content.
pub fn heading(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(SMALL))
        .text_color(theme(cx).text_tertiary)
        .child(text.into())
}

/// The width of a detail card's label column: room for "Runners go stale after" on one
/// line.
const FIELD_LABEL_WIDTH: f32 = 176.0;

/// A label and value on one line, for detail cards. On a narrow window the value wraps under
/// the label.
pub fn field(label: impl Into<SharedString>, value: impl IntoElement, cx: &App) -> Div {
    let theme = theme(cx);
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(px(8.0))
        .min_h(px(22.0))
        .child(
            div()
                .w(px(FIELD_LABEL_WIDTH))
                .flex_none()
                .text_color(theme.text_tertiary)
                .child(label.into()),
        )
        .child(div().min_w_0().text_color(theme.text_primary).child(value))
}

/// The color of secondary text, for cells that dim.
pub fn muted(cx: &App) -> Hsla {
    theme(cx).text_tertiary
}

/// A duration as its two largest units: `12s`, `4m 03s`, `1h 02m`, `3d 4h`.
pub fn format_duration(duration: TimeDelta) -> String {
    let secs = duration.num_seconds().max(0);
    let (d, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// How a timestamp is shown.
#[derive(Clone, Copy, Debug)]
pub struct TimeStyle {
    pub relative: bool,
    /// The zone absolute times are shown in.
    pub offset: Option<FixedOffset>,
}

impl TimeStyle {
    /// The style the settings ask for.
    pub fn from_settings(cx: &App) -> Self {
        let settings = settings(cx);
        Self {
            relative: settings.relative_times,
            offset: (!settings.utc).then(platform::local_offset),
        }
    }

    /// `at` as "3m ago", "in 2h", or as a date and time, against `now`.
    pub fn format(self, at: DateTime<Utc>, now: DateTime<Utc>) -> String {
        if self.relative {
            let ago = now - at;
            if ago <= TimeDelta::seconds(-5) {
                format!(
                    "in {}",
                    format_duration(-ago).split(' ').next().unwrap_or("")
                )
            } else if ago < TimeDelta::seconds(5) {
                "just now".to_string()
            } else {
                format!(
                    "{} ago",
                    format_duration(ago).split(' ').next().unwrap_or("")
                )
            }
        } else {
            self.absolute(at)
        }
    }

    /// `at` as a date and time, whatever the relative setting.
    pub fn absolute(self, at: DateTime<Utc>) -> String {
        match self.offset {
            Some(offset) => at
                .with_timezone(&offset)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
            None => at.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        }
    }
}

/// How long `job` has run: until it finished, or until `now` while it runs.
pub fn job_duration(job: &Job, now: DateTime<Utc>) -> Option<TimeDelta> {
    let started = job.state.started_at()?;
    let end = match &job.state {
        JobState::Running { .. } | JobState::Cancelling { .. } | JobState::Waiting { .. } => now,
        state => state.finished_at()?,
    };
    Some(end - started)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_show_two_units() {
        assert_eq!(format_duration(TimeDelta::seconds(0)), "0s");
        assert_eq!(format_duration(TimeDelta::seconds(59)), "59s");
        assert_eq!(format_duration(TimeDelta::seconds(243)), "4m 03s");
        assert_eq!(format_duration(TimeDelta::seconds(3720)), "1h 02m");
        assert_eq!(
            format_duration(TimeDelta::seconds(3 * 86_400 + 4 * 3600)),
            "3d 4h"
        );
        assert_eq!(format_duration(TimeDelta::seconds(-5)), "0s");
    }

    #[test]
    fn times_are_relative_or_absolute() {
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let relative = TimeStyle {
            relative: true,
            offset: None,
        };
        assert_eq!(
            relative.format(now - TimeDelta::seconds(2), now),
            "just now"
        );
        assert_eq!(
            relative.format(now - TimeDelta::seconds(300), now),
            "5m ago"
        );
        assert_eq!(relative.format(now - TimeDelta::hours(26), now), "1d ago");
        assert_eq!(
            relative.format(now + TimeDelta::seconds(2), now),
            "just now"
        );
        assert_eq!(relative.format(now + TimeDelta::seconds(300), now), "in 5m");
        assert_eq!(relative.format(now + TimeDelta::hours(26), now), "in 1d");
        let utc = TimeStyle {
            relative: false,
            offset: None,
        };
        assert_eq!(utc.format(now, now), "2027-01-15 08:00:00 UTC");
        let plus_two = TimeStyle {
            relative: false,
            offset: FixedOffset::east_opt(7200),
        };
        assert_eq!(plus_two.format(now, now), "2027-01-15 10:00:00");
    }
}

#[cfg(test)]
mod args_tests {
    use super::args_hash;
    use serde_json::json;

    #[test]
    fn the_args_hash_ignores_key_order_and_sees_values() {
        let a = json!({"ref": "main", "shards": 2, "opts": {"x": 1, "y": [1, 2]}});
        let b = json!({"opts": {"y": [1, 2], "x": 1}, "shards": 2, "ref": "main"});
        let c = json!({"ref": "main", "shards": 3, "opts": {"x": 1, "y": [1, 2]}});
        let h = |v: serde_json::Value| args_hash(v.as_object().unwrap());
        assert_eq!(h(a.clone()), h(b));
        assert_ne!(h(a.clone()), h(c));
        assert_eq!(h(a).len(), 6);
    }
}
