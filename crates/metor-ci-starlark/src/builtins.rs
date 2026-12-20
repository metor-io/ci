//! The builtins every program gets: `job()`, `task()`, `run()`, the `runner` selector
//! helpers, and the input builtins `string()`, `integer()`, `number()`, `boolean()`, `choice()`
//! and `choices()`.

// Each parameter of a builtin is one of its Starlark keyword arguments, and the module's
// macro generates the functions, so the allowance is module-wide.
#![allow(clippy::too_many_arguments)]

use std::collections::BTreeMap;

use metor_ci_types::api::{CreateJob, CreateTask, Ref};
use metor_ci_types::spec::{Input, InputKind};
use metor_ci_types::{Metadata, Queue, RunnerSelector, TaskKey};
use serde_json::Value as Json;
use starlark::environment::GlobalsBuilder;
use starlark::starlark_module;
use starlark::values::Value;
use starlark::values::list::ListRef;
use starlark::values::tuple::{TupleRef, UnpackTuple};

use crate::values::{InputValue, JobValue, RunValue, SelectorValue, TaskValue, job_id};

/// A builtin's argument was wrong.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BadArgument(pub String);

fn bad(msg: impl Into<String>) -> anyhow::Error {
    BadArgument(msg.into()).into()
}

/// The items of a list or tuple, or `v` alone for anything else.
fn items(v: Value) -> Vec<Value> {
    if let Some(list) = ListRef::from_value(v) {
        return list.content().to_vec();
    }
    if let Some(tuple) = TupleRef::from_value(v) {
        return tuple.content().to_vec();
    }
    vec![v]
}

/// A string, or a list of strings.
fn strings(v: Value, what: &str) -> anyhow::Result<Vec<String>> {
    items(v)
        .into_iter()
        .map(|i| {
            i.unpack_str()
                .map(str::to_owned)
                .ok_or_else(|| bad(format!("{what} must be strings, not {}", i.get_type())))
        })
        .collect()
}

/// A value as JSON, for defaults and selector values.
fn json(v: Value) -> anyhow::Result<Json> {
    v.to_json_value()
        .map_err(|e| bad(format!("{} can't be used here: {e}", v.get_type())))
}

/// A `metadata = {...}` argument, checked like any object's metadata (D154).
fn metadata_arg(v: Option<Value>, of: &str) -> anyhow::Result<Metadata> {
    let Some(v) = v.filter(|v| !v.is_none()) else {
        return Ok(Metadata::default());
    };
    let Json::Object(map) = json(v)? else {
        return Err(bad(format!("{of} metadata must be a dict")));
    };
    let m = Metadata(map.into_iter().collect());
    match m.problem() {
        Some(p) => Err(bad(format!("{of} metadata: {p}"))),
        None => Ok(m),
    }
}

fn task_key(id: &str) -> anyhow::Result<TaskKey> {
    TaskKey::new(id).map_err(|e| bad(format!("task id {id:?}: {e}")))
}

/// An input descriptor, its default checked against its own rules.
fn input(
    kind: InputKind,
    default: Option<Json>,
    description: Option<&str>,
) -> anyhow::Result<InputValue> {
    let mut input = Input {
        name: String::new(),
        kind,
        default: None,
        description: description.map(str::to_owned),
    };
    if let Some(d) = default.filter(|d| !d.is_null()) {
        let d = input
            .check(Some(&d))
            .map_err(|e| bad(format!("the default {d} {e}")))?;
        input.default = Some(d);
    }
    Ok(InputValue(input))
}

