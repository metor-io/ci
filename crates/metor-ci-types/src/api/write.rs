//! Request bodies that create or replace objects (D33, D34, D59).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{JobId, QueueId, TaskKey};
use crate::job::{Job, JobState};
use crate::object::{Object, Spec};
use crate::selector::RunnerSelector;
use crate::task::{Task, TaskState};
use crate::validate::DEFAULT_JOB_NAME;

/// `POST /jobs`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateJob {
    /// Defaults to `"job"` (D59).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tasks: Vec<CreateTask>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<JobId>,
    /// Filled from a job token by the server when omitted (D59).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<JobId>,
    #[serde(default, skip_serializing_if = "is_default_selector")]
    pub runner_selector: RunnerSelector,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_failure: bool,
    /// Reserved; must be null.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<QueueId>,
    /// If present, must be `pending`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<JobState>,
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
    /// If present, must be `pending`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<TaskState>,
}

fn is_default_selector(s: &RunnerSelector) -> bool {
    *s == RunnerSelector::default()
}

impl CreateJob {
    /// Applies defaults and splits the body into the job name and spec that the validators take.
    /// Omitted states become `pending`; explicit ones are kept so validation can reject them.
    pub fn into_parts(self) -> (String, Job) {
        let name = self.name.unwrap_or_else(|| DEFAULT_JOB_NAME.to_string());
        let job = Job {
            tasks: self.tasks.into_iter().map(Task::from).collect(),
            state: self.state.unwrap_or_default(),
            depends_on: self.depends_on,
            parent: self.parent,
            queue: self.queue,
            runner_selector: self.runner_selector,
            allow_failure: self.allow_failure,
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
            state: t.state.unwrap_or_default(),
        }
    }
}

/// `POST /runners`: registration (D34).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateRunner {
    pub name: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

/// A PUT body: the object, read leniently. `version` is required (428 without it, D33);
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
