//! Starlark for metor-ci: JobSpec programs, webhook `args` and `when`
//! expressions, and role binding `when` expressions.
//!
//! Programs run with no I/O, clock or randomness, so the same program and arguments always give
//! the same result, and within a step budget, a heap cap and a wall-clock backstop. Only the
//! server and the CLI build this crate; the GUI reads the inputs the server stored.

mod builtins;
mod plan;
mod values;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use metor_ci_types::Object;
use metor_ci_types::plan::{Plan, SpecPin, palette_problem};
use metor_ci_types::spec::{
    ArgProblem, Input, InputKind, JobSpec, SpecJob, SpecOutput, check_args,
};
use serde::Deserialize;
use serde_json::{Map, Value as Json};
use starlark::PrintHandler;
use starlark::any::ProvidesStaticType;
use starlark::docs::{DocItem, DocMember};
use starlark::environment::{Globals, GlobalsBuilder, LibraryExtension, Module};
use starlark::eval::Evaluator;
use starlark::syntax::{AstModule, Dialect, DialectTypes};
use starlark::values::Value;
use starlark::values::list::ListRef;
use starlark::values::tuple::TupleRef;

use plan::PlanValue;
use values::{Declared, JobValue, RunValue, input_from_repr, to_value};

/// The name a spec's entry point must have.
pub const MAIN: &str = "main";
/// The parameter of `main` that receives the run's context instead of an input.
pub const CTX: &str = "ctx";

/// Resource limits for one Starlark evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Evaluation steps (starlark-rust "ticks").
    pub steps: u64,
    /// Bytes of Starlark heap.
    pub heap: usize,
    /// Wall-clock time, a backstop for slow builtins.
    pub timeout: Duration,
}

impl Limits {
    /// For spec programs: 10 M steps, 64 MiB, 2 s.
    pub const SPEC: Self = Self {
        steps: 10_000_000,
        heap: 64 << 20,
        timeout: Duration::from_secs(2),
    };
    /// For `when` and `args` expressions, which run per delivery or per sign-in.
    pub const EXPR: Self = Self {
        steps: 100_000,
        heap: 8 << 20,
        timeout: Duration::from_millis(250),
    };
}

/// The error returned when Starlark evaluation fails.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    /// The source failed to parse.
    #[error("{0}")]
    Syntax(String),
    /// A spec program parsed but cannot be a spec (for example, it defines no `main` or has a
    /// parameter that is not an input).
    #[error("{0}")]
    Invalid(String),
    /// The program raised an error while running.
    #[error("{0}")]
    Failed(String),
    /// The program exceeded its step, heap, or time budget.
    #[error("{0}")]
    Limit(String),
    /// `main` returned something other than jobs.
    #[error("{0}")]
    Output(String),
    /// One or more arguments did not match the spec's declared inputs.
    #[error("the arguments don't match the inputs: {}", problem_list(.0))]
    Args(Vec<ArgProblem>),
}

fn problem_list(problems: &[ArgProblem]) -> String {
    let each: Vec<String> = problems
        .iter()
        .map(|p| format!("{} {}", p.input, p.message))
        .collect();
    each.join("; ")
}

impl Error {
    /// The error as one line of text, with the arguments that were wrong.
    fn detail(&self) -> String {
        match self {
            Error::Args(problems) => problem_list(problems),
            other => other.to_string(),
        }
    }
}

/// A stage of a plan whose block failed. It keeps the error apart from its text, so running out
/// of a limit inside a block still reads as that.
#[derive(Debug, thiserror::Error)]
#[error("stage {stage:?}: {}", source.detail())]
struct StageFailed {
    stage: String,
    source: Error,
}

/// Standard Starlark with type annotations checked at run time, keyword-only arguments and
/// f-strings, and no `load()`.
fn dialect() -> Dialect {
    Dialect {
        enable_load: false,
        enable_types: DialectTypes::Enable,
        enable_keyword_only_arguments: true,
        enable_f_strings: true,
        ..Dialect::Standard
    }
}

fn globals() -> &'static Globals {
    static GLOBALS: OnceLock<Globals> = OnceLock::new();
    GLOBALS.get_or_init(|| {
        let mut builder = GlobalsBuilder::extended_by(&[
            LibraryExtension::StructType,
            LibraryExtension::Json,
            LibraryExtension::Map,
            LibraryExtension::Filter,
            LibraryExtension::Partial,
            LibraryExtension::Typing,
            LibraryExtension::Print,
        ]);
        builtins::register(&mut builder);
        builder.build()
    })
}

