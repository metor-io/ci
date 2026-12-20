use chrono::{DateTime, TimeDelta, Utc};
use proptest::prelude::*;

use super::*;
use crate::actor::{Actor, RunnerCreator};
use crate::codes::{Code, Coded};
use crate::derive::*;
use crate::ids::{JobId, QueueEntryId, QueueId, RunnerId, TaskKey};
use crate::job::{Job, JobFailure, JobState};
use crate::object::Object;
use crate::queue::{Queue, QueueEntry};
use crate::runner::Runner;
use crate::stamp::{stamp_job_update, stamp_runner_update};
use crate::task::{Task, TaskFailure, TaskState};

const R: RunnerId = RunnerId(3);
const OTHER: RunnerId = RunnerId(4);

fn now() -> DateTime<Utc> {
    "2026-11-26T12:00:00Z".parse().unwrap()
}

fn earlier() -> DateTime<Utc> {
    now() - TimeDelta::minutes(5)
}

fn task(key: &str, deps: &[&str]) -> Task {
    Task {
        metadata: Default::default(),
        id: TaskKey::new(key).unwrap(),
        name: None,
        env_vars: Default::default(),
        cmds: vec!["true".into()],
        depends_on: deps.iter().map(|d| TaskKey::new(*d).unwrap()).collect(),
        timeout_secs: None,
        allow_failure: false,
        artifacts: Vec::new(),
        junit: Vec::new(),
        state: TaskState::Pending,
    }
}

fn job(tasks: Vec<Task>) -> Job {
    Job {
        gate: None,
        metadata: Default::default(),
        subtree: None,
        tasks,
        state: JobState::Pending,
        depends_on: vec![],
        parent: None,
        queue: None,
        queue_entry: None,
        enqueued_at: None,
        trigger: None,
        created_by: None,
        spec_run: None,
        runner_selector: Default::default(),
        allow_failure: false,
    }
}

fn obj(spec: Job) -> Object<Job> {
    Object {
        project: None,
        id: JobId(10),
        name: "ci".into(),
        version: 1,
        created_at: earlier(),
        updated_at: earlier(),
        derived: Default::default(),
        spec,
    }
}

fn running(r: RunnerId) -> JobState {
    JobState::Running {
        runner_id: r,
        started_at: earlier(),
    }
}

fn cancelling(r: RunnerId) -> JobState {
    JobState::Cancelling {
        started_at: None,
        runner_id: r,
        requested_at: earlier(),
    }
}

fn claimed(r: RunnerId) -> JobState {
    JobState::Claimed {
        runner_id: r,
        claimed_at: earlier(),
    }
}

fn done(finished_at: DateTime<Utc>) -> TaskState {
    TaskState::Succeeded {
        started_at: None,
        finished_at,
    }
}

fn failed(reason: TaskFailure) -> TaskState {
    TaskState::Failed {
        started_at: None,
        reason,
        finished_at: earlier(),
    }
}

/// Simulates the server's PUT pipeline up to validation: clone, mutate, stamp, validate.
fn put(
    old: &Object<Job>,
    actor: Actor,
    f: impl FnOnce(&mut Job),
) -> Result<UpdateOutcome, ValidationError> {
    let mut new = old.spec.clone();
    f(&mut new);
    stamp_job_update(&old.spec, &mut new, now());
    validate_job_update(old, &old.name, &new, &actor)
}

fn code(r: Result<UpdateOutcome, ValidationError>) -> Code {
    r.expect_err("expected a violation").code()
}

fn with_state(spec: Job, state: JobState) -> Object<Job> {
    obj(Job { state, ..spec })
}

fn two_tasks() -> Job {
    job(vec![task("a", &[]), task("b", &["a"])])
}

// ---------- dag ----------

#[test]
fn valid_diamond() {
    let tasks = vec![
        task("a", &[]),
        task("b", &["a"]),
        task("c", &["a"]),
        task("d", &["b", "c"]),
    ];
    assert!(validate_task_graph(&tasks).is_empty());
    let order = topo_order(&tasks).unwrap();
    let pos = |k: &str| {
        order
            .iter()
            .position(|&i| tasks[i].id.as_str() == k)
            .unwrap()
    };
    assert!(pos("a") < pos("b") && pos("b") < pos("d") && pos("c") < pos("d"));
}

#[test]
fn duplicate_key() {
    let v = validate_task_graph(&[task("a", &[]), task("a", &[])]);
    assert_eq!(v[0].code, Code::DuplicateTaskKey);
    assert_eq!(v[0].path, "/tasks/1/id");
}

#[test]
fn unknown_dep() {
    let v = validate_task_graph(&[task("a", &["nope"])]);
    assert_eq!(v[0].code, Code::UnknownTaskDependency);
    assert_eq!(v[0].path, "/tasks/0/depends_on/0");
}

#[test]
fn three_cycle_members() {
    let tasks = vec![
        task("a", &["c"]),
        task("b", &["a"]),
        task("c", &["b"]),
        task("d", &["c"]),
    ];
    let v = validate_task_graph(&tasks);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].code, Code::TaskCycle);
    assert_eq!(v[0].message, "tasks form a cycle: a, b, c");
    let members: Vec<_> = topo_order(&tasks)
        .unwrap_err()
        .into_iter()
        .map(|k| k.as_str().to_string())
        .collect();
    assert_eq!(members, ["a", "b", "c"]);
}

#[test]
fn self_dependency_reported_once() {
    let v = validate_task_graph(&[task("a", &["a"])]);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].code, Code::TaskCycle);
}

proptest! {
    /// Edges only point to earlier tasks, so every generated graph is a DAG.
    #[test]
    fn random_dag_valid(edges in proptest::collection::vec(proptest::collection::vec(any::<prop::sample::Index>(), 0..4), 1..30)) {
        let tasks = random_tasks(&edges);
        prop_assert!(validate_task_graph(&tasks).is_empty());
        let order = topo_order(&tasks).unwrap();
        prop_assert_eq!(order.len(), tasks.len());
    }

    /// Adding an edge from the first task to the last one closes a cycle whenever a path exists.
    #[test]
    fn back_edge_is_cycle(n in 2usize..20) {
        let mut tasks: Vec<Task> = (0..n).map(|i| {
            let deps: Vec<String> = if i == 0 { vec![] } else { vec![format!("t{}", i - 1)] };
            task(&format!("t{i}"), &deps.iter().map(String::as_str).collect::<Vec<_>>())
        }).collect();
        tasks[0].depends_on.push(TaskKey::new(format!("t{}", n - 1)).unwrap());
        let v = validate_task_graph(&tasks);
        prop_assert!(v.iter().any(|v| v.code == Code::TaskCycle));
        prop_assert_eq!(topo_order(&tasks).unwrap_err().len(), n);
    }
}

