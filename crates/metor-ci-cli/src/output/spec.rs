//! Result types for `spec` commands, and their three renderings.

use std::io::{self, Write};

use metor_ci_types::Object;
use metor_ci_types::api::RunCreated;
use metor_ci_types::spec::{Input, InputKind, JobSpec, SpecJob, SpecOutput, SpecRevision, SpecRun};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{Printer, Render, write_table};
use crate::style::{self, ACCENT, DIM, MUTED, OK};

/// The result of `spec list`.
pub struct SpecList(pub Vec<Object<JobSpec>>);

/// The result of `spec get` and `spec apply`.
pub struct SpecView {
    pub spec: Object<JobSpec>,
    /// Whether to print the program.
    pub program: bool,
}

/// The result of `spec run` and `spec rerun`.
#[derive(Serialize)]
pub struct RunOut {
    pub spec: String,
    #[serde(flatten)]
    pub created: RunCreated,
}

/// The result of `spec runs`.
#[derive(Serialize)]
pub struct RunsOut {
    pub spec: String,
    pub runs: Vec<SpecRun>,
}

/// The result of `spec revisions`.
pub struct RevisionsOut(pub Vec<SpecRevision>);

/// The result of `spec check`.
#[derive(Serialize)]
pub struct SpecCheckOut {
    pub inputs: Vec<Input>,
    pub args: Map<String, Value>,
    pub output: SpecOutput,
}

/// An input's kind and rules, such as `choice: staging|prod` or `integer 1..16`.
pub(super) fn kind_label(i: &Input) -> String {
    match &i.kind {
        InputKind::String { multiline, pattern } => {
            let mut s = if *multiline { "text" } else { "string" }.to_string();
            if let Some(p) = pattern {
                s.push_str(&format!(" /{p}/"));
            }
            s
        }
        InputKind::Integer { min, max } => bounded("integer", min, max),
        InputKind::Number { min, max } => bounded("number", min, max),
        InputKind::Boolean => "boolean".into(),
        InputKind::Choice { options } => format!("choice: {}", options.join("|")),
        InputKind::Choices { options } => format!("choices: {}", options.join(",")),
        InputKind::Stages { blocks, .. } => {
            let names: Vec<&str> = blocks.iter().map(|b| b.name.as_str()).collect();
            format!("stages: {}", names.join(","))
        }
    }
}

fn bounded<T: std::fmt::Display>(kind: &str, min: &Option<T>, max: &Option<T>) -> String {
    match (min, max) {
        (None, None) => kind.into(),
        (a, b) => format!(
            "{kind} {}..{}",
            a.as_ref().map(ToString::to_string).unwrap_or_default(),
            b.as_ref().map(ToString::to_string).unwrap_or_default()
        ),
    }
}

/// Says that a form asks for more than the inputs listed, if it is `dynamic` (D300).
pub(super) fn write_dynamic(p: &Printer, w: &mut dyn Write, dynamic: bool) -> io::Result<()> {
    if dynamic {
        let note = "additional inputs may depend on your selections";
        writeln!(w, "  {}", p.paint_out(DIM, note))?;
    }
    Ok(())
}

pub(super) fn default_label(i: &Input) -> String {
    match &i.default {
        _ if i.required() => "required".into(),
        Some(v) => v.to_string(),
        None => "false".into(),
    }
}

