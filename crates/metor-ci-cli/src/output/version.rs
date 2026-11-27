//! The `version` result and its three renderings.

use std::io::{self, Write};

use metor_ci_types::api::ServerInfo;
use serde::Serialize;

use super::{Printer, Render, dash};
use crate::style::{ACCENT, MUTED};

/// The result of `version`.
#[derive(Serialize)]
pub struct VersionOut {
    pub client_version: String,
    pub server: Option<ServerInfo>,
    /// Server clock minus local clock, in seconds.
    #[serde(skip)]
    pub skew_secs: Option<f64>,
}

impl Render for VersionOut {
    type Json = Self;
    fn json(&self) -> &Self {
        self
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let mut s = format!(
            "{} {} (client)",
            p.paint_out(ACCENT, "metor-ci"),
            self.client_version
        );
        if let Some(i) = &self.server {
            s.push_str(&format!(
                " · server {} · api v{} · stale {}s",
                i.server_version, i.api_version, i.runner_stale_after_secs
            ));
        }
        if let Some(k) = self.skew_secs {
            s.push_str(&format!(" · skew {k:+.1}s"));
        }
        writeln!(w, "{s}")?;
        if self.server.is_none() {
            writeln!(w, "{}", p.paint_out(MUTED, "server unreachable"))?;
        }
        Ok(())
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(
            w,
            "{}\t{}\t{}\t{}",
            self.client_version,
            dash(self.server.as_ref().map(|s| &s.server_version)),
            dash(self.server.as_ref().map(|s| s.api_version)),
            dash(self.skew_secs.map(|k| format!("{k:.3}"))),
        )
    }
}