fn random_tasks(edges: &[Vec<prop::sample::Index>]) -> Vec<Task> {
    edges
        .iter()
        .enumerate()
        .map(|(i, es)| {
            let mut deps: Vec<String> = if i == 0 {
                vec![]
            } else {
                es.iter().map(|e| format!("t{}", e.index(i))).collect()
            };
            deps.sort();
            deps.dedup();
            task(
                &format!("t{i}"),
                &deps.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        })
        .collect()
}

// ---------- create ----------

#[test]
fn spec_validates_without_actor() {
    assert!(validate_job_spec(DEFAULT_JOB_NAME, &two_tasks()).is_ok());
}

#[test]
fn create_calls_spec() {
    let err = validate_job_create("ci", &job(vec![]), &Actor::Admin).unwrap_err();
    assert_eq!(err.code(), Code::NoTasks);
}

#[test]
fn name_watch_reserved() {
    assert_eq!(
        validate_addressable_name("watch").unwrap().code,
        Code::BadName
    );
    assert!(validate_addressable_name("gpu-box-1").is_none());
    assert_eq!(
        validate_addressable_name("Gpu").unwrap().code,
        Code::BadName
    );
}

#[test]
fn rejects_zero_tasks() {
    assert_eq!(
        validate_job_spec("ci", &job(vec![])).unwrap_err().code(),
        Code::NoTasks
    );
}

#[test]
fn rejects_reserved_env_prefix() {
    let mut t = task("a", &[]);
    t.env_vars.insert("METOR_CI_TOKEN".into(), "x".into());
    t.env_vars.insert("9BAD".into(), "x".into());
    let codes: Vec<Code> = validate_job_spec("ci", &job(vec![t]))
        .unwrap_err()
        .violations
        .iter()
        .map(|v| v.code)
        .collect();
    assert_eq!(codes, [Code::BadEnvKey, Code::ReservedEnvPrefix]);
}

#[test]
fn job_actor_parent_must_be_self() {
    let mut j = two_tasks();
    j.parent = Some(JobId(7));
    assert!(validate_job_create("ci", &j, &Actor::Job(JobId(7))).is_ok());
    assert_eq!(
        validate_job_create("ci", &j, &Actor::Job(JobId(8)))
            .unwrap_err()
            .code(),
        Code::OutOfScope
    );
}

#[test]
fn runner_cannot_create_job() {
    assert_eq!(
        validate_job_create("ci", &two_tasks(), &Actor::Runner(R))
            .unwrap_err()
            .code(),
        Code::RoleNotAllowed
    );
}

#[test]
fn runner_name_all_digits() {
    let r = Runner {
        metadata: Default::default(),
        last_seen: Default::default(),
    };
    assert_eq!(
        validate_runner_create("123", &r, RunnerCreator::Admin)
            .unwrap_err()
            .code(),
        Code::NumericName
    );
    assert_eq!(
        validate_runner_create(
            "box-a",
            &r,
            RunnerCreator::Runner {
                bound_name: "box-b"
            }
        )
        .unwrap_err()
        .code(),
        Code::OutOfScope
    );
    assert!(
        validate_runner_create(
            "box-a",
            &r,
            RunnerCreator::Runner {
                bound_name: "box-a"
            }
        )
        .is_ok()
    );
}

#[test]
fn collects_all_violations() {
    let mut j = job(vec![task("a", &["zz"]), task("a", &[])]);
    j.queue = Some(crate::ids::QueueId(1));
    j.depends_on = vec![JobId(2)];
    j.tasks[0].cmds.clear();
    j.tasks[1].timeout_secs = Some(0);
    let err = validate_job_create("", &j, &Actor::Runner(R)).unwrap_err();
    let codes: Vec<Code> = err.violations.iter().map(|v| v.code).collect();
    assert_eq!(codes[0], Code::RoleNotAllowed, "403 sorts first");
    for c in [
        Code::BadName,
        Code::QueueWithDependsOn,
        Code::EmptyCmds,
        Code::ZeroTimeout,
        Code::DuplicateTaskKey,
        Code::UnknownTaskDependency,
    ] {
        assert!(codes.contains(&c), "missing {c:?} in {codes:?}");
    }
}

#[test]
fn rejects_non_pending_initial_state() {
    let mut j = two_tasks();
    j.state = JobState::Blocked;
    assert_eq!(
        validate_job_spec("ci", &j).unwrap_err().code(),
        Code::NonPendingInitialState
    );
}

// ---------- update: job transitions ----------

#[test]
fn claim_pending() {
    let old = obj(two_tasks());
    assert_eq!(
        put(&old, Actor::Runner(R), |j| j.state = claimed(R)),
        Ok(UpdateOutcome::Change)
    );
    assert_eq!(
        code(put(&old, Actor::Runner(R), |j| j.state = claimed(OTHER))),
        Code::NotOwner
    );
    assert_eq!(
        code(put(&old, Actor::User, |j| j.state = claimed(R))),
        Code::RoleNotAllowed
    );
}

#[test]
fn cannot_steal_claim() {
    let old = with_state(two_tasks(), claimed(R));
    assert_eq!(
        code(put(&old, Actor::Runner(OTHER), |j| j.state = claimed(OTHER))),
        Code::NotOwner
    );
    assert_eq!(
        code(put(&old, Actor::Runner(OTHER), |j| j.state = running(OTHER))),
        Code::NotOwner
    );
}

#[test]
fn start_claimed() {
    let old = with_state(two_tasks(), claimed(R));
    assert_eq!(
        put(&old, Actor::Runner(R), |j| j.state = running(R)),
        Ok(UpdateOutcome::Change)
    );
    assert_eq!(
        code(put(&old, Actor::Runner(OTHER), |j| j.state = running(OTHER))),
        Code::NotOwner
    );
}

#[test]
fn claim_and_start_tasks_same_put() {
    let old = obj(two_tasks());
    let r = put(&old, Actor::Runner(R), |j| {
        j.state = running(R);
        j.tasks[0].state = TaskState::Running {
            started_at: earlier(),
        };
    });
    assert_eq!(r, Ok(UpdateOutcome::Change));
    let r = put(&old, Actor::Runner(R), |j| {
        j.state = running(R);
        j.tasks[1].state = TaskState::Running {
            started_at: earlier(),
        };
    });
    assert_eq!(code(r), Code::DependencyNotSatisfied);
}

#[test]
fn abandon() {
    let old = with_state(two_tasks(), running(R));
    let lost = JobState::Failed {
        runner_id: None,
        started_at: None,
        reason: JobFailure::RunnerLost,
        finished_at: earlier(),
    };
    assert_eq!(
        put(&old, Actor::Runner(R), |j| j.state = lost.clone()),
        Ok(UpdateOutcome::Change)
    );
    assert_eq!(
        code(put(&old, Actor::Runner(OTHER), |j| j.state = lost.clone())),
        Code::NotOwner
    );
}

#[test]
fn abandon_with_task_changes_rejected() {
    let mut spec = two_tasks();
    spec.tasks[0].state = TaskState::Running {
        started_at: earlier(),
    };
    let old = with_state(spec, running(R));
    let r = put(&old, Actor::Runner(R), |j| {
        j.state = JobState::Failed {
            runner_id: None,
            started_at: None,
            reason: JobFailure::RunnerLost,
            finished_at: earlier(),
        };
        j.tasks[0].state = done(earlier());
    });
    assert_eq!(code(r), Code::IllegalTransition);
}

#[test]
fn cancel_unclaimed_with_cancelled() {
    for state in [JobState::Blocked, JobState::Pending] {
        let old = with_state(two_tasks(), state);
        assert_eq!(
            put(&old, Actor::User, |j| j.state = JobState::Cancelled {
                runner_id: None,
                started_at: None,
                finished_at: earlier()
            }),
            Ok(UpdateOutcome::Change)
        );
        let r = put(&old, Actor::Runner(R), |j| {
            j.state = JobState::Cancelled {
                runner_id: None,
                started_at: None,
                finished_at: earlier(),
            }
        });
        assert_eq!(r.unwrap_err().http_status(), 403, "runners cannot cancel");
    }
}

#[test]
fn cancel_running_with_cancelling() {
    for state in [claimed(R), running(R)] {
        let old = with_state(two_tasks(), state);
        assert_eq!(
            put(&old, Actor::Admin, |j| j.state = cancelling(R)),
            Ok(UpdateOutcome::Change)
        );
        assert_eq!(
            code(put(&old, Actor::Runner(R), |j| j.state = cancelling(R))),
            Code::RoleNotAllowed
        );
    }
}

#[test]
fn wrong_cancel_form_both_directions() {
    let pending = obj(two_tasks());
    assert_eq!(
        code(put(&pending, Actor::User, |j| j.state = cancelling(R))),
        Code::WrongCancelForm
    );
    let run = with_state(two_tasks(), running(R));
    assert_eq!(
        code(put(&run, Actor::User, |j| j.state = JobState::Cancelled {
            runner_id: None,
            started_at: None,
            finished_at: earlier()
        })),
        Code::WrongCancelForm
    );
}

#[test]
fn cancelling_owner_mismatch() {
    let old = with_state(two_tasks(), running(R));
    assert_eq!(
        code(put(&old, Actor::User, |j| j.state = cancelling(OTHER))),
        Code::OwnerMismatch
    );
}

#[test]
fn server_only_transitions_rejected_for_clients() {
    let blocked = with_state(two_tasks(), JobState::Blocked);
    assert_eq!(
        code(put(&blocked, Actor::Admin, |j| j.state = JobState::Pending)),
        Code::ServerOnlyTransition
    );
    assert_eq!(
        put(&blocked, Actor::Server, |j| j.state = JobState::Pending),
        Ok(UpdateOutcome::Change)
    );
    let run = with_state(two_tasks(), running(R));
    let ok = JobState::Succeeded {
        runner_id: None,
        started_at: None,
        finished_at: earlier(),
    };
    assert_eq!(
        code(put(&run, Actor::Runner(R), |j| j.state = ok.clone())),
        Code::ServerOnlyTransition
    );
    assert_eq!(
        put(&run, Actor::Server, |j| j.state = ok.clone()),
        Ok(UpdateOutcome::Change)
    );
}

#[test]
fn reaper_finalize_validates_as_server() {
    let mut spec = two_tasks();
    spec.tasks[0].state = TaskState::Running {
        started_at: earlier(),
    };
    let old = with_state(spec, running(R));
    assert_eq!(
        put(&old, Actor::Server, |j| {
            j.finalize_lost(now());
        }),
        Ok(UpdateOutcome::Change)
    );
}

#[test]
fn illegal_and_immutable_state_changes() {
    let done_job = with_state(
        two_tasks(),
        JobState::Succeeded {
            runner_id: None,
            started_at: None,
            finished_at: earlier(),
        },
    );
    assert_eq!(
        code(put(&done_job, Actor::Admin, |j| j.state = JobState::Pending)),
        Code::IllegalTransition
    );
    let run = with_state(two_tasks(), running(R));
    assert_eq!(
        code(put(&run, Actor::Runner(R), |j| j.state = running(OTHER))),
        Code::ImmutableField
    );
}

#[test]
fn job_token_cancel_scope() {
    let mut child = two_tasks();
    child.parent = Some(JobId(7));
    let child = obj(child);
    let cancel = |j: &mut Job| {
        j.state = JobState::Cancelled {
            runner_id: None,
            started_at: None,
            finished_at: earlier(),
        }
    };
    assert_eq!(
        put(&child, Actor::Job(JobId(7)), cancel),
        Ok(UpdateOutcome::Change)
    );
    assert_eq!(
        put(&child, Actor::Job(JobId(10)), cancel),
        Ok(UpdateOutcome::Change),
        "a job may cancel itself"
    );
    assert_eq!(
        code(put(&child, Actor::Job(JobId(8)), cancel)),
        Code::OutOfScope
    );
}

#[test]
fn immutable_task_order() {
    let old = obj(job(vec![task("a", &[]), task("b", &[])]));
    let err = put(&old, Actor::Admin, |j| j.tasks.swap(0, 1)).unwrap_err();
    assert_eq!(err.code(), Code::ImmutableField);
    assert_eq!(err.violations[0].path, "/tasks/0");
    let err = put(&old, Actor::Admin, |j| j.allow_failure = true).unwrap_err();
    assert_eq!(err.violations[0].path, "/allow_failure");
}

#[test]
fn forbidden_sorted_first() {
    let mut spec = two_tasks();
    spec.parent = Some(JobId(1));
    let old = obj(spec);
    let err = put(&old, Actor::Job(JobId(99)), |j| j.allow_failure = true).unwrap_err();
    assert_eq!(err.code(), Code::OutOfScope);
    assert_eq!(err.http_status(), 403);
}

#[test]
fn noop_after_stamping() {
    let old = with_state(two_tasks(), running(R));
    let r = put(&old, Actor::Runner(R), |j| {
        j.state = JobState::Running {
            runner_id: R,
            started_at: now(),
        }
    });
    assert_eq!(
        r,
        Ok(UpdateOutcome::NoOp),
        "a client timestamp alone is not a change"
    );
}

#[test]
fn noop_still_authorizes() {
    let old = with_state(two_tasks(), running(R));
    assert_eq!(
        code(put(&old, Actor::Runner(OTHER), |_| {})),
        Code::NotOwner
    );
}

// ---------- update: task transitions ----------

#[test]
fn task_lifecycle() {
    let old = with_state(two_tasks(), running(R));
    assert_eq!(
        put(&old, Actor::Runner(R), |j| j.tasks[0].state =
            TaskState::Running {
                started_at: earlier()
            }),
        Ok(UpdateOutcome::Change)
    );
    assert_eq!(
        code(put(&old, Actor::User, |j| j.tasks[0].state =
            TaskState::Running {
                started_at: earlier()
            })),
        Code::RoleNotAllowed
    );

    let mut started = two_tasks();
    started.tasks[0].state = TaskState::Running {
        started_at: earlier(),
    };
    let old = with_state(started, running(R));
    assert_eq!(
        put(&old, Actor::Runner(R), |j| j.tasks[0].state =
            done(earlier())),
        Ok(UpdateOutcome::Change)
    );
    assert_eq!(
        put(&old, Actor::Runner(R), |j| j.tasks[0].state =
            failed(TaskFailure::ExitCode { code: 1 })),
        Ok(UpdateOutcome::Change)
    );
    assert_eq!(
        code(put(&old, Actor::Runner(OTHER), |j| j.tasks[0].state =
            done(earlier()))),
        Code::NotOwner
    );
    assert_eq!(
        code(put(&old, Actor::Runner(R), |j| j.tasks[0].state =
            failed(TaskFailure::RunnerLost))),
        Code::ServerOnlyTransition
    );
}

#[test]
fn task_setup_failure() {
    let old = with_state(two_tasks(), running(R));
    let err = failed(TaskFailure::RunnerError {
        code: "MCI-4001".into(),
        message: "clone failed".into(),
    });
    assert_eq!(
        put(&old, Actor::Runner(R), |j| j.tasks[0].state = err.clone()),
        Ok(UpdateOutcome::Change)
    );
    assert_eq!(
        code(put(&old, Actor::Runner(R), |j| j.tasks[0].state =
            failed(TaskFailure::Timeout))),
        Code::IllegalTransition
    );
}

#[test]
fn task_cancel_only_while_cancelling() {
    let cancel = |j: &mut Job| {
        j.tasks[0].state = TaskState::Cancelled {
            started_at: None,
            finished_at: earlier(),
        }
    };
    assert_eq!(
        put(
            &with_state(two_tasks(), cancelling(R)),
            Actor::Runner(R),
            cancel
        ),
        Ok(UpdateOutcome::Change)
    );
    assert_eq!(
        code(put(
            &with_state(two_tasks(), running(R)),
            Actor::Runner(R),
            cancel
        )),
        Code::IllegalTransition
    );
}

#[test]
fn task_skip_is_server_only() {
    let old = with_state(two_tasks(), running(R));
    let skip = |j: &mut Job| {
        j.tasks[1].state = TaskState::Skipped {
            started_at: None,
            finished_at: earlier(),
        }
    };
    assert_eq!(
        code(put(&old, Actor::Runner(R), skip)),
        Code::ServerOnlyTransition
    );
    assert_eq!(put(&old, Actor::Server, skip), Ok(UpdateOutcome::Change));
}

// ---------- runner update ----------

fn runner_obj() -> Object<Runner> {
    Object {
        project: None,
        id: R,
        name: "box".into(),
        version: 5,
        created_at: earlier(),
        updated_at: earlier(),
        derived: Default::default(),
        spec: Runner {
            metadata: [("os".to_string(), "linux".into())].into(),
            last_seen: earlier(),
        },
    }
}

fn put_runner(
    actor: Actor,
    name: &str,
    f: impl FnOnce(&mut Runner),
) -> Result<RunnerUpdate, ValidationError> {
    let old = runner_obj();
    let mut new = old.spec.clone();
    f(&mut new);
    stamp_runner_update(&old, &mut new, &actor, now());
    validate_runner_update(&old, name, &new, &actor)
}

#[test]
fn touch_detected() {
    assert_eq!(
        put_runner(Actor::Runner(R), "box", |_| {}),
        Ok(RunnerUpdate::Touch)
    );
    assert_eq!(
        put_runner(Actor::Runner(R), "box", |r| {
            r.metadata.insert("tags".into(), "gpu".into());
        }),
        Ok(RunnerUpdate::Change)
    );
}

#[test]
fn runner_update_actors() {
    assert_eq!(
        put_runner(Actor::Runner(OTHER), "box", |_| {})
            .unwrap_err()
            .code(),
        Code::NotOwner
    );
    assert_eq!(
        put_runner(Actor::Admin, "box", |_| {}).unwrap_err().code(),
        Code::RoleNotAllowed
    );
}

#[test]
fn runner_rename_rejected() {
    assert_eq!(
        put_runner(Actor::Runner(R), "other", |_| {})
            .unwrap_err()
            .code(),
        Code::ImmutableField
    );
}

// ---------- delete ----------

#[test]
fn job_delete_rules() {
    let done_job = with_state(
        two_tasks(),
        JobState::Succeeded {
            runner_id: None,
            started_at: None,
            finished_at: earlier(),
        },
    );
    assert!(validate_job_delete(&done_job, &[]).is_ok());
    assert_eq!(
        validate_job_delete(&done_job, &[JobId(11)])
            .unwrap_err()
            .code(),
        Code::JobHasDependents
    );
    assert_eq!(
        validate_job_delete(&obj(two_tasks()), &[])
            .unwrap_err()
            .code(),
        Code::JobNotTerminal
    );
}

// ---------- stamp ----------

#[test]
fn unchanged_states_keep_timestamps() {
    let old = with_state(two_tasks(), running(R));
    let mut new = old.spec.clone();
    new.state = JobState::Running {
        runner_id: R,
        started_at: DateTime::<Utc>::default(),
    };
    stamp_job_update(&old.spec, &mut new, now());
    assert_eq!(new.state, running(R));
}

#[test]
fn client_timestamps_overwritten() {
    let old = with_state(two_tasks(), running(R));
    let mut new = old.spec.clone();
    let bogus: DateTime<Utc> = "2000-01-01T00:00:00Z".parse().unwrap();
    new.state = JobState::Cancelling {
        started_at: None,
        runner_id: R,
        requested_at: bogus,
    };
    new.tasks[0].state = TaskState::Running { started_at: bogus };
    stamp_job_update(&old.spec, &mut new, now());
    assert_eq!(
        new.state,
        JobState::Cancelling {
            started_at: Some(earlier()),
            runner_id: R,
            requested_at: now()
        }
    );
    assert_eq!(new.tasks[0].state, TaskState::Running { started_at: now() });
}

#[test]
fn finished_job_keeps_run_history() {
    // A client's run history is ignored: the server copies it from the old state.
    let bogus = JobState::Cancelled {
        runner_id: Some(OTHER),
        started_at: Some(now()),
        finished_at: now(),
    };
    for (old, ran_by, started) in [
        (running(R), Some(R), Some(earlier())),
        (claimed(R), Some(R), None),
        (JobState::Pending, None, None),
    ] {
        let old = with_state(two_tasks(), old);
        let mut new = old.spec.clone();
        new.state = bogus.clone();
        stamp_job_update(&old.spec, &mut new, now());
        assert_eq!(new.state.ran_by(), ran_by, "from {:?}", old.spec.state);
        assert_eq!(new.state.started_at(), started, "from {:?}", old.spec.state);
    }

    let mut cancelling = with_state(two_tasks(), running(R));
    let mut new = cancelling.spec.clone();
    new.state = JobState::Cancelling {
        runner_id: R,
        started_at: None,
        requested_at: now(),
    };
    stamp_job_update(&cancelling.spec, &mut new, now());
    assert_eq!(new.state.started_at(), Some(earlier()));
    cancelling.spec.state = new.state;
    // An unchanged state with a different client history is a no-op.
    let mut same = cancelling.spec.clone();
    same.state.inherit_run(&JobState::Pending);
    stamp_job_update(&cancelling.spec, &mut same, now());
    assert_eq!(same.state, cancelling.spec.state);
}

#[test]
fn derived_results_keep_run_history() {
    let mut j = two_tasks().with(JobState::Cancelling {
        runner_id: R,
        started_at: Some(earlier()),
        requested_at: earlier(),
    });
    for t in &mut j.tasks {
        t.state = TaskState::Cancelled {
            started_at: None,
            finished_at: now(),
        };
    }
    let result = j.derive_result(now()).unwrap();
    assert_eq!(
        result,
        JobState::Cancelled {
            runner_id: Some(R),
            started_at: Some(earlier()),
            finished_at: now(),
        }
    );

    let mut lost = two_tasks().with(claimed(R));
    assert!(lost.finalize_lost(now()));
    assert_eq!(lost.state.ran_by(), Some(R));
    assert_eq!(lost.state.started_at(), None);
    let mut lost = two_tasks().with(running(R));
    assert!(lost.finalize_lost(now()));
    assert_eq!(lost.state.started_at(), Some(earlier()));
}

// ---------- derive ----------

#[test]
fn readiness_skip_beats_blocked() {
    let waiting = with_state(two_tasks(), running(R)).spec;
    let poisoned = job(vec![]).with(JobState::Cancelled {
        runner_id: None,
        started_at: None,
        finished_at: earlier(),
    });
    assert_eq!(Readiness::of([&waiting, &poisoned]), Readiness::Skip);
    assert_eq!(Readiness::of([&waiting]), Readiness::Blocked);
    assert_eq!(Readiness::of([]), Readiness::Ready);
}

#[test]
fn readiness_allow_failure_dep() {
    let mut dep = job(vec![]).with(JobState::Failed {
        runner_id: None,
        started_at: None,
        reason: JobFailure::TaskFailed,
        finished_at: earlier(),
    });
    assert_eq!(Readiness::of([&dep]), Readiness::Skip);
    dep.allow_failure = true;
    assert_eq!(Readiness::of([&dep]), Readiness::Ready);
}

#[test]
fn apply_readiness_transitions() {
    let mut j = two_tasks().with(JobState::Blocked);
    assert!(j.apply_readiness(Readiness::Ready, now()));
    assert_eq!(j.state, JobState::Pending);
    assert!(!j.apply_readiness(Readiness::Ready, now()));
    assert!(j.apply_readiness(Readiness::Skip, now()));
    assert_eq!(
        j.state,
        JobState::Skipped {
            runner_id: None,
            started_at: None,
            finished_at: now()
        }
    );
    assert!(j.tasks.iter().all(|t| t.state
        == TaskState::Skipped {
            started_at: None,
            finished_at: now()
        }));
}

#[test]
fn cascade_transitive() {
    let mut tasks = vec![
        task("a", &[]),
        task("b", &["a"]),
        task("c", &["b"]),
        task("d", &[]),
    ];
    tasks[0].state = failed(TaskFailure::ExitCode { code: 1 });
    let skipped: Vec<String> = task_skip_cascade(&mut tasks, now())
        .iter()
        .map(|k| k.to_string())
        .collect();
    assert_eq!(skipped, ["b", "c"]);
    assert_eq!(tasks[3].state, TaskState::Pending);
}

#[test]
fn cascade_respects_allow_failure() {
    let mut tasks = vec![task("a", &[]), task("b", &["a"])];
    tasks[0].allow_failure = true;
    tasks[0].state = failed(TaskFailure::ExitCode { code: 1 });
    assert!(task_skip_cascade(&mut tasks, now()).is_empty());
}

#[test]
fn result_runner_error_only_when_all() {
    let mut j = two_tasks().with(running(R));
    let rerr = failed(TaskFailure::RunnerError {
        code: "MCI-4001".into(),
        message: "x".into(),
    });
    j.tasks[0].state = rerr.clone();
    j.tasks[1].state = TaskState::Skipped {
        started_at: None,
        finished_at: earlier(),
    };
    assert!(matches!(
        j.derive_result(now()),
        Some(JobState::Failed {
            reason: JobFailure::RunnerError,
            ..
        })
    ));
    j.tasks[1].state = failed(TaskFailure::ExitCode { code: 2 });
    assert!(matches!(
        j.derive_result(now()),
        Some(JobState::Failed {
            reason: JobFailure::TaskFailed,
            ..
        })
    ));
}

#[test]
fn result_failed_beats_cancelled() {
    let mut j = two_tasks().with(cancelling(R));
    j.tasks[0].state = failed(TaskFailure::ExitCode { code: 1 });
    j.tasks[1].state = TaskState::Cancelled {
        started_at: None,
        finished_at: earlier(),
    };
    assert!(matches!(
        j.derive_result(now()),
        Some(JobState::Failed { .. })
    ));
    j.tasks[0].state = done(earlier());
    assert!(matches!(
        j.derive_result(now()),
        Some(JobState::Cancelled { .. })
    ));
    j.tasks[1].state = done(earlier());
    assert!(matches!(
        j.derive_result(now()),
        Some(JobState::Succeeded { .. })
    ));
    j.tasks[1].state = TaskState::Running {
        started_at: earlier(),
    };
    assert_eq!(j.derive_result(now()), None);
}

#[test]
fn reconcile_abandon_finalizes() {
    let mut j = two_tasks().with(JobState::Failed {
        runner_id: None,
        started_at: None,
        reason: JobFailure::RunnerLost,
        finished_at: now(),
    });
    j.tasks[0].state = TaskState::Running {
        started_at: earlier(),
    };
    let r = j.reconcile(now());
    assert!(r.became_terminal);
    assert!(matches!(
        j.tasks[0].state,
        TaskState::Failed {
            reason: TaskFailure::RunnerLost,
            ..
        }
    ));
    assert_eq!(
        j.tasks[1].state,
        TaskState::Skipped {
            started_at: None,
            finished_at: now()
        }
    );
}

#[test]
fn reconcile_setup_failure_cascades() {
    let mut j = two_tasks().with(running(R));
    j.tasks[0].state = failed(TaskFailure::RunnerError {
        code: "MCI-4001".into(),
        message: "x".into(),
    });
    let r = j.reconcile(now());
    assert_eq!(r.skipped_tasks, [TaskKey::new("b").unwrap()]);
    assert!(r.became_terminal);
    assert!(matches!(
        j.state,
        JobState::Failed {
            reason: JobFailure::RunnerError,
            ..
        }
    ));
}

#[test]
fn reconcile_cancel_unclaimed() {
    let mut j = two_tasks().with(JobState::Cancelled {
        runner_id: None,
        started_at: None,
        finished_at: now(),
    });
    assert!(j.reconcile(now()).became_terminal);
    assert!(
        j.tasks
            .iter()
            .all(|t| matches!(t.state, TaskState::Cancelled { .. }))
    );
}

#[test]
fn finalize_lost_ignores_terminal() {
    let mut j = two_tasks().with(JobState::Succeeded {
        runner_id: None,
        started_at: None,
        finished_at: earlier(),
    });
    assert!(!j.finalize_lost(now()));
}

// ---------- diagnostics ----------

#[test]
fn validation_error_diagnostic() {
    use miette::Diagnostic;
    let err =
        validate_job_spec("ci", &job(vec![task("a", &["a"]), task("b", &["zz"])])).unwrap_err();
    assert_eq!(err.code().as_str(), "MCI-1004");
    assert_eq!(Diagnostic::code(&err).unwrap().to_string(), "MCI-1004");
    assert!(Diagnostic::help(&err).unwrap().to_string().contains("DAG"));
    assert_eq!(err.related().unwrap().count(), 2);
    assert!(err.to_string().ends_with("(and 1 more)"));
}

trait WithState {
    fn with(self, state: JobState) -> Job;
}

impl WithState for Job {
    fn with(mut self, state: JobState) -> Job {
        self.state = state;
        self
    }
}

#[test]
fn finished_task_keeps_server_started_at() {
    let mut spec = two_tasks();
    spec.tasks[0].state = TaskState::Running {
        started_at: earlier(),
    };
    let old = with_state(spec, running(R));
    let bogus: DateTime<Utc> = "2000-01-01T00:00:00Z".parse().unwrap();
    let mut new = old.spec.clone();
    new.tasks[0].state = TaskState::Succeeded {
        started_at: Some(bogus),
        finished_at: bogus,
    };
    stamp_job_update(&old.spec, &mut new, now());
    assert_eq!(
        new.tasks[0].state,
        TaskState::Succeeded {
            started_at: Some(earlier()),
            finished_at: now(),
        }
    );
    assert_eq!(
        validate_job_update(&old, &old.name, &new, &Actor::Runner(R)),
        Ok(UpdateOutcome::Change)
    );

    let mut never_ran = old.spec.clone();
    never_ran.tasks[1].state = failed(TaskFailure::RunnerError {
        code: "MCI-4001".into(),
        message: "x".into(),
    });
    stamp_job_update(&old.spec, &mut never_ran, now());
    assert_eq!(
        never_ran.tasks[1].state.started_at(),
        None,
        "a client-sent started_at is dropped"
    );

    let mut lost = old.spec.clone();
    lost.finalize_lost(now());
    assert_eq!(
        lost.tasks[0].state.started_at(),
        Some(earlier()),
        "runner_lost keeps when it started"
    );
}

// ---------- queues ----------

fn entry(id: i64, parent: Option<i64>) -> QueueEntry {
    QueueEntry {
        id: QueueEntryId(id),
        job: serde_json::from_value(serde_json::json!({
            "tasks": [{"id": "t", "cmds": ["true"]}],
            "parent": parent,
            "queue": 12,
        }))
        .unwrap(),
        trigger: None,
        created_by: None,
        spec_run: None,
        enqueued_at: earlier(),
    }
}

fn queue_obj(entries: Vec<QueueEntry>) -> Object<Queue> {
    Object {
        project: None,
        id: QueueId(12),
        name: "bench".into(),
        version: 5,
        created_at: earlier(),
        updated_at: earlier(),
        derived: Default::default(),
        spec: Queue {
            entries,
            active: vec![JobId(40)],
            ..Queue::default()
        },
    }
}

fn queue_put(old: &Object<Queue>, new: &Queue, actor: Actor) -> Result<UpdateOutcome, Code> {
    validate_queue_update(old, &old.name, new, &actor).map_err(|e| e.code())
}

#[test]
fn queue_in_a_job_rules_out_depends_on() {
    let mut j = two_tasks();
    j.queue = Some(QueueId(1));
    assert!(validate_job_spec("ci", &j).is_ok());
    j.depends_on = vec![JobId(3)];
    assert_eq!(
        validate_job_spec("ci", &j).unwrap_err().code(),
        Code::QueueWithDependsOn
    );
}

#[test]
fn queue_create_checks_name_concurrency_and_server_fields() {
    let ok = Queue::default();
    assert!(validate_queue_create("bench", &ok).is_ok());
    let zero = Queue {
        concurrency: 0,
        ..Queue::default()
    };
    assert_eq!(
        validate_queue_create("bench", &zero).unwrap_err().code(),
        Code::BadConcurrency
    );
    let seeded = Queue {
        active: vec![JobId(1)],
        ..Queue::default()
    };
    assert_eq!(
        validate_queue_create("bench", &seeded).unwrap_err().code(),
        Code::ServerOwnedField
    );
    assert_eq!(
        validate_queue_create("123", &ok).unwrap_err().code(),
        Code::NumericName
    );
}

#[test]
fn queue_update_by_actor() {
    let old = queue_obj(vec![entry(1, None), entry(2, Some(7)), entry(3, None)]);
    let keep = |ids: &[i64]| {
        let mut q = old.spec.clone();
        q.entries = ids
            .iter()
            .map(|i| entry(*i, (*i == 2).then_some(7)))
            .collect();
        q
    };
    let removed = keep(&[1, 3]);
    let reordered = keep(&[3, 1, 2]);
    let mut paused = old.spec.clone();
    paused.paused = true;
    let mut added = old.spec.clone();
    added.entries.push(entry(9, None));
    let mut edited = old.spec.clone();
    edited.entries[0].job.name = Some("other".into());
    let mut stole = old.spec.clone();
    stole.active.clear();
    let mut duped = old.spec.clone();
    duped.entries.push(entry(1, None));

    use Actor::*;
    let change = Ok(UpdateOutcome::Change);
    assert_eq!(queue_put(&old, &old.spec, User), Ok(UpdateOutcome::NoOp));
    assert_eq!(queue_put(&old, &removed, User), change);
    assert_eq!(queue_put(&old, &removed, Admin), change);
    assert_eq!(queue_put(&old, &reordered, Admin), change);
    assert_eq!(queue_put(&old, &paused, Admin), change);
    assert_eq!(queue_put(&old, &stole, Server), change);
    assert_eq!(
        queue_put(&old, &reordered, User),
        Err(Code::QueueEditNotAllowed)
    );
    assert_eq!(
        queue_put(&old, &paused, User),
        Err(Code::QueueEditNotAllowed)
    );
    for q in [&added, &edited, &duped] {
        assert_eq!(queue_put(&old, q, Admin), Err(Code::QueueEditNotAllowed));
    }
    assert_eq!(queue_put(&old, &stole, Admin), Err(Code::ServerOwnedField));
    assert_eq!(
        queue_put(&old, &removed, Runner(R)),
        Err(Code::RoleNotAllowed)
    );
    // Entry 2 is job 7's child: job 7 may remove it, but nothing else, and job 8 may not.
    assert_eq!(queue_put(&old, &keep(&[1, 3]), Job(JobId(7))), change);
    assert_eq!(
        queue_put(&old, &keep(&[1, 2]), Job(JobId(7))),
        Err(Code::OutOfScope)
    );
    assert_eq!(
        queue_put(&old, &keep(&[1, 3]), Job(JobId(8))),
        Err(Code::OutOfScope)
    );
}

#[test]
fn queue_pop_accounting() {
    let mut q = queue_obj(vec![entry(1, None), entry(2, None)]).spec;
    assert_eq!(q.pops_available(), 0, "the one slot is taken");
    assert!(!q.admits_directly());
    q.concurrency = 3;
    assert_eq!(q.pops_available(), 2);
    assert!(!q.admits_directly(), "entries wait first");
    q.paused = true;
    assert_eq!(q.pops_available(), 0);
    q.entries.clear();
    q.paused = false;
    assert!(q.admits_directly());
    q.concurrency = 1;
    assert!(!q.admits_directly(), "lowered below active: drains");
    assert_eq!(q.pops_available(), 0);
    assert_eq!(q.position(QueueEntryId(1)), None);
}

#[test]
fn would_finish_matches_reconcile() {
    let mut j = job(vec![task("a", &[]), task("b", &["a"])]);
    j.state = running(R);
    assert!(!j.would_finish());
    j.tasks[0].state = failed(TaskFailure::ExitCode { code: 1 });
    assert!(j.would_finish(), "the cascade skips b, so the job fails");
    j.tasks[0].allow_failure = true;
    assert!(!j.would_finish(), "b can still run");

    let mut pending = two_tasks();
    pending.state = JobState::Cancelled {
        runner_id: None,
        started_at: None,
        finished_at: now(),
    };
    assert!(pending.would_finish());
}

// ---------- webhooks ----------

mod webhooks {
    use super::*;
    use crate::api::Ref;
    use crate::webhook::{BodyFormat, Verify, Webhook};

    fn hook(spec: &str) -> Webhook {
        Webhook {
            spec: Ref::Name(spec.into()),
            args: Some("{'ref': body.ref}".into()),
            when: None,
            verify: Verify::Github,
            body_format: BodyFormat::Auto,
            secret_set_at: None,
        }
    }

    fn ok_job() -> &'static str {
        "build"
    }

    fn codes(r: Result<(), ValidationError>) -> Vec<Code> {
        r.err()
            .map(|e| e.violations.iter().map(|v| v.code).collect())
            .unwrap_or_default()
    }

    #[test]
    fn create_checks() {
        assert!(validate_webhook_create("gh", &hook(ok_job())).is_ok());
        assert_eq!(
            codes(validate_webhook_create("GH", &hook(ok_job()))),
            [Code::BadName]
        );
        let mut bad_header = hook(ok_job());
        bad_header.verify = Verify::Token {
            header: "X Token".into(),
        };
        assert_eq!(
            codes(validate_webhook_create("gh", &bad_header)),
            [Code::BadHeaderName]
        );
        let mut claims_secret = hook(ok_job());
        claims_secret.secret_set_at = Some(now());
        assert_eq!(
            codes(validate_webhook_create("gh", &claims_secret)),
            [Code::ServerOwnedField]
        );
    }

    #[test]
    fn update_checks() {
        let old = Object {
            project: None,
            id: crate::ids::WebhookId(5),
            name: "gh".into(),
            version: 3,
            created_at: earlier(),
            updated_at: earlier(),
            derived: Default::default(),
            spec: hook(ok_job()),
        };
        let mut when = old.spec.clone();
        when.when = Some("'x' in body".into());
        assert_eq!(
            validate_webhook_update(&old, "gh", &old.spec, &Actor::Admin),
            Ok(UpdateOutcome::NoOp)
        );
        assert_eq!(
            validate_webhook_update(&old, "gh", &when, &Actor::Admin),
            Ok(UpdateOutcome::Change)
        );
        let code = |r: Result<UpdateOutcome, ValidationError>| r.unwrap_err().code();
        assert_eq!(
            code(validate_webhook_update(&old, "gh", &when, &Actor::User)),
            Code::RoleNotAllowed
        );
        assert_eq!(
            code(validate_webhook_update(&old, "other", &when, &Actor::Admin)),
            Code::ImmutableField
        );
        let mut secret = old.spec.clone();
        secret.secret_set_at = Some(now());
        assert_eq!(
            code(validate_webhook_update(&old, "gh", &secret, &Actor::Admin)),
            Code::ServerOwnedField
        );
        assert_eq!(
            validate_webhook_update(&old, "gh", &secret, &Actor::Server),
            Ok(UpdateOutcome::Change)
        );
    }

    #[test]
    fn webhook_actor_creates_root_jobs_only() {
        let wh = Actor::Webhook(crate::ids::WebhookId(5));
        let mut j = two_tasks();
        assert!(validate_job_create("ci", &j, &wh).is_ok());
        j.parent = Some(JobId(1));
        assert_eq!(
            validate_job_create("ci", &j, &wh).unwrap_err().code(),
            Code::WebhookParent
        );
        let o = obj(two_tasks());
        let mut cancel = o.spec.clone();
        cancel.state = JobState::Cancelled {
            runner_id: None,
            started_at: None,
            finished_at: now(),
        };
        assert_eq!(
            validate_job_update(&o, &o.name, &cancel, &wh)
                .unwrap_err()
                .code(),
            Code::RoleNotAllowed
        );
    }
}

