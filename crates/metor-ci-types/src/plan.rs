//! Stage plans: the graph of stages a person composes from the blocks an author offers (plan 26).
//!
//! The GUI's builder and the server check a plan with the same [`Plan::check`], so a plan the
//! builder accepts is one the server will run.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ids::JobSpecId;
use crate::spec::{Input, InputKind, check_args};

/// The most stages a plan may have.
pub const MAX_STAGES: usize = 200;
const MAX_STAGE_ID: usize = 64;

/// Something a stage can run, offered by the author of a [`InputKind::Stages`] input.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Block {
    /// What stages refer to and people see. Unique within the input.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The settings each stage gives it.
    #[serde(default)]
    pub inputs: Vec<Input>,
    /// Its function takes a `form()`, so each stage has its own settings, which the server works
    /// out (D300). `inputs` is then empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dynamic: bool,
    /// The saved spec the block runs. `None` for a function of the program that declares it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<BlockSpec>,
}

impl Block {
    /// Whether `inputs` are known. A spec block's are its spec's, so they are unknown until the
    /// spec is pinned.
    pub fn is_resolved(&self) -> bool {
        self.spec.as_ref().is_none_or(|s| s.pin.is_some())
    }
}

/// The saved spec a [`Block`] runs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BlockSpec {
    /// The spec's name in the gate's project, as the author wrote it.
    pub name: String,
    /// The revision the block runs, whatever is saved later (D296). Server-owned: `None` until
    /// the server resolves the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<SpecPin>,
}

/// One saved revision of a spec.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpecPin {
    pub spec: JobSpecId,
    pub revision: u32,
}

/// A ready-made plan to start from (D286).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Preset {
    pub name: String,
    pub plan: Plan,
}

/// A graph of stages: the value of an [`InputKind::Stages`] input.
///
/// It names blocks but no program version, so a stored plan can be checked again against blocks
/// that have changed since.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub stages: Vec<Stage>,
}

/// One use of a [`Block`] in a [`Plan`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    /// Unique within the plan: 1-64 characters of `[a-z0-9_-]`.
    pub id: String,
    /// The name of the block it runs.
    pub block: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub args: Map<String, Value>,
    /// The stages that must succeed before this one starts. Order only: no data moves along
    /// these edges (D284).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

/// One reason a plan can't run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanProblem {
    /// The stage it is about, or `None` for the plan as a whole.
    pub stage: Option<String>,
    /// The stage's setting it is about, if any.
    pub input: Option<String>,
    pub message: String,
}

impl PlanProblem {
    fn plan(message: impl Into<String>) -> Self {
        Self {
            stage: None,
            input: None,
            message: message.into(),
        }
    }

    fn stage(stage: &Stage, message: impl Into<String>) -> Self {
        Self {
            stage: Some(stage.id.clone()),
            ..Self::plan(message)
        }
    }

    /// The problems on one line.
    pub fn list(problems: &[PlanProblem]) -> String {
        let each: Vec<String> = problems.iter().map(ToString::to_string).collect();
        each.join("; ")
    }
}

impl std::fmt::Display for PlanProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(stage) = &self.stage {
            write!(f, "stage {stage:?}: ")?;
        }
        if let Some(input) = &self.input {
            write!(f, "{input} ")?;
        }
        f.write_str(&self.message)
    }
}

impl Stage {
    /// Checks the stage's arguments against `inputs`, as [`check_args`] does.
    pub fn check_args(&self, inputs: &[Input]) -> Result<Map<String, Value>, Vec<PlanProblem>> {
        check_args(inputs, &self.args).map_err(|bad| {
            bad.into_iter()
                .map(|p| PlanProblem {
                    input: Some(p.input),
                    ..PlanProblem::stage(self, p.message)
                })
                .collect()
        })
    }
}

impl Plan {
    /// Reads the value given for a stages input: a plan, the same as JSON text, or
    /// `preset:NAME`, as the command line gives them. It isn't checked.
    pub fn read(value: &Value, presets: &[Preset]) -> Result<Plan, String> {
        let shape = |e: serde_json::Error| format!("must be a plan of stages: {e}");
        match value {
            Value::String(s) => match s.strip_prefix("preset:") {
                Some(name) => presets
                    .iter()
                    .find(|p| p.name == name)
                    .map(|p| p.plan.clone())
                    .ok_or_else(|| format!("has no preset {name:?}")),
                None => serde_json::from_str(s).map_err(shape),
            },
            other => Plan::deserialize(other).map_err(shape),
        }
    }

