//! Result types for `job` commands and their three renderings.

use std::collections::HashMap;
use std::io::{self, Write};

use metor_ci_types::{
    Job, JobState, JobStateKind, Object, ProjectId, RunnerId, RunnerSelector, TaskState,
};

use super::{Printer, Render, dash, write_table};
use crate::style::{self, ACCENT, DIM};

/// Runner names by id, from one cached `runners().list`.
pub type RunnerNames = HashMap<RunnerId, String>;

/// The result of `job list`: a page of jobs plus runner names for the table.
pub struct JobList {
    pub jobs: Vec<Object<Job>>,
    pub runners: RunnerNames,
    /// Project names by id, when the list spans every project; adds a PROJECT column.
    pub projects: Option<HashMap<ProjectId, String>>,
}

/// The result of `job get`: one job with its tasks.
pub struct JobView {
    pub job: Object<Job>,
    pub runners: RunnerNames,
}

/// The result of `job create`/`job run`.
pub struct JobCreated(pub Object<Job>);

fn runner_label(names: &RunnerNames, id: Option<RunnerId>) -> String {
    match id {
        Some(id) => names.get(&id).cloned().unwrap_or_else(|| format!("#{id}")),
        None => "—".into(),
    }
}

/// A project's name, or its id when the name isn't known.
pub fn project_label(names: &HashMap<ProjectId, String>, id: Option<ProjectId>) -> String {
    match id {
        Some(id) => names.get(&id).cloned().unwrap_or_else(|| format!("#{id}")),
        None => "—".into(),
    }
}

fn task_progress(job: &Object<Job>) -> String {
    let c = job.derived.task_counts;
    let done = c.succeeded + c.failed + c.cancelled + c.skipped;
    format!("{done}/{}", done + c.pending + c.running)
}

/// `id state name runner_id created_at`.
fn job_row_raw(j: &Object<Job>) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}",
        j.id,
        j.spec.state.kind(),
        j.name,
        dash(j.spec.state.ran_by()),
        style::ts(j.created_at)
    )
}

impl JobList {
    /// `3 jobs · 1 running · 1 failed`.
    pub fn summary(&self) -> String {
        let n = |k: JobStateKind| {
            self.jobs
                .iter()
                .filter(|j| j.spec.state.kind() == k)
                .count()
        };
        let mut s = format!(
            "{} job{}",
            self.jobs.len(),
            if self.jobs.len() == 1 { "" } else { "s" }
        );
        for k in [
            JobStateKind::Running,
            JobStateKind::AwaitingInput,
            JobStateKind::Waiting,
            JobStateKind::Failed,
        ] {
            if n(k) > 0 {
                s.push_str(&format!(" · {} {k}", n(k)));
            }
        }
        s
    }
}

