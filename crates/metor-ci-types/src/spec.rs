//! JobSpecs: the inputs a spec declares, the one check every run's
//! arguments go through, and the tree of jobs a spec program returns.
//!
//! The Starlark evaluator lives in `metor-ci-starlark`, which only the server and CLI build.
//! These types are plain data, so the GUI can build a run dialog and check its fields with the
//! same rules as the server.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::CreateJob;
use crate::ids::{JobId, JobSpecId};
use crate::object::{DeriveCtx, ObjectType, Spec};

/// A named, versioned Starlark program that builds jobs: `main(...)` takes the spec's
/// inputs and returns a job or a list of jobs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct JobSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub program: String,
    /// Server-owned: read from `main`'s defaults whenever the program is saved.
    #[serde(default)]
    pub inputs: Vec<Input>,
    /// Server-owned: `main` takes a `form()`, so `inputs` are only what it asks for first and
    /// `POST /job_specs/{ref}/form` says what it asks for next (D300).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dynamic: bool,
    /// Server-owned: the number of the saved program, from 1.
    #[serde(default)]
    pub revision: u32,
    /// Server-owned: the program's top-level `METADATA` dict, read whenever it is saved (D153).
    #[serde(default, skip_serializing_if = "crate::metadata::Metadata::is_empty")]
    pub metadata: crate::metadata::Metadata,
    /// Server-owned: the newest run and how it stands, kept current whenever a run is created
    /// or one of its jobs changes state (D224).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<LastRun>,
}

/// A spec's newest run, as its row in a list shows it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastRun {
    pub number: u64,
    /// The state of the run's top-level job that matters most: one still going, else the
    /// worst outcome, with an allowed failure counting as a success.
    pub state: crate::job::JobStateKind,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl LastRun {
    /// The state a run with top-level jobs in `states` shows, each with its `allow_failure`.
    /// `None` when there are no jobs.
    #[must_use]
    pub fn state_of(
        states: impl IntoIterator<Item = (crate::job::JobStateKind, bool)>,
    ) -> Option<crate::job::JobStateKind> {
        use crate::job::JobStateKind as K;
        // Lower ranks win: work in progress, then failures, then the quiet outcomes.
        let rank = |(k, allowed): (K, bool)| match k {
            K::Running => 0,
            K::Cancelling => 1,
            K::Claimed => 2,
            K::AwaitingInput => 3,
            K::Waiting => 4,
            K::Pending => 5,
            K::Blocked => 6,
            K::Failed if !allowed => 7,
            K::Cancelled => 8,
            K::Succeeded | K::Failed => 9,
            K::Skipped => 10,
        };
        states
            .into_iter()
            .min_by_key(|s| rank(*s))
            .map(|(k, allowed)| match k {
                K::Failed if allowed => K::Succeeded,
                k => k,
            })
    }
}

impl Spec for JobSpec {
    const TYPE: ObjectType = ObjectType::JobSpec;
    type Id = JobSpecId;
    type Derived = ();

    fn derive(&self, _ctx: &DeriveCtx) {}
}

/// Which run of which spec created a job. Server-set and immutable.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SpecRunRef {
    pub spec: JobSpecId,
    pub revision: u32,
    pub number: u64,
}

/// One run of a spec, as `GET /job_specs/{ref}/runs` lists it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SpecRun {
    pub spec: JobSpecId,
    pub number: u64,
    pub revision: u32,
    /// The checked arguments `main` received.
    pub args: Map<String, Value>,
    /// Who or what started it.
    pub trigger: RunTrigger,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<crate::Principal>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// The jobs it created, top-level jobs first.
    pub jobs: Vec<JobId>,
    /// The run this one replayed or re-evaluated, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun_of: Option<u64>,
    /// Labels such as the commit it built: `main`'s, then merges (D153, D155).
    #[serde(default, skip_serializing_if = "crate::metadata::Metadata::is_empty")]
    pub metadata: crate::metadata::Metadata,
}