fn waiting(failure: Option<JobFailure>) -> JobState {
    JobState::Waiting {
        runner_id: Some(R),
        started_at: Some(earlier()),
        tasks_finished_at: earlier(),
        failure,
    }
}

#[test]
fn waiting_jobs_cancel_with_cancelled_and_settle_as_server() {
    let old = with_state(two_tasks(), waiting(None));
    let cancelled = JobState::Cancelled {
        runner_id: None,
        started_at: None,
        finished_at: earlier(),
    };
    for actor in [Actor::User, Actor::Job(old.id)] {
        assert_eq!(
            put(&old, actor, |j| j.state = cancelled.clone()),
            Ok(UpdateOutcome::Change)
        );
    }
    assert_eq!(
        code(put(&old, Actor::User, |j| j.state = cancelling(R))),
        Code::WrongCancelForm
    );
    assert_eq!(
        code(put(&old, Actor::Runner(R), |j| j.state = cancelled.clone())),
        Code::NotOwner,
        "nobody owns a waiting job"
    );
    let child_failed = JobState::Failed {
        reason: JobFailure::ChildFailed,
        runner_id: None,
        started_at: None,
        finished_at: earlier(),
    };
    assert_eq!(
        code(put(&old, Actor::Admin, |j| j.state = child_failed.clone())),
        Code::ServerOnlyTransition
    );
    assert_eq!(
        put(&old, Actor::Server, |j| j.state = child_failed.clone()),
        Ok(UpdateOutcome::Change)
    );
    // Only a waiting job fails for its children.
    let run = with_state(two_tasks(), running(R));
    assert_eq!(
        code(put(&run, Actor::Server, |j| j.state = child_failed.clone())),
        Code::IllegalTransition
    );
    assert_eq!(
        put(&run, Actor::Server, |j| j.state = waiting(None)),
        Ok(UpdateOutcome::Change)
    );
}

