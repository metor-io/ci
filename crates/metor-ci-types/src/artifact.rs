//! Artifacts: what a job produces besides its logs and state (plan 20, D182).
//!
//! Files and test reports keep their bytes in an S3 store, which clients reach through
//! presigned URLs (D183, D202). Annotations are markdown cards stored in the object itself.

use core::fmt;
use core::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{ArtifactId, JobId, TaskKey};
use crate::object::{DeriveCtx, ObjectType, Spec};
use crate::spec::SpecRunRef;

/// Something a job produced. Its name is its path, for files and test reports, or its context,
/// for annotations.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Artifact {
    pub job: JobId,
    /// The task that made it, if a task did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskKey>,
    /// The job's spec run, so filters and watches can match a whole run. Server-set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_run: Option<SpecRunRef>,
    #[serde(flatten)]
    pub kind: ArtifactKind,
}

/// What an artifact is, with the fields of its kind.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArtifactKind {
    /// A file from the job's work directory.
    File {
        /// Relative to the job's work directory, as uploaded.
        path: String,
        content_type: String,
        /// Server-owned.
        blob: BlobState,
    },
    /// Test results parsed from a report file. The blob is the JSON list of every case (D186).
    TestReport {
        /// The file it was parsed from.
        path: String,
        format: TestFormat,
        counts: TestCounts,
        /// Server-owned.
        blob: BlobState,
    },
    /// A markdown card on the job's page. One per context and job (D187).
    Annotation {
        context: String,
        #[serde(default)]
        style: AnnotationStyle,
        /// CommonMark, at most [`MAX_ANNOTATION_BYTES`].
        body: String,
    },
    /// A spec program people can run from the job's page, as a button (D188). One per label
    /// and job.
    Action {
        label: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        description: String,
        /// A Starlark spec program; `ctx.action.job` is the publishing job.
        program: String,
        /// `main`'s inputs, read by the server when the action is added (D141).
        #[serde(default)]
        inputs: Vec<crate::spec::Input>,
    },
}

/// The kind of an artifact, without its fields.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKindName {
    File,
    TestReport,
    Annotation,
    Action,
}

impl ArtifactKindName {
    /// Every kind.
    pub const ALL: [Self; 4] = [Self::File, Self::TestReport, Self::Annotation, Self::Action];

    /// The wire name, such as `"test_report"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::TestReport => "test_report",
            Self::Annotation => "annotation",
            Self::Action => "action",
        }
    }
}

impl fmt::Display for ArtifactKindName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ArtifactKindName {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| format!("unknown artifact kind {s:?}"))
    }
}

/// The largest annotation body, in bytes.
pub const MAX_ANNOTATION_BYTES: usize = 64 * 1024;

/// The context an annotation without one gets.
pub const DEFAULT_CONTEXT: &str = "default";

/// Where an artifact's bytes are.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BlobState {
    /// Declared on create and not yet confirmed. The store rejects an upload whose bytes
    /// differ from the declared size and digest (D202).
    Uploading {
        size: u64,
        sha256: String,
    },
    Ready {
        size: u64,
        sha256: String,
    },
    /// Past `retention_days`: the bytes are gone, the object stays (D185).
    Expired {
        size: u64,
        sha256: String,
        expired_at: DateTime<Utc>,
    },
}

impl BlobState {
    /// The declared or stored size in bytes.
    pub fn size(&self) -> u64 {
        match self {
            Self::Uploading { size, .. }
            | Self::Ready { size, .. }
            | Self::Expired { size, .. } => *size,
        }
    }

    /// The lowercase hex SHA-256 of the bytes.
    pub fn sha256(&self) -> &str {
        match self {
            Self::Uploading { sha256, .. }
            | Self::Ready { sha256, .. }
            | Self::Expired { sha256, .. } => sha256,
        }
    }

    /// Returns `true` once the bytes can be downloaded.
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }
}

/// The format a test report was parsed from.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TestFormat {
    #[default]
    Junit,
}

/// A test report's totals.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TestCounts {
    pub passed: u32,
    pub failed: u32,
    pub errored: u32,
    pub skipped: u32,
    /// The whole report's run time, when the report gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

impl TestCounts {
    /// Every case counted.
    pub fn total(&self) -> u32 {
        self.passed + self.failed + self.errored + self.skipped
    }
}

/// How an annotation card is styled.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationStyle {
    #[default]
    Info,
    Success,
    Warning,
    Error,
}

impl Artifact {
    /// The kind, without its fields.
    pub fn kind_name(&self) -> ArtifactKindName {
        match self.kind {
            ArtifactKind::File { .. } => ArtifactKindName::File,
            ArtifactKind::TestReport { .. } => ArtifactKindName::TestReport,
            ArtifactKind::Annotation { .. } => ArtifactKindName::Annotation,
            ArtifactKind::Action { .. } => ArtifactKindName::Action,
        }
    }

    /// The bytes' state, for the kinds that have bytes.
    pub fn blob(&self) -> Option<&BlobState> {
        match &self.kind {
            ArtifactKind::File { blob, .. } | ArtifactKind::TestReport { blob, .. } => Some(blob),
            ArtifactKind::Annotation { .. } | ArtifactKind::Action { .. } => None,
        }
    }

    /// Mutable access to the bytes' state, for the server.
    pub fn blob_mut(&mut self) -> Option<&mut BlobState> {
        match &mut self.kind {
            ArtifactKind::File { blob, .. } | ArtifactKind::TestReport { blob, .. } => Some(blob),
            ArtifactKind::Annotation { .. } | ArtifactKind::Action { .. } => None,
        }
    }

    /// The object name: the path of a file or report, the context of an annotation, the label
    /// of an action.
    pub fn name(&self) -> &str {
        match &self.kind {
            ArtifactKind::File { path, .. } | ArtifactKind::TestReport { path, .. } => path,
            ArtifactKind::Annotation { context, .. } => context,
            ArtifactKind::Action { label, .. } => label,
        }
    }

    /// The content type a download is served with.
    pub fn content_type(&self) -> &str {
        match &self.kind {
            ArtifactKind::File { content_type, .. } => content_type,
            ArtifactKind::TestReport { .. } => "application/json",
            ArtifactKind::Annotation { .. } => "text/markdown",
            ArtifactKind::Action { .. } => "text/x-starlark",
        }
    }
}

impl Spec for Artifact {
    const TYPE: ObjectType = ObjectType::Artifact;
    type Id = ArtifactId;
    type Derived = ();

    fn derive(&self, _ctx: &DeriveCtx) {}
}