/// What started a spec run.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunTrigger {
    /// Through the API, the CLI or the GUI.
    Manual,
    /// A webhook delivery.
    Webhook {
        webhook_id: crate::ids::WebhookId,
        delivery_id: crate::ids::DeliveryId,
    },
    /// A job's task, with its job token; the run's jobs are its children.
    Job { job_id: JobId },
}

/// One saved revision of a spec's program.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SpecRevision {
    pub revision: u32,
    pub program: String,
    pub saved_at: chrono::DateTime<chrono::Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_by: Option<crate::Principal>,
}

/// One input of a spec: a parameter of its `main` whose default is an input builtin.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Input {
    pub name: String,
    #[serde(flatten)]
    pub kind: InputKind,
    /// The value used when a run gives none. `None` makes the input required, except for a
    /// boolean, which defaults to false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// Help text for the run dialog and `spec get`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// What an input holds, with its kind-specific rules.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputKind {
    String {
        /// Shown as a text area instead of a one-line field.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        multiline: bool,
        /// A regular expression the whole value must match.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pattern: Option<String>,
    },
    Integer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<i64>,
    },
    Number {
        #[serde(
            default,
            deserialize_with = "bound",
            skip_serializing_if = "Option::is_none"
        )]
        min: Option<f64>,
        #[serde(
            default,
            deserialize_with = "bound",
            skip_serializing_if = "Option::is_none"
        )]
        max: Option<f64>,
    },
    Boolean,
    /// One of `options`, shown as a dropdown.
    Choice {
        options: Vec<String>,
    },
    /// Any subset of `options`, shown as a multi-select.
    Choices {
        options: Vec<String>,
    },
    /// A graph of stages built from `blocks`, shown as the stage builder (D281).
    Stages {
        blocks: Vec<crate::plan::Block>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        presets: Vec<crate::plan::Preset>,
    },
}

/// Reads a number's bound.
///
/// With serde_json's `arbitrary_precision`, which starlark turns on, a decimal in an internally
/// tagged enum only reads as a [`Number`](serde_json::Number), not as an `f64`.
fn bound<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    let n = Option::<serde_json::Number>::deserialize(d)?;
    Ok(n.and_then(|n| n.as_f64()))
}

impl InputKind {
    /// The kind's wire name, for messages.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::String { .. } => "string",
            Self::Integer { .. } => "integer",
            Self::Number { .. } => "number",
            Self::Boolean => "boolean",
            Self::Choice { .. } => "choice",
            Self::Choices { .. } => "choices",
            Self::Stages { .. } => "stages",
        }
    }
}

impl Input {
    /// Whether this is a plan with a block whose settings depend on each other, which only the
    /// server can work out (D300).
    pub fn has_dynamic_blocks(&self) -> bool {
        matches!(&self.kind, InputKind::Stages { blocks, .. } if blocks.iter().any(|b| b.dynamic))
    }

    /// Whether a run must give this input.
    pub fn required(&self) -> bool {
        self.default.is_none() && self.kind != InputKind::Boolean
    }

