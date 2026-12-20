//! Server-side timestamping.
//!
//! Clients may send any timestamps they like; the server overwrites them with its own clock
//! before validation, so validators and the stored object only ever see server time.

use chrono::{DateTime, Utc};

use crate::actor::Actor;
use crate::job::{Job, JobState};
use crate::object::Object;
use crate::runner::Runner;
use crate::task::TaskState;

/// Stamps the job state and each task state of a job PUT.
///
/// A state whose kind and non-time fields are unchanged keeps the old timestamps; any other
/// state gets `now` in every timestamp. Tasks are matched by position, as validation requires.
///
/// A PUT that leaves out `created_by`, `spec_run` or `gate` keeps the stored value, so minimal
/// bodies stay valid; any other value is caught as an immutable-field change. `subtree` is the
/// server's own, so whatever the PUT says is replaced by the stored value.
pub fn stamp_job_update(old: &Job, new: &mut Job, now: DateTime<Utc>) {
    new.subtree = old.subtree;
    if new.created_by.is_none() {
        new.created_by.clone_from(&old.created_by);
    }
    if new.gate.is_none() {
        new.gate.clone_from(&old.gate);
    }
    if new.spec_run.is_none() {
        new.spec_run.clone_from(&old.spec_run);
    }
    stamp_job_state(&old.state, &mut new.state, now);
    for (o, n) in old.tasks.iter().zip(&mut new.tasks) {
        if o.id == n.id {
            stamp_task_state(&o.state, &mut n.state, now);
        }
    }
}

/// A runner's own PUT sets `last_seen` to `now`; nobody else can change it.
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

/// A new runner has been seen just now.
pub fn stamp_runner_create(new: &mut Runner, now: DateTime<Utc>) {
    new.last_seen = now;
}

fn stamp_job_state(old: &JobState, new: &mut JobState, now: DateTime<Utc>) {
    let epoch = DateTime::<Utc>::default();
    if with_job_times(old.clone(), epoch) == with_job_times(new.clone(), epoch) {
        *new = old.clone();
    } else {
        *new = with_job_times(new.clone(), now);
        // A finished job keeps the runner and start of the run it finished.
        new.inherit_run(old);
    }
}

fn stamp_task_state(old: &TaskState, new: &mut TaskState, now: DateTime<Utc>) {
    let epoch = DateTime::<Utc>::default();
    if with_task_times(old.clone(), epoch) == with_task_times(new.clone(), epoch) {
        *new = old.clone();
    } else {
        *new = with_task_times(new.clone(), now);
        // A finished task keeps the `started_at` of the run it finished.
        set_task_started(new, old.started_at());
    }
}

fn set_task_started(s: &mut TaskState, started: Option<DateTime<Utc>>) {
    match s {
        TaskState::Succeeded { started_at, .. }
        | TaskState::Failed { started_at, .. }
        | TaskState::Cancelled { started_at, .. }
        | TaskState::Skipped { started_at, .. } => *started_at = started,
        TaskState::Pending | TaskState::Running { .. } => {}
    }
}

/// `s` with every timestamp set to `t` and its server-owned run history cleared.
fn with_job_times(s: JobState, t: DateTime<Utc>) -> JobState {
    let mut s = s.without_run();
    match &mut s {
        JobState::Blocked | JobState::Pending => {}
        JobState::AwaitingInput { since: at }
        | JobState::Claimed { claimed_at: at, .. }
        | JobState::Running { started_at: at, .. }
        | JobState::Cancelling {
            requested_at: at, ..
        }
        | JobState::Waiting {
            tasks_finished_at: at,
            ..
        }
        | JobState::Succeeded {
            finished_at: at, ..
        }
        | JobState::Failed {
            finished_at: at, ..
        }
        | JobState::Cancelled {
            finished_at: at, ..
        }
        | JobState::Skipped {
            finished_at: at, ..
        } => *at = t,
    }
    s
}

/// `s` with every timestamp set to `t` and a finished state's server-owned `started_at` cleared.
fn with_task_times(mut s: TaskState, t: DateTime<Utc>) -> TaskState {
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
