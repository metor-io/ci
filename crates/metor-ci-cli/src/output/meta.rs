//! Metadata as `meta get` and `meta set` print it (plan 16).

use std::io::{self, Write};

use metor_ci_types::Metadata;
use metor_ci_types::metadata::well_known;

use super::{Printer, Render, write_table};

/// One object's metadata.
pub struct MetaOut(pub Metadata);

impl Render for MetaOut {
    type Json = Metadata;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    /// Each entry as renderers read it, with its link when it has one (D151, D152).
    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        if self.0.is_empty() {
            return writeln!(w, "no metadata");
        }
        let repo = self.0.get(well_known::GIT_REPO).and_then(|v| v.as_str());
        let mut t = p.table(&["KEY", "VALUE", "LINK"]);
        for (key, entry) in self.0.entries() {
            t.add_row(vec![
                key.to_owned(),
                entry.text(),
                entry.href(repo).unwrap_or_default(),
            ]);
        }
        write_table(w, &t)
    }

    /// `KEY<TAB>JSON` per entry.
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for (k, v) in self.0.iter() {
            writeln!(w, "{k}\t{v}")?;
        }
        Ok(())
    }
}
