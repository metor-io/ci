//! The builtins every program gets: `job()`, `task()`, `run()`, the `runner` selector
//! helpers, the input builtins `string()`, `integer()`, `number()`, `boolean()`, `choice()`,
//! `choices()`, `stages()` and `form()`, and `gate()`, `block()` and `stage()` (plan 26).

// Each parameter of a builtin is one of its Starlark keyword arguments, and the module's
// macro generates the functions, so the allowance is module-wide.
#![allow(clippy::too_many_arguments)]

use std::collections::{BTreeMap, HashSet};

use metor_ci_types::api::{CreateGate, CreateJob, CreateTask, Ref};
use metor_ci_types::plan::{Block, BlockSpec, Plan, Preset, Stage, palette_problem};
use metor_ci_types::spec::{Input, InputKind};
use metor_ci_types::{JobId, Metadata, Queue, RunnerSelector, TaskKey};
use serde_json::Value as Json;
use starlark::collections::SmallMap;
use starlark::environment::GlobalsBuilder;
use starlark::eval::Evaluator;
use starlark::starlark_module;
use starlark::values::Value;
use starlark::values::dict::DictRef;
use starlark::values::list::ListRef;
use starlark::values::tuple::{TupleRef, UnpackTuple};

use crate::plan::{BlockValue, StageValue};
use crate::values::{
    Declared, FormValue, InputValue, JobValue, RunValue, SelectorValue, TaskValue, job_id,
};
use crate::{Asks, Host, read_inputs};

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
    Ok(InputValue(Declared {
        input,
        functions: BTreeMap::new(),
    }))
}

/// What a `depends_on` argument names.
#[derive(Default)]
pub struct Dependencies {
    /// Keys of jobs of the same program.
    pub after: Vec<u64>,
    /// Jobs that already exist.
    pub existing: Vec<JobId>,
}

impl Dependencies {
    /// Reads one job or id, or a list of them.
    pub fn parse(v: Option<Value>) -> anyhow::Result<Self> {
        let mut out = Self::default();
        for d in v.filter(|v| !v.is_none()).map(items).unwrap_or_default() {
            if let Some(j) = JobValue::from_value(d) {
                if j.is_optional_gate() {
                    return Err(bad(format!(
                        "nothing can wait for the optional {j}; have its function return the jobs that follow it"
                    )));
                }
                out.after.push(j.key);
            } else if let Some(id) = job_id(d) {
                out.existing.push(id);
            } else {
                return Err(bad(format!(
                    "depends_on takes job() values or job ids, not {}",
                    d.get_type()
                )));
            }
        }
        Ok(out)
    }

    fn bytes(&self) -> usize {
        std::mem::size_of_val(self.after.as_slice())
            .saturating_add(std::mem::size_of_val(self.existing.as_slice()))
    }
}

/// The name `f` has at the top level of the program, which is how it is found when the program
/// is evaluated again.
fn top_level(f: Value, eval: &Evaluator) -> anyhow::Result<String> {
    let module = eval.module();
    module
        .names()
        .filter(|n| module.get(n).is_some_and(|v| v.ptr_eq(f)))
        .map(|n| n.as_str().to_owned())
        .min()
        .ok_or_else(|| {
            bad(format!(
                "{f} must be a function defined at the top level, with a name that doesn't start with _"
            ))
        })
}

/// A `timeout` argument, in seconds.
fn timeout_secs(timeout: Option<i32>) -> anyhow::Result<Option<u64>> {
    match timeout {
        Some(t) if t <= 0 => Err(bad("timeout must be a positive number of seconds")),
        Some(t) => Ok(Some(u64::from(t.unsigned_abs()))),
        None => Ok(None),
    }
}

