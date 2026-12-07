//! Result types for `auth` commands and their three renderings.

use std::io::{self, Write};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::{Printer, Render, dash};
use crate::style::{ACCENT, OK};

/// The result of `auth keygen`.
#[derive(Serialize)]
pub struct KeygenOut {
    pub private_key_path: PathBuf,
    pub public_key_path: PathBuf,
    pub public_key: String,
}

/// The result of `auth keygen --oidc`.
#[derive(Serialize)]
pub struct OidcKeygenOut {
    pub private_key_path: PathBuf,
    /// The key's id in the JWKS.
    pub kid: String,
}

/// The result of `auth mint`.
#[derive(Serialize)]
pub struct MintOut {
    pub token: String,
    pub role: &'static str,
    pub runner_name: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

/// The result of `auth delegate`.
#[derive(Serialize)]
pub struct DelegateOut {
    pub certificate: String,
    pub session_key: String,
    pub max_role: &'static str,
    pub expires_at: DateTime<Utc>,
}

/// The result of `auth inspect`.
#[derive(Serialize)]
pub struct TokenOut {
    pub role: Option<&'static str>,
    pub runner_name: Option<String>,
    /// A session token's `(session id, provider, subject)`.
    pub session: Option<(i64, String, String)>,
    pub rights: Vec<String>,
    /// A certificate's `(session key, max role)`.
    pub delegation: Option<(String, String)>,
    pub job_scope: Option<i64>,
    pub expires_at: Option<DateTime<Utc>>,
    pub blocks: usize,
    pub verified: bool,
}

impl Render for KeygenOut {
    type Json = Self;
    fn json(&self) -> &Self {
        self
    }
    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let ok = p.paint_out(OK, "✓");
        writeln!(w, " {ok} wrote {}", self.private_key_path.display())?;
        writeln!(w, " {ok} wrote {}", self.public_key_path.display())
    }
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", self.public_key)
    }
}

impl Render for OidcKeygenOut {
    type Json = Self;
    fn json(&self) -> &Self {
        self
    }
    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let ok = p.paint_out(OK, "✓");
        writeln!(
            w,
            " {ok} wrote {} (kid {})",
            self.private_key_path.display(),
            self.kid
        )
    }
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", self.kid)
    }
}

impl Render for MintOut {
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

impl Render for DelegateOut {
    type Json = Self;
    fn json(&self) -> &Self {
        self
    }
    fn pretty(&self, _: &Printer, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", self.certificate)
    }
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", self.certificate)
    }
}

impl Render for TokenOut {
    type Json = Self;
    fn json(&self) -> &Self {
        self
    }
    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        if let Some((key, max_role)) = &self.delegation {
            writeln!(w, "{}", p.paint_out(ACCENT, "session certificate"))?;
            p.field(w, 10, "key", key)?;
            p.field(w, 10, "max role", max_role)?;
        } else if let Some((id, provider, subject)) = &self.session {
            writeln!(w, "{}", p.paint_out(ACCENT, "session token"))?;
            p.field(w, 10, "session", id)?;
            p.field(w, 10, "identity", format!("{provider} · {subject}"))?;
            p.field(w, 10, "role", self.role.unwrap_or("—"))?;
            for r in &self.rights {
                p.field(w, 10, "right", r)?;
            }
        } else {
            writeln!(w, "{}", p.paint_out(ACCENT, "token"))?;
            p.field(w, 10, "role", self.role.unwrap_or("—"))?;
            p.field(w, 10, "runner", self.runner_name.as_deref().unwrap_or("—"))?;
        }
        if let Some(j) = self.job_scope {
            p.field(w, 10, "scope", format!("job_scope({j}) · metor-ci:job:{j}"))?;
        }
        p.field(
            w,
            10,
            "expires",
            self.expires_at.map_or("never".into(), crate::style::ts),
        )?;
        p.field(w, 10, "blocks", self.blocks)?;
        p.field(
            w,
            10,
            "signature",
            if self.verified {
                p.paint_out(OK, "verified")
            } else {
                "not checked (pass --public-key)".into()
            },
        )
    }
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(
            w,
            "{}\t{}\t{}\t{}\t{}",
            dash(self.role),
            dash(self.runner_name.as_ref()),
            dash(self.job_scope),
            dash(self.expires_at.map(crate::style::ts)),
            self.blocks
        )
    }
}
