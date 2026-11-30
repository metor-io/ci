//! Result types for `webhook` commands and their three renderings.

use std::io::{self, Write};

use metor_ci_types::api::{Delivery, DeliveryOutcome, HookResponse};
use metor_ci_types::{Object, Verify, Webhook};

use super::{Printer, Render, dash, write_table};
use crate::style::{self, ACCENT, DIM, ERR, MUTED, OK, WARN};

/// The result of `webhook list`.
pub struct WebhookList(pub Vec<Object<Webhook>>);
/// The result of `webhook get` and webhook writes, with the URL senders post to.
pub struct WebhookView {
    pub hook: Object<Webhook>,
    pub url: String,
}
/// The result of `webhook deliveries`.
pub struct DeliveryListOut(pub Vec<Delivery>);
/// The result of `webhook delivery`.
pub struct DeliveryView(pub Delivery);
/// The result of a local `webhook test`: the job it would create, or `None` when `when` is
/// false.
pub struct HookPreview(pub Option<HookRun>);

/// What a delivery would run: the spec, its checked arguments, and the jobs it would create.
#[derive(serde::Serialize)]
pub struct HookRun {
    pub spec: String,
    pub args: serde_json::Map<String, serde_json::Value>,
    pub output: metor_ci_types::spec::SpecOutput,
}
/// The result of `webhook test --send`.
pub struct HookSent(pub HookResponse);

/// The verify mode as a short label.
fn verify_label(v: &Verify) -> String {
    match v {
        Verify::None => "none".into(),
        Verify::Token { header } => format!("token ({header})"),
        Verify::HmacSha256 { header, .. } => format!("hmac-sha256 ({header})"),
        Verify::Github => "github".into(),
        Verify::Gitlab => "gitlab".into(),
    }
}

fn verify_painted(p: &Printer, h: &Object<Webhook>) -> String {
    match (&h.spec.verify, h.spec.secret_set_at) {
        (Verify::None, _) => p.paint_out(WARN, "none (anyone may trigger it)"),
        (v, None) => format!("{} {}", verify_label(v), p.paint_out(ERR, "· no secret")),
        (v, Some(_)) => verify_label(v),
    }
}

/// `id name verify secret_set`.
fn webhook_row_raw(h: &Object<Webhook>) -> String {
    format!(
        "{}\t{}\t{}\t{}",
        h.id,
        h.name,
        verify_label(&h.spec.verify),
        h.spec.secret_set_at.is_some()
    )
}