#[test]
fn waiting_keeps_the_run_and_settles_to_the_worse_outcome() {
    let done = |state| Job {
        state,
        ..two_tasks()
    };
    let succeeded = JobState::Succeeded {
        runner_id: Some(R),
        started_at: Some(earlier()),
        finished_at: earlier(),
    };
    let mut j = done(succeeded.clone());
    j.wait_for_children();
    assert_eq!(j.state, waiting(None));
    assert!(j.state.owner().is_none() && !j.state.is_terminal());
    assert_eq!(j.state.ran_by(), Some(R));

    let mut ok = j.clone();
    assert!(ok.settle(false, now()));
    assert_eq!(
        ok.state,
        JobState::Succeeded {
            runner_id: Some(R),
            started_at: Some(earlier()),
            finished_at: now(),
        }
    );
    let mut child = j.clone();
    child.settle(true, now());
    assert!(matches!(
        child.state,
        JobState::Failed {
            reason: JobFailure::ChildFailed,
            ..
        }
    ));
    // The job's own failure wins over a child's.
    let mut own = done(JobState::Failed {
        reason: JobFailure::TaskFailed,
        runner_id: Some(R),
        started_at: Some(earlier()),
        finished_at: earlier(),
    });
    own.wait_for_children();
    own.settle(true, now());
    assert!(matches!(
        own.state,
        JobState::Failed {
            reason: JobFailure::TaskFailed,
            ..
        }
    ));
    // A cancelled job never waits, and a settled one doesn't settle again.
    let mut c = done(JobState::Cancelled {
        runner_id: None,
        started_at: None,
        finished_at: earlier(),
    });
    c.wait_for_children();
    assert!(c.state.is_terminal());
    assert!(!ok.settle(true, now()));

    // `allow_failure` children don't fail their parent; cancelled ones do.
    let failed = JobState::Failed {
        reason: JobFailure::TaskFailed,
        runner_id: None,
        started_at: None,
        finished_at: earlier(),
    };
    assert!(done(failed.clone()).fails_parent());
    assert!(
        !Job {
            allow_failure: true,
            ..done(failed)
        }
        .fails_parent()
    );
    assert!(c.fails_parent());
    assert!(!done(succeeded).fails_parent());
}