/// A list of `stage()` values as a plan. Stages without an id get `s1`, `s2` and so on.
fn plan_of(v: Value) -> anyhow::Result<Plan> {
    let mut stages = items(v)
        .into_iter()
        .map(|s| {
            StageValue::from_value(s)
                .map(|s| s.0.clone())
                .ok_or_else(|| {
                    bad(format!(
                        "a plan is a list of stage() values, not {}",
                        s.get_type()
                    ))
                })
        })
        .collect::<anyhow::Result<Vec<Stage>>>()?;
    let mut taken: HashSet<String> = stages.iter().map(|s| s.id.clone()).collect();
    let mut next = 1;
    for s in stages.iter_mut().filter(|s| s.id.is_empty()) {
        while !taken.insert(format!("s{next}")) {
            next += 1;
        }
        s.id = format!("s{next}");
    }
    Ok(Plan { stages })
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
        let timeout_secs = timeout_secs(timeout)?;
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
        let deps = Dependencies::parse(depends_on)?;
        let child_refs = children
            .map(items)
            .unwrap_or_default()
            .into_iter()
            .map(|c| {
                let child = JobValue::from_value(c).ok_or_else(|| {
                    bad(format!(
                        "children must be job() values, not {}",
                        c.get_type()
                    ))
                })?;
                if child.is_optional_gate() {
                    return Err(bad(format!(
                        "the optional {child} can't be a child job; return it beside the others"
                    )));
                }
                Ok(child)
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
            .saturating_add(deps.bytes());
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
                depends_on: deps.existing,
                parent: None,
                runner_selector,
                allow_failure,
                queue: queue.map(Ref::<Queue>::parse),
                state: None,
            },
            deps.after,
            children,
            nodes,
            depth,
            bytes,
        ))
    }

    /// A job that waits for a person, then calls `function` with what they chose and runs the jobs it
    /// returns as its child jobs. `function` is a top-level function whose parameters are inputs, like
    /// `main`'s. The program is evaluated again for the submission, so it reads what it needs from
    /// this run as `ctx.values`. An `optional` gate is a job outside the run, which neither waits
    /// for it nor fails with it. `timeout` cancels the gate that many seconds after it opens.
    fn gate<'v>(
        name: &str,
        function: Value<'v>,
        #[starlark(require = named)] depends_on: Option<Value<'v>>,
        #[starlark(require = named)] values: Option<Value<'v>>,
        #[starlark(require = named, default = false)] optional: bool,
        #[starlark(require = named)] timeout: Option<i32>,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> anyhow::Result<JobValue> {
        let host = Host::of(eval)?;
        let entry = top_level(function, eval)?;
        // Read here only to refuse a function that can't be asked for its inputs.
        read_inputs(&entry, function).map_err(|e| bad(format!("gate {name:?}: {e}")))?;
        let values = match values.filter(|v| !v.is_none()).map(json).transpose()? {
            None => serde_json::Map::new(),
            Some(Json::Object(map)) => map,
            Some(_) => return Err(bad(format!("gate {name:?}: values must be a dict"))),
        };
        let deps = Dependencies::parse(depends_on)?;
        let bytes = std::mem::size_of::<JobValue>()
            .saturating_add(name.len())
            .saturating_add(host.program.len())
            .saturating_add(serde_json::to_string(&values).map_or(0, |s| s.len()))
            .saturating_add(deps.bytes());
        Ok(JobValue::new(
            CreateJob {
                metadata: Metadata::default(),
                name: Some(name.to_owned()),
                tasks: Vec::new(),
                gate: Some(CreateGate {
                    program: host.program.clone(),
                    entry,
                    values,
                    optional,
                    timeout_secs: timeout_secs(timeout)?,
                }),
                depends_on: deps.existing,
                parent: None,
                runner_selector: RunnerSelector::default(),
                allow_failure: false,
                queue: None,
                state: None,
            },
            deps.after,
            Vec::new(),
            1,
            1,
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

    /// A whole form as the default of a function's one parameter besides `ctx`, for inputs that
    /// depend on each other. `function` is a top-level function that takes the current values and
    /// returns a dict of field names to inputs. It runs again whenever a value changes. The
    /// parameter receives the values of the fields it returned last.
    fn form<'v>(
        function: Value<'v>,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> anyhow::Result<FormValue> {
        Ok(FormValue(top_level(function, eval)?))
    }

    /// Something a stage can run: a top-level function whose parameters are inputs, or the saved
    /// spec named `spec`. Its inputs are the settings each stage gives it.
    fn block<'v>(
        name: &str,
        function: Option<Value<'v>>,
        #[starlark(require = named)] spec: Option<&str>,
        #[starlark(require = named)] description: Option<&str>,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> anyhow::Result<BlockValue> {
        let (inputs, dynamic, function) = match (function.filter(|f| !f.is_none()), spec) {
            (Some(f), None) => {
                let called = top_level(f, eval)?;
                let signature =
                    read_inputs(&called, f).map_err(|e| bad(format!("block {name:?}: {e}")))?;
                let dynamic = signature.asks.is_form();
                let inputs = match signature.asks {
                    Asks::Each(declared) => declared.into_iter().map(|d| d.input).collect(),
                    Asks::Form { .. } => Vec::new(),
                };
                (inputs, dynamic, Some(called))
            }
            (None, Some(_)) => (Vec::new(), false, None),
            _ => {
                return Err(bad(format!(
                    "block {name:?} takes either a function or spec = \"name\""
                )));
            }
        };
        Ok(BlockValue {
            block: Block {
                name: name.to_owned(),
                description: description.map(str::to_owned),
                inputs,
                dynamic,
                spec: spec.map(|s| BlockSpec {
                    name: s.to_owned(),
                    pin: None,
                }),
            },
            function,
        })
    }

    /// One stage of a preset: the block it runs, the ids of the stages it runs `after`, and the
    /// block's settings as the remaining arguments. Without an `id` it is numbered `s1`, `s2`...
    fn stage<'v>(
        #[starlark(require = pos)] block: &str,
        #[starlark(require = named)] id: Option<&str>,
        #[starlark(require = named)] after: Option<Value<'v>>,
        #[starlark(kwargs)] settings: SmallMap<String, Value<'v>>,
    ) -> anyhow::Result<StageValue> {
        if id == Some("") {
            return Err(bad("a stage's id can't be empty"));
        }
        Ok(StageValue(Stage {
            id: id.unwrap_or_default().to_owned(),
            block: block.to_owned(),
            args: settings
                .into_iter()
                .map(|(k, v)| Ok((k, json(v)?)))
                .collect::<anyhow::Result<_>>()?,
            after: after.map_or(Ok(Vec::new()), |a| strings(a, "stage after"))?,
        }))
    }

    /// A graph of stages that people compose from `blocks`. The function receives a plan, whose
    /// `jobs()` are the stages' jobs. `presets` maps names to lists of `stage()` to start from,
    /// and `default` is a preset's name or such a list.
    fn stages<'v>(
        blocks: Value<'v>,
        #[starlark(require = named)] presets: Option<Value<'v>>,
        #[starlark(require = named)] default: Option<Value<'v>>,
        #[starlark(require = named)] description: Option<&str>,
    ) -> anyhow::Result<InputValue> {
        let offered = items(blocks)
            .into_iter()
            .map(|b| {
                BlockValue::from_value(b).ok_or_else(|| {
                    bad(format!(
                        "blocks must be block() values, not {}",
                        b.get_type()
                    ))
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let blocks: Vec<Block> = offered.iter().map(|b| b.block.clone()).collect();
        let presets = match presets.filter(|p| !p.is_none()) {
            None => Vec::new(),
            Some(p) => DictRef::from_value(p)
                .ok_or_else(|| bad("presets must be a dict of names to lists of stage()"))?
                .iter()
                .map(|(name, plan)| {
                    let name = name
                        .unpack_str()
                        .ok_or_else(|| bad("presets are named by strings"))?;
                    Ok(Preset {
                        name: name.to_owned(),
                        plan: plan_of(plan).map_err(|e| bad(format!("preset {name:?}: {e}")))?,
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?,
        };
        if let Some(problem) = palette_problem(&blocks, &presets) {
            return Err(bad(format!("the stages input {problem}")));
        }
        let default = match default.filter(|d| !d.is_none()) {
            None => None,
            Some(d) => Some(match d.unpack_str() {
                Some(name) => Json::String(format!("preset:{name}")),
                None => serde_json::to_value(plan_of(d)?)?,
            }),
        };
        let mut value = input(InputKind::Stages { blocks, presets }, default, description)?;
        value.0.functions = offered
            .iter()
            .filter_map(|b| Some((b.block.name.clone(), b.function.clone()?)))
            .collect();
        Ok(value)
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
