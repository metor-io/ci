//! JobSpec requests and responses.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ids::JobId;
use crate::spec::{JobSpec, SpecRevision, SpecRun};

/// `POST /job_specs`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CreateJobSpec {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub program: String,
}

impl CreateJobSpec {
    /// Splits the body into the spec's name and spec. The server fills `inputs` and `revision`.
    pub fn into_parts(self) -> (String, JobSpec) {
        (
            self.name,
            JobSpec {
                metadata: Default::default(),
                description: self.description,
                program: self.program,
                inputs: Vec::new(),
                dynamic: false,
                revision: 0,
                last_run: None,
            },
        )
    }
}

/// `POST /job_specs/{ref}/runs`: the arguments, checked against the spec's inputs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct RunSpec {
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub args: Map<String, Value>,
}

/// `POST /job_specs/{ref}/runs/{n}/rerun` query: `latest=true` re-evaluates the newest revision
/// with the run's arguments instead of replaying its jobs.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct RerunParams {
    #[serde(default)]
    pub latest: bool,
}

/// The answer to a run or a re-run: the run, with the jobs it created.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RunCreated {
    pub run: SpecRun,
    /// What `main` printed, for `spec run` and `spec check` to show.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub printed: Vec<String>,
}

/// The answer to cancelling a run (D179).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct RunCancelled {
    /// The run's jobs it cancelled or started cancelling.
    pub jobs: u32,
    /// The run's entries it removed from queues before they became jobs.
    pub entries: u32,
}

impl RunCreated {
    /// The run's top-level jobs come first; the first is the one to follow.
    pub fn first_job(&self) -> Option<JobId> {
        self.run.jobs.first().copied()
    }
}

/// `GET /job_specs/{ref}/runs`, newest first.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct SpecRunList {
    pub items: Vec<SpecRun>,
    /// The `before` cursor for the next page, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before: Option<u64>,
}

/// `GET /job_specs/{ref}/runs` paging.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct RunPage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Runs numbered below this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    /// `?meta.KEY=VALUE`: runs whose metadata holds each entry (D156), as query pairs.
    #[serde(skip)]
    pub meta: crate::metadata::MetaFilter,
}

/// `GET /job_specs/{ref}/revisions`, newest first.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct SpecRevisionList {
    pub items: Vec<SpecRevision>,
}

/// `POST /job_specs/check`: evaluates a program without saving it, for `spec check`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CheckSpec {
    pub program: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub args: Map<String, Value>,
}

/// What `POST /job_specs/check` found: the inputs and, when the arguments passed, the jobs the
/// program would create.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SpecChecked {
    pub inputs: Vec<crate::spec::Input>,
    pub output: crate::spec::SpecOutput,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub printed: Vec<String>,
}
