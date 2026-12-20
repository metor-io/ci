//! Submitting gates, and previews of what a submission or a run would create (plan 26).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ids::{JobId, QueueId};
use crate::spec::Input;

/// `POST /jobs/{id}/submit`, `/preview` and `/form`: the arguments for the gate's function,
/// checked against its inputs.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SubmitGate {
    #[serde(default)]
    pub args: Map<String, Value>,
}

/// What submitting a gate created.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct GateSubmitted {
    /// The jobs created, top-level first. A job that waits in a queue has no id yet.
    pub jobs: Vec<JobId>,
    /// What the program printed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub printed: Vec<String>,
}

/// What a gate or a spec asks for, given the arguments so far (D300). Arguments that don't pass
/// count as not given yet.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Form {
    pub inputs: Vec<Input>,
    /// For each stages input, the settings of every stage whose block is
    /// [dynamic](crate::plan::Block::dynamic), by stage id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stages: BTreeMap<String, BTreeMap<String, Vec<Input>>>,
}

/// The jobs a submission or a spec run would create, without creating them (D295).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Preview {
    /// In tree order: parents before their children.
    pub jobs: Vec<PreviewJob>,
    /// What the program printed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub printed: Vec<String>,
}

/// One job of a [`Preview`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PreviewJob {
    /// Unique within the preview, so jobs can name each other.
    pub key: u32,
    pub name: String,
    /// The key of the job it would be a child of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u32>,
    /// The keys of the jobs it would wait for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<u32>,
    /// The stage of the plan it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// Whether it waits for nothing and would join its line right away. Otherwise `place` is
    /// where it would stand if it joined now.
    pub starts_now: bool,
    /// `None` for a gate, which waits for a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
}

/// Where a job would stand in line: an estimate, since several runners empty a line faster and
/// blocked jobs created earlier go ahead once they unblock.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Place {
    /// It would wait for a runner.
    Runner {
        /// 1 for the next in line.
        position: u32,
        /// The online runners that could take it.
        runners: u32,
        /// The jobs those runners are working on.
        running: u32,
    },
    /// It would wait in its queue.
    Queue {
        queue: QueueId,
        name: String,
        /// 1 for the next in line.
        position: u32,
        /// The jobs holding the queue's slots.
        active: u32,
    },
    /// No online runner could take it.
    NoRunner,
}
