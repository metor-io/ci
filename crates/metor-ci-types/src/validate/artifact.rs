//! Artifact checks: paths, content types, digests, annotation contexts and bodies.

use super::{ValidationError, Violation};
use crate::api::{CreateArtifact, NewArtifact};
use crate::artifact::{Artifact, ArtifactKind, MAX_ANNOTATION_BYTES};
use crate::codes::Code;

/// The longest artifact path, in bytes.
pub const MAX_ARTIFACT_PATH: usize = 1024;

/// The longest action label, in characters.
pub const MAX_ACTION_LABEL: usize = 64;
/// The longest action description, in characters.
pub const MAX_ACTION_DESCRIPTION: usize = 1000;

const MAX_CONTENT_TYPE: usize = 255;
const MAX_CONTEXT: usize = 64;

/// Checks a new artifact's fields. The server checks the job, task and size limit itself.
pub fn validate_artifact_create(req: &CreateArtifact) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    match &req.kind {
        NewArtifact::File {
            path,
            content_type,
            sha256,
            ..
        } => {
            v.extend(check_path(path));
            if let Some(ct) = content_type {
                v.extend(check_content_type(ct));
            }
            v.extend(check_sha256(sha256));
        }
        NewArtifact::TestReport { path, sha256, .. } => {
            v.extend(check_path(path));
            v.extend(check_sha256(sha256));
        }
        NewArtifact::Annotation { context, body, .. } => {
            if let Some(c) = context {
                v.extend(check_context(c));
            }
            v.extend(check_body(body));
        }
        NewArtifact::Action {
            label,
            description,
            program,
        } => {
            let bad = |at: &str, why: String| Violation::new(at, Code::BadAction, why);
            let chars = label.chars().count();
            if label.trim().is_empty() || chars > MAX_ACTION_LABEL {
                v.push(bad(
                    "/label",
                    format!("labels are 1-{MAX_ACTION_LABEL} characters"),
                ));
            } else if label.chars().any(char::is_control) {
                v.push(bad("/label", "labels have no control characters".into()));
            }
            if description
                .as_ref()
                .is_some_and(|d| d.chars().count() > MAX_ACTION_DESCRIPTION)
            {
                v.push(bad(
                    "/description",
                    format!("descriptions are at most {MAX_ACTION_DESCRIPTION} characters"),
                ));
            }
            if program.trim().is_empty() || program.len() > super::MAX_PROGRAM {
                v.push(bad(
                    "/program",
                    format!("programs are 1 byte to {} KiB", super::MAX_PROGRAM >> 10),
                ));
            }
        }
    }
    ValidationError::check(v)
}

/// Checks a `PUT` of an artifact: only an annotation's style and body may change.
pub fn validate_artifact_update(old: &Artifact, new: &Artifact) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    let fixed = |field: &str| {
        Violation::new(
            format!("/{field}"),
            Code::ServerOwnedField,
            format!("{field} can't change"),
        )
    };
    if old.job != new.job {
        v.push(fixed("job"));
    }
    if old.task != new.task {
        v.push(fixed("task"));
    }
    if old.spec_run != new.spec_run {
        v.push(fixed("spec_run"));
    }
    match (&old.kind, &new.kind) {
        (
            ArtifactKind::Annotation { context: a, .. },
            ArtifactKind::Annotation {
                context: b, body, ..
            },
        ) => {
            if a != b {
                v.push(fixed("context"));
            }
            v.extend(check_body(body));
        }
        (ArtifactKind::Annotation { .. }, _) => v.push(fixed("kind")),
        _ => v.push(Violation::new(
            "",
            Code::BadArtifact,
            "only annotations can be changed; files, test reports and actions are immutable",
        )),
    }
    ValidationError::check(v)
}

/// The most globs a task's `artifacts` or `junit` lists.
pub const MAX_TASK_GLOBS: usize = 32;

/// Checks a task's `artifacts` or `junit` globs, at JSON pointer `at`. Each is a relative path
/// pattern that stays inside the job's work directory.
pub(super) fn check_globs(at: &str, globs: &[String], v: &mut Vec<Violation>) {
    if globs.len() > MAX_TASK_GLOBS {
        v.push(Violation::new(
            at,
            Code::TooMany,
            format!("{} globs; the limit is {MAX_TASK_GLOBS}", globs.len()),
        ));
    }
    for (i, g) in globs.iter().enumerate() {
        let at = format!("{at}/{i}");
        if let Some(bad) = check_relative(&at, "glob", g) {
            v.push(bad);
        } else if let Err(e) = glob::Pattern::new(g) {
            v.push(Violation::new(
                at,
                Code::BadArtifact,
                format!("glob {g:?}: {}", e.msg),
            ));
        }
    }
}