#[test]
fn job_update_cannot_attach_or_change_spec_run() {
    let old = obj(job(vec![task("a", &[])]));
    let mut forged = old.spec.clone();
    forged.spec_run = Some(crate::spec::SpecRunRef {
        spec: crate::ids::JobSpecId(1),
        number: 1,
        revision: 1,
    });
    let err = validate_job_update(&old, &old.name, &forged, &Actor::Admin).unwrap_err();
    assert_eq!(err.code(), Code::ImmutableField);
    assert_eq!(err.violations[0].path, "/spec_run");
}

#[test]
fn provider_url_rejects_userinfo_and_malformed_hosts() {
    use crate::identity::{IdentityProvider, ProviderKind};
    let make = |issuer: &str| IdentityProvider {
        kind: ProviderKind::Oidc {
            issuer: issuer.into(),
            groups_claim: None,
        },
        display_name: "test".into(),
        client_id: "cid".into(),
        extra_scopes: vec![],
        enabled: true,
        default_grant: None,
        secret_set_at: None,
    };
    for bad in [
        "http://localhost:80@evil.com/path",
        "http://[::1]@evil.com/path",
        "http://[::1",
        "https://user:pass@example.com",
        "https://example.com\r\nX-Injected: 1",
        "https://example.com:notaport",
    ] {
        let err = validate_identity_provider_create("p", &make(bad)).unwrap_err();
        assert_eq!(
            err.code(),
            Code::BadProvider,
            "expected rejection for {bad}"
        );
    }
    assert!(validate_identity_provider_create("p", &make("http://localhost:8080")).is_ok());
    assert!(validate_identity_provider_create("p", &make("http://[::1]:8080/oidc")).is_ok());
}

