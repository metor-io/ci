//! The palette, state icons and small formatting helpers.

use chrono::{DateTime, TimeDelta, Utc};
use metor_ci_types::{
    JobFailure, JobState, JobStateKind, Task, TaskFailure, TaskState, TaskStateKind,
};
use owo_colors::{AnsiColors, OwoColorize, Style};

/// Charm pink: headers, ids and prompts.
pub const ACCENT: Style = Style::new().truecolor(255, 95, 175);
pub const MUTED: Style = Style::new().truecolor(108, 108, 108);
pub const DIM: Style = Style::new().dimmed();
pub const OK: Style = Style::new().green();
pub const ERR: Style = Style::new().red().bold();
pub const WARN: Style = Style::new().yellow();

const TASK_COLORS: [AnsiColors; 6] = [
    AnsiColors::Cyan,
    AnsiColors::Magenta,
    AnsiColors::Yellow,
    AnsiColors::Green,
    AnsiColors::Blue,
    AnsiColors::BrightRed,
];

/// Styles `text` only when `enabled`, so uncolored output carries no escapes.
pub fn paint(enabled: bool, style: Style, text: impl std::fmt::Display) -> String {
    if enabled {
        text.style(style).to_string()
    } else {
        text.to_string()
    }
}

/// A stable color for a task key.
pub fn task_color(key: &str) -> Style {
    let h = key
        .bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
    Style::new().color(TASK_COLORS[h as usize % TASK_COLORS.len()])
}

/// The glyph and style for a job state.
pub fn job_icon(k: JobStateKind) -> (&'static str, Style) {
    use JobStateKind as K;
    match k {
        K::Blocked => ("◌", DIM),
        K::Pending => ("○", WARN),
        K::AwaitingInput => ("◇", WARN),
        K::Claimed => ("◔", Style::new().cyan()),
        K::Running => ("●", Style::new().blue().bold()),
        K::Cancelling => ("⊘", Style::new().magenta()),
        K::Waiting => ("◑", Style::new().blue()),
        K::Succeeded => ("✓", OK),
        K::Failed => ("✗", ERR),
        K::Cancelled => ("⊘", DIM),
        K::Skipped => ("↷", DIM),
    }
}

/// The glyph and style for a task state; tasks reuse the job palette.
pub fn task_icon(k: TaskStateKind) -> (&'static str, Style) {
    use TaskStateKind as K;
    match k {
        K::Pending => job_icon(JobStateKind::Pending),
        K::Running => job_icon(JobStateKind::Running),
        K::Succeeded => job_icon(JobStateKind::Succeeded),
        K::Failed => job_icon(JobStateKind::Failed),
        K::Cancelled => job_icon(JobStateKind::Cancelled),
        K::Skipped => job_icon(JobStateKind::Skipped),
    }
}

/// `● running`, or `✗ failed (allowed)` in yellow for allowed failures.
pub fn job_state(color: bool, state: &JobState, allow_failure: bool) -> String {
    let k = state.kind();
    let (icon, style) = job_icon(k);
    match state {
        JobState::Failed { reason, .. } if allow_failure => paint(
            color,
            WARN,
            format!("{icon} failed (allowed, {})", job_reason(reason)),
        ),
        JobState::Failed { reason, .. } => paint(
            color,
            style,
            format!("{icon} failed ({})", job_reason(reason)),
        ),
        JobState::AwaitingInput { .. } => paint(color, style, format!("{icon} awaiting input")),
        JobState::Waiting { .. } => paint(color, style, format!("{icon} waiting for child jobs")),
        _ => paint(color, style, format!("{icon} {k}")),
    }
}

/// `● running`, or `✗ failed (exit 1)`; allowed failures are yellow.
pub fn task_state(color: bool, task: &Task) -> String {
    let k = task.state.kind();
    let (icon, style) = task_icon(k);
    match &task.state {
        TaskState::Failed { reason, .. } => {
            let style = if task.allow_failure { WARN } else { style };
            let allowed = if task.allow_failure { "allowed, " } else { "" };
            paint(
                color,
                style,
                format!("{icon} failed ({allowed}{})", task_reason(reason)),
            )
        }
        _ => paint(color, style, format!("{icon} {k}")),
    }
}

/// A short label for why a job failed.
pub fn job_reason(r: &JobFailure) -> &'static str {
    match r {
        JobFailure::TaskFailed => "task failed",
        JobFailure::RunnerLost => "runner lost",
        JobFailure::RunnerError => "runner error",
        JobFailure::ChildFailed => "a child job failed",
    }
}

/// A short label for why a task failed.
pub fn task_reason(r: &TaskFailure) -> String {
    match r {
        TaskFailure::ExitCode { code } => format!("exit {code}"),
        TaskFailure::Signal { signal } => format!("signal {signal}"),
        TaskFailure::Timeout => "timeout".into(),
        TaskFailure::RunnerLost => "runner lost".into(),
        TaskFailure::RunnerError { code, message } => format!("runner error: {code} {message}"),
    }
}

/// `1m 52s`, `3h 4m`, `12s`.
pub fn duration(d: TimeDelta) -> String {
    let s = d.num_seconds().max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {}s", s / 60, s % 60),
        3600..86400 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d {}h", s / 86400, s % 86400 / 3600),
    }
}

/// A coarse age: `12s`, `3m`, `1h`, `2d`.
pub fn age(now: DateTime<Utc>, t: DateTime<Utc>) -> String {
    let s = (now - t).num_seconds().max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

/// RFC 3339 UTC with second precision, as used in raw output.
pub fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// When the job started running (or was claimed) and finished, if known.
pub fn job_times(s: &JobState) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    match s {
        JobState::Claimed { claimed_at: t, .. } | JobState::Running { started_at: t, .. } => {
            (Some(*t), None)
        }
        _ => (s.started_at(), s.finished_at()),
    }
}

/// A byte count in binary units: `812 B`, `1.5 KiB`, `22.0 MiB`.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}
