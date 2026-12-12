//! Result types for `context` commands and their three renderings.

use std::io::{self, Write};

use serde::Serialize;

use super::{Printer, Render, dash, write_table};
use crate::style::{ACCENT, OK};

/// One context as `context list` and `context show` print it. The token is never printed, only
/// what kind it is.
#[derive(Serialize)]
pub struct ContextOut {
    pub name: String,
    pub current: bool,
    pub api_url: String,
    pub project: Option<String>,
    /// What authenticates: a session, a role, a token file, or nothing.
    pub token: Option<String>,
    /// The trusted CA: its fingerprint, or the PEM file's path.
    pub ca: Option<String>,
}

/// The result of `context list`.
#[derive(Serialize)]
#[serde(transparent)]
pub struct ContextList(pub Vec<ContextOut>);

impl Render for ContextList {
    type Json = [ContextOut];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let mut t = p.table(&["", "NAME", "URL", "PROJECT", "TOKEN", "CA"]);
        for c in &self.0 {
            t.add_row(vec![
                if c.current {
                    p.paint_out(OK, "*")
                } else {
                    String::new()
                },
                p.paint_out(ACCENT, &c.name),
                c.api_url.clone(),
                dash(c.project.as_deref()),
                dash(c.token.as_deref()),
                dash(c.ca.as_deref()),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for c in &self.0 {
            let mark = if c.current { "*" } else { "" };
            writeln!(w, "{mark}\t{}\t{}", c.name, c.api_url)?;
        }
        Ok(())
    }
}

impl Render for ContextOut {
    type Json = Self;
    fn json(&self) -> &Self {
        self
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let title = if self.current {
            format!("{} (current)", self.name)
        } else {
            self.name.clone()
        };
        writeln!(w, "{}", p.paint_out(ACCENT, title))?;
        p.field(w, 8, "url", &self.api_url)?;
        p.field(w, 8, "project", dash(self.project.as_deref()))?;
        p.field(w, 8, "token", dash(self.token.as_deref()))?;
        p.field(w, 8, "ca", dash(self.ca.as_deref()))
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}\t{}", self.name, self.api_url)
    }
}
