//! Server-side timestamping (D28). Runs before validation: clients' timestamps are never trusted.

use chrono::{DateTime, Utc};

use crate::actor::Actor;
use crate::job::{Job, JobState};
use crate::object::Object;
use crate::runner::Runner;
use crate::task::TaskState;

/// For the job state and each task state: if the kind and non-time fields are unchanged, keep the
/// old timestamps; otherwise every timestamp in the new state becomes `now`.
pub fn stamp_job_update(old: &Job, new: &mut Job, now: DateTime<Utc>) {
    stamp_job_state(&old.state, &mut new.state, now);
    for (o, n) in old.tasks.iter().zip(&mut new.tasks) {
        if o.id == n.id {
            stamp_task_state(&o.state, &mut n.state, now);
        }
    }
}

/// A runner's self-PUT sets `last_seen = now`; any other actor can't change it.
pub fn stamp_runner_update(
    old: &Object<Runner>,
    new: &mut Runner,
    actor: &Actor,
    now: DateTime<Utc>,
) {
    new.last_seen = if *actor == Actor::Runner(old.id) {
        now
    } else {
        old.spec.last_seen
    };
}

pub fn stamp_runner_create(new: &mut Runner, now: DateTime<Utc>) {
    new.last_seen = now;
}

fn stamp_job_state(old: &JobState, new: &mut JobState, now: DateTime<Utc>) {
    let epoch = DateTime::<Utc>::default();
    if job_times(old.clone(), epoch) == job_times(new.clone(), epoch) {
        *new = old.clone();
    } else {
        *new = job_times(new.clone(), now);
    }
}

fn stamp_task_state(old: &TaskState, new: &mut TaskState, now: DateTime<Utc>) {
    let epoch = DateTime::<Utc>::default();
    if task_times(old.clone(), epoch) == task_times(new.clone(), epoch) {
        *new = old.clone();
    } else {
        *new = task_times(new.clone(), now);
        set_task_started(new, old.started_at());
    }
}

/// A finished task keeps the `started_at` of the run it finished (server-side, like every timestamp).
fn set_task_started(s: &mut TaskState, started: Option<DateTime<Utc>>) {
    match s {
        TaskState::Succeeded { started_at, .. }
        | TaskState::Failed { started_at, .. }
        | TaskState::Cancelled { started_at, .. }
        | TaskState::Skipped { started_at, .. } => *started_at = started,
        TaskState::Pending | TaskState::Running { .. } => {}
    }
}

fn job_times(mut s: JobState, t: DateTime<Utc>) -> JobState {
    match &mut s {
        JobState::Blocked | JobState::Pending => {}
        JobState::Claimed { claimed_at: at, .. }
        | JobState::Running { started_at: at, .. }
        | JobState::Cancelling {
            requested_at: at, ..
        }
        | JobState::Succeeded { finished_at: at }
        | JobState::Failed {
            finished_at: at, ..
        }
        | JobState::Cancelled { finished_at: at }
        | JobState::Skipped { finished_at: at } => *at = t,
    }
    s
}

/// Sets every timestamp to `t` (clearing a finished state's `started_at`, which is server-owned).
fn task_times(mut s: TaskState, t: DateTime<Utc>) -> TaskState {
    set_task_started(&mut s, None);
    match &mut s {
        TaskState::Pending => {}
        TaskState::Running { started_at: at }
        | TaskState::Succeeded {
            finished_at: at, ..
        }
        | TaskState::Failed {
            finished_at: at, ..
        }
        | TaskState::Cancelled {
            finished_at: at, ..
        }
        | TaskState::Skipped {
            finished_at: at, ..
        } => *at = t,
    }
    s
}
