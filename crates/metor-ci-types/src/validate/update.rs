use super::create::metadata_violation;
use super::{ValidationError, Violation};
use crate::actor::Actor;
use crate::codes::Code;
use crate::ids::RunnerId;
use crate::job::{Job, JobFailure, JobState};
use crate::object::Object;
use crate::queue::Queue;
use crate::runner::Runner;
use crate::task::{Task, TaskFailure, TaskState};

/// What a valid object PUT amounts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// Write the new object, bump the version, and emit an event.
    Change,
    /// Nothing changed: return the current object and write nothing.
    NoOp,
}

/// What a valid runner PUT amounts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnerUpdate {
    /// Only `last_seen` changed: update the row, but no version bump and no event.
    Touch,
    /// Write the new object, bump the version and emit an event.
    Change,
    /// Nothing changed: write nothing.
    NoOp,
}

/// Validates a queue PUT.
///
/// Nobody adds entries or edits them through PUT, and `active` belongs to the server. Users may
/// remove entries, and job tokens only entries whose `parent` is their job. Admins may also
/// reorder entries and change `concurrency` and `paused`. The name is fixed.
pub fn validate_queue_update(
    old: &Object<Queue>,
    new_name: &str,
    new: &Queue,
    actor: &Actor,
) -> Result<UpdateOutcome, ValidationError> {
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
        return Ok(UpdateOutcome::NoOp);
    }
    if *actor == Actor::Server {
        return Ok(UpdateOutcome::Change);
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
    ValidationError::check(v).map(|()| UpdateOutcome::Change)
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
) -> Result<UpdateOutcome, ValidationError> {
    if let Some(v) = authorize(old, actor) {
        return Err(v.into());
    }
    let mut v = immutable_violations(old, new_name, new);
    if v.is_empty() {
        if old.name == new_name && old.spec == *new {
            return Ok(UpdateOutcome::NoOp);
        }
        if old.spec.state != new.state {
            v.extend(job_transition(old, &new.state, actor));
        }
        v.extend(task_transitions(&old.spec, new, actor));
    }
    ValidationError::check(v).map(|()| UpdateOutcome::Change)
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
    if let Some(v) = metadata_violation(&new.metadata) {
        return Err(v.into());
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
    let Job {
        tasks: old_tasks,
        gate: old_gate,
        state: _,
        depends_on: old_depends_on,
        parent: old_parent,
        queue: old_queue,
        queue_entry: old_queue_entry,
        enqueued_at: old_enqueued_at,
        trigger: old_trigger,
        created_by: old_created_by,
        spec_run: old_spec_run,
        runner_selector: old_runner_selector,
        allow_failure: old_allow_failure,
        metadata: old_metadata,
        subtree: _,
    } = &old.spec;
    let Job {
        tasks: new_tasks,
        gate: new_gate,
        state: _,
        depends_on: new_depends_on,
        parent: new_parent,
        queue: new_queue,
        queue_entry: new_queue_entry,
        enqueued_at: new_enqueued_at,
        trigger: new_trigger,
        created_by: new_created_by,
        spec_run: new_spec_run,
        runner_selector: new_runner_selector,
        allow_failure: new_allow_failure,
        metadata: new_metadata,
        subtree: _,
    } = new;
    if old_metadata != new_metadata {
        v.push(Violation::new(
            "/metadata",
            Code::ImmutableField,
            "metadata changes by merge: PATCH /jobs/{id}/metadata",
        ));
    }
    if old_tasks.len() != new_tasks.len() {
        v.push(Violation::new(
            "/tasks",
            Code::ImmutableField,
            "tasks cannot change after creation",
        ));
    } else {
        for (i, (a, b)) in old_tasks.iter().zip(new_tasks).enumerate() {
            if !task_immutable_eq(a, b) {
                v.push(Violation::new(
                    format!("/tasks/{i}"),
                    Code::ImmutableField,
                    "only a task's state may change",
                ));
            }
        }
    }
    let mut check = |eq: bool, key: &str| {
        if !eq {
            v.push(Violation::new(
                format!("/{key}"),
                Code::ImmutableField,
                format!("{key} cannot change after creation"),
            ));
        }
    };
    check(old_gate == new_gate, "gate");
    check(old_depends_on == new_depends_on, "depends_on");
    check(old_parent == new_parent, "parent");
    check(old_queue == new_queue, "queue");
    check(old_queue_entry == new_queue_entry, "queue_entry");
    check(old_enqueued_at == new_enqueued_at, "enqueued_at");
    check(old_trigger == new_trigger, "trigger");
    check(old_created_by == new_created_by, "created_by");
    check(old_spec_run == new_spec_run, "spec_run");
    check(
        old_runner_selector == new_runner_selector,
        "runner_selector",
    );
    check(old_allow_failure == new_allow_failure, "allow_failure");
    v
}

fn task_immutable_eq(a: &Task, b: &Task) -> bool {
    let Task {
        id: a_id,
        name: a_name,
        env_vars: a_env,
        cmds: a_cmds,
        depends_on: a_deps,
        timeout_secs: a_timeout,
        allow_failure: a_allow,
        artifacts: a_artifacts,
        junit: a_junit,
        metadata: a_metadata,
        state: _,
    } = a;
    let Task {
        id: b_id,
        name: b_name,
        env_vars: b_env,
        cmds: b_cmds,
        depends_on: b_deps,
        timeout_secs: b_timeout,
        allow_failure: b_allow,
        artifacts: b_artifacts,
        junit: b_junit,
        metadata: b_metadata,
        state: _,
    } = b;
    a_id == b_id
        && a_name == b_name
        && a_env == b_env
        && a_cmds == b_cmds
        && a_deps == b_deps
        && a_timeout == b_timeout
        && a_allow == b_allow
        && a_artifacts == b_artifacts
        && a_junit == b_junit
        && a_metadata == b_metadata
}

/// Transitions only the server performs (as side effects), never a client.
fn server_row(o: &JobState, n: &JobState) -> bool {
    use JobState as S;
    matches!(
        (o, n),
        (
            S::Blocked,
            S::Pending | S::AwaitingInput { .. } | S::Skipped { .. }
        )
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
            // Tasks done, children not, and settling once they are.
            | (
                S::Claimed { .. } | S::Running { .. } | S::Cancelling { .. },
                S::Waiting { .. }
            )
            // A gate submitted, with and without jobs to wait for, or timed out.
            | (
                S::AwaitingInput { .. },
                S::Waiting { .. } | S::Succeeded { .. } | S::Cancelled { .. }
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
            (
                S::Blocked | S::Pending | S::AwaitingInput { .. } | S::Waiting { .. },
                S::Cancelled { .. },
            ) => None,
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
            (
                S::Blocked | S::Pending | S::AwaitingInput { .. } | S::Waiting { .. },
                S::Cancelling { .. },
            )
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
            S::Blocked | S::Pending | S::AwaitingInput { .. } | S::Waiting { .. },
            S::Cancelled { .. }
        ) | (S::Claimed { .. } | S::Running { .. }, S::Cancelling { .. })
    )
}

fn cancel_form(o: &JobState) -> &'static str {
    match o {
        JobState::Blocked
        | JobState::Pending
        | JobState::AwaitingInput { .. }
        | JobState::Waiting { .. } => "state=cancelled",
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
