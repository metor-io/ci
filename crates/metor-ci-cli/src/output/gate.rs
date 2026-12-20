//! What a gate asks, and previews of the jobs a submission or a run would create.

use std::collections::HashMap;
use std::io::{self, Write};

use metor_ci_types::api::{Place, Preview};
use metor_ci_types::gate::Gate;

use super::spec::{default_label, kind_label, write_dynamic};
use super::{Printer, Render, write_table};
use crate::style::{self, DIM};

/// `gate submit --preview` and `spec run --preview`.
pub struct PreviewOut(pub Preview);

/// `5th in line · 1 runner, busy`.
fn place_label(place: &Place) -> String {
    match place {
        Place::Runner {
            position,
            runners,
            running,
        } => {
            let s = if *runners == 1 { "" } else { "s" };
            let busy = match running {
                0 => "idle".to_owned(),
                1 => "1 job running".to_owned(),
                n => format!("{n} jobs running"),
            };
            format!(
                "{} in line · {runners} runner{s}, {busy}",
                ordinal(*position)
            )
        }
        Place::Queue { name, position, .. } => format!("{} in queue {name}", ordinal(*position)),
        Place::NoRunner => "no online runner fits".into(),
    }
}

/// `1st`, `2nd`, `3rd`, `4th`, `11th`.
fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

impl Render for PreviewOut {
    type Json = Preview;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        for line in &self.0.printed {
            writeln!(w, "{}", p.paint_out(DIM, line))?;
        }
        if self.0.jobs.is_empty() {
            return writeln!(w, "no jobs");
        }
        let mut depths: HashMap<u32, usize> = HashMap::new();
        let mut t = p.table(&["JOB", "NAME", "AFTER", "PLACE"]);
        for j in &self.0.jobs {
            let depth = j.parent.and_then(|k| depths.get(&k)).map_or(0, |d| d + 1);
            depths.insert(j.key, depth);
            let after: Vec<String> = j.after.iter().map(|k| format!("[{k}]")).collect();
            let place = match &j.place {
                Some(place) if j.starts_now => place_label(place),
                Some(place) => p.paint_out(DIM, format!("{} now", place_label(place))),
                None => p.paint_out(DIM, "waits for a person"),
            };
            t.add_row(vec![
                format!("[{}]", j.key),
                format!("{}{}", "  ".repeat(depth), j.name),
                after.join(" "),
                place,
            ]);
        }
        write_table(w, &t)
    }

    /// `key  name  place`, tab separated.
    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for j in &self.0.jobs {
            let place = j.place.as_ref().map(place_label).unwrap_or_default();
            writeln!(w, "{}\t{}\t{place}", j.key, j.name)?;
        }
        Ok(())
    }
}

/// The gate's part of `job get`: how it ends without a submission, its inputs, and the submission.
pub(super) fn write_gate(p: &Printer, w: &mut dyn Write, gate: &Gate) -> io::Result<()> {
    let kind = if gate.optional {
        "optional"
    } else {
        "required"
    };
    p.field(w, 13, "gate", kind)?;
    if let Some(secs) = gate.timeout_secs {
        let timeout = humantime::format_duration(std::time::Duration::from_secs(secs));
        p.field(w, 13, "timeout", timeout)?;
    }
    if let Some(a) = &gate.submission {
        let ago = style::age(p.now, a.submitted_at);
        p.field(
            w,
            13,
            "submitted",
            format!("{ago} ago by {}", a.submitted_by.label()),
        )?;
    }
    writeln!(w)?;
    let earlier = gate.prefill.as_ref().map(|f| &f.args);
    let (heading, values) = match &gate.submission {
        Some(a) => ("SUBMITTED", Some(&a.args)),
        None => ("DEFAULT", earlier),
    };
    let mut t = p.table(&["INPUT", "KIND", heading]);
    if let Some(submitted) = &gate.submission
        && gate.dynamic
    {
        // Which inputs it asked for depended on these values (D300).
        for (name, value) in &submitted.args {
            let input = gate.inputs.iter().find(|i| i.name == *name);
            let kind = input.map(kind_label).unwrap_or_default();
            t.add_row(vec![name.clone(), kind, value.to_string()]);
        }
        return write_table(w, &t);
    }
    for i in &gate.inputs {
        let value = match values.and_then(|v| v.get(&i.name)) {
            Some(v) => v.to_string(),
            None => default_label(i),
        };
        t.add_row(vec![i.name.clone(), kind_label(i), value]);
    }
    write_table(w, &t)?;
    write_dynamic(p, w, gate.dynamic)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_read_as_sentences() {
        let place = |position, running| Place::Runner {
            position,
            runners: 1,
            running,
        };
        assert_eq!(
            place_label(&place(5, 1)),
            "5th in line · 1 runner, 1 job running"
        );
        assert_eq!(place_label(&place(1, 0)), "1st in line · 1 runner, idle");
        let got: Vec<String> = [2, 3, 11, 12, 13, 21, 112].map(ordinal).to_vec();
        assert_eq!(got, ["2nd", "3rd", "11th", "12th", "13th", "21st", "112th"]);
    }
}
