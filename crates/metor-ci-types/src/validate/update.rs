use serde_json::Value;

use super::{ValidationError, Violation};
use crate::actor::Actor;
use crate::codes::Code;
use crate::ids::RunnerId;
use crate::job::{Job, JobFailure, JobState};
use crate::object::Object;
use crate::queue::Queue;
use crate::runner::Runner;
use crate::task::{TaskFailure, TaskState};

/// What a valid job PUT amounts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobUpdate {
    /// Write the new object, bump the version and emit an event.
    Change,
    /// Nothing changed after stamping: return the current object and write nothing (D58).
    NoOp,
}

/// What a valid runner PUT amounts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnerUpdate {
    /// Only `last_seen` changed: update the row, but no version bump and no event (D35).
    Touch,
    /// Write the new object, bump the version and emit an event.
    Change,
    /// Nothing changed: write nothing (D58).
    NoOp,
}

/// What a valid queue PUT amounts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueUpdate {
    /// Write the new object; the server then pops into any freed slots.
    Change,
    /// Nothing changed: write nothing (D58).
    NoOp,
}

/// Validates a queue PUT (D86).
///
/// Nobody adds entries or edits them through PUT, and `active` belongs to the server. Users may
/// remove entries, and job tokens only entries whose `parent` is their job. Admins may also
/// reorder entries and change `concurrency` and `paused`. The name is fixed.
pub fn validate_queue_update(
    old: &Object<Queue>,
    new_name: &str,
    new: &Queue,
    actor: &Actor,
) -> Result<QueueUpdate, ValidationError> {
    match actor {
        Actor::Admin | Actor::User | Actor::Job(_) | Actor::Server => {}
        Actor::Runner(_) | Actor::Webhook(_) => {
            return Err(Violation::new(
                "",
                Code::RoleNotAllowed,
                "only admins, users and job tokens update queues",
            )
            .into());
        }
    }
    if old.name != new_name {
        return Err(
            Violation::new("/name", Code::ImmutableField, "queue names cannot change").into(),
        );
    }
    if old.spec == *new {
        return Ok(QueueUpdate::NoOp);
    }
    if *actor == Actor::Server {
        return Ok(QueueUpdate::Change);
    }
    let mut v = Vec::new();
    if old.spec.active != new.active {
        v.push(Violation::new(
            "/active",
            Code::ServerOwnedField,
            "active is maintained by the server",
        ));
    }
    v.extend(entry_violations(&old.spec, new, actor));
    let config_changed = old.spec.concurrency != new.concurrency || old.spec.paused != new.paused;
    if *actor == Actor::Admin {
        v.extend(super::create::concurrency_violation(new.concurrency));
    } else if config_changed {
        v.push(Violation::new(
            "",
            Code::QueueEditNotAllowed,
            "only admins may change concurrency or paused",
        ));
    }
    ValidationError::check(v).map(|()| QueueUpdate::Change)
}

/// Entries may only be kept unchanged or removed; non-admins also keep their order, and job
/// tokens remove only their own job's children.
fn entry_violations(old: &Queue, new: &Queue, actor: &Actor) -> Vec<Violation> {
    let mut v = Vec::new();
    let mut kept = Vec::with_capacity(new.entries.len());
    for (i, e) in new.entries.iter().enumerate() {
        match old.entries.iter().position(|o| o.id == e.id) {
            Some(at) if old.entries[at] == *e && !kept.contains(&at) => kept.push(at),
            Some(at) if kept.contains(&at) => v.push(Violation::new(
                format!("/entries/{i}"),
                Code::QueueEditNotAllowed,
                format!("entry {} is listed twice", e.id),
            )),
            Some(_) => v.push(Violation::new(
                format!("/entries/{i}"),
                Code::QueueEditNotAllowed,
                format!("entry {} cannot be edited, only removed", e.id),
            )),
            None => v.push(Violation::new(
                format!("/entries/{i}"),
                Code::QueueEditNotAllowed,
                format!(
                    "no entry {}; enqueue by creating a job with `queue` set",
                    e.id
                ),
            )),
        }
    }
    if *actor != Actor::Admin && !kept.is_sorted() {
        v.push(Violation::new(
            "/entries",
            Code::QueueEditNotAllowed,
            "only admins may reorder entries",
        ));
    }
    if let Actor::Job(n) = actor {
        for (i, e) in old.entries.iter().enumerate() {
            if !kept.contains(&i) && e.job.parent != Some(*n) {
                v.push(Violation::new(
                    format!("/entries/{i}"),
                    Code::OutOfScope,
                    format!("job tokens may only remove entries whose parent is job {n}"),
                ));
            }
        }
    }
    v
}