fn parse(name: &str, source: &str) -> Result<AstModule, Error> {
    AstModule::parse(name, source.to_owned(), &dialect()).map_err(|e| Error::Syntax(e.to_string()))
}

/// Maximum bytes buffered from `print()` during a spec run.
const MAX_PRINT_BYTES: usize = 1 << 20;

/// Collects `print()` output up to a byte cap, or discards it when `cap` is `None`.
struct Printed {
    cap: Option<usize>,
    bytes: Cell<usize>,
    exceeded: Cell<bool>,
    lines: RefCell<Vec<String>>,
}

impl Printed {
    fn bounded(cap: usize) -> Self {
        Self {
            cap: Some(cap),
            bytes: Cell::new(0),
            exceeded: Cell::new(false),
            lines: RefCell::new(Vec::new()),
        }
    }

    fn discard() -> Self {
        Self {
            cap: None,
            bytes: Cell::new(0),
            exceeded: Cell::new(false),
            lines: RefCell::new(Vec::new()),
        }
    }
}

impl PrintHandler for Printed {
    fn println(&self, text: &str) -> starlark::Result<()> {
        let Some(cap) = self.cap else {
            return Ok(());
        };
        let next = self.bytes.get().saturating_add(text.len());
        if next > cap {
            self.exceeded.set(true);
            return Err(starlark::Error::new_other(anyhow::anyhow!(
                "print() output exceeded limit of {cap} bytes"
            )));
        }
        self.bytes.set(next);
        self.lines.borrow_mut().push(text.to_owned());
        Ok(())
    }
}

/// Sorts a starlark error into running out of a limit, or failing.
fn failed(e: starlark::Error, printed: &Printed) -> Error {
    let text = format!("{e}");
    if let starlark::ErrorKind::Native(inner) | starlark::ErrorKind::Other(inner) = e.kind()
        && let Some(stage) = inner.downcast_ref::<StageFailed>()
    {
        return match stage.source {
            Error::Limit(_) => Error::Limit(text),
            _ => Error::Failed(text),
        };
    }
    if printed.exceeded.get() {
        return Error::Limit(format!(
            "the program ran out of steps, memory or time: {text}"
        ));
    }
    if matches!(e.kind(), starlark::ErrorKind::Fail(_)) {
        return Error::Failed(text);
    }
    let lower = text.to_lowercase();
    if lower.contains("tick") || lower.contains("heap") || lower.contains("cancel") {
        Error::Limit(format!(
            "the program ran out of steps, memory or time: {text}"
        ))
    } else {
        Error::Failed(text)
    }
}

/// What the builtins of a spec program need to know about the evaluation they run in.
#[derive(Clone, ProvidesStaticType)]
struct Host {
    /// The program's source, which gates carry.
    program: String,
    /// What functions with a `ctx` parameter receive.
    ctx: Json,
    specs: Specs,
    /// When the whole evaluation must be done, the specs that blocks run included.
    deadline: Instant,
    printed: Rc<Printed>,
}

impl Host {
    fn new(program: &str, ctx: Json, specs: Specs, printed: Printed) -> Self {
        Self {
            program: program.to_owned(),
            ctx,
            specs,
            deadline: Instant::now() + Limits::SPEC.timeout,
            printed: Rc::new(printed),
        }
    }

