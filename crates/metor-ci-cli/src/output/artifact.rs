//! Result types for `artifact` commands, and their three renderings (plan 20).

use std::io::{self, Write};

use metor_ci_types::artifact::{ArtifactKind, BlobState, TestCounts};
use metor_ci_types::{Artifact, Object};

use super::{Printer, Render, dash, write_table};
use crate::style::{self, ACCENT, DIM, ERR, OK, WARN};

/// The result of `artifact list`.
pub struct ArtifactList(pub Vec<Object<Artifact>>);
/// The result of `artifact get`.
pub struct ArtifactView(pub Object<Artifact>);

/// `12 passed, 1 failed`, leaving out zero counts other than passed.
fn counts_text(c: &TestCounts) -> String {
    let mut parts = vec![format!("{} passed", c.passed)];
    for (n, what) in [
        (c.failed, "failed"),
        (c.errored, "errored"),
        (c.skipped, "skipped"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {what}"));
        }
    }
    parts.join(", ")
}

/// The counts, red when anything failed.
fn counts_painted(p: &Printer, c: &TestCounts) -> String {
    let style = if c.failed + c.errored > 0 { ERR } else { OK };
    p.paint_out(style, counts_text(c))
}

/// `ready`, `uploading` or `expired`, for raw output.
fn blob_state(b: &BlobState) -> &'static str {
    match b {
        BlobState::Uploading { .. } => "uploading",
        BlobState::Ready { .. } => "ready",
        BlobState::Expired { .. } => "expired",
    }
}

/// The size, with a pill for bytes that can't be downloaded.
fn blob_painted(p: &Printer, b: &BlobState) -> String {
    let size = style::size(b.size());
    match b {
        BlobState::Ready { .. } => size,
        BlobState::Uploading { .. } => format!("{size}  {}", p.paint_out(WARN, "uploading")),
        BlobState::Expired { .. } => p.paint_out(DIM, format!("{size} expired")),
    }
}

/// What the artifact holds, in a few words.
fn summary(p: &Printer, a: &Artifact) -> String {
    match &a.kind {
        ArtifactKind::File { blob, .. } => blob_painted(p, blob),
        ArtifactKind::TestReport { counts, blob, .. } => match blob {
            BlobState::Ready { .. } => counts_painted(p, counts),
            _ => format!("{}  {}", counts_painted(p, counts), blob_painted(p, blob)),
        },
        ArtifactKind::Annotation { style, .. } => {
            p.paint_out(DIM, format!("{style:?}").to_lowercase())
        }
        ArtifactKind::Action { inputs, .. } => p.paint_out(
            DIM,
            match inputs.len() {
                1 => "1 input".to_string(),
                n => format!("{n} inputs"),
            },
        ),
    }
}

/// `id kind name job task state size-or-counts`.
fn row_raw(a: &Object<Artifact>) -> String {
    let s = &a.spec;
    let (state, detail) = match &s.kind {
        ArtifactKind::File { blob, .. } => (blob_state(blob), blob.size().to_string()),
        ArtifactKind::TestReport { counts, blob, .. } => (
            blob_state(blob),
            format!(
                "{}/{}/{}/{}",
                counts.passed, counts.failed, counts.errored, counts.skipped
            ),
        ),
        ArtifactKind::Annotation { .. } | ArtifactKind::Action { .. } => ("-", "-".into()),
    };
    format!(
        "{}\t{}\t{}\t{}\t{}\t{state}\t{detail}",
        a.id,
        s.kind_name(),
        s.name(),
        s.job,
        dash(s.task.as_ref()),
    )
}

impl Render for ArtifactList {
    type Json = [Object<Artifact>];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        if self.0.is_empty() {
            return writeln!(w, "no artifacts");
        }
        let mut t = p.table(&["ID", "KIND", "NAME", "JOB", "TASK", "", "AGE"]);
        for a in &self.0 {
            t.add_row(vec![
                p.paint_out(ACCENT, format!("#{}", a.id)),
                a.spec.kind_name().to_string(),
                a.spec.name().to_owned(),
                format!("#{}", a.spec.job),
                dash(a.spec.task.as_ref()),
                summary(p, &a.spec),
                style::age(p.now, a.created_at),
            ]);
        }
        write_table(w, &t)
    }

    /// `id kind name job task state detail` per artifact: the size of a file, and
    /// `passed/failed/errored/skipped` of a test report.
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for a in &self.0 {
            writeln!(w, "{}", row_raw(a))?;
        }
        Ok(())
    }
}

impl Render for ArtifactView {
    type Json = Object<Artifact>;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let a = &self.0;
        let s = &a.spec;
        writeln!(
            w,
            "{}  {}  {}",
            p.paint_out(ACCENT, format!("#{}", a.id)),
            s.name(),
            p.paint_out(DIM, s.kind_name()),
        )?;
        p.field(w, 12, "job", format!("#{}", s.job))?;
        p.field(w, 12, "task", dash(s.task.as_ref()))?;
        match &s.kind {
            ArtifactKind::File {
                content_type, blob, ..
            } => {
                p.field(w, 12, "type", content_type)?;
                p.field(w, 12, "size", blob_painted(p, blob))?;
                p.field(w, 12, "sha256", blob.sha256())?;
            }
            ArtifactKind::TestReport { counts, blob, .. } => {
                p.field(w, 12, "tests", counts_painted(p, counts))?;
                if let Some(ms) = counts.duration_ms {
                    p.field(w, 12, "duration", format!("{:.1}s", ms as f64 / 1000.0))?;
                }
                p.field(w, 12, "size", blob_painted(p, blob))?;
            }
            ArtifactKind::Action {
                description,
                inputs,
                ..
            } => {
                if !description.is_empty() {
                    p.field(w, 12, "about", description)?;
                }
                let names: Vec<&str> = inputs.iter().map(|i| i.name.as_str()).collect();
                p.field(
                    w,
                    12,
                    "inputs",
                    if names.is_empty() {
                        "—".to_string()
                    } else {
                        names.join(", ")
                    },
                )?;
            }
            ArtifactKind::Annotation { style, body, .. } => {
                p.field(w, 12, "style", format!("{style:?}").to_lowercase())?;
                writeln!(w)?;
                for line in body.lines() {
                    writeln!(w, "  {line}")?;
                }
                return Ok(());
            }
        }
        p.field(w, 12, "created", style::ts(a.created_at))
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", row_raw(&self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_leave_out_zeros() {
        let c = TestCounts {
            passed: 3,
            failed: 0,
            errored: 1,
            skipped: 0,
            duration_ms: None,
        };
        assert_eq!(counts_text(&c), "3 passed, 1 errored");
    }
}
