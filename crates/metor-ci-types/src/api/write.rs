//! Request bodies that create or replace objects.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::Ref;
use crate::gate::Gate;
use crate::ids::{JobId, QueueEntryId, QueueId, TaskKey};
use crate::job::{Job, JobState};
use crate::object::{Object, Spec};
use crate::queue::Queue;
use crate::selector::RunnerSelector;
use crate::task::{Task, TaskState};
use crate::validate::DEFAULT_JOB_NAME;

/// `POST /jobs`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateJob {
    /// Defaults to `"job"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Required unless `gate` is set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<CreateTask>,
    /// Makes the job a gate instead of a set of tasks (D279).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<CreateGate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<JobId>,
    /// Filled from a job token by the server when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<JobId>,
    #[serde(default, skip_serializing_if = "is_default_selector")]
    pub runner_selector: RunnerSelector,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_failure: bool,
    /// The queue to run the job in, by id or name. The job is created at once if the queue
    /// has a free slot and nothing waiting; otherwise it is enqueued and the server answers 202
    /// with an [`Enqueued`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<Ref<Queue>>,
    /// If present, must be `pending`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<JobState>,
    /// Labels such as a commit or a link (plan 16, D150).
    #[serde(default, skip_serializing_if = "crate::metadata::Metadata::is_empty")]
    pub metadata: crate::metadata::Metadata,
}

/// The gate of a [`CreateJob`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateGate {
    pub program: String,
    /// The program's function to call with the submission. Defaults to `main`.
    #[serde(default = "default_entry")]
    pub entry: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub values: Map<String, Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

fn default_entry() -> String {
    "main".into()
}

/// The server fills in `inputs`, which it reads from the program.
impl From<CreateGate> for Gate {
    fn from(g: CreateGate) -> Self {
        Gate {
            program: g.program,
            entry: g.entry,
            inputs: Vec::new(),
            dynamic: false,
            values: g.values,
            optional: g.optional,
            timeout_secs: g.timeout_secs,
            prefill: None,
            submission: None,
        }
    }
}

/// The request that asks the same question again.
impl From<&Gate> for CreateGate {
    fn from(g: &Gate) -> Self {
        CreateGate {
            program: g.program.clone(),
            entry: g.entry.clone(),
            values: g.values.clone(),
            optional: g.optional,
            timeout_secs: g.timeout_secs,
        }
    }
}

/// One task of a [`CreateJob`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateTask {
    pub id: TaskKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env_vars: BTreeMap<String, String>,
    pub cmds: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<TaskKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_failure: bool,
    /// Globs of files to upload as artifacts when the task ends (plan 20 §3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    /// Globs of JUnit XML reports to upload as test reports (D186).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub junit: Vec<String>,
    /// If present, must be `pending`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<TaskState>,
    /// Labels such as a commit or a link (plan 16, D150).
    #[serde(default, skip_serializing_if = "crate::metadata::Metadata::is_empty")]
    pub metadata: crate::metadata::Metadata,
}

fn is_default_selector(s: &RunnerSelector) -> bool {
    *s == RunnerSelector::default()
}

impl CreateJob {
    /// The queue's id, if the body names its queue by id.
    pub fn queue_id(&self) -> Option<QueueId> {
        match self.queue {
            Some(Ref::Id(id)) => Some(id),
            _ => None,
        }
    }

    /// Applies defaults and splits the body into the job name and spec that the validators take.
    /// Omitted states become `pending`; explicit ones are kept so validation can reject them.
    ///
    /// The spec stores the queue as an id, so a queue named by name must first be resolved to
    /// [`Ref::Id`]; an unresolved name leaves `queue` empty. Server-set fields start empty.
    pub fn into_parts(self) -> (String, Job) {
        let queue = self.queue_id();
        let name = self.name.unwrap_or_else(|| DEFAULT_JOB_NAME.to_string());
        let job = Job {
            tasks: self.tasks.into_iter().map(Task::from).collect(),
            gate: self.gate.map(Gate::from),
            state: self.state.unwrap_or_default(),
            depends_on: self.depends_on,
            parent: self.parent,
            queue,
            queue_entry: None,
            enqueued_at: None,
            trigger: None,
            created_by: None,
            spec_run: None,
            runner_selector: self.runner_selector,
            allow_failure: self.allow_failure,
            metadata: self.metadata,
            subtree: None,
        };
        (name, job)
    }
}

/// An omitted state becomes `pending`; an explicit one is kept so validation can reject it.
impl From<CreateTask> for Task {
    fn from(t: CreateTask) -> Self {
        Task {
            id: t.id,
            name: t.name,
            env_vars: t.env_vars,
            cmds: t.cmds,
            depends_on: t.depends_on,
            timeout_secs: t.timeout_secs,
            allow_failure: t.allow_failure,
            artifacts: t.artifacts,
            junit: t.junit,
            metadata: t.metadata,
            state: t.state.unwrap_or_default(),
        }
    }
}

/// `POST /runners`: registration.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateRunner {
    pub name: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

/// `POST /queues`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateQueue {
    pub name: String,
    #[serde(default = "default_concurrency")]
    pub concurrency: u32,
    #[serde(default)]
    pub paused: bool,
}

fn default_concurrency() -> u32 {
    crate::queue::DEFAULT_CONCURRENCY
}

impl CreateQueue {
    /// Splits the body into the queue name and an empty queue.
    pub fn into_parts(self) -> (String, Queue) {
        let queue = Queue {
            concurrency: self.concurrency,
            paused: self.paused,
            ..Queue::default()
        };
        (self.name, queue)
    }
}

/// The 202 body of a `POST /jobs` whose job was enqueued rather than created.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Enqueued {
    pub queue_id: QueueId,
    pub entry_id: QueueEntryId,
    /// 1-based position in the queue when it was enqueued.
    pub position: u32,
}

/// A PUT body: the object, read leniently. `version` is required (428 without it);
/// `created_at`, `updated_at` and `derived` are ignored.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(bound = "")]
pub struct Put<T: Spec> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<T::Id>,
    /// If present, must equal the stored name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i64>,
    #[serde(flatten)]
    pub spec: T,
}

impl<T: Spec> From<&Object<T>> for Put<T> {
    fn from(o: &Object<T>) -> Self {
        Self {
            id: Some(o.id),
            name: Some(o.name.clone()),
            version: Some(o.version),
            spec: o.spec.clone(),
        }
    }
}