    /// The host of a running evaluation. Expressions have none.
    fn of<'a>(eval: &Evaluator<'_, 'a, '_>) -> anyhow::Result<&'a Host> {
        eval.extra
            .and_then(|e| e.downcast_ref::<Host>())
            .ok_or_else(|| anyhow::anyhow!("gates and stages can only be used in a spec program"))
    }

    /// The host for the spec of a block. It shares the deadline and the output, and has no spec
    /// blocks of its own, since plans don't nest.
    fn nested(&self, program: &str, ctx: Json) -> Self {
        Self {
            program: program.to_owned(),
            ctx,
            specs: Specs::new(),
            deadline: self.deadline,
            printed: self.printed.clone(),
        }
    }

    /// Evaluates the program's top level and hands `f` the module.
    fn load<R>(
        &self,
        f: impl for<'v> FnOnce(&Module<'v>, &mut Evaluator<'v, '_, '_>) -> Result<R, Error>,
    ) -> Result<R, Error> {
        let ast = parse("spec.star", &self.program)?;
        with_eval(Limits::SPEC, &self.printed, Some(self), |module, eval| {
            eval.eval_module(ast, globals())
                .map_err(|e| failed(e, &self.printed))?;
            f(module, eval)
        })
    }

    /// Calls the program's function `entry` with `args`, checked against its inputs.
    fn evaluate(&self, entry: &str, args: &Map<String, Json>) -> Result<Evaluated, Error> {
        self.load(|module, eval| {
            let function = entry_point(module, entry)?;
            let (mut declared, _) = read_inputs(entry, function)?;
            self.resolve(&mut declared)?;
            let inputs: Vec<Input> = declared.iter().map(|d| d.input.clone()).collect();
            let args = check_args(&inputs, args).map_err(Error::Args)?;
            let named = declared
                .iter()
                .filter_map(|d| Some((d, args.get(&d.input.name)?)))
                .map(|(d, v)| Ok((d.input.name.as_str(), argument(module, d, v)?)))
                .collect::<Result<_, Error>>()?;
            let (jobs, metadata) = call(eval, self, entry, function, named)?;
            Ok(Evaluated {
                args,
                jobs,
                metadata,
            })
        })
    }

    /// Gives the spec blocks among `declared` the inputs and revision of their specs, as far as
    /// the specs are at hand, and checks the presets and defaults that use them.
    fn resolve(&self, declared: &mut [Declared]) -> Result<(), Error> {
        for d in declared {
            let input = &mut d.input;
            let InputKind::Stages { blocks, presets } = &mut input.kind else {
                continue;
            };
            for block in blocks.iter_mut() {
                if let Some(spec) = &mut block.spec
                    && let Some(source) = self.specs.get(&spec.name)
                {
                    spec.pin = Some(source.pin);
                    block.inputs = source.inputs.clone();
                }
            }
            if let Some(problem) = palette_problem(blocks, presets) {
                return Err(Error::Invalid(format!("input `{}` {problem}", input.name)));
            }
            if let Some(default) = input.default.take() {
                let checked = input.check(Some(&default)).map_err(|e| {
                    Error::Invalid(format!("the default of input `{}`: {e}", input.name))
                })?;
                input.default = Some(checked);
            }
        }
        Ok(())
    }
}

/// What calling a function of a program gave.
struct Evaluated {
    args: Map<String, Json>,
    jobs: Vec<JobValue>,
    metadata: metor_ci_types::Metadata,
}

/// Runs `f` in a fresh module with `limits` applied. A `host` sets the deadline, since it may
/// cover several evaluations.
fn with_eval<R>(
    limits: Limits,
    printed: &Printed,
    host: Option<&Host>,
    f: impl for<'v> FnOnce(&Module<'v>, &mut Evaluator<'v, '_, '_>) -> Result<R, Error>,
) -> Result<R, Error> {
    Module::with_temp_heap(|module| {
        let mut eval = Evaluator::new(&module);
        let setup = |e: anyhow::Error| Error::Failed(format!("setting up the evaluator: {e}"));
        eval.set_max_tick_count(limits.steps).map_err(setup)?;
        eval.set_max_heap_size(limits.heap).map_err(setup)?;
        let deadline = host.map_or_else(|| Instant::now() + limits.timeout, |h| h.deadline);
        eval.set_check_cancelled(Box::new(move || Instant::now() > deadline));
        eval.set_print_handler(printed);
        if let Some(host) = host {
            eval.extra = Some(host);
        }
        f(&module, &mut eval)
    })
}

/// The program's top-level function `name`.
fn entry_point<'v>(module: &Module<'v>, name: &str) -> Result<Value<'v>, Error> {
    module
        .get(name)
        .ok_or_else(|| Error::Invalid(format!("the program defines no {name}()")))
}

/// A checked argument as the value the function receives: a plan for a stages input.
fn argument<'v>(module: &Module<'v>, d: &Declared, v: &Json) -> Result<Value<'v>, Error> {
    let InputKind::Stages { blocks, .. } = &d.input.kind else {
        return Ok(to_value(module.heap(), v));
    };
    let plan = Plan::deserialize(v).map_err(|e| Error::Failed(format!("reading the plan: {e}")))?;
    Ok(module.heap().alloc(PlanValue {
        plan,
        functions: d.functions.clone(),
        specs: blocks
            .iter()
            .filter_map(|b| Some((b.name.clone(), b.spec.as_ref()?.name.clone())))
            .collect(),
    }))
}