    /// The value a run passes for this input, from what it gave: `None` falls back to the
    /// default. Strings are accepted for every kind, as the CLI and webhook payloads give them:
    /// `"4"` for an integer, `"true"` for a boolean, and `"linux,macos"` for choices.
    pub fn check(&self, given: Option<&Value>) -> Result<Value, String> {
        let value = match given {
            Some(Value::Null) | None => match (&self.default, &self.kind) {
                (Some(d), _) => return Ok(d.clone()),
                (None, InputKind::Boolean) => return Ok(Value::Bool(false)),
                (None, _) => return Err("is required".into()),
            },
            Some(v) => v,
        };
        match &self.kind {
            InputKind::String { pattern, .. } => {
                let Value::String(s) = value else {
                    return Err(format!("must be a string, not {value}"));
                };
                if let Some(p) = pattern {
                    let re = regex::Regex::new(&format!(r"\A(?:{p})\z"))
                        .map_err(|e| format!("has a bad pattern: {e}"))?;
                    if !re.is_match(s) {
                        return Err(format!("must match {p}"));
                    }
                }
                Ok(value.clone())
            }
            InputKind::Integer { min, max } => {
                let n = match value {
                    Value::Number(n) => n.as_i64(),
                    Value::String(s) => s.trim().parse().ok(),
                    _ => None,
                }
                .ok_or_else(|| format!("must be a whole number, not {value}"))?;
                if min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m) {
                    return Err(range(min, max));
                }
                Ok(Value::from(n))
            }
            InputKind::Number { min, max } => {
                let n = match value {
                    Value::Number(n) => n.as_f64(),
                    Value::String(s) => s.trim().parse().ok(),
                    _ => None,
                }
                .filter(|n: &f64| n.is_finite())
                .ok_or_else(|| format!("must be a number, not {value}"))?;
                if min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m) {
                    return Err(range(min, max));
                }
                Ok(Value::from(n))
            }
            InputKind::Boolean => match value {
                Value::Bool(b) => Ok(Value::Bool(*b)),
                Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "yes" | "1" => Ok(Value::Bool(true)),
                    "false" | "no" | "0" | "" => Ok(Value::Bool(false)),
                    _ => Err(format!("must be true or false, not {s:?}")),
                },
                _ => Err(format!("must be true or false, not {value}")),
            },
            InputKind::Choice { options } => {
                let Value::String(s) = value else {
                    return Err(format!("must be one of {}", options.join(", ")));
                };
                if options.contains(s) {
                    Ok(value.clone())
                } else {
                    Err(format!("must be one of {}, not {s:?}", options.join(", ")))
                }
            }
            InputKind::Choices { options } => {
                let picked: Vec<String> = match value {
                    Value::Array(items) => items
                        .iter()
                        .map(|v| v.as_str().map(str::to_owned))
                        .collect::<Option<_>>()
                        .ok_or("must be a list of strings")?,
                    Value::String(s) if s.trim().is_empty() => Vec::new(),
                    Value::String(s) => s.split(',').map(|p| p.trim().to_owned()).collect(),
                    _ => return Err(format!("must be a list of {}", options.join(", "))),
                };
                if let Some(bad) = picked.iter().find(|p| !options.contains(p)) {
                    return Err(format!("{bad:?} isn't one of {}", options.join(", ")));
                }
                // Kept in the options' order, without repeats.
                let ordered: Vec<Value> = options
                    .iter()
                    .filter(|o| picked.contains(o))
                    .map(|o| Value::String(o.clone()))
                    .collect();
                Ok(Value::Array(ordered))
            }
            InputKind::Stages { blocks, presets } => {
                crate::plan::check_value(value, blocks, presets)
            }
        }
    }
}

fn range<T: std::fmt::Display>(min: &Option<T>, max: &Option<T>) -> String {
    match (min, max) {
        (Some(a), Some(b)) => format!("must be between {a} and {b}"),
        (Some(a), None) => format!("must be at least {a}"),
        (None, Some(b)) => format!("must be at most {b}"),
        (None, None) => "is out of range".into(),
    }
}

/// One input a run's arguments failed, for `bad_args` (1032).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ArgProblem {
    /// The input's name, or the unknown argument's.
    pub input: String,
    pub message: String,
}

/// Checks `args` against `inputs`: fills defaults, normalizes values, and refuses
/// unknown names. Every problem is reported, not just the first.
pub fn check_args(
    inputs: &[Input],
    args: &Map<String, Value>,
) -> Result<Map<String, Value>, Vec<ArgProblem>> {
    let mut out = Map::new();
    let mut problems = Vec::new();
    for input in inputs {
        match input.check(args.get(&input.name)) {
            Ok(v) => {
                out.insert(input.name.clone(), v);
            }
            Err(message) => problems.push(ArgProblem {
                input: input.name.clone(),
                message,
            }),
        }
    }
    for name in args.keys() {
        if !inputs.iter().any(|i| i.name == *name) {
            problems.push(ArgProblem {
                input: name.clone(),
                message: "isn't an input of this spec".into(),
            });
        }
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems)
    }
}

