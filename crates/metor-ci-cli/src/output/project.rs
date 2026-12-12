//! Result types for `project` commands.

use std::io::{self, Write};

use metor_ci_types::{Object, Project};

use super::{Printer, Render, dash, write_table};
use crate::style::{ACCENT, DIM};

/// The result of `project list`, with the project commands use now marked.
pub struct ProjectList {
    pub projects: Vec<Object<Project>>,
    pub current: String,
}

/// The result of `project get` and `project create`.
pub struct ProjectView(pub Object<Project>);

impl Render for ProjectList {
    type Json = [Object<Project>];
    fn json(&self) -> &Self::Json {
        &self.projects
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let mut t = p.table(&["", "ID", "NAME", "DESCRIPTION"]);
        for pr in &self.projects {
            let mark = if pr.name == self.current { "*" } else { "" };
            t.add_row(vec![
                mark.to_owned(),
                p.paint_out(ACCENT, format!("#{}", pr.id)),
                pr.name.clone(),
                dash(pr.spec.description.clone()),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for pr in &self.projects {
            writeln!(w, "{}\t{}", pr.id, pr.name)?;
        }
        Ok(())
    }
}

impl Render for ProjectView {
    type Json = Object<Project>;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let pr = &self.0;
        writeln!(
            w,
            "{}  {}",
            p.paint_out(ACCENT, format!("#{}", pr.id)),
            pr.name
        )?;
        p.field(w, 12, "description", dash(pr.spec.description.clone()))?;
        p.field(w, 12, "version", pr.version)?;
        let sub = match &pr.spec.id_token_sub {
            Some(keys) => keys.join(","),
            None => "default (project, spec, trigger)".to_owned(),
        };
        p.field(w, 12, "token sub", sub)?;
        if pr.spec.metadata.is_empty() {
            return writeln!(w, "\n  {}", p.paint_out(DIM, "no metadata"));
        }
        writeln!(w)?;
        for (k, v) in pr.spec.metadata.iter() {
            p.field(w, 12, k, v)?;
        }
        Ok(())
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}\t{}", self.0.id, self.0.name)
    }
}
