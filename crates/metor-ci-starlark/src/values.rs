//! The values Starlark programs build and read: jobs, tasks, input descriptors, and read-only
//! data from outside (payloads, claims, `ctx`).
//!
//! All are immutable Rust data. A job holds its tasks and children by value, so building one
//! copies them, which is fine at CI-pipeline sizes.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use allocative::Allocative;
use metor_ci_types::api::{CreateJob, CreateTask};
use metor_ci_types::spec::Input;
use metor_ci_types::{JobId, RunnerSelector};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use starlark::any::ProvidesStaticType;
use starlark::starlark_simple_value;
use starlark::values::list::AllocList;
use starlark::values::{Heap, StarlarkValue, Value, starlark_value};

/// Hands out keys for jobs, unique within a process, so jobs can name each other in
/// `depends_on`. The output renumbers them from 0, so keys don't depend on what ran before.
static NEXT_KEY: AtomicU64 = AtomicU64::new(1);

/// Maximum number of jobs in a single `job()` tree or spec output.
pub(crate) const MAX_JOB_NODES: usize = 10_000;
/// Maximum parent/child nesting depth of a `job()` tree.
pub(crate) const MAX_JOB_DEPTH: usize = 64;
/// Maximum estimated host memory (in bytes) cloned into a `job()` tree or spec output.
pub(crate) const MAX_JOB_TREE_BYTES: usize = 16 << 20;

/// A job built by `job()`, not yet created.
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct JobValue {
    pub key: u64,
    #[allocative(skip)]
    pub job: CreateJob,
    /// Keys of jobs of the same program this one depends on.
    pub after: Vec<u64>,
    pub children: Vec<JobValue>,
    /// The stage of a plan that made it.
    pub stage: Option<String>,
    /// Total jobs in this subtree (including self).
    pub nodes: usize,
    /// Maximum parent-child depth of this subtree (1 for a leaf).
    pub depth: usize,
    /// Approximate host-heap bytes owned by this subtree.
    pub bytes: usize,
}

impl JobValue {
    pub fn new(
        job: CreateJob,
        after: Vec<u64>,
        children: Vec<JobValue>,
        nodes: usize,
        depth: usize,
        bytes: usize,
    ) -> Self {
        Self {
            key: NEXT_KEY.fetch_add(1, Ordering::Relaxed),
            job,
            after,
            children,
            stage: None,
            nodes,
            depth,
            bytes,
        }
    }

    /// Whether this is an optional gate: a root job that nothing may wait for (D288).
    pub fn is_optional_gate(&self) -> bool {
        self.job.gate.as_ref().is_some_and(|g| g.optional)
    }
}

/// Estimates the host-heap bytes owned by a `CreateTask`.
pub(crate) fn task_bytes(t: &CreateTask) -> usize {
    let mut n = std::mem::size_of::<CreateTask>() + t.id.as_str().len();
    if let Some(name) = &t.name {
        n = n.saturating_add(name.len());
    }
    for (k, v) in &t.env_vars {
        n = n.saturating_add(k.len()).saturating_add(v.len());
    }
    for c in &t.cmds {
        n = n.saturating_add(c.len());
    }
    for d in &t.depends_on {
        n = n.saturating_add(d.as_str().len());
    }
    n
}

impl fmt::Display for JobValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.job.gate.is_some() {
            return write!(f, "gate({:?})", self.job.name.as_deref().unwrap_or("job"));
        }
        write!(
            f,
            "job({:?}, {} tasks)",
            self.job.name.as_deref().unwrap_or("job"),
            self.job.tasks.len()
        )
    }
}

starlark_simple_value!(JobValue);

#[starlark_value(type = "job", skip_vtable)]
impl<'v> StarlarkValue<'v> for JobValue {
    fn get_attr(&self, attribute: &str, heap: Heap<'v>) -> Option<Value<'v>> {
        match attribute {
            "name" => Some(heap.alloc(self.job.name.as_deref().unwrap_or("job"))),
            _ => None,
        }
    }

    fn has_attr(&self, attribute: &str, _heap: Heap<'v>) -> bool {
        attribute == "name"
    }

    fn dir_attr(&self) -> Vec<String> {
        vec!["name".into()]
    }
}

/// What `run()` builds: jobs and the run's metadata (D154).
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct RunValue {
    pub jobs: Vec<JobValue>,
    #[allocative(skip)]
    pub metadata: metor_ci_types::Metadata,
}

impl fmt::Display for RunValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "run({} jobs)", self.jobs.len())
    }
}

