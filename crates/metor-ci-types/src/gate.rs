//! Gates: jobs that wait for a person, whose answer decides which jobs they contain (plan 26).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::principal::Principal;
use crate::spec::Input;

/// What a gate asks and what it does with the answer. A job has either tasks or a gate.
///
/// Immutable, apart from `answer`, which the server sets once (D298).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Gate {
    /// The Starlark program that declares the gate's function. It is evaluated again with the
    /// answer.
    pub program: String,
    /// The program's top-level function that takes the answer and returns jobs.
    pub entry: String,
    /// The function's inputs, which the gate's form asks for. Server-owned.
    #[serde(default)]
    pub inputs: Vec<Input>,
    /// What the function reads as `ctx.values`, such as the commit the gate is about.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub values: Map<String, Value>,
    /// An optional gate is a root job outside the run, so the run neither waits for it nor fails
    /// with it, and no job may depend on it (D288).
    #[serde(default)]
    pub optional: bool,
    /// Cancels the gate this long after it opens. `None` waits forever (D289).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// An earlier gate's answer, for the form to open on (D290). Server-set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefill: Option<Prefill>,
    /// Server-set.
    #[serde(default)]
    pub answer: Option<Answer>,
}

impl Gate {
    /// What the next gate that asks the same question opens on, when this one is job `id`: its
    /// answer, or what it opened on itself if nobody answered it.
    pub fn next_prefill(&self, id: crate::ids::JobId) -> Option<Prefill> {
        match &self.answer {
            Some(a) => Some(Prefill {
                from: id,
                args: a.args.clone(),
            }),
            None => self.prefill.clone(),
        }
        .filter(|p| !p.args.is_empty())
    }
}

/// The answer a re-run gate starts from.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Prefill {
    /// The gate that was answered. It may have been deleted since.
    pub from: crate::ids::JobId,
    pub args: Map<String, Value>,
}

/// Who answered a gate, and with what.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Answer {
    /// The checked arguments the gate's function received.
    pub args: Map<String, Value>,
    pub answered_by: Principal,
    pub answered_at: DateTime<Utc>,
}