#[starlark_module]
pub fn builtins(builder: &mut GlobalsBuilder) {
    /// Quotes `s` as one POSIX shell word, so a value from a payload can go into `cmds` safely:
    /// `it's` becomes `'it'\''s'`.
    fn shell_quote(s: &str) -> anyhow::Result<String> {
        Ok(format!("'{}'", s.replace('\'', r"'\''")))
    }

    /// A task: `cmds` (a string or a list of strings) run as one bash script in the job's work
    /// directory. `depends_on` names other tasks of the same job by id. `artifacts` and `junit`
    /// are globs, relative to the work directory, of files and JUnit reports the runner uploads
    /// when the task ends.
    fn task<'v>(
        id: &str,
        cmds: Value<'v>,
        #[starlark(require = named)] depends_on: Option<Value<'v>>,
        #[starlark(require = named)] env: Option<Value<'v>>,
        #[starlark(require = named)] name: Option<&str>,
        #[starlark(require = named)] timeout: Option<i32>,
        #[starlark(require = named, default = false)] allow_failure: bool,
        #[starlark(require = named)] metadata: Option<Value<'v>>,
        #[starlark(require = named)] artifacts: Option<Value<'v>>,
        #[starlark(require = named)] junit: Option<Value<'v>>,
    ) -> anyhow::Result<TaskValue> {
        let depends_on = match depends_on {
            Some(d) => strings(d, "task depends_on")?
                .iter()
                .map(|k| task_key(k))
                .collect::<anyhow::Result<_>>()?,
            None => Vec::new(),
        };
        let env_vars = match env {
            Some(e) => match json(e)? {
                Json::Object(map) => map
                    .into_iter()
                    .map(|(k, v)| {
                        let v = match v {
                            Json::String(s) => s,
                            Json::Number(_) | Json::Bool(_) => v.to_string(),
                            other => {
                                return Err(bad(format!("env {k} must be a string, not {other}")));
                            }
                        };
                        Ok((k, v))
                    })
                    .collect::<anyhow::Result<BTreeMap<_, _>>>()?,
                _ => return Err(bad("env must be a dict of strings")),
            },
            None => BTreeMap::new(),
        };
        let timeout_secs = match timeout {
            Some(t) if t <= 0 => return Err(bad("timeout must be a positive number of seconds")),
            Some(t) => Some(u64::try_from(t).unwrap_or_default()),
            None => None,
        };
        Ok(TaskValue::new(CreateTask {
            metadata: metadata_arg(metadata, &format!("task {id:?}"))?,
            id: task_key(id)?,
            name: name.map(str::to_owned),
            env_vars,
            cmds: strings(cmds, "cmds")?,
            depends_on,
            timeout_secs,
            allow_failure,
            artifacts: artifacts.map_or(Ok(Vec::new()), |a| strings(a, "artifacts"))?,
            junit: junit.map_or(Ok(Vec::new()), |j| strings(j, "junit"))?,
            state: None,
        }))
    }

    /// A run of jobs with metadata of its own, such as the commit it builds. `main`
    /// returns this, or the jobs alone.
    fn run<'v>(
        jobs: Value<'v>,
        #[starlark(require = named)] metadata: Option<Value<'v>>,
    ) -> anyhow::Result<RunValue> {
        let job_refs = items(jobs)
            .into_iter()
            .map(|j| {
                JobValue::from_value(j)
                    .ok_or_else(|| bad(format!("run takes job() values, not {}", j.get_type())))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut total_nodes = 0usize;
        let mut total_bytes = 0usize;
        for j in &job_refs {
            total_nodes = total_nodes.saturating_add(j.nodes);
            if total_nodes > crate::values::MAX_JOB_NODES {
                return Err(bad(format!(
                    "run exceeds maximum of {} jobs",
                    crate::values::MAX_JOB_NODES
                )));
            }
            total_bytes = total_bytes.saturating_add(j.bytes);
            if total_bytes > crate::values::MAX_JOB_TREE_BYTES {
                return Err(bad(format!(
                    "run exceeds maximum size of {} bytes",
                    crate::values::MAX_JOB_TREE_BYTES
                )));
            }
        }
        Ok(RunValue {
            jobs: job_refs.into_iter().cloned().collect(),
            metadata: metadata_arg(metadata, "run")?,
        })
    }

    /// A job: a DAG of `tasks` that one runner runs. `depends_on` takes jobs of the same
    /// program, or ids of jobs that already exist; `children` are created as its child jobs.
    fn job<'v>(
        name: &str,
        tasks: Value<'v>,
        #[starlark(require = named)] depends_on: Option<Value<'v>>,
        #[starlark(require = named)] children: Option<Value<'v>>,
        #[starlark(require = named)] runner: Option<Value<'v>>,
        #[starlark(require = named)] queue: Option<&str>,
        #[starlark(require = named, default = false)] allow_failure: bool,
        #[starlark(require = named)] metadata: Option<Value<'v>>,
    ) -> anyhow::Result<JobValue> {
        let task_refs = items(tasks)
            .into_iter()
            .map(|t| {
                TaskValue::from_value(t).ok_or_else(|| {
                    bad(format!("tasks must be task() values, not {}", t.get_type()))
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let (mut after, mut existing) = (Vec::new(), Vec::new());
        for d in depends_on.map(items).unwrap_or_default() {
            if let Some(j) = JobValue::from_value(d) {
                after.push(j.key);
            } else if let Some(id) = job_id(d) {
                existing.push(id);
            } else {
                return Err(bad(format!(
                    "depends_on takes job() values or job ids, not {}",
                    d.get_type()
                )));
            }
        }
        let child_refs = children
            .map(items)
            .unwrap_or_default()
            .into_iter()
            .map(|c| {
                JobValue::from_value(c).ok_or_else(|| {
                    bad(format!(
                        "children must be job() values, not {}",
                        c.get_type()
                    ))
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let depth = child_refs
            .iter()
            .map(|c| c.depth)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        if depth > crate::values::MAX_JOB_DEPTH {
            return Err(bad(format!(
                "job nesting exceeds maximum depth of {}",
                crate::values::MAX_JOB_DEPTH
            )));
        }
        let nodes = child_refs
            .iter()
            .fold(1usize, |acc, c| acc.saturating_add(c.nodes));
        if nodes > crate::values::MAX_JOB_NODES {
            return Err(bad(format!(
                "job tree exceeds maximum of {} jobs",
                crate::values::MAX_JOB_NODES
            )));
        }
        let mut bytes = std::mem::size_of::<JobValue>()
            .saturating_add(name.len())
            .saturating_add(queue.map_or(0, str::len))
            .saturating_add(after.len().saturating_mul(std::mem::size_of::<u64>()))
            .saturating_add(
                existing
                    .len()
                    .saturating_mul(std::mem::size_of::<metor_ci_types::JobId>()),
            );
        for t in &task_refs {
            bytes = bytes.saturating_add(t.bytes);
        }
        for c in &child_refs {
            bytes = bytes.saturating_add(c.bytes);
        }
        if bytes > crate::values::MAX_JOB_TREE_BYTES {
            return Err(bad(format!(
                "job tree exceeds maximum size of {} bytes",
                crate::values::MAX_JOB_TREE_BYTES
            )));
        }
        let tasks = task_refs.into_iter().map(|t| t.task.clone()).collect();
        let children = child_refs.into_iter().cloned().collect();
        let runner_selector = match runner {
            None => RunnerSelector::default(),
            Some(r) if r.is_none() => RunnerSelector::default(),
            Some(r) => SelectorValue::from_value(r)
                .map(|s| s.0.clone())
                .ok_or_else(|| bad("runner takes runner.exact(), runner.contains(), runner.all() or runner.any()"))?,
        };
        Ok(JobValue::new(
            CreateJob {
                metadata: metadata_arg(metadata, &format!("job {name:?}"))?,
                name: Some(name.to_owned()),
                tasks,
                gate: None,
                depends_on: existing,
                parent: None,
                runner_selector,
                allow_failure,
                queue: queue.map(Ref::<Queue>::parse),
                state: None,
            },
            after,
            children,
            nodes,
            depth,
            bytes,
        ))
    }

    /// A string input. `None` as the default makes it required.
    fn string<'v>(
        default: Option<Value<'v>>,
        #[starlark(require = named)] description: Option<&str>,
        #[starlark(require = named, default = false)] multiline: bool,
        #[starlark(require = named)] pattern: Option<&str>,
    ) -> anyhow::Result<InputValue> {
        if let Some(p) = pattern {
            regex::Regex::new(p).map_err(|e| bad(format!("pattern {p:?}: {e}")))?;
        }
        input(
            InputKind::String {
                multiline,
                pattern: pattern.map(str::to_owned),
            },
            default.map(json).transpose()?,
            description,
        )
    }

    /// A whole-number input, optionally bounded.
    fn integer<'v>(
        default: Option<Value<'v>>,
        #[starlark(require = named)] description: Option<&str>,
        #[starlark(require = named)] min: Option<i32>,
        #[starlark(require = named)] max: Option<i32>,
    ) -> anyhow::Result<InputValue> {
        if let (Some(lo), Some(hi)) = (min, max)
            && lo > hi
        {
            return Err(bad("min cannot be greater than max"));
        }
        input(
            InputKind::Integer {
                min: min.map(i64::from),
                max: max.map(i64::from),
            },
            default.map(json).transpose()?,
            description,
        )
    }

    /// A number input, optionally bounded.
    fn number<'v>(
        default: Option<Value<'v>>,
        #[starlark(require = named)] description: Option<&str>,
        #[starlark(require = named)] min: Option<Value<'v>>,
        #[starlark(require = named)] max: Option<Value<'v>>,
    ) -> anyhow::Result<InputValue> {
        let bound = |v: Option<Value>| -> anyhow::Result<Option<f64>> {
            let n = v
                .map(|v| {
                    json(v)?
                        .as_f64()
                        .ok_or_else(|| bad("min and max must be numbers"))
                })
                .transpose()?;
            if n.is_some_and(|x| !x.is_finite()) {
                return Err(bad("min and max must be finite numbers"));
            }
            Ok(n)
        };
        let (min, max) = (bound(min)?, bound(max)?);
        if let (Some(lo), Some(hi)) = (min, max)
            && lo > hi
        {
            return Err(bad("min cannot be greater than max"));
        }
        input(
            InputKind::Number { min, max },
            default.map(json).transpose()?,
            description,
        )
    }

    /// A true/false input, shown as a checkbox.
    fn boolean(
        #[starlark(default = false)] default: bool,
        #[starlark(require = named)] description: Option<&str>,
    ) -> anyhow::Result<InputValue> {
        input(InputKind::Boolean, Some(Json::Bool(default)), description)
    }

    /// One of `options`, shown as a dropdown.
    fn choice<'v>(
        options: Value<'v>,
        #[starlark(require = named)] default: Option<&str>,
        #[starlark(require = named)] description: Option<&str>,
    ) -> anyhow::Result<InputValue> {
        let options = strings(options, "options")?;
        if options.is_empty() {
            return Err(bad("a choice needs at least one option"));
        }
        input(
            InputKind::Choice { options },
            default.map(|d| Json::String(d.to_owned())),
            description,
        )
    }

    /// Any subset of `options`, shown as a multi-select.
    fn choices<'v>(
        options: Value<'v>,
        #[starlark(require = named)] default: Option<Value<'v>>,
        #[starlark(require = named)] description: Option<&str>,
    ) -> anyhow::Result<InputValue> {
        let options = strings(options, "options")?;
        let default = match default {
            Some(d) => json(d)?,
            None => Json::Array(Vec::new()),
        };
        input(InputKind::Choices { options }, Some(default), description)
    }
}

#[starlark_module]
pub fn runner_members(builder: &mut GlobalsBuilder) {
    /// Runners whose metadata `key` equals `value`.
    fn exact<'v>(key: &str, value: Value<'v>) -> anyhow::Result<SelectorValue> {
        Ok(SelectorValue(RunnerSelector::exact(key, json(value)?)))
    }

    /// Runners whose metadata `key` (a list, or a string) contains `value`.
    fn contains<'v>(key: &str, value: Value<'v>) -> anyhow::Result<SelectorValue> {
        Ok(SelectorValue(RunnerSelector::contains(key, json(value)?)))
    }

    /// Runners matching every selector.
    fn all<'v>(
        #[starlark(args)] selectors: UnpackTuple<Value<'v>>,
    ) -> anyhow::Result<SelectorValue> {
        Ok(SelectorValue(RunnerSelector::all(selectors_of(selectors)?)))
    }

    /// Runners matching at least one selector.
    fn any<'v>(
        #[starlark(args)] selectors: UnpackTuple<Value<'v>>,
    ) -> anyhow::Result<SelectorValue> {
        Ok(SelectorValue(RunnerSelector::any(selectors_of(selectors)?)))
    }
}

fn selectors_of(args: UnpackTuple<Value>) -> anyhow::Result<Vec<RunnerSelector>> {
    args.items
        .into_iter()
        .map(|v| {
            SelectorValue::from_value(v)
                .map(|s| s.0.clone())
                .ok_or_else(|| bad(format!("expected a runner selector, not {}", v.get_type())))
        })
        .collect()
}

/// Every builtin, with the `runner` namespace.
pub fn register(builder: &mut GlobalsBuilder) {
    builtins(builder);
    builder.namespace("runner", runner_members);
}
