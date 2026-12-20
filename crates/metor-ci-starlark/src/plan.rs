//! The values behind the stage builder: `block()`, `stage()` and the plan a function receives
//! (plan 26).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use allocative::Allocative;
use metor_ci_types::JobId;
use metor_ci_types::plan::{Block, Plan, Stage};
use serde::Serialize;
use serde_json::Value as Json;
use starlark::any::ProvidesStaticType;
use starlark::environment::{Methods, MethodsBuilder};
use starlark::eval::Evaluator;
use starlark::values::list::AllocList;
use starlark::values::{Heap, StarlarkValue, Value, starlark_value};
use starlark::{starlark_module, starlark_simple_value};

use crate::builtins::{BadArgument, Dependencies};
use crate::values::{JobValue, MAX_JOB_TREE_BYTES, to_value};
use crate::{Error, Host, StageFailed, call};

/// A block built by `block()`.
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct BlockValue {
    #[allocative(skip)]
    pub block: Block,
    /// The program's function it calls. `None` for a spec block.
    pub function: Option<String>,
}

impl fmt::Display for BlockValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "block({:?})", self.block.name)
    }
}

starlark_simple_value!(BlockValue);

#[starlark_value(type = "block", skip_vtable)]
impl<'v> StarlarkValue<'v> for BlockValue {}

/// A stage of a preset, built by `stage()`. Its id is empty until the preset numbers it.
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct StageValue(#[allocative(skip)] pub Stage);

impl fmt::Display for StageValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "stage({:?})", self.0.block)
    }
}

starlark_simple_value!(StageValue);

#[starlark_value(type = "stage", skip_vtable)]
impl<'v> StarlarkValue<'v> for StageValue {}

/// The value of a stages input: a checked plan, which `jobs()` turns into jobs.
#[derive(Clone, Debug, ProvidesStaticType, Allocative, Serialize)]
pub struct PlanValue {
    #[allocative(skip)]
    pub plan: Plan,
    /// The function each block calls. Blocks that aren't listed run the spec in `specs`.
    pub functions: BTreeMap<String, String>,
    /// The spec each spec block runs.
    pub specs: BTreeMap<String, String>,
}

impl fmt::Display for PlanValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "plan({} stages)", self.plan.stages.len())
    }
}

starlark_simple_value!(PlanValue);
starlark::methods_static!(PLAN_METHODS = plan_methods);

#[starlark_value(type = "plan", skip_vtable)]
impl<'v> StarlarkValue<'v> for PlanValue {
    fn get_methods() -> Option<&'static Methods> {
        Some(PLAN_METHODS.methods())
    }

    fn get_attr(&self, attribute: &str, heap: Heap<'v>) -> Option<Value<'v>> {
        (attribute == "stages").then(|| {
            let stages = self.plan.stages.iter().map(|s| {
                let fields = serde_json::json!({
                    "id": s.id, "block": s.block, "args": s.args, "after": s.after,
                });
                to_value(heap, &fields)
            });
            heap.alloc(AllocList(stages.collect::<Vec<_>>()))
        })
    }

    fn has_attr(&self, attribute: &str, _heap: Heap<'v>) -> bool {
        attribute == "stages"
    }

    fn dir_attr(&self) -> Vec<String> {
        vec!["stages".into()]
    }

    fn to_bool(&self) -> bool {
        !self.plan.stages.is_empty()
    }
}

#[starlark_module]
fn plan_methods(builder: &mut MethodsBuilder) {
    /// The jobs of every stage, each stage's after those of the stages it follows. The stages
    /// that follow none run after `after`, which takes what a job's `depends_on` does.
    fn jobs<'v>(
        this: Value<'v>,
        #[starlark(require = named)] after: Option<Value<'v>>,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> anyhow::Result<Value<'v>> {
        let plan = PlanValue::from_value(this)
            .ok_or_else(|| BadArgument("jobs() is a method of a plan".into()))?;
        let jobs = plan.jobs(Dependencies::parse(after)?, eval)?;
        Ok(eval.heap().alloc(AllocList(jobs)))
    }
}