/// Validates a job PUT: authorization, immutability, then the job and task transition tables.
/// `new` must already be stamped with [`stamp_job_update`](crate::stamp::stamp_job_update).
pub fn validate_job_update(
    old: &Object<Job>,
    new_name: &str,
    new: &Job,
    actor: &Actor,
) -> Result<JobUpdate, ValidationError> {
    if let Some(v) = authorize(old, actor) {
        return Err(v.into());
    }
    let mut v = immutable_violations(old, new_name, new);
    if v.is_empty() {
        if old.name == new_name && old.spec == *new {
            return Ok(JobUpdate::NoOp);
        }
        if old.spec.state != new.state {
            v.extend(job_transition(old, &new.state, actor));
        }
        v.extend(task_transitions(&old.spec, new, actor));
    }
    ValidationError::check(v).map(|()| JobUpdate::Change)
}

/// Validates a runner PUT: only the runner itself (or the server) may change it, and only its
/// metadata and `last_seen`. `new` must already be stamped with
/// [`stamp_runner_update`](crate::stamp::stamp_runner_update).
pub fn validate_runner_update(
    old: &Object<Runner>,
    new_name: &str,
    new: &Runner,
    actor: &Actor,
) -> Result<RunnerUpdate, ValidationError> {
    match actor {
        Actor::Runner(r) if *r == old.id => {}
        Actor::Server => {}
        Actor::Runner(_) => {
            return Err(
                Violation::new("", Code::NotOwner, "runners may only update themselves").into(),
            );
        }
        _ => {
            return Err(Violation::new(
                "",
                Code::RoleNotAllowed,
                "only the runner itself may update a runner",
            )
            .into());
        }
    }
    if old.name != new_name {
        return Err(
            Violation::new("/name", Code::ImmutableField, "runner names cannot change").into(),
        );
    }
    Ok(if old.spec == *new {
        RunnerUpdate::NoOp
    } else if old.spec.metadata == new.metadata {
        RunnerUpdate::Touch
    } else {
        RunnerUpdate::Change
    })
}

/// Whether the actor may PUT this job at all. Runs before anything else, so a forbidden actor
/// gets 403 even for an unchanged body.
fn authorize(old: &Object<Job>, actor: &Actor) -> Option<Violation> {
    match actor {
        Actor::Admin | Actor::User | Actor::Server => None,
        Actor::Webhook(_) => Some(Violation::new(
            "",
            Code::RoleNotAllowed,
            "webhooks only create jobs",
        )),
        Actor::Job(n) if old.id == *n || old.spec.parent == Some(*n) => None,
        Actor::Job(n) => Some(Violation::new(
            "",
            Code::OutOfScope,
            format!("job tokens act only on job {n} and its children"),
        )),
        Actor::Runner(r) => {
            let owns = old.spec.state.owner() == Some(*r);
            let claiming = matches!(old.spec.state, JobState::Pending);
            (!owns && !claiming).then(|| {
                Violation::new(
                    "",
                    Code::NotOwner,
                    format!("job {} is not owned by runner {r}", old.id),
                )
            })
        }
    }
}

/// Everything except the job state and task states is immutable after creation.
fn immutable_violations(old: &Object<Job>, new_name: &str, new: &Job) -> Vec<Violation> {
    let mut v = Vec::new();
    if old.name != new_name {
        v.push(Violation::new(
            "/name",
            Code::ImmutableField,
            "job names cannot change",
        ));
    }
    let (a, b) = (strip_mutable(&old.spec), strip_mutable(new));
    if a == b {
        return v;
    }
    let (Value::Object(a), Value::Object(b)) = (a, b) else {
        return v;
    };
    for (key, av) in &a {
        if b.get(key) == Some(av) {
            continue;
        }
        match (key.as_str(), av, b.get(key)) {
            ("metadata", ..) => v.push(Violation::new(
                "/metadata",
                Code::ImmutableField,
                "metadata changes by merge: PATCH /jobs/{id}/metadata (D155)",
            )),
            ("tasks", Value::Array(at), Some(Value::Array(bt))) if at.len() == bt.len() => {
                for (i, (x, y)) in at.iter().zip(bt).enumerate() {
                    if x != y {
                        v.push(Violation::new(
                            format!("/tasks/{i}"),
                            Code::ImmutableField,
                            "only a task's state may change",
                        ));
                    }
                }
            }
            _ => v.push(Violation::new(
                format!("/{key}"),
                Code::ImmutableField,
                format!("{key} cannot change after creation"),
            )),
        }
    }
    v
}

fn strip_mutable(job: &Job) -> Value {
    let mut j = job.clone();
    j.state = JobState::Pending;
    for t in &mut j.tasks {
        t.state = TaskState::Pending;
    }
    serde_json::to_value(j).unwrap_or(Value::Null)
}