starlark_simple_value!(RunValue);

#[starlark_value(type = "run", skip_vtable)]
impl<'v> StarlarkValue<'v> for RunValue {}

/// A task built by `task()`.
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct TaskValue {
    #[allocative(skip)]
    pub task: CreateTask,
    pub bytes: usize,
}

impl TaskValue {
    pub fn new(task: CreateTask) -> Self {
        let bytes = task_bytes(&task);
        Self { task, bytes }
    }
}

impl fmt::Display for TaskValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "task({:?})", self.task.id.as_str())
    }
}

starlark_simple_value!(TaskValue);

#[starlark_value(type = "task", skip_vtable)]
impl<'v> StarlarkValue<'v> for TaskValue {
    fn get_attr(&self, attribute: &str, heap: Heap<'v>) -> Option<Value<'v>> {
        match attribute {
            "id" => Some(heap.alloc(self.task.id.as_str())),
            _ => None,
        }
    }

    fn has_attr(&self, attribute: &str, _heap: Heap<'v>) -> bool {
        attribute == "id"
    }

    fn dir_attr(&self) -> Vec<String> {
        vec!["id".into()]
    }
}

/// A runner selector built by `runner.exact()` and friends.
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct SelectorValue(#[allocative(skip)] pub RunnerSelector);

impl fmt::Display for SelectorValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let json = serde_json::to_string(&self.0).unwrap_or_default();
        write!(f, "runner({json})")
    }
}

starlark_simple_value!(SelectorValue);

#[starlark_value(type = "runner_selector", skip_vtable)]
impl<'v> StarlarkValue<'v> for SelectorValue {}

/// The prefix of an input descriptor's repr. `main`'s documentation shows its defaults by repr,
/// and the server reads inputs back from it.
pub const INPUT_REPR: &str = "input(";

/// An input as its program declares it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Declared {
    pub input: Input,
    /// For a stages input, the function each block calls. It stays in the evaluator: the wire
    /// only says that a block has no spec.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub functions: BTreeMap<String, String>,
}

/// An input descriptor built by `string()`, `choice()` and the rest, used as a default of
/// `main`. Its name comes from the parameter it's the default of.
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct InputValue(#[allocative(skip)] pub Declared);

impl fmt::Display for InputValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let json = serde_json::to_string(&self.0).unwrap_or_default();
        write!(f, "{INPUT_REPR}{json})")
    }
}

starlark_simple_value!(InputValue);

#[starlark_value(type = "input", skip_vtable)]
impl<'v> StarlarkValue<'v> for InputValue {}

/// The default of a parameter that takes a whole form, built by `form()`: the name of the
/// function that returns its fields.
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct FormValue(pub String);

impl FormValue {
    const REPR: &str = "form(";

    /// Reads the function's name back from the value's repr, as [`input_from_repr`] does.
    pub fn from_repr(repr: &str) -> Option<String> {
        let json = repr.strip_prefix(Self::REPR)?.strip_suffix(')')?;
        serde_json::from_str(json).ok()
    }
}

impl fmt::Display for FormValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{})", Self::REPR, Json::from(self.0.as_str()))
    }
}

starlark_simple_value!(FormValue);

#[starlark_value(type = "form", skip_vtable)]
impl<'v> StarlarkValue<'v> for FormValue {}

/// The values a form function reads: those of the fields it returned last. A field without a
/// value, or that it hasn't returned, reads as `None`.
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct Current(#[allocative(skip)] pub serde_json::Map<String, Json>);

impl fmt::Display for Current {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let json = serde_json::to_string(&self.0).unwrap_or_default();
        f.write_str(&json)
    }
}

