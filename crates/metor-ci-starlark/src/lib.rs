//! Starlark for metor-ci: JobSpec programs, webhook `args` and `when`
//! expressions, and role binding `when` expressions.
//!
//! Programs run with no I/O, clock or randomness, so the same program and arguments always give
//! the same result, and within a step budget, a heap cap and a wall-clock backstop. Only the
//! server and the CLI build this crate; the GUI reads the inputs the server stored.

mod builtins;
mod values;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use metor_ci_types::spec::{ArgProblem, Input, SpecJob, SpecOutput, check_args};
use serde_json::{Map, Value as Json};
use starlark::PrintHandler;
use starlark::docs::{DocItem, DocMember};
use starlark::environment::{Globals, GlobalsBuilder, LibraryExtension, Module};
use starlark::eval::Evaluator;
use starlark::syntax::{AstModule, Dialect, DialectTypes};
use starlark::values::Value;
use starlark::values::list::ListRef;
use starlark::values::tuple::TupleRef;

use values::{JobValue, RunValue, input_from_repr, to_value};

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
    #[error("the arguments don't match the spec's inputs")]
    Args(Vec<ArgProblem>),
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

    fn into_lines(self) -> Vec<String> {
        self.lines.into_inner()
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

/// Runs `f` in a fresh module with `limits` applied.
fn with_eval<R>(
    limits: Limits,
    printed: &Printed,
    f: impl for<'v> FnOnce(&Module<'v>, &mut Evaluator<'v, '_, '_>) -> Result<R, Error>,
) -> Result<R, Error> {
    Module::with_temp_heap(|module| {
        let mut eval = Evaluator::new(&module);
        let setup = |e: anyhow::Error| Error::Failed(format!("setting up the evaluator: {e}"));
        eval.set_max_tick_count(limits.steps).map_err(setup)?;
        eval.set_max_heap_size(limits.heap).map_err(setup)?;
        let deadline = Instant::now() + limits.timeout;
        eval.set_check_cancelled(Box::new(move || Instant::now() > deadline));
        eval.set_print_handler(printed);
        f(&module, &mut eval)
    })
}

/// A spec program's inputs, read from `main`'s defaults, and whether `main` takes `ctx`.
fn read_inputs(main: Value) -> Result<(Vec<Input>, bool), Error> {
    let DocItem::Member(DocMember::Function(f)) = main.documentation() else {
        return Err(Error::Invalid(format!("{MAIN} must be a function")));
    };
    let p = &f.params;
    if p.args.is_some() || p.kwargs.is_some() {
        return Err(Error::Invalid(format!(
            "{MAIN} can't take *args or **kwargs; declare each input"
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
        let input = param
            .default_value
            .as_deref()
            .and_then(input_from_repr)
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "parameter `{}` of {MAIN} needs an input as its default, such as \
                     string(\"main\") or choice([\"a\", \"b\"])",
                    param.name
                ))
            })?;
        inputs.push(Input {
            name: param.name.clone(),
            ..input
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

/// Checks a spec program and describes it: it parses, defines `main`, every parameter of
/// `main` is an input or `ctx`, and a top-level `METADATA` is a dict of valid metadata. Runs
/// the module's top level, within [`Limits::SPEC`].
pub fn describe(program: &str) -> Result<Described, Error> {
    let ast = parse("spec.star", program)?;
    let printed = Printed::discard();
    with_eval(Limits::SPEC, &printed, |module, eval| {
        eval.eval_module(ast, globals())
            .map_err(|e| failed(e, &printed))?;
        let main = module
            .get(MAIN)
            .ok_or_else(|| Error::Invalid(format!("the program defines no {MAIN}()")))?;
        let (inputs, _) = read_inputs(main)?;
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
        Ok(Described { inputs, metadata })
    })
}

/// One evaluation of a spec program.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    /// The arguments `main` was called with, defaults filled in and values normalized.
    pub args: Map<String, Json>,
    /// The jobs it returned.
    pub output: SpecOutput,
    /// What it printed.
    pub printed: Vec<String>,
}

/// Runs a spec program: checks `args` against its inputs, calls `main` with them (and `ctx`,
/// if it takes one), and converts what it returns into a [`SpecOutput`].
pub fn run(program: &str, args: &Map<String, Json>, ctx: &Json) -> Result<Run, Error> {
    let ast = parse("spec.star", program)?;
    let printed = Printed::bounded(MAX_PRINT_BYTES);
    let (args, output) = with_eval(Limits::SPEC, &printed, |module, eval| {
        eval.eval_module(ast, globals())
            .map_err(|e| failed(e, &printed))?;
        let main = module
            .get(MAIN)
            .ok_or_else(|| Error::Invalid(format!("the program defines no {MAIN}()")))?;
        let (inputs, takes_ctx) = read_inputs(main)?;
        let args = check_args(&inputs, args).map_err(Error::Args)?;
        let heap = module.heap();
        let mut named: Vec<(&str, Value)> = args
            .iter()
            .map(|(k, v)| (k.as_str(), to_value(heap, v)))
            .collect();
        if takes_ctx {
            named.push((CTX, to_value(heap, ctx)));
        }
        let returned = eval
            .eval_function(main, &[], &named)
            .map_err(|e| failed(e, &printed))?;
        Ok((args, output_of(returned)?))
    })?;
    Ok(Run {
        args,
        output,
        printed: printed.into_lines(),
    })
}

/// The jobs a program returned: one `job()`, a list or tuple of them, or a `run()`.
fn output_of(returned: Value) -> Result<SpecOutput, Error> {
    if let Some(run) = RunValue::from_value(returned) {
        let refs: Vec<&JobValue> = run.jobs.iter().collect();
        let mut output = renumber(&refs)?;
        output.metadata = run.metadata.clone();
        return Ok(output);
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
                "{MAIN} must return a job(), a list of them or a run(), not {}",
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
    renumber(&jobs)
}

/// Gives the jobs keys 0, 1, 2… in tree order, so outputs don't depend on what ran before, and
/// checks that each job appears once and depends only on jobs of the output.
fn renumber(roots: &[&JobValue]) -> Result<SpecOutput, Error> {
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
    fn convert(job: &JobValue, keys: &HashMap<u64, u32>) -> Result<SpecJob, Error> {
        let name = job.job.name.as_deref().unwrap_or("job");
        let after = job
            .after
            .iter()
            .map(|k| {
                keys.get(k).copied().ok_or_else(|| {
                    Error::Output(format!(
                        "job {name:?} depends on a job that {MAIN} doesn't return"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(SpecJob {
            key: keys[&job.key],
            job: job.job.clone(),
            after,
            children: job
                .children
                .iter()
                .map(|c| convert(c, keys))
                .collect::<Result<_, _>>()?,
        })
    }
    let mut keys = HashMap::new();
    roots.iter().try_for_each(|j| number(j, &mut keys))?;
    let output = SpecOutput {
        metadata: Default::default(),
        jobs: roots
            .iter()
            .map(|j| convert(j, &keys))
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
    with_eval(Limits::EXPR, &printed, |module, eval| {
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
    with_eval(Limits::EXPR, &printed, |module, eval| {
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