/// Transitions only the server performs (as side effects), never a client.
fn server_row(o: &JobState, n: &JobState) -> bool {
    use JobState as S;
    matches!(
        (o, n),
        (S::Blocked, S::Pending | S::Skipped { .. })
            | (
                S::Running { .. } | S::Cancelling { .. },
                S::Succeeded { .. }
                    | S::Failed {
                        reason: JobFailure::TaskFailed | JobFailure::RunnerError,
                        ..
                    }
                    | S::Cancelled { .. }
            )
            | (
                S::Claimed { .. } | S::Running { .. } | S::Cancelling { .. },
                S::Failed {
                    reason: JobFailure::RunnerLost,
                    ..
                }
            )
            // Tasks done, children not (D116), and settling once they are (D117).
            | (
                S::Claimed { .. } | S::Running { .. } | S::Cancelling { .. },
                S::Waiting { .. }
            )
            | (S::Waiting { .. }, S::Succeeded { .. } | S::Failed { .. })
    )
}

fn job_transition(old: &Object<Job>, n: &JobState, actor: &Actor) -> Option<Violation> {
    use JobState as S;
    let o = &old.spec.state;
    let at = |code, msg: String| Some(Violation::new("/state", code, msg));
    let illegal = || {
        at(
            Code::IllegalTransition,
            format!("job cannot go from {} to {}", o.kind(), n.kind()),
        )
    };
    if o.kind() == n.kind() {
        return at(
            Code::ImmutableField,
            format!("{} fields cannot change", o.kind()),
        );
    }
    let server_only = || {
        at(
            Code::ServerOnlyTransition,
            format!("{} is derived by the server", n.kind()),
        )
    };
    match actor {
        Actor::Server => (!server_row(o, n)).then(illegal).flatten(),
        Actor::Webhook(_) => at(Code::RoleNotAllowed, "webhooks only create jobs".into()),
        Actor::Runner(r) => match (o, n) {
            (S::Pending, S::Claimed { runner_id, .. } | S::Running { runner_id, .. }) => (runner_id
                != r)
                .then(|| {
                    at(
                        Code::NotOwner,
                        format!("runner {r} cannot claim for runner {runner_id}"),
                    )
                })
                .flatten(),
            (S::Claimed { runner_id: a, .. }, S::Running { runner_id: b, .. }) => {
                owner_check(*a, *r).or_else(|| {
                    (a != b)
                        .then(|| at(Code::ImmutableField, "runner_id cannot change".into()))
                        .flatten()
                })
            }
            (
                S::Claimed { runner_id: a, .. }
                | S::Running { runner_id: a, .. }
                | S::Cancelling { runner_id: a, .. },
                S::Failed {
                    reason: JobFailure::RunnerLost,
                    ..
                },
            ) => owner_check(*a, *r),
            _ if user_row(o, n) => at(Code::RoleNotAllowed, "runners cannot cancel jobs".into()),
            _ if server_row(o, n) => server_only(),
            _ => illegal(),
        },
        Actor::Admin | Actor::User | Actor::Job(_) => match (o, n) {
            (S::Blocked | S::Pending | S::Waiting { .. }, S::Cancelled { .. }) => None,
            (
                S::Claimed { runner_id: a, .. } | S::Running { runner_id: a, .. },
                S::Cancelling { runner_id: b, .. },
            ) => (a != b)
                .then(|| {
                    at(
                        Code::OwnerMismatch,
                        format!("job is owned by runner {a}, not {b}"),
                    )
                })
                .flatten(),
            (S::Blocked | S::Pending | S::Waiting { .. }, S::Cancelling { .. })
            | (S::Claimed { .. } | S::Running { .. }, S::Cancelled { .. }) => at(
                Code::WrongCancelForm,
                format!("a {} job is cancelled with {}", o.kind(), cancel_form(o)),
            ),
            (S::Pending, S::Claimed { .. } | S::Running { .. }) => {
                at(Code::RoleNotAllowed, "only runners claim jobs".into())
            }
            _ if server_row(o, n) => server_only(),
            _ => illegal(),
        },
    }
}

fn user_row(o: &JobState, n: &JobState) -> bool {
    use JobState as S;
    matches!(
        (o, n),
        (
            S::Blocked | S::Pending | S::Waiting { .. },
            S::Cancelled { .. }
        ) | (S::Claimed { .. } | S::Running { .. }, S::Cancelling { .. })
    )
}

fn cancel_form(o: &JobState) -> &'static str {
    match o {
        JobState::Blocked | JobState::Pending | JobState::Waiting { .. } => "state=cancelled",
        _ => "state=cancelling with the current runner_id",
    }
}