/// Calls `function`, named `name`, with `args` and `ctx` if it takes one, and returns the jobs
/// it built with the metadata of its `run()`.
fn call<'v>(
    eval: &mut Evaluator<'v, '_, '_>,
    host: &Host,
    name: &str,
    function: Value<'v>,
    mut args: Vec<(&str, Value<'v>)>,
) -> Result<(Vec<JobValue>, metor_ci_types::Metadata), Error> {
    let (_, takes_ctx) = read_inputs(name, function)?;
    if takes_ctx {
        args.push((CTX, to_value(eval.heap(), &host.ctx)));
    }
    let returned = eval
        .eval_function(function, &[], &args)
        .map_err(|e| failed(e, &host.printed))?;
    jobs_of(name, returned)
}

/// The inputs of `function`, named `name`, read from its parameters' defaults, and whether it
/// takes `ctx`.
fn read_inputs(name: &str, function: Value) -> Result<(Vec<Declared>, bool), Error> {
    let DocItem::Member(DocMember::Function(f)) = function.documentation() else {
        return Err(Error::Invalid(format!("{name} must be a function")));
    };
    let p = &f.params;
    if p.args.is_some() || p.kwargs.is_some() {
        return Err(Error::Invalid(format!(
            "{name} can't take *args or **kwargs; declare each input"
        )));
    }
    let mut inputs = Vec::new();
    let mut takes_ctx = false;
    for param in p
        .pos_only
        .iter()
        .chain(&p.pos_or_named)
        .chain(&p.named_only)
    {
        if param.name == CTX {
            takes_ctx = true;
            continue;
        }
        let declared = param
            .default_value
            .as_deref()
            .and_then(input_from_repr)
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "parameter `{}` of {name} needs an input as its default, such as \
                     string(\"main\") or choice([\"a\", \"b\"])",
                    param.name
                ))
            })?;
        inputs.push(Declared {
            input: Input {
                name: param.name.clone(),
                ..declared.input
            },
            ..declared
        });
    }
    Ok((inputs, takes_ctx))
}

/// The name of a spec program's top-level metadata dict (D153).
pub const METADATA: &str = "METADATA";

/// What saving a spec program reads from it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Described {
    /// `main`'s inputs (D141).
    pub inputs: Vec<Input>,
    /// The top-level `METADATA` dict, if the program has one (D153).
    pub metadata: metor_ci_types::Metadata,
}

/// Gives the jobs keys 0, 1, 2… in tree order, so outputs don't depend on what ran before, and
/// The saved specs a program's blocks may run, by name.
pub type Specs = BTreeMap<String, SpecSource>;

/// One revision of a saved spec, as a block runs it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpecSource {
    pub pin: SpecPin,
    pub program: String,
    pub inputs: Vec<Input>,
}

/// The spec's current revision.
impl From<&Object<JobSpec>> for SpecSource {
    fn from(spec: &Object<JobSpec>) -> Self {
        Self {
            pin: SpecPin {
                spec: spec.id,
                revision: spec.spec.revision,
            },
            program: spec.spec.program.clone(),
            inputs: spec.spec.inputs.clone(),
        }
    }
}

/// A spec program or a gate's, and which of its functions to call.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    source: String,
    entry: String,
    specs: Specs,
}

