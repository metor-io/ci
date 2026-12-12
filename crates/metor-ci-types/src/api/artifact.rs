//! `/artifacts`: creating artifacts, uploading their bytes and downloading them (plan 20).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::ApiError;
use super::list::{MAX_FILTER_IDS, comma_list};
use crate::artifact::{AnnotationStyle, ArtifactKindName, TestCounts, TestFormat};
use crate::codes::Code;
use crate::ids::{JobId, JobSpecId, ProjectId, TaskKey};

/// `POST /artifacts`.
///
/// A file or test report starts `uploading`; its bytes go to the URL from
/// `POST /artifacts/{id}/upload`, then `POST /artifacts/{id}/complete` makes it `ready`. An
/// annotation is stored whole, and replaces the job's annotation with the same context.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CreateArtifact {
    pub job: JobId,
    /// The task that made it, which must be one of the job's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskKey>,
    #[serde(flatten)]
    pub kind: NewArtifact,
}

/// The kind-specific part of [`CreateArtifact`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NewArtifact {
    File {
        path: String,
        /// `application/octet-stream` when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_type: Option<String>,
        /// The bytes' size and lowercase hex SHA-256, which the upload must match.
        size: u64,
        sha256: String,
    },
    TestReport {
        path: String,
        #[serde(default)]
        format: TestFormat,
        counts: TestCounts,
        /// The size and digest of the JSON case list uploaded as the report's blob.
        size: u64,
        sha256: String,
    },
    Annotation {
        /// [`DEFAULT_CONTEXT`](crate::artifact::DEFAULT_CONTEXT) when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<String>,
        #[serde(default)]
        style: AnnotationStyle,
        body: String,
    },
    /// A spec program to run from the job's page. One with the label the job already has
    /// replaces it (200).
    Action {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        program: String,
    },
}

/// `POST /artifacts/{id}/upload`: where to `PUT` an uploading artifact's bytes.
///
/// The request must carry every header in `headers`, which the URL's signature covers, and no
/// `Authorization`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct UploadUrl {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub expires_at: DateTime<Utc>,
}

/// `POST /artifacts/{id}/link`: a presigned download URL for a ready artifact (D191).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DownloadLink {
    pub url: String,
    pub expires_at: DateTime<Utc>,
}

/// `GET /artifacts` filters. Every field is optional and ANDed; all are watchable.
#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ArtifactFilter {
    /// Only objects in this project. Nested routes set it from the path (D165).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// `?job=4,7`: artifacts of these jobs, at most [`MAX_FILTER_IDS`].
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "comma_list::option"
    )]
    pub job: Option<Vec<JobId>>,
    /// With `job`, or alone: artifacts made by tasks with this key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskKey>,
    /// `?kind=file,test_report`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "comma_list::option"
    )]
    pub kind: Option<Vec<ArtifactKindName>>,
    /// Artifacts of jobs created by runs of this spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<JobSpecId>,
    /// With `spec`: artifacts of jobs created by this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_run: Option<u64>,
}

impl ArtifactFilter {
    /// Rejects a `job` list longer than [`MAX_FILTER_IDS`].
    pub fn check(&self) -> Result<(), ApiError> {
        if self.job.as_ref().is_some_and(|j| j.len() > MAX_FILTER_IDS) {
            return Err(ApiError::new(
                Code::BadRequest,
                format!("job takes at most {MAX_FILTER_IDS} ids"),
            )
            .with_details(serde_json::json!({ "field": "job" })));
        }
        Ok(())
    }
}

/// `POST /artifacts/{id}/run`: runs an action with `args`, checked against its inputs.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct RunAction {
    #[serde(default)]
    pub args: serde_json::Map<String, serde_json::Value>,
}

/// What running an action created: plain root jobs with `trigger: action` (D188).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ActionRun {
    /// The jobs created, top-level first. A job that waits in a queue has no id yet.
    pub jobs: Vec<crate::ids::JobId>,
    /// What the program printed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub printed: Vec<String>,
}
