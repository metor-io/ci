use std::collections::BTreeSet;

use super::names::{validate_addressable_name, validate_job_name};
use super::spec::MAX_PROGRAM;
use super::{ValidationError, Violation, validate_task_graph};
use crate::actor::{Actor, RunnerCreator};
use crate::codes::Code;
use crate::gate::Gate;
use crate::job::{Job, JobState};
use crate::queue::{DEFAULT_CONCURRENCY, MAX_CONCURRENCY, Queue};
use crate::runner::Runner;
use crate::selector::RunnerSelector;
use crate::task::{Task, TaskState};

/// The job name used when a create omits one.
pub const DEFAULT_JOB_NAME: &str = "job";

const MAX_TASKS: usize = 500;
const MAX_CMDS: usize = 1000;
const MAX_TASK_NAME: usize = 256;
const MAX_GATE_VALUES: usize = 64 << 10;
const MAX_JOB_DEPS: usize = 500;
const MAX_SELECTOR_DEPTH: usize = 16;
const MAX_SELECTOR_NODES: usize = 256;
const MAX_METADATA_KEYS: usize = 64;
const MAX_METADATA_KEY_LEN: usize = 64;
const RESERVED_ENV_PREFIX: &str = "METOR_CI_";

/// Shape checks that need no actor. The CLI runs these locally before POSTing, so a bad job file
/// fails with the same codes the server would send.
pub fn validate_job_spec(name: &str, job: &Job) -> Result<(), ValidationError> {
    ValidationError::check(job_spec_violations(name, job))
}

/// Actor checks plus [`validate_job_spec`]. The server fills `parent` for job tokens before
/// calling this, and checks that the parent and the dependencies exist itself.
pub fn validate_job_create(name: &str, job: &Job, actor: &Actor) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    match actor {
        Actor::Admin | Actor::User | Actor::Server => {}
        Actor::Webhook(_) if job.parent.is_none() => {}
        Actor::Webhook(_) => v.push(Violation::new(
            "/parent",
            Code::WebhookParent,
            "webhook jobs are root jobs",
        )),
        Actor::Job(n) if job.parent == Some(*n) => {}
        // An optional gate runs nothing until a person submits it, so a job may leave one behind
        // as a root (D291).
        Actor::Job(_) if job.is_optional_gate() && job.parent.is_none() => {}
        Actor::Job(n) => v.push(Violation::new(
            "/parent",
            Code::OutOfScope,
            format!("job tokens may only create children of job {n}"),
        )),
        Actor::Runner(_) => v.push(Violation::new(
            "",
            Code::RoleNotAllowed,
            "runners may not create jobs",
        )),
    }
    v.extend(job_spec_violations(name, job));
    ValidationError::check(v)
}

/// Checks a runner registration: the name (and that a runner token registers only its own) and
/// the metadata limits.
pub fn validate_runner_create(
    name: &str,
    runner: &Runner,
    creator: RunnerCreator<'_>,
) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    if let RunnerCreator::Runner { bound_name } = creator
        && bound_name != name
    {
        v.push(Violation::new(
            "/name",
            Code::OutOfScope,
            format!("this token may only register runner {bound_name:?}"),
        ));
    }
    v.extend(validate_addressable_name(name));
    v.extend(metadata_violation(&runner.metadata));
    ValidationError::check(v)
}

/// Checks runner metadata key count and key lengths.
pub(crate) fn metadata_violation(
    metadata: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Option<Violation> {
    if metadata.len() > MAX_METADATA_KEYS
        || metadata
            .keys()
            .any(|k| k.is_empty() || k.chars().count() > MAX_METADATA_KEY_LEN)
    {
        return Some(Violation::new(
            "/metadata",
            Code::TooManyMetadata,
            "at most 64 keys of 1-64 characters",
        ));
    }
    None
}

/// Checks a new queue: its name and concurrency, and that it starts with no entries and no
/// active jobs.
pub fn validate_queue_create(name: &str, queue: &Queue) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    v.extend(validate_addressable_name(name));
    v.extend(concurrency_violation(queue.concurrency));
    if !queue.entries.is_empty() {
        v.push(Violation::new(
            "/entries",
            Code::ServerOwnedField,
            "queues start empty; enqueue by creating jobs with `queue` set",
        ));
    }
    if !queue.active.is_empty() {
        v.push(Violation::new(
            "/active",
            Code::ServerOwnedField,
            "active is maintained by the server",
        ));
    }
    ValidationError::check(v)
}

/// `concurrency` is within `1..=MAX_CONCURRENCY`.
pub(super) fn concurrency_violation(c: u32) -> Option<Violation> {
    (!(DEFAULT_CONCURRENCY..=MAX_CONCURRENCY).contains(&c)).then(|| {
        Violation::new(
            "/concurrency",
            Code::BadConcurrency,
            format!("concurrency {c} is outside 1..={MAX_CONCURRENCY}"),
        )
    })
}