impl Program {
    /// A program entered at [`MAIN`], with no specs for its blocks.
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            entry: MAIN.to_owned(),
            specs: Specs::new(),
        }
    }

    /// Calls `entry` instead of [`MAIN`], as a gate does.
    pub fn with_entry(self, entry: impl Into<String>) -> Self {
        Self {
            entry: entry.into(),
            ..self
        }
    }

    /// Supplies the specs its blocks name. A block whose spec is missing is described without
    /// inputs, and fails if a plan uses it.
    pub fn with_specs(self, specs: Specs) -> Self {
        Self { specs, ..self }
    }

    /// Checks the program and describes it: it parses, defines its entry function, every
    /// parameter of that function is an input or `ctx`, and a top-level `METADATA` is a dict of
    /// valid metadata. Runs the module's top level, within [`Limits::SPEC`].
    pub fn describe(&self) -> Result<Described, Error> {
        let host = Host::new(
            &self.source,
            Json::Null,
            self.specs.clone(),
            Printed::discard(),
        );
        host.load(|module, _| {
            let function = entry_point(module, &self.entry)?;
            let (mut declared, _) = read_inputs(&self.entry, function)?;
            host.resolve(&mut declared)?;
            let metadata = match module.get(METADATA) {
                None => metor_ci_types::Metadata::default(),
                Some(v) => {
                    let Ok(Json::Object(map)) = v.to_json_value() else {
                        return Err(Error::Invalid(format!("{METADATA} must be a dict")));
                    };
                    let m = metor_ci_types::Metadata(map.into_iter().collect());
                    if let Some(p) = m.problem() {
                        return Err(Error::Invalid(format!("{METADATA}: {p}")));
                    }
                    m
                }
            };
            Ok(Described {
                inputs: declared.into_iter().map(|d| d.input).collect(),
                metadata,
            })
        })
    }

    /// Runs the program: checks `args` against the entry function's inputs, calls it with them
    /// (and `ctx`, if it takes one), and converts what it returns into a [`SpecOutput`].
    pub fn run(&self, args: &Map<String, Json>, ctx: &Json) -> Result<Run, Error> {
        let host = Host::new(
            &self.source,
            ctx.clone(),
            self.specs.clone(),
            Printed::bounded(MAX_PRINT_BYTES),
        );
        let Evaluated {
            args,
            jobs,
            metadata,
        } = host.evaluate(&self.entry, args)?;
        Ok(Run {
            args,
            output: SpecOutput {
                metadata,
                ..renumber(&self.entry, &jobs)?
            },
            printed: host.printed.lines.take(),
        })
    }
}

/// One evaluation of a program.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// The arguments its function was called with, defaults filled in and values normalized.
    pub args: Map<String, Json>,
    /// The jobs it returned.
    pub output: SpecOutput,
    /// What it printed.
    pub printed: Vec<String>,
}

/// The jobs function `name` returned (one `job()`, a list or tuple of them, or a `run()`), and
/// the metadata of the `run()`.
fn jobs_of(
    name: &str,
    returned: Value,
) -> Result<(Vec<JobValue>, metor_ci_types::Metadata), Error> {
    if let Some(run) = RunValue::from_value(returned) {
        return Ok((run.jobs.clone(), run.metadata.clone()));
    }
    let roots: Vec<Value> = if let Some(list) = ListRef::from_value(returned) {
        list.content().to_vec()
    } else if let Some(tuple) = TupleRef::from_value(returned) {
        tuple.content().to_vec()
    } else {
        vec![returned]
    };
    let mut jobs = Vec::with_capacity(roots.len());
    let mut total_nodes = 0usize;
    let mut total_bytes = 0usize;
    for v in roots {
        let job = JobValue::from_value(v).ok_or_else(|| {
            Error::Output(format!(
                "{name} must return a job(), a list of them or a run(), not {}",
                v.get_type()
            ))
        })?;
        total_nodes = total_nodes.saturating_add(job.nodes);
        if total_nodes > values::MAX_JOB_NODES {
            return Err(Error::Limit(format!(
                "output exceeds maximum of {} jobs",
                values::MAX_JOB_NODES
            )));
        }
        total_bytes = total_bytes.saturating_add(job.bytes);
        if total_bytes > values::MAX_JOB_TREE_BYTES {
            return Err(Error::Limit(format!(
                "output exceeds maximum size of {} bytes",
                values::MAX_JOB_TREE_BYTES
            )));
        }
        jobs.push(job);
    }
    Ok((
        jobs.into_iter().cloned().collect(),
        metor_ci_types::Metadata::default(),
    ))
}