    /// Checks the plan against the blocks on offer and returns it with every stage's arguments
    /// normalized and defaults filled in. Every problem is reported, not just the first.
    ///
    /// An empty plan passes: it is how someone goes on without running anything.
    ///
    /// The arguments of a block that is [dynamic](Block::dynamic) or isn't
    /// [resolved](Block::is_resolved) are left as they are.
    pub fn check(&self, blocks: &[Block]) -> Result<Plan, Vec<PlanProblem>> {
        let mut problems = Vec::new();
        if self.stages.len() > MAX_STAGES {
            problems.push(PlanProblem::plan(format!(
                "{} stages; the limit is {MAX_STAGES}",
                self.stages.len()
            )));
        }
        let ids: BTreeSet<&str> = self.stages.iter().map(|s| s.id.as_str()).collect();
        let mut seen = BTreeSet::new();
        let mut checked = self.clone();
        for (stage, out) in self.stages.iter().zip(&mut checked.stages) {
            if !is_stage_id(&stage.id) {
                problems.push(PlanProblem::stage(
                    stage,
                    "ids are 1-64 characters of [a-z0-9_-]",
                ));
            }
            if !seen.insert(stage.id.as_str()) {
                problems.push(PlanProblem::stage(stage, "the id is used twice"));
            }
            problems.extend(after_problems(stage, &ids));
            let Some(block) = blocks.iter().find(|b| b.name == stage.block) else {
                problems.push(PlanProblem::stage(
                    stage,
                    format!("there is no block {:?}", stage.block),
                ));
                continue;
            };
            if block.dynamic || !block.is_resolved() {
                continue;
            }
            match stage.check_args(&block.inputs) {
                Ok(args) => out.args = args,
                Err(bad) => problems.extend(bad),
            }
        }
        if let Err(stuck) = self.topo_order() {
            problems.push(PlanProblem::plan(format!(
                "stages wait for each other in a cycle: {}",
                stuck.join(", ")
            )));
        }
        if problems.is_empty() {
            Ok(checked)
        } else {
            Err(problems)
        }
    }

    /// The indexes of the stages with each one after those it waits for, otherwise in plan
    /// order. On a cycle, the ids of the stages that can never start. Unknown ids in `after` are
    /// ignored, since [`Plan::check`] reports them.
    pub fn topo_order(&self) -> Result<Vec<usize>, Vec<&str>> {
        let mut waits: BTreeMap<usize, BTreeSet<&str>> = self
            .stages
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let known = s
                    .after
                    .iter()
                    .map(String::as_str)
                    .filter(|a| self.stages.iter().any(|t| t.id == **a))
                    .collect();
                (i, known)
            })
            .collect();
        let mut order = Vec::with_capacity(self.stages.len());
        while let Some(i) = waits.iter().find(|(_, w)| w.is_empty()).map(|(i, _)| *i) {
            waits.remove(&i);
            for w in waits.values_mut() {
                w.remove(self.stages[i].id.as_str());
            }
            order.push(i);
        }
        if waits.is_empty() {
            Ok(order)
        } else {
            Err(waits.keys().map(|i| self.stages[*i].id.as_str()).collect())
        }
    }
}

/// [Reads](Plan::read) and checks the value given for a stages input.
pub(crate) fn check_value(
    value: &Value,
    blocks: &[Block],
    presets: &[Preset],
) -> Result<Value, String> {
    let checked = Plan::read(value, presets)?
        .check(blocks)
        .map_err(|problems| PlanProblem::list(&problems))?;
    serde_json::to_value(checked).map_err(|e| e.to_string())
}

/// What is wrong with a stages input as its author declared it, if anything: blocks need unique
/// names and may not take plans themselves, and every preset must pass [`Plan::check`].
pub fn palette_problem(blocks: &[Block], presets: &[Preset]) -> Option<String> {
    if blocks.is_empty() {
        return Some("offers no blocks".into());
    }
    let mut names = BTreeSet::new();
    for b in blocks {
        if b.name.trim().is_empty() {
            return Some("has a block with no name".into());
        }
        if !names.insert(&b.name) {
            return Some(format!("has two blocks named {:?}", b.name));
        }
        if b.inputs
            .iter()
            .any(|i| matches!(i.kind, InputKind::Stages { .. }))
        {
            return Some(format!(
                "block {:?} takes stages, which can't be nested",
                b.name
            ));
        }
    }
    let mut names = BTreeSet::new();
    for p in presets {
        if !names.insert(&p.name) {
            return Some(format!("has two presets named {:?}", p.name));
        }
        if let Err(problems) = p.plan.check(blocks) {
            return Some(format!("preset {:?}: {}", p.name, problems[0]));
        }
    }
    None
}

fn after_problems(stage: &Stage, ids: &BTreeSet<&str>) -> Vec<PlanProblem> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for a in &stage.after {
        if !ids.contains(a.as_str()) {
            out.push(PlanProblem::stage(
                stage,
                format!("there is no stage {a:?} to run after"),
            ));
        } else if !seen.insert(a) {
            out.push(PlanProblem::stage(stage, format!("{a:?} is listed twice")));
        }
    }
    out
}