/// A relative path of `/`-separated parts, none empty, `.` or `..`.
fn check_path(path: &str) -> Option<Violation> {
    check_relative("/path", "path", path)
}

fn check_relative(at: &str, what: &str, path: &str) -> Option<Violation> {
    let bad = |why: &str| {
        Some(Violation::new(
            at,
            Code::BadArtifact,
            format!("{what} {path:?} {why}"),
        ))
    };
    if path.is_empty() || path.len() > MAX_ARTIFACT_PATH {
        return bad(&format!("must be 1-{MAX_ARTIFACT_PATH} bytes"));
    }
    if path.starts_with('/') {
        return bad("must be relative to the job's work directory");
    }
    if path.chars().any(|c| c.is_control() || c == '\\') {
        return bad("has a control character or backslash");
    }
    if path
        .split('/')
        .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return bad("has an empty, `.` or `..` part");
    }
    None
}

fn check_content_type(ct: &str) -> Option<Violation> {
    let ok = !ct.is_empty()
        && ct.len() <= MAX_CONTENT_TYPE
        && ct.contains('/')
        && ct.bytes().all(|b| b.is_ascii_graphic() || b == b' ');
    (!ok).then(|| {
        Violation::new(
            "/content_type",
            Code::BadArtifact,
            format!("content type {ct:?} is not a media type"),
        )
    })
}

fn check_sha256(sha: &str) -> Option<Violation> {
    let ok = sha.len() == 64 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (!ok).then(|| {
        Violation::new(
            "/sha256",
            Code::BadArtifact,
            "sha256 is 64 lowercase hex digits",
        )
    })
}

fn check_context(c: &str) -> Option<Violation> {
    let ok = (1..=MAX_CONTEXT).contains(&c.len())
        && c.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'));
    (!ok).then(|| {
        Violation::new(
            "/context",
            Code::BadArtifact,
            format!("context {c:?} is not 1-{MAX_CONTEXT} characters of [a-z0-9_.-]"),
        )
    })
}

fn check_body(body: &str) -> Option<Violation> {
    (body.len() > MAX_ANNOTATION_BYTES).then(|| {
        Violation::new(
            "/body",
            Code::BadArtifact,
            format!(
                "the body is {} bytes; the limit is {MAX_ANNOTATION_BYTES}",
                body.len()
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::JobId;

    fn file(path: &str, sha: &str) -> CreateArtifact {
        CreateArtifact {
            job: JobId(1),
            task: None,
            kind: NewArtifact::File {
                path: path.into(),
                content_type: None,
                size: 1,
                sha256: sha.into(),
            },
        }
    }

    const SHA: &str = "a3f5c0d1e2b4a6c8d0e2f4a6b8c0d2e4f6a8b0c2d4e6f8a0b2c4d6e8f0a2b4c6";

    #[test]
    fn paths() {
        for ok in [
            "a",
            "dist/x.tar.gz",
            "target/nextest/ci/junit.xml",
            ".hidden/f",
        ] {
            assert!(validate_artifact_create(&file(ok, SHA)).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "a/../b",
            "./a",
            "a//b",
            "a/",
            "a\\b",
            "a\nb",
        ] {
            let e = validate_artifact_create(&file(bad, SHA)).unwrap_err();
            assert_eq!(e.code(), Code::BadArtifact, "{bad:?}");
        }
    }

    #[test]
    fn digests_and_contexts() {
        assert!(validate_artifact_create(&file("a", &SHA.to_uppercase())).is_err());
        assert!(validate_artifact_create(&file("a", &SHA[1..])).is_err());
        let note = |context: &str, body: String| CreateArtifact {
            job: JobId(1),
            task: None,
            kind: NewArtifact::Annotation {
                context: Some(context.into()),
                style: Default::default(),
                body,
            },
        };
        assert!(validate_artifact_create(&note("clippy.v2", "**hi**".into())).is_ok());
        assert!(validate_artifact_create(&note("Clippy", String::new())).is_err());
        let big = "x".repeat(MAX_ANNOTATION_BYTES + 1);
        assert!(validate_artifact_create(&note("a", big)).is_err());
    }
}