/// What a spec program returned: a tree of jobs, stored with its run so a re-run can
/// replay it exactly.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct SpecOutput {
    pub jobs: Vec<SpecJob>,
    /// The run's metadata, from `run(jobs, metadata = ...)` (D154).
    #[serde(default, skip_serializing_if = "crate::metadata::Metadata::is_empty")]
    pub metadata: crate::metadata::Metadata,
}

/// One job of a [`SpecOutput`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SpecJob {
    /// Unique within the output, so jobs can name each other in `after`.
    pub key: u32,
    /// The job. Its `depends_on` holds only jobs that existed before the run; `parent` is set by
    /// the server.
    pub job: CreateJob,
    /// Jobs of the same output this one depends on, by key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<u32>,
    /// The stage of a plan that made it (plan 26).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// Jobs created as this job's children.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<SpecJob>,
}

impl SpecOutput {
    /// Every job of the tree, parents before their children.
    pub fn walk(&self) -> Vec<&SpecJob> {
        fn visit<'a>(jobs: &'a [SpecJob], out: &mut Vec<&'a SpecJob>) {
            for j in jobs {
                out.push(j);
                visit(&j.children, out);
            }
        }
        let mut out = Vec::new();
        visit(&self.jobs, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(kind: InputKind, default: Option<Value>) -> Input {
        Input {
            name: "x".into(),
            kind,
            default,
            description: None,
        }
    }

    #[test]
    fn inputs_check_and_normalize() {
        let int = input(
            InputKind::Integer {
                min: Some(1),
                max: Some(16),
            },
            Some(json!(4)),
        );
        assert_eq!(int.check(None), Ok(json!(4)));
        assert_eq!(int.check(Some(&json!("8"))), Ok(json!(8)));
        assert_eq!(
            int.check(Some(&json!(20))),
            Err("must be between 1 and 16".into())
        );
        let s = input(
            InputKind::String {
                multiline: false,
                pattern: Some("v[0-9]+".into()),
            },
            None,
        );
        assert!(s.required());
        assert_eq!(s.check(None), Err("is required".into()));
        assert_eq!(s.check(Some(&json!("v12"))), Ok(json!("v12")));
        assert!(
            s.check(Some(&json!("v12-rc"))).is_err(),
            "the whole value must match"
        );
        let b = input(InputKind::Boolean, None);
        assert!(!b.required());
        assert_eq!(b.check(None), Ok(json!(false)));
        assert_eq!(b.check(Some(&json!("yes"))), Ok(json!(true)));
        let choice = input(
            InputKind::Choice {
                options: vec!["staging".into(), "prod".into()],
            },
            Some(json!("staging")),
        );
        assert!(choice.check(Some(&json!("dev"))).is_err());
        let choices = input(
            InputKind::Choices {
                options: vec!["linux".into(), "macos".into(), "windows".into()],
            },
            Some(json!(["linux"])),
        );
        assert_eq!(
            choices.check(Some(&json!("windows, linux"))),
            Ok(json!(["linux", "windows"]))
        );
        assert!(choices.check(Some(&json!(["bsd"]))).is_err());
    }

    #[test]
    fn args_report_every_problem() {
        let inputs = vec![
            Input {
                name: "ref".into(),
                ..input(
                    InputKind::String {
                        multiline: false,
                        pattern: None,
                    },
                    None,
                )
            },
            Input {
                name: "shards".into(),
                ..input(
                    InputKind::Integer {
                        min: None,
                        max: None,
                    },
                    Some(json!(2)),
                )
            },
        ];
        let args = json!({"shards": "x", "nope": 1});
        let problems = check_args(&inputs, args.as_object().unwrap()).unwrap_err();
        let names: Vec<&str> = problems.iter().map(|p| p.input.as_str()).collect();
        assert_eq!(names, ["ref", "shards", "nope"]);
        let ok = check_args(&inputs, json!({"ref": "main"}).as_object().unwrap()).unwrap();
        assert_eq!(Value::Object(ok), json!({"ref": "main", "shards": 2}));
    }
}