fn job_spec_violations(name: &str, job: &Job) -> Vec<Violation> {
    let mut v = Vec::new();
    if let Some(problem) = job.metadata.problem() {
        v.push(Violation::new("/metadata", Code::BadMetadata, problem));
    }
    v.extend(validate_job_name(name));
    if job.state != JobState::Pending {
        v.push(Violation::new(
            "/state",
            Code::NonPendingInitialState,
            "create jobs as pending",
        ));
    }
    if job.queue.is_some() && !job.depends_on.is_empty() {
        v.push(Violation::new(
            "/depends_on",
            Code::QueueWithDependsOn,
            "a job in a queue can't have depends_on",
        ));
    }
    if let Some(gate) = &job.gate {
        gate_violations(job, gate, &mut v);
    }
    match job.tasks.len() {
        0 if job.gate.is_some() => {}
        0 => v.push(Violation::new(
            "/tasks",
            Code::NoTasks,
            "a job needs at least one task",
        )),
        n if n > MAX_TASKS => v.push(Violation::new(
            "/tasks",
            Code::TooMany,
            format!("{n} tasks; the limit is {MAX_TASKS}"),
        )),
        _ => {}
    }
    for (i, t) in job.tasks.iter().enumerate() {
        task_violations(i, t, &mut v);
    }
    v.extend(validate_task_graph(&job.tasks));
    if job.depends_on.len() > MAX_JOB_DEPS {
        v.push(Violation::new(
            "/depends_on",
            Code::TooMany,
            format!(
                "{} dependencies; the limit is {MAX_JOB_DEPS}",
                job.depends_on.len()
            ),
        ));
    }
    let mut seen = BTreeSet::new();
    for (j, d) in job.depends_on.iter().enumerate() {
        if !seen.insert(d) {
            v.push(Violation::new(
                format!("/depends_on/{j}"),
                Code::DuplicateDependency,
                format!("job {d} is listed twice"),
            ));
        }
    }
    v.extend(selector_violation(&job.runner_selector));
    v
}

/// A gate only asks: what its submission runs is for the jobs it creates to say.
fn gate_violations(job: &Job, gate: &Gate, v: &mut Vec<Violation>) {
    let mut bad = |path: &str, msg: String| v.push(Violation::new(path, Code::BadGate, msg));
    if !job.tasks.is_empty() {
        bad("/tasks", "a job has either tasks or a gate".into());
    }
    if job.queue.is_some() {
        bad("/queue", "a gate can't join a queue".into());
    }
    if job.runner_selector != RunnerSelector::default() {
        bad("/runner_selector", "no runner runs a gate".into());
    }
    if job.allow_failure {
        bad(
            "/allow_failure",
            "a gate can't allow failure; make it optional".into(),
        );
    }
    if gate.optional && job.parent.is_some() {
        bad("/parent", "an optional gate is a root job".into());
    }
    if gate.program.trim().is_empty() || gate.program.len() > MAX_PROGRAM {
        bad(
            "/gate/program",
            format!("programs are 1 byte to {} KiB", MAX_PROGRAM >> 10),
        );
    }
    if gate.entry.is_empty() {
        bad("/gate/entry", "name the function to call".into());
    }
    if serde_json::to_string(&gate.values).map_or(true, |s| s.len() > MAX_GATE_VALUES) {
        bad(
            "/gate/values",
            format!("values are at most {} KiB", MAX_GATE_VALUES >> 10),
        );
    }
    if gate.timeout_secs == Some(0) {
        v.push(Violation::new(
            "/gate/timeout_secs",
            Code::ZeroTimeout,
            "timeout_secs must be positive",
        ));
    }
}

fn task_violations(i: usize, t: &Task, v: &mut Vec<Violation>) {
    if let Some(problem) = t.metadata.problem() {
        v.push(Violation::new(
            format!("/tasks/{i}/metadata"),
            Code::BadMetadata,
            problem,
        ));
    }
    let at = |field: &str| format!("/tasks/{i}/{field}");
    if t.state != TaskState::Pending {
        v.push(Violation::new(
            at("state"),
            Code::NonPendingInitialState,
            "create tasks as pending",
        ));
    }
    match t.cmds.len() {
        0 => v.push(Violation::new(
            at("cmds"),
            Code::EmptyCmds,
            "a task needs at least one command",
        )),
        n if n > MAX_CMDS => v.push(Violation::new(
            at("cmds"),
            Code::TooMany,
            format!("{n} commands; the limit is {MAX_CMDS}"),
        )),
        _ => {}
    }
    if t.name
        .as_ref()
        .is_some_and(|n| n.chars().count() > MAX_TASK_NAME)
    {
        v.push(Violation::new(
            at("name"),
            Code::TooLong,
            format!("task names are at most {MAX_TASK_NAME} characters"),
        ));
    }
    super::artifact::check_globs(&at("artifacts"), &t.artifacts, v);
    super::artifact::check_globs(&at("junit"), &t.junit, v);
    if t.timeout_secs == Some(0) {
        v.push(Violation::new(
            at("timeout_secs"),
            Code::ZeroTimeout,
            "timeout_secs must be positive",
        ));
    }
    for key in t.env_vars.keys() {
        let path = format!(
            "/tasks/{i}/env_vars/{}",
            key.replace('~', "~0").replace('/', "~1")
        );
        if !is_env_key(key) {
            v.push(Violation::new(
                path,
                Code::BadEnvKey,
                format!("invalid env var name {key:?}"),
            ));
        } else if key.starts_with(RESERVED_ENV_PREFIX) {
            v.push(Violation::new(
                path,
                Code::ReservedEnvPrefix,
                format!("{key} is set by the runner"),
            ));
        }
    }
}

fn is_env_key(k: &str) -> bool {
    let b = k.as_bytes();
    b.first()
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn selector_violation(s: &RunnerSelector) -> Option<Violation> {
    let too_complex = s.depth() > MAX_SELECTOR_DEPTH
        || s.node_count() > MAX_SELECTOR_NODES
        || s.keys().iter().any(|k| k.is_empty());
    too_complex.then(|| {
        Violation::new(
            "/runner_selector",
            Code::SelectorTooComplex,
            "selectors allow depth <= 16, <= 256 nodes, and non-empty keys",
        )
    })
}
