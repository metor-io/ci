//! Result types for `queue` commands and enqueued jobs, and their three renderings.

use std::io::{self, Write};

use metor_ci_types::api::Enqueued;
use metor_ci_types::{Object, Queue};

use super::{Printer, Render, dash, write_table};
use crate::style::{self, ACCENT, DIM, MUTED, WARN};

/// The result of `queue list`.
pub struct QueueList(pub Vec<Object<Queue>>);
/// The result of `queue get` and queue writes.
pub struct QueueView(pub Object<Queue>);
/// A job that was enqueued rather than created, with the queue as the user named it.
pub struct JobEnqueued {
    pub enqueued: Enqueued,
    pub queue: String,
}

fn occupancy(q: &Object<Queue>) -> String {
    format!("{}/{}", q.spec.active.len(), q.spec.concurrency)
}

/// `id name active/concurrency waiting paused|running`.
fn queue_row_raw(q: &Object<Queue>) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}",
        q.id,
        q.name,
        occupancy(q),
        q.spec.entries.len(),
        if q.spec.paused { "paused" } else { "running" }
    )
}

fn paused_pill(p: &Printer, q: &Object<Queue>) -> String {
    if q.spec.paused {
        p.paint_out(WARN, "paused")
    } else {
        String::new()
    }
}

impl Render for QueueList {
    type Json = [Object<Queue>];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let mut t = p.table(&["ID", "NAME", "ACTIVE", "WAITING", ""]);
        for q in &self.0 {
            t.add_row(vec![
                p.paint_out(ACCENT, format!("#{}", q.id)),
                q.name.clone(),
                occupancy(q),
                q.spec.entries.len().to_string(),
                paused_pill(p, q),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for q in &self.0 {
            writeln!(w, "{}", queue_row_raw(q))?;
        }
        Ok(())
    }
}

impl Render for QueueView {
    type Json = Object<Queue>;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let q = &self.0;
        let pill = paused_pill(p, q);
        let gap = if pill.is_empty() { "" } else { "  " };
        writeln!(
            w,
            "{}  {}{gap}{pill}",
            p.paint_out(ACCENT, format!("#{}", q.id)),
            q.name,
        )?;
        let field = |w: &mut dyn Write, k: &str, v: String| {
            writeln!(w, "  {}  {v}", p.paint_out(MUTED, format!("{k:<12}")))
        };
        field(w, "active", occupancy(q))?;
        let active: Vec<String> = q.spec.active.iter().map(|j| format!("#{j}")).collect();
        field(
            w,
            "jobs",
            if active.is_empty() {
                "—".into()
            } else {
                active.join(", ")
            },
        )?;
        field(w, "version", q.version.to_string())?;
        if q.spec.entries.is_empty() {
            return writeln!(w, "\n  {}", p.paint_out(DIM, "nothing waiting"));
        }
        writeln!(w)?;
        let mut t = p.table(&["POS", "ENTRY", "NAME", "PARENT", "WAITING"]);
        for (i, e) in q.spec.entries.iter().enumerate() {
            t.add_row(vec![
                (i + 1).to_string(),
                p.paint_out(ACCENT, format!("{}", e.id)),
                e.job.name.clone().unwrap_or_else(|| "job".into()),
                dash(e.job.parent.map(|p| format!("#{p}"))),
                style::age(p.now, e.enqueued_at),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", queue_row_raw(&self.0))?;
        for (i, e) in self.0.spec.entries.iter().enumerate() {
            writeln!(
                w,
                "{}\t{}\t{}\t{}",
                i + 1,
                e.id,
                e.job.name.as_deref().unwrap_or("job"),
                style::ts(e.enqueued_at)
            )?;
        }
        Ok(())
    }
}

impl Render for JobEnqueued {
    type Json = Enqueued;
    fn json(&self) -> &Self::Json {
        &self.enqueued
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let e = &self.enqueued;
        writeln!(
            w,
            " {} enqueued in {} at position {} (entry {})",
            p.paint_out(WARN, "⧗"),
            p.paint_out(ACCENT, &self.queue),
            e.position,
            e.entry_id
        )
    }

    /// `entry:<id>`, so a script that expects a job id fails loudly instead of misreading it.
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "entry:{}", self.enqueued.entry_id)
    }
}
