//! How job and task states look: their [`StateTone`] and label.
//!
//! Colors come from the theme's state tokens, so every palette shows states the same way.

use metor_ci_types::{Job, JobStateKind, Task, TaskStateKind};
use metor_gpui::StateTone;

/// A state the UI draws as a pill: a tone and a label.
pub trait Tone: Copy {
    fn tone(self) -> StateTone;

    /// The lowercase wire name, in words.
    fn label(self) -> &'static str;
}

impl Tone for JobStateKind {
    fn tone(self) -> StateTone {
        match self {
            Self::Blocked => StateTone::Idle,
            Self::Pending | Self::AwaitingInput => StateTone::Queued,
            // A waiting parent's work is still running, in its children.
            Self::Claimed | Self::Running | Self::Waiting => StateTone::Active,
            // A cancel in progress already reads as cancelled; the label tells them apart.
            Self::Cancelling | Self::Cancelled => StateTone::Cancelled,
            Self::Succeeded => StateTone::Success,
            Self::Failed => StateTone::Failure,
            Self::Skipped => StateTone::Skipped,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::AwaitingInput => "awaiting input",
            other => other.as_str(),
        }
    }
}

impl Tone for TaskStateKind {
    fn tone(self) -> StateTone {
        match self {
            Self::Pending => StateTone::Queued,
            Self::Running => StateTone::Active,
            Self::Succeeded => StateTone::Success,
            Self::Failed => StateTone::Failure,
            Self::Cancelled => StateTone::Cancelled,
            Self::Skipped => StateTone::Skipped,
        }
    }

    fn label(self) -> &'static str {
        self.as_str()
    }
}

/// A task's tone, muted when it failed or was cancelled but was allowed to (D216).
pub fn task_tone(task: &Task) -> StateTone {
    match task.state.kind() {
        TaskStateKind::Failed | TaskStateKind::Cancelled if task.allow_failure => {
            StateTone::Allowed
        }
        kind => kind.tone(),
    }
}

/// A job's tone, muted when it failed but was allowed to (D216), and dimmed while it is an
/// optional gate nobody has to answer.
pub fn job_tone(job: &Job) -> StateTone {
    match job.state.kind() {
        JobStateKind::Failed if job.allow_failure => StateTone::Allowed,
        JobStateKind::AwaitingInput if job.is_optional_gate() => StateTone::Idle,
        kind => kind.tone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_job_states_have_terminal_tones() {
        for &kind in JobStateKind::ALL {
            let finished = matches!(
                kind.tone(),
                StateTone::Success | StateTone::Failure | StateTone::Skipped
            ) || kind == JobStateKind::Cancelled;
            assert_eq!(finished, kind.is_terminal(), "{kind}");
        }
    }

    #[test]
    fn task_and_job_outcomes_agree() {
        let pairs = [
            (JobStateKind::Running, TaskStateKind::Running),
            (JobStateKind::Succeeded, TaskStateKind::Succeeded),
            (JobStateKind::Failed, TaskStateKind::Failed),
            (JobStateKind::Cancelled, TaskStateKind::Cancelled),
            (JobStateKind::Skipped, TaskStateKind::Skipped),
            (JobStateKind::Pending, TaskStateKind::Pending),
        ];
        for (job, task) in pairs {
            assert_eq!(job.tone(), task.tone(), "{job}");
            assert_eq!(job.label(), task.label());
        }
    }
}