#[test]
fn runner_update_validates_metadata() {
    let old = Object {
        project: None,
        id: R,
        name: "r1".into(),
        version: 1,
        created_at: earlier(),
        updated_at: earlier(),
        spec: Runner {
            metadata: Default::default(),
            last_seen: earlier(),
        },
        derived: Default::default(),
    };
    let mut bad = old.spec.clone();
    bad.metadata.insert(String::new(), serde_json::json!("v"));
    let err = validate_runner_update(&old, &old.name, &bad, &Actor::Runner(R)).unwrap_err();
    assert_eq!(err.code(), Code::TooManyMetadata);
}

#[test]
fn task_globs_stay_in_the_work_dir() {
    let mut j = job(vec![task("a", &[])]);
    j.tasks[0].artifacts = vec!["dist/**/*.wasm".into(), "/etc/passwd".into(), "../x".into()];
    j.tasks[0].junit = vec!["target/[".into(), "junit.xml".into()];
    let err = validate_job_create("job", &j, &Actor::Admin).unwrap_err();
    let at: Vec<(&str, Code)> = err
        .violations
        .iter()
        .map(|v| (v.path.as_str(), v.code))
        .collect();
    assert_eq!(
        at,
        [
            ("/tasks/0/artifacts/1", Code::BadArtifact),
            ("/tasks/0/artifacts/2", Code::BadArtifact),
            ("/tasks/0/junit/0", Code::BadArtifact),
        ]
    );
    j.tasks[0].artifacts = vec!["x".into(); crate::validate::MAX_TASK_GLOBS + 1];
    j.tasks[0].junit.clear();
    let err = validate_job_create("job", &j, &Actor::Admin).unwrap_err();
    assert_eq!(err.violations[0].code, Code::TooMany);
}

