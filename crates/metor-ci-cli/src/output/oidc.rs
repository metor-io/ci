//! Result types for `oidc` commands (plan 23).

use std::io::{self, Write};

use chrono::{DateTime, Utc};
use metor_ci_types::api::IdTokenRecord;
use metor_ci_types::id_token::{IdTokenClaims, Jwks};
use serde::Serialize;

use super::{Printer, Render, dash, write_table};
use crate::style::{self, DIM};

/// The result of `oidc token`: the token alone in pretty and raw output, so
/// `$(metor-ci oidc token)` works; JSON adds its decoded claims.
#[derive(Serialize)]
pub struct IdTokenOut {
    pub token: String,
    pub jti: String,
    pub expires_at: DateTime<Utc>,
    pub claims: IdTokenClaims,
}

/// The result of `oidc list`, and the ID token section of `job get`.
pub struct IdTokenRecords {
    pub items: Vec<IdTokenRecord>,
    /// Prints an "ID tokens" heading first, as a section of another view.
    pub section: bool,
}

/// The result of `oidc jwks`: always JSON, since it is uploaded as is.
pub struct JwksOut(pub Jwks);

impl Render for IdTokenOut {
    type Json = Self;
    fn json(&self) -> &Self {
        self
    }
    fn pretty(&self, _: &Printer, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", self.token)
    }
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", self.token)
    }
}

impl Render for IdTokenRecords {
    type Json = [IdTokenRecord];
    fn json(&self) -> &Self::Json {
        &self.items
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        if self.section {
            writeln!(w, "\n{}", p.paint_out(DIM, "ID tokens"))?;
        }
        if self.items.is_empty() {
            return writeln!(w, "{}", p.paint_out(DIM, "no ID tokens issued"));
        }
        let mut t = p.table(&["ISSUED", "TASK", "AUDIENCE", "SUBJECT", "EXPIRES"]);
        for r in &self.items {
            let expires = if r.expires_at > p.now {
                format!("in {}", style::age(r.expires_at, p.now))
            } else {
                "expired".to_owned()
            };
            t.add_row(vec![
                format!("{} ago", style::age(p.now, r.issued_at)),
                dash(r.task.as_ref()),
                r.audience.clone(),
                r.sub.clone(),
                expires,
            ]);
        }
        write_table(w, &t)
    }

    /// `jti task audience sub issued_at expires_at` per token, tab-separated.
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for r in &self.items {
            writeln!(
                w,
                "{}\t{}\t{}\t{}\t{}\t{}",
                r.jti,
                r.task.as_ref().map_or("-", |t| t.as_str()),
                r.audience,
                r.sub,
                r.issued_at.to_rfc3339(),
                r.expires_at.to_rfc3339()
            )?;
        }
        Ok(())
    }
}

impl Render for JwksOut {
    type Json = Jwks;
    fn json(&self) -> &Jwks {
        &self.0
    }
    fn pretty(&self, _: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let json = serde_json::to_string_pretty(&self.0).map_err(io::Error::other)?;
        writeln!(w, "{json}")
    }
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        let json = serde_json::to_string(&self.0).map_err(io::Error::other)?;
        writeln!(w, "{json}")
    }
}