impl Render for SpecList {
    type Json = [Object<JobSpec>];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let mut t = p.table(&["ID", "NAME", "REVISION", "INPUTS", "DESCRIPTION"]);
        for s in &self.0 {
            t.add_row(vec![
                p.paint_out(ACCENT, format!("#{}", s.id)),
                s.name.clone(),
                s.spec.revision.to_string(),
                s.spec
                    .inputs
                    .iter()
                    .map(|i| i.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                s.spec.description.clone().unwrap_or_default(),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for s in &self.0 {
            writeln!(w, "{}\t{}\t{}", s.id, s.name, s.spec.revision)?;
        }
        Ok(())
    }
}

impl Render for SpecView {
    type Json = Object<JobSpec>;
    fn json(&self) -> &Self::Json {
        &self.spec
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let s = &self.spec;
        writeln!(
            w,
            "{}  {}",
            p.paint_out(ACCENT, format!("#{}", s.id)),
            s.name
        )?;
        if let Some(d) = &s.spec.description {
            p.field(w, 12, "description", d)?;
        }
        p.field(w, 12, "revision", s.spec.revision)?;
        p.field(
            w,
            12,
            "updated",
            format!("{} ago", style::age(p.now, s.updated_at)),
        )?;
        if s.spec.inputs.is_empty() {
            writeln!(w, "\n  {}", p.paint_out(DIM, "no inputs"))?;
        } else {
            writeln!(w)?;
            let mut t = p.table(&["INPUT", "KIND", "DEFAULT", "DESCRIPTION"]);
            for i in &s.spec.inputs {
                t.add_row(vec![
                    i.name.clone(),
                    kind_label(i),
                    default_label(i),
                    i.description.clone().unwrap_or_default(),
                ]);
            }
            write_table(w, &t)?;
            write_dynamic(p, w, s.spec.dynamic)?;
        }
        if self.program {
            writeln!(w, "\n  {}", p.paint_out(MUTED, "program"))?;
            for line in s.spec.program.lines() {
                writeln!(w, "  {line}")?;
            }
        }
        Ok(())
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        let s = &self.spec;
        writeln!(w, "{}\t{}\t{}", s.id, s.name, s.spec.revision)?;
        for i in &s.spec.inputs {
            writeln!(w, "{}\t{}\t{}", i.name, i.kind.as_str(), default_label(i))?;
        }
        Ok(())
    }
}

/// `#142  2 jobs  #57 #58` for a run.
fn run_line(p: &Printer, spec: &str, run: &SpecRun) -> String {
    let jobs = run
        .jobs
        .iter()
        .map(|j| p.paint_out(ACCENT, format!("#{j}")))
        .collect::<Vec<_>>()
        .join(" ");
    let again = run
        .rerun_of
        .map(|n| p.paint_out(DIM, format!(" (rerun of #{n})")))
        .unwrap_or_default();
    format!("{spec} #{}{again}  {jobs}", run.number)
}

impl Render for RunOut {
    type Json = Self;
    fn json(&self) -> &Self::Json {
        self
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        writeln!(
            w,
            " {} {}",
            p.paint_out(OK, "✓"),
            run_line(p, &self.spec, &self.created.run)
        )
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        let run = &self.created.run;
        let jobs: Vec<String> = run.jobs.iter().map(ToString::to_string).collect();
        writeln!(w, "{}\t{}", run.number, jobs.join(","))
    }
}

impl Render for RunsOut {
    type Json = Self;
    fn json(&self) -> &Self::Json {
        self
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let mut t = p.table(&["RUN", "REVISION", "TRIGGER", "ARGS", "JOBS", "AGE"]);
        for r in &self.runs {
            let trigger = match &r.trigger {
                metor_ci_types::spec::RunTrigger::Manual => "manual".to_string(),
                metor_ci_types::spec::RunTrigger::Webhook { delivery_id, .. } => {
                    format!("delivery {delivery_id}")
                }
                metor_ci_types::spec::RunTrigger::Job { job_id } => format!("job #{job_id}"),
            };
            t.add_row(vec![
                p.paint_out(ACCENT, format!("#{}", r.number)),
                r.revision.to_string(),
                trigger,
                serde_json::to_string(&r.args).unwrap_or_default(),
                r.jobs.len().to_string(),
                style::age(p.now, r.created_at),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for r in &self.runs {
            let jobs: Vec<String> = r.jobs.iter().map(ToString::to_string).collect();
            writeln!(w, "{}\t{}\t{}", r.number, r.revision, jobs.join(","))?;
        }
        Ok(())
    }
}

impl Render for RevisionsOut {
    type Json = [SpecRevision];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let mut t = p.table(&["REVISION", "SAVED", "BY", "LINES"]);
        for r in &self.0 {
            t.add_row(vec![
                r.revision.to_string(),
                format!("{} ago", style::age(p.now, r.saved_at)),
                r.saved_by.as_ref().map(|b| b.label()).unwrap_or_default(),
                r.program.lines().count().to_string(),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for r in &self.0 {
            writeln!(w, "{}\t{}", r.revision, r.saved_at.to_rfc3339())?;
        }
        Ok(())
    }
}

/// Renders a tree of [`SpecJob`]s with task counts, optionally showing keys and `after` deps.
pub(super) fn write_spec_tree(
    p: &Printer,
    w: &mut dyn Write,
    jobs: &[SpecJob],
    depth: usize,
    show_keys: bool,
) -> io::Result<()> {
    for j in jobs {
        let indent = "  ".repeat(depth);
        let name = j.job.name.as_deref().unwrap_or("job");
        let holds = match &j.job.gate {
            Some(g) if g.optional => "optional gate".to_owned(),
            Some(_) => "gate".to_owned(),
            None => format!("{} tasks", j.job.tasks.len()),
        };
        let tasks = p.paint_out(DIM, format!("({holds})"));
        if show_keys {
            let after = if j.after.is_empty() {
                String::new()
            } else {
                let keys: Vec<String> = j.after.iter().map(|k| format!("[{k}]")).collect();
                p.paint_out(DIM, format!(" after {}", keys.join(" ")))
            };
            writeln!(w, "  {indent}[{}] {name} {tasks}{after}", j.key)?;
        } else {
            writeln!(w, "  {indent}{name} {tasks}")?;
        }
        write_spec_tree(p, w, &j.children, depth + 1, show_keys)?;
    }
    Ok(())
}

impl Render for SpecCheckOut {
    type Json = Self;
    fn json(&self) -> &Self::Json {
        self
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let args = serde_json::to_string(&self.args).unwrap_or_default();
        writeln!(w, " {} args {args}", p.paint_out(OK, "✓"))?;
        write_spec_tree(p, w, &self.output.jobs, 0, true)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(
            w,
            "{}",
            serde_json::to_string(&self.output).unwrap_or_default()
        )
    }
}