// ---------- gates ----------

fn gate(optional: bool) -> Job {
    let mut j = job(vec![]);
    j.gate = Some(
        crate::api::CreateGate {
            program: "def main():\n    return []\n".into(),
            entry: "main".into(),
            values: Default::default(),
            optional,
            timeout_secs: None,
        }
        .into(),
    );
    j
}

fn open() -> JobState {
    JobState::AwaitingInput { since: earlier() }
}

fn cancelled() -> JobState {
    JobState::Cancelled {
        runner_id: None,
        started_at: None,
        finished_at: now(),
    }
}

fn submission() -> crate::Submission {
    crate::Submission {
        args: Default::default(),
        submitted_by: crate::Principal::Token {
            role: "user".into(),
        },
        submitted_at: now(),
    }
}

#[test]
fn a_gate_has_no_tasks_or_anything_about_running_them() {
    assert!(validate_job_spec("ci", &gate(false)).is_ok());
    let refused = |change: fn(&mut Job)| {
        let mut j = gate(true);
        change(&mut j);
        validate_job_spec("ci", &j).unwrap_err().code()
    };
    assert_eq!(refused(|j| j.tasks = two_tasks().tasks), Code::BadGate);
    assert_eq!(refused(|j| j.queue = Some(QueueId(1))), Code::BadGate);
    assert_eq!(refused(|j| j.allow_failure = true), Code::BadGate);
    assert_eq!(refused(|j| j.parent = Some(JobId(1))), Code::BadGate);
    assert_eq!(
        refused(|j| j.runner_selector = crate::RunnerSelector::exact("os", "linux")),
        Code::BadGate
    );
    assert_eq!(
        refused(|j| j.gate.as_mut().unwrap().program.clear()),
        Code::BadGate
    );
    assert_eq!(
        refused(|j| {
            let big = "x".repeat(65 << 10);
            j.gate
                .as_mut()
                .unwrap()
                .values
                .insert("k".into(), big.into());
        }),
        Code::BadGate
    );
    assert_eq!(
        refused(|j| j.gate.as_mut().unwrap().timeout_secs = Some(0)),
        Code::ZeroTimeout
    );
}