impl Render for JobList {
    type Json = [Object<Job>];
    fn json(&self) -> &Self::Json {
        &self.jobs
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let mut headers = vec!["ID"];
        if self.projects.is_some() {
            headers.push("PROJECT");
        }
        headers.extend(["NAME", "STATE", "TASKS", "RUNNER", "AGE"]);
        let mut t = p.table(&headers);
        for j in &self.jobs {
            let mut row = vec![p.paint_out(ACCENT, format!("#{}", j.id))];
            if let Some(names) = &self.projects {
                row.push(project_label(names, j.project));
            }
            t.add_row(row.into_iter().chain([
                j.name.clone(),
                style::job_state(p.color_out, &j.spec.state, j.spec.allow_failure),
                task_progress(j),
                runner_label(&self.runners, j.spec.state.ran_by()),
                style::age(p.now, j.created_at),
            ]));
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for j in &self.jobs {
            writeln!(w, "{}", job_row_raw(j))?;
        }
        Ok(())
    }
}

/// `os = "linux" ∧ tags ∋ "gpu"`.
fn selector(s: &RunnerSelector) -> String {
    fn go(s: &RunnerSelector, nested: bool) -> String {
        match s {
            RunnerSelector::Exact { key, value } => format!("{key} = {value}"),
            RunnerSelector::Contains { key, value } => format!("{key} ∋ {value}"),
            RunnerSelector::All { selectors } if selectors.is_empty() => "any runner".into(),
            RunnerSelector::Any { selectors } if selectors.is_empty() => "no runner".into(),
            RunnerSelector::All { selectors } | RunnerSelector::Any { selectors } => {
                let op = if matches!(s, RunnerSelector::All { .. }) {
                    " ∧ "
                } else {
                    " ∨ "
                };
                let inner: Vec<_> = selectors.iter().map(|c| go(c, true)).collect();
                let joined = inner.join(op);
                if nested && selectors.len() > 1 {
                    format!("({joined})")
                } else {
                    joined
                }
            }
        }
    }
    go(s, false)
}

impl Render for JobView {
    type Json = Object<Job>;
    fn json(&self) -> &Self::Json {
        &self.job
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let j = &self.job;
        let c = p.color_out;
        writeln!(
            w,
            "{}  {}  {}",
            p.paint_out(ACCENT, format!("#{}", j.id)),
            j.name,
            style::job_state(c, &j.spec.state, j.spec.allow_failure)
        )?;
        p.field(
            w,
            13,
            "runner",
            runner_label(&self.runners, j.spec.state.ran_by()),
        )?;
        p.field(
            w,
            13,
            "parent",
            j.spec.parent.map_or("—".into(), |p| format!("#{p}")),
        )?;
        let deps: Vec<_> = j.spec.depends_on.iter().map(|d| format!("#{d}")).collect();
        p.field(
            w,
            13,
            "depends",
            if deps.is_empty() {
                "—".into()
            } else {
                deps.join(", ")
            },
        )?;
        if let Some(q) = j.spec.queue {
            let waited = j
                .spec
                .enqueued_at
                .map(|t| format!(" · waited {}", style::age(j.created_at, t)))
                .unwrap_or_default();
            p.field(w, 13, "queue", format!("#{q}{waited}"))?;
        }
        p.field(w, 13, "selector", selector(&j.spec.runner_selector))?;
        p.field(w, 13, "version", j.version)?;
        p.field(w, 13, "allow_failure", j.spec.allow_failure)?;
        p.field(
            w,
            13,
            "created",
            format!("{} ago", style::age(p.now, j.created_at)),
        )?;
        let (started, finished) = style::job_times(&j.spec.state);
        if let Some(t) = started {
            p.field(w, 13, "started", format!("{} ago", style::age(p.now, t)))?;
        }
        if let Some(t) = finished {
            p.field(w, 13, "finished", format!("{} ago", style::age(p.now, t)))?;
        }
        // Metadata, each entry as renderers read it: `git.commit  53ccffd`.
        for (key, entry) in j.spec.metadata.entries() {
            p.field(w, 13, key, entry.text())?;
        }
        if let Some(gate) = &j.spec.gate {
            return super::gate::write_gate(p, w, gate);
        }
        writeln!(w)?;
        let mut t = p.table(&["TASK", "STATE", "DURATION", "DEPENDS"]);
        for task in &j.spec.tasks {
            let dur = match (task.state.started_at(), task.state.finished_at()) {
                (Some(s), Some(f)) => style::duration(f - s),
                (Some(s), None) => style::duration(p.now - s),
                _ => "—".into(),
            };
            let deps: Vec<_> = task.depends_on.iter().map(|d| d.as_str()).collect();
            t.add_row(vec![
                style::paint(c, style::task_color(task.id.as_str()), task.id.as_str()),
                style::task_state(c, task),
                dur,
                if deps.is_empty() {
                    style::paint(c, DIM, "—")
                } else {
                    deps.join(", ")
                },
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        let j = &self.job;
        writeln!(w, "{}", job_row_raw(j))?;
        for t in &j.spec.tasks {
            let reason = match &t.state {
                TaskState::Failed { reason, .. } => Some(style::task_reason(reason)),
                _ => None,
            };
            let (started, finished) = (t.state.started_at(), t.state.finished_at());
            writeln!(
                w,
                "{}/{}\t{}\t{}\t{}\t{}",
                j.id,
                t.id,
                t.state.kind(),
                dash(reason),
                dash(started.map(style::ts)),
                dash(finished.map(style::ts)),
            )?;
        }
        Ok(())
    }
}

impl Render for JobCreated {
    type Json = Object<Job>;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let j = &self.0;
        let n = j.spec.tasks.len();
        let mut s = format!(
            " {} created job {} {:?} ({n} task{})",
            p.paint_out(style::OK, "✓"),
            p.paint_out(ACCENT, format!("#{}", j.id)),
            j.name,
            if n == 1 { "" } else { "s" }
        );
        if matches!(j.spec.state, JobState::Blocked) {
            let deps: Vec<_> = j.spec.depends_on.iter().map(|d| format!("#{d}")).collect();
            s.push_str(&format!(" · blocked on {}", deps.join(", ")));
        }
        writeln!(w, "{s}")
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", self.0.id)
    }
}
