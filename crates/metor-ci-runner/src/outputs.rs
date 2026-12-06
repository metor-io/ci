//! A task's declared outputs: the files its `artifacts` and `junit` globs match, uploaded once
//! its process exits and before its terminal state is sent (plan 20 §3).
//!
//! Failures go to the task's `system` log and never change its result.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use metor_ci_types::test_report::TestReport;
use metor_ci_types::{Code, JobId, Task};

use crate::api::ControlPlane;
use crate::logs::TaskLog;

/// A file a glob matched.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Match {
    /// Its path relative to the work directory, with `/` separators: the artifact's name.
    pub path: String,
    pub local: PathBuf,
}

/// The files `globs` match under `workdir`, each once, in path order.
///
/// Only regular files count. A match that resolves outside the work directory through a
/// symlink is skipped, as is one whose path isn't UTF-8. Each skip, and each glob that matched
/// nothing, adds a line to `notes`.
pub(crate) fn expand(workdir: &Path, globs: &[String], notes: &mut Vec<String>) -> Vec<Match> {
    let mut found = BTreeSet::new();
    let Ok(root) = workdir.canonicalize() else {
        notes.push(format!("work directory {} is gone", workdir.display()));
        return Vec::new();
    };
    let opts = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    for g in globs {
        let pattern = format!("{}/{g}", glob::Pattern::escape(&workdir.to_string_lossy()));
        let paths = match glob::glob_with(&pattern, opts) {
            Ok(p) => p,
            Err(e) => {
                notes.push(format!("glob {g:?}: {}", e.msg));
                continue;
            }
        };
        let mut matched = false;
        for entry in paths {
            let local = match entry {
                Ok(p) => p,
                Err(e) => {
                    notes.push(format!("glob {g:?}: {e}"));
                    continue;
                }
            };
            let Ok(rel) = local.strip_prefix(workdir) else {
                continue;
            };
            let Some(path) = rel.to_str().map(|p| p.replace('\\', "/")) else {
                notes.push(format!("skipping {}: not UTF-8", rel.display()));
                continue;
            };
            match local.canonicalize() {
                Ok(real) if !real.starts_with(&root) => {
                    notes.push(format!(
                        "skipping {path}: it links outside the work directory"
                    ));
                    continue;
                }
                Err(e) => {
                    notes.push(format!("skipping {path}: {e}"));
                    continue;
                }
                Ok(_) => {}
            }
            if local.is_file() {
                matched = true;
                found.insert(Match { path, local });
            }
        }
        if !matched {
            notes.push(format!("no files match {g:?}"));
        }
    }
    found.into_iter().collect()
}

/// Uploads what `task`'s globs match under `workdir`, as the job token `token`, and reports each
/// upload or failure in `log`.
pub(crate) async fn upload<C: ControlPlane>(
    cp: &C,
    token: &str,
    job: JobId,
    task: &Task,
    workdir: &Path,
    log: &TaskLog,
) {
    if task.artifacts.is_empty() && task.junit.is_empty() {
        return;
    }
    let note = |line: &str| log.system(&format!("[metor-ci] {line}\n"));
    let failed = |code: Code, what: String, e: &dyn std::fmt::Display| {
        note(&format!("{}: {what}: {e}", code.as_str()));
    };
    let (dir, artifacts, junit) = (
        workdir.to_owned(),
        task.artifacts.clone(),
        task.junit.clone(),
    );
    let expanded = tokio::task::spawn_blocking(move || {
        let mut notes = Vec::new();
        let files = expand(&dir, &artifacts, &mut notes);
        let reports = expand(&dir, &junit, &mut notes);
        (files, reports, notes)
    })
    .await;
    let Ok((files, reports, notes)) = expanded else {
        return;
    };
    for n in &notes {
        note(n);
    }
    let key = &task.id;
    for m in files {
        match cp.upload_file(token, job, key, &m.local, &m.path).await {
            Ok(a) => note(&format!(
                "uploaded {} ({}) as artifact #{}",
                m.path,
                human_size(a.spec.blob().map_or(0, |b| b.size())),
                a.id
            )),
            Err(e) if e.is(Code::ArtifactsDisabled) => return note(DISABLED),
            Err(e) => failed(
                Code::ArtifactUploadFailed,
                format!("uploading {} failed", m.path),
                &e,
            ),
        }
    }
    for m in reports {
        let local = m.local.clone();
        let parsed = tokio::task::spawn_blocking(move || {
            let xml = std::fs::read_to_string(&local).map_err(|e| e.to_string())?;
            TestReport::parse_junit(&xml).map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        let report = match parsed {
            Ok(r) => r,
            Err(e) => {
                failed(
                    Code::TestReportParseFailed,
                    format!("{} isn't a JUnit report", m.path),
                    &e,
                );
                continue;
            }
        };
        match cp.upload_report(token, job, key, &m.path, &report).await {
            Ok(a) => {
                let c = report.counts;
                note(&format!(
                    "uploaded {} as test report #{}: {} passed, {} failed, {} errored, {} skipped",
                    m.path, a.id, c.passed, c.failed, c.errored, c.skipped
                ));
            }
            Err(e) if e.is(Code::ArtifactsDisabled) => return note(DISABLED),
            Err(e) => failed(
                Code::ArtifactUploadFailed,
                format!("uploading test report {} failed", m.path),
                &e,
            ),
        }
    }
}

const DISABLED: &str = "the server has no artifact store; not uploading this task's outputs";

/// `1.5 MiB`, for log lines.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn globs_match_files_inside_the_work_dir() {
        let dir = tempfile::tempdir().unwrap();
        let w = dir.path().join("work [1]");
        fs::create_dir_all(w.join("dist/assets")).unwrap();
        fs::write(w.join("dist/app.wasm"), "w").unwrap();
        fs::write(w.join("dist/assets/a.css"), "c").unwrap();
        fs::write(w.join("junit.xml"), "<x/>").unwrap();
        fs::write(dir.path().join("secret"), "s").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("secret"), w.join("dist/leak")).unwrap();
        let mut notes = Vec::new();
        let got = expand(
            &w,
            &[
                "dist/*".into(),
                "dist/**/*.css".into(),
                "dist/app.wasm".into(),
                "missing/*".into(),
            ],
            &mut notes,
        );
        let paths: Vec<&str> = got.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths, ["dist/app.wasm", "dist/assets/a.css"]);
        assert!(
            notes
                .iter()
                .any(|n| n.contains("dist/leak") && n.contains("outside")),
            "{notes:?}"
        );
        assert!(
            notes.iter().any(|n| n == "no files match \"missing/*\""),
            "{notes:?}"
        );
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(human_size(12), "12 B");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }
}
