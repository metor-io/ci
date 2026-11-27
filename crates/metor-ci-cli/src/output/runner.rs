//! Result types for `runner` commands and their three renderings.

use std::io::{self, Write};

use metor_ci_types::runner::well_known as wk;
use metor_ci_types::{Object, Runner};
use serde_json::Value;

use super::{Printer, Render, write_table};
use crate::style::{self, ACCENT, DIM, MUTED, OK};

/// The result of `runner list`.
pub struct RunnerList(pub Vec<Object<Runner>>);
/// The result of `runner get`.
pub struct RunnerView(pub Object<Runner>);

fn status(p: &Printer, r: &Object<Runner>) -> String {
    if r.derived.online {
        p.paint_out(OK, "● online")
    } else {
        p.paint_out(DIM, "○ offline")
    }
}

/// A metadata value for display: strings unquoted, arrays comma-joined.
fn meta_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "—".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| meta_str(Some(x)))
            .collect::<Vec<_>>()
            .join(","),
        Some(v) => v.to_string(),
    }
}

/// `id name online|offline last_seen metadata_json`.
fn runner_row_raw(r: &Object<Runner>) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}",
        r.id,
        r.name,
        if r.derived.online {
            "online"
        } else {
            "offline"
        },
        style::ts(r.spec.last_seen),
        serde_json::to_string(&r.spec.metadata).unwrap_or_default()
    )
}

impl Render for RunnerList {
    type Json = [Object<Runner>];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let mut t = p.table(&[
            "ID",
            "NAME",
            "STATUS",
            "LAST-SEEN",
            "OS",
            "ARCH",
            "CORES",
            "TAGS",
        ]);
        for r in &self.0 {
            let m = &r.spec.metadata;
            t.add_row(vec![
                p.paint_out(ACCENT, format!("#{}", r.id)),
                r.name.clone(),
                status(p, r),
                format!("{} ago", style::age(p.now, r.spec.last_seen)),
                meta_str(m.get(wk::OS)),
                meta_str(m.get(wk::ARCH)),
                meta_str(m.get(wk::CORE_COUNT)),
                meta_str(m.get(wk::TAGS)),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for r in &self.0 {
            writeln!(w, "{}", runner_row_raw(r))?;
        }
        Ok(())
    }
}

impl Render for RunnerView {
    type Json = Object<Runner>;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let r = &self.0;
        writeln!(
            w,
            "{}  {}  {}",
            p.paint_out(ACCENT, format!("#{}", r.id)),
            r.name,
            status(p, r)
        )?;
        let field = |w: &mut dyn Write, k: &str, v: String| {
            writeln!(w, "  {}  {v}", p.paint_out(MUTED, format!("{k:<12}")))
        };
        field(
            w,
            "last seen",
            format!("{} ago", style::age(p.now, r.spec.last_seen)),
        )?;
        field(w, "version", r.version.to_string())?;
        field(
            w,
            "registered",
            format!("{} ago", style::age(p.now, r.created_at)),
        )?;
        for (k, v) in &r.spec.metadata {
            field(w, k, meta_str(Some(v)))?;
        }
        Ok(())
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", runner_row_raw(&self.0))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn meta_strings() {
        use serde_json::json;
        assert_eq!(super::meta_str(Some(&json!(["gpu", "x86"]))), "gpu,x86");
        assert_eq!(super::meta_str(Some(&json!(8))), "8");
        assert_eq!(super::meta_str(None), "—");
    }
}