fn is_stage_id(id: &str) -> bool {
    (1..=MAX_STAGE_ID).contains(&id.len())
        && id
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn blocks() -> Vec<Block> {
        serde_json::from_value(json!([
            {"name": "Flash", "inputs": [
                {"name": "bench", "kind": "choice", "options": ["a", "b"]}]},
            {"name": "Soak", "spec": {"name": "hil-soak", "pin": {"spec": 3, "revision": 1}},
             "inputs": [
                {"name": "hours", "kind": "integer", "min": 1, "default": 4}]},
        ]))
        .unwrap()
    }

    fn plan(v: Value) -> Plan {
        serde_json::from_value(v).unwrap()
    }

    fn problems(v: Value) -> Vec<String> {
        plan(v)
            .check(&blocks())
            .unwrap_err()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn check_fills_defaults_and_normalizes() {
        let p = plan(json!({"stages": [
            {"id": "s1", "block": "Flash", "args": {"bench": "a"}},
            {"id": "s2", "block": "Soak", "after": ["s1"]},
            {"id": "s3", "block": "Soak", "args": {"hours": "8"}, "after": ["s1"]},
        ]}));
        let got = p.check(&blocks()).unwrap();
        assert_eq!(got.stages[1].args["hours"], 4);
        assert_eq!(got.stages[2].args["hours"], 8);
        assert_eq!(got.check(&blocks()).unwrap(), got, "checking is idempotent");
    }

    #[test]
    fn an_empty_plan_passes() {
        assert_eq!(Plan::default().check(&blocks()), Ok(Plan::default()));
    }

    #[test]
    fn check_reports_every_problem() {
        assert_eq!(
            problems(json!({"stages": [
                {"id": "S 1", "block": "Flash", "args": {"bench": "c"}},
                {"id": "x", "block": "Gone", "after": ["nope"]},
                {"id": "x", "block": "Soak", "args": {"hours": 0, "speed": 1}, "after": ["S 1", "S 1"]},
            ]})),
            [
                "stage \"S 1\": ids are 1-64 characters of [a-z0-9_-]",
                "stage \"S 1\": bench must be one of a, b, not \"c\"",
                "stage \"x\": there is no stage \"nope\" to run after",
                "stage \"x\": there is no block \"Gone\"",
                "stage \"x\": the id is used twice",
                "stage \"x\": \"S 1\" is listed twice",
                "stage \"x\": hours must be at least 1",
                "stage \"x\": speed isn't an input of this spec",
            ]
        );
    }

    #[test]
    fn cycles_are_refused() {
        let cyclic = json!({"stages": [
            {"id": "a", "block": "Soak"},
            {"id": "b", "block": "Soak", "after": ["c"]},
            {"id": "c", "block": "Soak", "after": ["b", "a"]},
        ]});
        assert_eq!(
            problems(cyclic),
            ["stages wait for each other in a cycle: b, c"]
        );
        assert_eq!(
            problems(json!({"stages": [{"id": "a", "block": "Soak", "after": ["a"]}]})),
            ["stages wait for each other in a cycle: a"]
        );
    }

    #[test]
    fn topo_order_keeps_plan_order_where_it_can() {
        let p = plan(json!({"stages": [
            {"id": "last", "block": "Soak", "after": ["x", "y"]},
            {"id": "x", "block": "Soak"},
            {"id": "y", "block": "Soak"},
        ]}));
        assert_eq!(p.topo_order(), Ok(vec![1, 2, 0]));
    }

    #[test]
    fn an_input_takes_a_plan_its_text_or_a_preset() {
        let nightly = json!({"stages": [{"id": "soak", "block": "Soak", "args": {"hours": 8}}]});
        let input: Input = serde_json::from_value(json!({
            "name": "plan",
            "kind": "stages", "blocks": blocks(),
            "presets": [{"name": "Nightly", "plan": nightly}],
        }))
        .unwrap();
        for given in [
            nightly.clone(),
            json!(nightly.to_string()),
            json!("preset:Nightly"),
        ] {
            assert_eq!(input.check(Some(&given)).unwrap(), nightly);
        }
        assert_eq!(
            input.check(Some(&json!("preset:Weekly"))).unwrap_err(),
            "has no preset \"Weekly\""
        );
        assert!(input.check(Some(&json!(3))).is_err());
        assert_eq!(input.check(None).unwrap_err(), "is required");
    }

    #[test]
    fn settings_of_an_unresolved_spec_block_wait() {
        let mut blocks = blocks();
        blocks[1].inputs.clear();
        blocks[1].spec.as_mut().unwrap().pin = None;
        let p = plan(json!({"stages": [{"id": "s", "block": "Soak", "args": {"hours": 0}}]}));
        assert_eq!(p.check(&blocks), Ok(p.clone()));
    }

    #[test]
    fn palettes_are_checked() {
        let preset = |hours: i64| Preset {
            name: "p".into(),
            plan: plan(json!({"stages": [
                {"id": "s", "block": "Soak", "args": {"hours": hours}}]})),
        };
        let says = |b: &[Block], p: &[Preset], want: &str| {
            let got = palette_problem(b, p).unwrap();
            assert!(got.contains(want), "{got}");
        };
        assert_eq!(palette_problem(&blocks(), &[preset(2)]), None);
        says(&[], &[], "no blocks");
        says(&[blocks(), blocks()].concat(), &[], "two blocks");
        says(&blocks(), &[preset(0)], "hours must be at least 1");
        says(&blocks(), &[preset(1), preset(2)], "two presets");
        let mut nested = blocks();
        nested[0].inputs[0].kind = InputKind::Stages {
            blocks: blocks(),
            presets: vec![],
        };
        says(&nested, &[], "can't be nested");
    }
}