starlark_simple_value!(Current);

#[starlark_value(type = "values", skip_vtable)]
impl<'v> StarlarkValue<'v> for Current {
    fn get_attr(&self, attribute: &str, heap: Heap<'v>) -> Option<Value<'v>> {
        Some(
            self.0
                .get(attribute)
                .map_or_else(Value::new_none, |v| to_value(heap, v)),
        )
    }

    fn has_attr(&self, _attribute: &str, _heap: Heap<'v>) -> bool {
        true
    }

    fn dir_attr(&self) -> Vec<String> {
        self.0.keys().cloned().collect()
    }
}

/// Reads an input descriptor back from its repr.
pub fn input_from_repr(repr: &str) -> Option<Declared> {
    let json = repr.strip_prefix(INPUT_REPR)?.strip_suffix(')')?;
    serde_json::from_str(json).ok()
}

/// A JSON object from outside the program: a webhook payload, sign-in claims, `ctx`. Fields are
/// read as `x.field` or `x["field"]`; a missing one is an error, and `getattr(x, "f", default)`
/// or `"f" in x` handle optional ones.
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct Data(#[allocative(skip)] pub serde_json::Map<String, Json>);

impl fmt::Display for Data {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let json = serde_json::to_string(&self.0).unwrap_or_default();
        f.write_str(&json)
    }
}

starlark_simple_value!(Data);

#[starlark_value(type = "data", skip_vtable)]
impl<'v> StarlarkValue<'v> for Data {
    fn get_attr(&self, attribute: &str, heap: Heap<'v>) -> Option<Value<'v>> {
        self.0.get(attribute).map(|v| to_value(heap, v))
    }

    fn has_attr(&self, attribute: &str, _heap: Heap<'v>) -> bool {
        self.0.contains_key(attribute)
    }

    fn dir_attr(&self) -> Vec<String> {
        self.0.keys().cloned().collect()
    }

    fn at(&self, index: Value<'v>, heap: Heap<'v>) -> starlark::Result<Value<'v>> {
        let key = index.unpack_str().ok_or_else(|| {
            starlark::Error::new_other(Missing(format!(
                "fields are named by strings, not {}",
                index.get_type()
            )))
        })?;
        self.0
            .get(key)
            .map(|v| to_value(heap, v))
            .ok_or_else(|| starlark::Error::new_other(Missing(format!("no field {key:?}"))))
    }

    fn is_in(&self, other: Value<'v>) -> starlark::Result<bool> {
        Ok(other.unpack_str().is_some_and(|k| self.0.contains_key(k)))
    }

    fn length(&self) -> starlark::Result<i32> {
        Ok(i32::try_from(self.0.len()).unwrap_or(i32::MAX))
    }

    fn to_bool(&self) -> bool {
        !self.0.is_empty()
    }

    fn equals(&self, other: Value<'v>) -> starlark::Result<bool> {
        Ok(Data::from_value(other).is_some_and(|o| self.0 == o.0))
    }
}

/// A missing field or a bad index into [`Data`].
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Missing(String);

/// A JSON value as a Starlark value: objects become [`Data`], arrays lists, and scalars the
/// matching Starlark type.
pub fn to_value<'v>(heap: Heap<'v>, v: &Json) -> Value<'v> {
    match v {
        Json::Null => Value::new_none(),
        Json::Bool(b) => Value::new_bool(*b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => heap.alloc(i),
            None => heap.alloc(n.as_f64().unwrap_or(f64::NAN)),
        },
        Json::String(s) => heap.alloc(s.as_str()),
        Json::Array(items) => {
            let items: Vec<Value<'v>> = items.iter().map(|i| to_value(heap, i)).collect();
            heap.alloc(AllocList(items))
        }
        Json::Object(map) => heap.alloc(Data(map.clone())),
    }
}

/// An existing job named in `depends_on` by id, rather than a job of the same program.
pub fn job_id(v: Value) -> Option<JobId> {
    use starlark::values::UnpackValue;
    i64::unpack_value(v)
        .ok()
        .flatten()
        .filter(|&i| i > 0)
        .map(JobId)
}