/// checks that each job appears once and depends only on jobs of the output.
fn renumber(entry: &str, roots: &[JobValue]) -> Result<SpecOutput, Error> {
    fn number(job: &JobValue, keys: &mut HashMap<u64, u32>) -> Result<(), Error> {
        let next = u32::try_from(keys.len()).unwrap_or(u32::MAX);
        if keys.insert(job.key, next).is_some() {
            return Err(Error::Output(format!(
                "job {:?} appears twice in the output; build it once per place it runs",
                job.job.name.as_deref().unwrap_or("job")
            )));
        }
        job.children.iter().try_for_each(|c| number(c, keys))
    }
    fn convert(entry: &str, job: &JobValue, keys: &HashMap<u64, u32>) -> Result<SpecJob, Error> {
        let name = job.job.name.as_deref().unwrap_or("job");
        let after = job
            .after
            .iter()
            .map(|k| {
                keys.get(k).copied().ok_or_else(|| {
                    Error::Output(format!(
                        "job {name:?} depends on a job that {entry} doesn't return"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(SpecJob {
            key: keys[&job.key],
            job: job.job.clone(),
            after,
            stage: job.stage.clone(),
            children: job
                .children
                .iter()
                .map(|c| convert(entry, c, keys))
                .collect::<Result<_, _>>()?,
        })
    }
    let mut keys = HashMap::new();
    roots.iter().try_for_each(|j| number(j, &mut keys))?;
    let output = SpecOutput {
        metadata: Default::default(),
        jobs: roots
            .iter()
            .map(|j| convert(entry, j, &keys))
            .collect::<Result<_, _>>()?,
    };
    // `after` may not point at an ancestor, which waits for its children.
    fn ancestors(jobs: &[SpecJob], above: &mut Vec<u32>, bad: &mut HashSet<u32>) {
        for j in jobs {
            if j.after.iter().any(|a| above.contains(a)) {
                bad.insert(j.key);
            }
            above.push(j.key);
            ancestors(&j.children, above, bad);
            above.pop();
        }
    }
    let mut bad = HashSet::new();
    ancestors(&output.jobs, &mut Vec::new(), &mut bad);
    if !bad.is_empty() {
        return Err(Error::Output(
            "a job depends on its own parent or ancestor, which waits for it".into(),
        ));
    }
    Ok(output)
}

/// Checks that an expression parses, without running it.
pub fn check_expr(expr: &str) -> Result<(), Error> {
    parse("expr.star", expr).map(|_| ())
}

/// Evaluates an expression (or a program whose last statement is one) with `vars` in scope,
/// within [`Limits::EXPR`]: a webhook's `when` or `args`, or a role binding's `when`.
pub fn eval(expr: &str, vars: &Map<String, Json>) -> Result<Json, Error> {
    let ast = parse("expr.star", expr)?;
    let printed = Printed::discard();
    with_eval(Limits::EXPR, &printed, None, |module, eval| {
        let heap = module.heap();
        for (k, v) in vars {
            module.set(k, to_value(heap, v));
        }
        let v = eval
            .eval_module(ast, globals())
            .map_err(|e| failed(e, &printed))?;
        v.to_json_value()
            .map_err(|e| Error::Output(format!("the result isn't plain data: {e}")))
    })
}

/// Evaluates a `when` expression to a boolean, by Starlark truthiness.
pub fn eval_when(expr: &str, vars: &Map<String, Json>) -> Result<bool, Error> {
    let ast = parse("when.star", expr)?;
    let printed = Printed::discard();
    with_eval(Limits::EXPR, &printed, None, |module, eval| {
        let heap = module.heap();
        for (k, v) in vars {
            module.set(k, to_value(heap, v));
        }
        Ok(eval
            .eval_module(ast, globals())
            .map_err(|e| failed(e, &printed))?
            .to_bool())
    })
}

/// Evaluates a webhook's `args` expression: it must give a dict, the spec's arguments.
pub fn eval_args(expr: &str, vars: &Map<String, Json>) -> Result<Map<String, Json>, Error> {
    match eval(expr, vars)? {
        Json::Object(args) => Ok(args),
        other => Err(Error::Output(format!(
            "args must give a dict of the spec's inputs, not {other}"
        ))),
    }
}

/// Evaluates a role binding's `when` over a sign-in: `claims`, `email`, `groups`,
/// `subject` and `name`. Errors are text, as [`GrantResolution`] records them.
///
/// [`GrantResolution`]: metor_ci_types::GrantResolution
pub fn eval_identity_when(expr: &str, who: &metor_ci_types::Identity) -> Result<bool, String> {
    let mut vars = Map::new();
    vars.insert("claims".into(), who.claims.clone());
    vars.insert(
        "email".into(),
        who.email.clone().map_or(Json::Null, Json::String),
    );
    vars.insert("groups".into(), who.groups.clone().into());
    vars.insert("subject".into(), who.subject.clone().into());
    vars.insert("name".into(), who.name.clone().into());
    eval_when(expr, &vars).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