/// What the stages after a stage wait for.
///
/// Sets, because wide stages make many edges, and the evaluator can't stop a builtin that takes
/// too long over them.
#[derive(Clone, Default)]
struct Ends {
    jobs: BTreeSet<u64>,
    existing: BTreeSet<JobId>,
}

impl Ends {
    fn add(&mut self, other: &Ends) {
        self.jobs.extend(&other.jobs);
        self.existing.extend(&other.existing);
    }

    fn bytes(&self) -> usize {
        (self.jobs.len() * std::mem::size_of::<u64>())
            .saturating_add(self.existing.len() * std::mem::size_of::<JobId>())
    }
}

impl PlanValue {
    /// Calls each stage's block and links the jobs, in an order where every stage comes after
    /// those it follows.
    fn jobs<'v>(
        &self,
        after: Dependencies,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> anyhow::Result<Vec<JobValue>> {
        let start = Ends {
            jobs: after.after.into_iter().collect(),
            existing: after.existing.into_iter().collect(),
        };
        let order = self
            .plan
            .topo_order()
            .map_err(|_| BadArgument("the plan has a cycle".into()))?;
        let mut ends: BTreeMap<&str, Ends> = BTreeMap::new();
        let mut jobs: Vec<JobValue> = Vec::new();
        let mut bytes = 0usize;
        for i in order {
            let stage = &self.plan.stages[i];
            let mut waits = Ends::default();
            if stage.after.is_empty() {
                waits.add(&start);
            }
            for e in stage.after.iter().filter_map(|a| ends.get(a.as_str())) {
                waits.add(e);
            }
            let made = self.stage_jobs(stage, eval).map_err(|source| StageFailed {
                stage: stage.id.clone(),
                source,
            })?;
            let mut end = Ends::default();
            for mut job in made {
                job.stage = Some(stage.id.clone());
                // Counted before linking: edges multiply where two wide stages meet.
                job.bytes = job.bytes.saturating_add(waits.bytes());
                bytes = bytes.saturating_add(job.bytes);
                if bytes > MAX_JOB_TREE_BYTES {
                    return Err(BadArgument(format!(
                        "the plan's jobs exceed the maximum size of {MAX_JOB_TREE_BYTES} bytes"
                    ))
                    .into());
                }
                let own: BTreeSet<u64> = job.after.iter().copied().collect();
                job.after.extend(waits.jobs.difference(&own));
                let own: BTreeSet<JobId> = job.job.depends_on.iter().copied().collect();
                job.job.depends_on.extend(waits.existing.difference(&own));
                if !job.is_optional_gate() {
                    end.jobs.insert(job.key);
                }
                jobs.push(job);
            }
            // A stage with nothing to wait for passes on what it waited for itself.
            if end.jobs.is_empty() {
                end = waits;
            }
            ends.insert(&stage.id, end);
        }
        Ok(jobs)
    }

    /// The jobs of one stage, unlinked.
    fn stage_jobs<'v>(
        &self,
        stage: &Stage,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> Result<Vec<JobValue>, Error> {
        let host = Host::of(eval).map_err(|e| Error::Failed(e.to_string()))?;
        if let Some(name) = self.functions.get(&stage.block) {
            let function = eval
                .module()
                .get(name)
                .ok_or_else(|| Error::Failed(format!("the program defines no {name}()")))?;
            let args = stage
                .args
                .iter()
                .map(|(k, v)| (k.as_str(), to_value(eval.heap(), v)))
                .collect();
            return Ok(call(eval, host, name, function, args)?.0);
        }
        let name = self.specs.get(&stage.block).map_or("", String::as_str);
        let spec = host.specs.get(name).ok_or_else(|| {
            Error::Failed(format!(
                "block {:?} runs the spec {name:?}, which isn't available here",
                stage.block
            ))
        })?;
        // A spec sees the gate's `ctx`, with itself as `ctx.spec`.
        let mut ctx = host.ctx.as_object().cloned().unwrap_or_default();
        ctx.insert(
            "spec".into(),
            serde_json::json!({"name": name, "revision": spec.pin.revision}),
        );
        host.nested(&spec.program, Json::Object(ctx))
            .evaluate(crate::MAIN, &stage.args)
            .map(|e| e.jobs)
            .map_err(|e| Error::Failed(format!("spec {name:?}: {}", e.detail())))
    }
}