#[test]
fn a_job_token_may_leave_only_an_optional_gate_as_a_root() {
    let actor = Actor::Job(JobId(5));
    assert!(validate_job_create("ci", &gate(true), &actor).is_ok());
    let out_of_scope = |j: &Job| validate_job_create("ci", j, &actor).unwrap_err().code();
    assert_eq!(out_of_scope(&gate(false)), Code::OutOfScope);
    assert_eq!(out_of_scope(&two_tasks()), Code::OutOfScope);
}

#[test]
fn a_ready_gate_opens_instead_of_becoming_pending() {
    for from in [JobState::Blocked, JobState::Pending] {
        let mut j = gate(false).with(from);
        assert!(j.apply_readiness(Readiness::Ready, now()));
        assert_eq!(j.state, JobState::AwaitingInput { since: now() });
        assert!(!j.apply_readiness(Readiness::Ready, now()));
    }
    let mut skipped = gate(false).with(JobState::Blocked);
    assert!(skipped.apply_readiness(Readiness::Skip, now()));
    assert!(skipped.state.is_terminal());
}

#[test]
fn a_submitted_gate_waits_for_its_jobs_or_succeeds() {
    let mut waits = gate(false).with(open());
    assert!(waits.submit(submission(), true));
    assert_eq!(waits.state.kind(), crate::JobStateKind::Waiting);
    assert_eq!(waits.gate.as_ref().unwrap().submission, Some(submission()));
    assert!(!waits.submit(submission(), false), "submitted once");
    assert!(waits.settle(true, now()));
    assert!(waits.fails_parent(), "its jobs' failure is its own");

    let mut empty = gate(false).with(open());
    assert!(empty.submit(submission(), false));
    assert_eq!(empty.dep_outcome(), DepOutcome::Satisfied);

    let mut closed = gate(false).with(JobState::Blocked);
    assert!(!closed.submit(submission(), true));
    assert_eq!(closed, gate(false).with(JobState::Blocked));
}

#[test]
fn open_gate_transitions() {
    let old = with_state(gate(false), open());
    let to = |state: JobState, actor: Actor| put(&old, actor, |j| j.state = state);
    assert_eq!(to(cancelled(), Actor::User), Ok(UpdateOutcome::Change));
    // A timeout.
    assert_eq!(to(cancelled(), Actor::Server), Ok(UpdateOutcome::Change));
    assert_eq!(
        code(to(cancelling(R), Actor::User)),
        Code::WrongCancelForm,
        "no runner owns it"
    );
    let succeeded = JobState::Succeeded {
        runner_id: None,
        started_at: None,
        finished_at: now(),
    };
    assert_eq!(
        code(to(succeeded, Actor::User)),
        Code::ServerOnlyTransition,
        "submitting is the only way through"
    );
    assert_eq!(
        code(to(JobState::Pending, Actor::User)),
        Code::IllegalTransition
    );
    assert_eq!(code(to(claimed(R), Actor::Runner(R))), Code::NotOwner);
}

#[test]
fn a_gate_is_immutable_and_may_be_left_out_of_a_put() {
    let old = with_state(gate(false), open());
    let forged = put(&old, Actor::Admin, |j| {
        j.gate.as_mut().unwrap().submission = Some(submission());
    });
    assert_eq!(code(forged), Code::ImmutableField);
    let mut minimal = old.spec.clone();
    minimal.gate = None;
    stamp_job_update(&old.spec, &mut minimal, now());
    assert_eq!(minimal, old.spec);
}