impl Render for WebhookList {
    type Json = [Object<Webhook>];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let mut t = p.table(&["ID", "NAME", "VERIFY", "WHEN"]);
        for h in &self.0 {
            t.add_row(vec![
                p.paint_out(ACCENT, format!("#{}", h.id)),
                h.name.clone(),
                verify_painted(p, h),
                h.spec.when.clone().unwrap_or_else(|| "always".into()),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for h in &self.0 {
            writeln!(w, "{}", webhook_row_raw(h))?;
        }
        Ok(())
    }
}

impl Render for WebhookView {
    type Json = Object<Webhook>;
    fn json(&self) -> &Self::Json {
        &self.hook
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let h = &self.hook;
        writeln!(
            w,
            "{}  {}",
            p.paint_out(ACCENT, format!("#{}", h.id)),
            h.name
        )?;
        let field = |w: &mut dyn Write, k: &str, v: String| {
            writeln!(w, "  {}  {v}", p.paint_out(MUTED, format!("{k:<12}")))
        };
        field(w, "url", self.url.clone())?;
        field(w, "verify", verify_painted(p, h))?;
        field(
            w,
            "secret set",
            h.spec
                .secret_set_at
                .map_or("—".into(), |t| format!("{} ago", style::age(p.now, t))),
        )?;
        field(
            w,
            "when",
            h.spec.when.clone().unwrap_or_else(|| "always".into()),
        )?;
        field(w, "version", h.version.to_string())?;
        writeln!(w, "\n  {}", p.paint_out(MUTED, "runs spec"))?;
        writeln!(w, "  {}", h.spec.spec)?;
        if let Some(args) = &h.spec.args {
            writeln!(w, "\n  {}", p.paint_out(MUTED, "args"))?;
            for line in args.lines() {
                writeln!(w, "  {line}")?;
            }
        }
        Ok(())
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}\t{}", webhook_row_raw(&self.hook), self.url)
    }
}

fn outcome_label(d: &Delivery) -> String {
    match &d.outcome {
        DeliveryOutcome::Created => format!("created #{}", dash(d.job_id)),
        DeliveryOutcome::Enqueued => format!("enqueued (entry {})", dash(d.entry_id)),
        DeliveryOutcome::Skipped => "skipped".into(),
        DeliveryOutcome::Rejected { code } => format!("rejected {code}"),
        DeliveryOutcome::RenderFailed { message } => format!("render failed: {message}"),
        DeliveryOutcome::Invalid { violations } => format!(
            "invalid: {}",
            violations
                .first()
                .map(ToString::to_string)
                .unwrap_or_default()
        ),
    }
}

fn outcome_painted(p: &Printer, d: &Delivery) -> String {
    let style = match d.outcome {
        DeliveryOutcome::Created | DeliveryOutcome::Enqueued => OK,
        DeliveryOutcome::Skipped => DIM,
        _ => ERR,
    };
    p.paint_out(style, outcome_label(d))
}

/// `id received_at outcome_kind job_id entry_id`.
fn delivery_row_raw(d: &Delivery) -> String {
    let kind = serde_json::to_value(&d.outcome)
        .ok()
        .and_then(|v| v["kind"].as_str().map(str::to_string))
        .unwrap_or_default();
    format!(
        "{}\t{}\t{kind}\t{}\t{}",
        d.id,
        style::ts(d.received_at),
        dash(d.job_id),
        dash(d.entry_id)
    )
}

impl Render for DeliveryListOut {
    type Json = [Delivery];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        if self.0.is_empty() {
            return writeln!(w, "{}", p.paint_out(DIM, "no deliveries yet"));
        }
        let mut t = p.table(&["ID", "RECEIVED", "OUTCOME"]);
        for d in &self.0 {
            t.add_row(vec![
                p.paint_out(ACCENT, d.id.to_string()),
                format!("{} ago", style::age(p.now, d.received_at)),
                outcome_painted(p, d),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for d in &self.0 {
            writeln!(w, "{}", delivery_row_raw(d))?;
        }
        Ok(())
    }
}

impl Render for DeliveryView {
    type Json = Delivery;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let d = &self.0;
        writeln!(
            w,
            "{}  {}",
            p.paint_out(ACCENT, format!("delivery {}", d.id)),
            outcome_painted(p, d)
        )?;
        writeln!(
            w,
            "  {}  {}",
            p.paint_out(MUTED, format!("{:<12}", "received")),
            style::ts(d.received_at)
        )?;
        for (k, v) in &d.headers {
            writeln!(w, "  {}  {v}", p.paint_out(MUTED, format!("{k:<12}")))?;
        }
        if let Some(body) = &d.body {
            writeln!(w, "\n{body}")?;
        }
        Ok(())
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", delivery_row_raw(&self.0))
    }
}

impl Render for HookPreview {
    type Json = Option<HookRun>;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        match &self.0 {
            None => writeln!(w, " {} skipped: `when` is false", p.paint_out(DIM, "○")),
            Some(run) => {
                writeln!(w, " {} would run spec {}", p.paint_out(OK, "✓"), run.spec)?;
                let args = serde_json::to_string(&run.args).unwrap_or_default();
                writeln!(w, "  args  {args}")?;
                fn tree(
                    p: &Printer,
                    w: &mut dyn Write,
                    jobs: &[metor_ci_types::spec::SpecJob],
                    depth: usize,
                ) -> io::Result<()> {
                    for j in jobs {
                        let name = j.job.name.as_deref().unwrap_or("job");
                        writeln!(
                            w,
                            "  {}{} {}",
                            "  ".repeat(depth),
                            name,
                            p.paint_out(DIM, format!("({} tasks)", j.job.tasks.len()))
                        )?;
                        tree(p, w, &j.children, depth + 1)?;
                    }
                    Ok(())
                }
                tree(p, w, &run.output.jobs, 0)
            }
        }
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        match &self.0 {
            None => writeln!(w, "skipped"),
            Some(run) => writeln!(w, "{}", serde_json::to_string(run).unwrap_or_default()),
        }
    }
}

impl Render for HookSent {
    type Json = HookResponse;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let r = &self.0;
        let what = match (r.job_id, r.entry_id) {
            (Some(j), _) => format!("created job {}", p.paint_out(ACCENT, format!("#{j}"))),
            (_, Some(e)) => format!("enqueued (entry {e})"),
            _ => "skipped: `when` is false".into(),
        };
        writeln!(
            w,
            " {} delivery {}: {what}",
            p.paint_out(OK, "✓"),
            r.delivery_id
        )
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        let r = &self.0;
        writeln!(
            w,
            "{}\t{}\t{}",
            r.delivery_id,
            dash(r.job_id),
            dash(r.entry_id)
        )
    }
}