fn owner_check(owner: RunnerId, r: RunnerId) -> Option<Violation> {
    (owner != r).then(|| {
        Violation::new(
            "/state",
            Code::NotOwner,
            format!("job is owned by runner {owner}"),
        )
    })
}

fn task_transitions(old: &Job, new: &Job, actor: &Actor) -> Vec<Violation> {
    let abandon = matches!(actor, Actor::Runner(_))
        && matches!(
            new.state,
            JobState::Failed {
                reason: JobFailure::RunnerLost,
                ..
            }
        )
        && !old.state.is_terminal();
    let mut v = Vec::new();
    for (i, (ot, nt)) in old.tasks.iter().zip(&new.tasks).enumerate() {
        if ot.state == nt.state {
            continue;
        }
        let path = format!("/tasks/{i}/state");
        let fail = |code, msg: String| Some(Violation::new(path.clone(), code, msg));
        let problem = match actor {
            Actor::Server => (!server_task_row(&ot.state, &nt.state))
                .then(|| fail(Code::IllegalTransition, task_msg(&ot.state, &nt.state)))
                .flatten(),
            Actor::Runner(_) if abandon => fail(
                Code::IllegalTransition,
                "an abandon PUT may not change tasks".into(),
            ),
            Actor::Runner(r) => runner_task_transition(new, i, *r, &ot.state, &nt.state)
                .map(|(c, m)| Violation::new(path.clone(), c, m)),
            _ => fail(
                Code::RoleNotAllowed,
                "only the owning runner changes task states".into(),
            ),
        };
        v.extend(problem);
    }
    v
}

fn task_msg(o: &TaskState, n: &TaskState) -> String {
    format!("task cannot go from {} to {}", o.kind(), n.kind())
}

fn server_task_row(o: &TaskState, n: &TaskState) -> bool {
    use TaskState as T;
    matches!(
        (o, n),
        (T::Pending, T::Skipped { .. } | T::Cancelled { .. })
            | (
                T::Pending | T::Running { .. },
                T::Failed {
                    reason: TaskFailure::RunnerLost,
                    ..
                }
            )
    )
}

fn runner_task_transition(
    new: &Job,
    i: usize,
    r: RunnerId,
    o: &TaskState,
    n: &TaskState,
) -> Option<(Code, String)> {
    use TaskState as T;
    let (running, cancelling) = match new.state {
        JobState::Running { runner_id, .. } if runner_id == r => (true, false),
        JobState::Cancelling { runner_id, .. } if runner_id == r => (false, true),
        _ if new.state.owner().is_some_and(|o| o != r) => {
            return Some((Code::NotOwner, "job is owned by another runner".into()));
        }
        _ => {
            return Some((
                Code::IllegalTransition,
                format!(
                    "tasks change only while the job is running, not {}",
                    new.state.kind()
                ),
            ));
        }
    };
    if o.kind() == n.kind() {
        return Some((
            Code::ImmutableField,
            format!("{} task fields cannot change", o.kind()),
        ));
    }
    match (o, n) {
        (T::Pending, T::Running { .. }) if !running => Some((
            Code::IllegalTransition,
            "tasks cannot start while the job is cancelling".into(),
        )),
        (T::Pending, T::Running { .. }) => {
            let task = &new.tasks[i];
            let unmet: Vec<&str> = task
                .depends_on
                .iter()
                .filter(|d| {
                    new.task(d.as_str())
                        .is_none_or(|t| t.dep_outcome() != crate::derive::DepOutcome::Satisfied)
                })
                .map(|d| d.as_str())
                .collect();
            (!unmet.is_empty()).then(|| {
                (
                    Code::DependencyNotSatisfied,
                    format!("waiting on {}", unmet.join(", ")),
                )
            })
        }
        (
            T::Pending,
            T::Failed {
                reason: TaskFailure::RunnerError { .. },
                ..
            },
        ) => None,
        (
            T::Running { .. },
            T::Succeeded { .. }
            | T::Failed {
                reason:
                    TaskFailure::ExitCode { .. }
                    | TaskFailure::Signal { .. }
                    | TaskFailure::Timeout
                    | TaskFailure::RunnerError { .. },
                ..
            },
        ) => None,
        (T::Pending | T::Running { .. }, T::Cancelled { .. }) if cancelling => None,
        (T::Pending | T::Running { .. }, T::Cancelled { .. }) => Some((
            Code::IllegalTransition,
            "tasks are cancelled only while the job is cancelling".into(),
        )),
        (
            _,
            T::Skipped { .. }
            | T::Failed {
                reason: TaskFailure::RunnerLost,
                ..
            },
        ) => Some((
            Code::ServerOnlyTransition,
            format!("{} is set by the server", n.kind()),
        )),
        _ => Some((Code::IllegalTransition, task_msg(o, n))),
    }
}
