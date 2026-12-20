//! The output layer: format resolution, [`Printer`] and [`Render`].
//!
//! Every result type implements [`Render`] once for all three formats; the submodules hold
//! those impls. [`Printer`] owns the resolved format and color decisions and does the writing.

mod access;
mod artifact;
mod auth;
mod context;
mod gate;
mod job;
mod logs;
mod meta;
mod oidc;
mod project;
mod queue;
mod runner;
mod spec;
mod version;
mod webhook;

use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::time::Duration;

use chrono::{DateTime, Utc};
use comfy_table::{ContentArrangement, Table, presets};
use indicatif::{ProgressBar, ProgressStyle};
use serde::Serialize;

pub use access::{
    AttemptListOut, BindingList, BindingView, ProviderList, ProviderView, ResolutionOut,
    SessionListOut,
};
pub use artifact::{ArtifactList, ArtifactView};
pub use auth::{DelegateOut, KeygenOut, MintOut, OidcKeygenOut, TokenOut};
pub use context::{ContextList, ContextOut};
pub use gate::PreviewOut;
pub use job::{JobCreated, JobList, JobView};
pub use logs::LogPrinter;
pub use meta::MetaOut;
pub use oidc::{IdTokenOut, IdTokenRecords, JwksOut, OidcExportOut};
pub use project::{ProjectList, ProjectView};
pub use queue::{JobEnqueued, QueueList, QueueView};
pub use runner::{RunnerList, RunnerView};
pub use spec::{RevisionsOut, RunOut, RunsOut, SpecCheckOut, SpecList, SpecView};
pub use version::VersionOut;
pub use webhook::{
    DeliveryListOut, DeliveryView, HookPreview, HookRun, HookSent, WebhookList, WebhookView,
};

use crate::style;
use crate::{ColorChoice, OutputFormat};

/// Something printable in all three formats. `json` is always the exact API object.
pub trait Render {
    type Json: Serialize + ?Sized;
    fn json(&self) -> &Self::Json;
    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()>;
    fn raw(&self, w: &mut dyn Write) -> io::Result<()>;
}

/// Renders to stdout/stderr with a resolved format and color decisions.
#[derive(Clone, Debug)]
pub struct Printer {
    pub fmt: OutputFormat,
    /// Whether stdout gets ANSI color (pretty only).
    pub color_out: bool,
    /// Whether stderr gets ANSI color (pretty only).
    pub color_err: bool,
    /// Terminal width for tables.
    pub width: u16,
    /// The instant ages are computed from.
    pub now: DateTime<Utc>,
    /// Whether stderr is a terminal, which decides if spinners are shown.
    pub tty_err: bool,
}

/// A spinner handle that finishes and clears its progress bar on drop, cancelling any pending
/// delayed display.
#[derive(Debug)]
pub struct Spinner(ProgressBar);

impl Drop for Spinner {
    fn drop(&mut self) {
        self.0.finish_and_clear();
    }
}

impl Printer {
    /// Resolves the format and per-stream color for this process.
    pub fn detect(explicit: Option<OutputFormat>, color: ColorChoice) -> Self {
        let (out_tty, err_tty) = (io::stdout().is_terminal(), io::stderr().is_terminal());
        let fmt = resolve_format(explicit, out_tty);
        let width = console::Term::stdout()
            .size_checked()
            .map_or(120, |(_, w)| w);
        Self {
            fmt,
            color_out: fmt == OutputFormat::Pretty && color.enabled(out_tty),
            color_err: fmt == OutputFormat::Pretty && color.enabled(err_tty),
            width,
            now: Utc::now(),
            tty_err: err_tty,
        }
    }

    /// A deterministic printer for tests.
    pub fn fixed(fmt: OutputFormat, color: bool, width: u16, now: DateTime<Utc>) -> Self {
        Self {
            fmt,
            color_out: color,
            color_err: color,
            width,
            now,
            tty_err: false,
        }
    }

    pub fn is_pretty(&self) -> bool {
        self.fmt == OutputFormat::Pretty
    }

    pub fn is_raw(&self) -> bool {
        self.fmt == OutputFormat::Raw
    }

    pub fn is_json(&self) -> bool {
        self.fmt == OutputFormat::Json
    }

    /// Renders `v` into `w` in this printer's format.
    pub fn render<T: Render + ?Sized>(&self, v: &T, w: &mut dyn Write) -> io::Result<()> {
        match self.fmt {
            OutputFormat::Pretty => v.pretty(self, w),
            OutputFormat::Raw => v.raw(w),
            OutputFormat::Json => {
                serde_json::to_writer(&mut *w, v.json())?;
                writeln!(w)
            }
        }
    }

    /// Prints `v` to stdout.
    pub fn print<T: Render + ?Sized>(&self, v: &T) -> io::Result<()> {
        let mut out = io::stdout().lock();
        self.render(v, &mut out)?;
        out.flush()
    }

    /// Writes one already-formatted line to stdout and flushes (NDJSON and streams).
    pub fn line(&self, s: impl Display) -> io::Result<()> {
        let mut out = io::stdout().lock();
        writeln!(out, "{s}")?;
        out.flush()
    }

    /// Writes `v` as one NDJSON line.
    pub fn json_line<T: Serialize + ?Sized>(&self, v: &T) -> io::Result<()> {
        self.line(serde_json::to_string(v).map_err(io::Error::other)?)
    }

    /// Writes one line about `obj`: the object itself as JSON, else `pretty` or `raw`.
    pub fn object_line<T: Serialize>(
        &self,
        obj: &T,
        pretty: impl Display,
        raw: impl Display,
    ) -> io::Result<()> {
        match self.fmt {
            OutputFormat::Json => self.json_line(obj),
            OutputFormat::Pretty => self.line(pretty),
            OutputFormat::Raw => self.line(raw),
        }
    }

    /// A status line on stderr, pretty only.
    pub fn status(&self, msg: impl Display) {
        if self.is_pretty() {
            eprintln!("{msg}");
        }
    }

    /// A warning on stderr in every format.
    pub fn warn(&self, msg: impl Display) {
        eprintln!("{} {msg}", self.paint_err(style::WARN, "warning:"));
    }

    /// Styles `t` for stderr, if stderr is colored.
    pub fn paint_err(&self, s: owo_colors::Style, t: impl Display) -> String {
        style::paint(self.color_err, s, t)
    }

    /// Writes a labeled detail row (`  <key>  <value>`) with the key padded to `width`.
    pub(crate) fn field(
        &self,
        w: &mut dyn Write,
        width: usize,
        key: &str,
        value: impl Display,
    ) -> io::Result<()> {
        writeln!(
            w,
            "  {}  {value}",
            self.paint_out(style::MUTED, format!("{key:<width$}"))
        )
    }

    /// Styles `t` for stdout, if stdout is colored.
    pub fn paint_out(&self, s: owo_colors::Style, t: impl Display) -> String {
        style::paint(self.color_out, s, t)
    }

    /// A spinner on stderr (pretty and a TTY only), shown after 150 ms.
    pub fn spinner(&self, msg: &str) -> Option<Spinner> {
        if !self.is_pretty() || !self.tty_err {
            return None;
        }
        let pb = ProgressBar::hidden();
        pb.set_style(ProgressStyle::with_template("{spinner} {msg}").ok()?);
        pb.set_message(msg.to_string());
        let shown = pb.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            if !shown.is_finished() {
                shown.set_draw_target(indicatif::ProgressDrawTarget::stderr());
                shown.enable_steady_tick(Duration::from_millis(100));
            }
        });
        Some(Spinner(pb))
    }

    /// A table in the house style, sized to the printer width.
    pub fn table(&self, header: &[&str]) -> Table {
        let mut t = Table::new();
        t.load_style(presets::NOTHING)
            .force_no_tty()
            .set_content_arrangement(ContentArrangement::Dynamic)
            .set_width(self.width)
            .set_header(header.iter().map(|h| self.paint_out(style::ACCENT, h)));
        t
    }
}

/// Explicit format wins; otherwise pretty on a TTY and raw when piped.
pub fn resolve_format(explicit: Option<OutputFormat>, stdout_tty: bool) -> OutputFormat {
    explicit.unwrap_or(if stdout_tty {
        OutputFormat::Pretty
    } else {
        OutputFormat::Raw
    })
}

/// Writes a table, trimming the trailing spaces comfy-table pads with.
pub(crate) fn write_table(w: &mut dyn Write, t: &Table) -> io::Result<()> {
    for line in t.lines() {
        writeln!(w, "{}", line.trim_end())?;
    }
    Ok(())
}

/// `-` for empty raw values.
pub(crate) fn dash<T: Display>(v: Option<T>) -> String {
    v.map_or_else(|| "-".into(), |v| v.to_string())
}

#[cfg(test)]
pub(crate) mod fixtures;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_matrix() {
        use OutputFormat::*;
        assert_eq!(resolve_format(None, true), Pretty);
        assert_eq!(resolve_format(None, false), Raw);
        assert_eq!(resolve_format(Some(Json), true), Json);
        assert_eq!(resolve_format(Some(Pretty), false), Pretty);
    }
}
#[cfg(test)]
mod snapshots {
    use metor_ci_types::api::LogChunk;
    use metor_ci_types::{Job, LogStream, Object, Runner, TaskKey};

    use super::fixtures::*;
    use super::*;

    #[test]
    fn job_list() {
        let mut list = JobList {
            jobs: jobs(),
            runners: runner_names(),
            projects: None,
        };
        insta::assert_snapshot!("job_list_120", all_formats(&list, 120));
        insta::assert_snapshot!("job_list_80", all_formats(&list, 80));
        list.projects = Some([(metor_ci_types::ProjectId(1), "default".to_owned())].into());
        for (i, j) in list.jobs.iter_mut().enumerate() {
            j.project = (i % 2 == 0).then_some(metor_ci_types::ProjectId(1));
        }
        insta::assert_snapshot!("job_list_projects_120", all_formats(&list, 120));
        list.projects = None;
        list.jobs = jobs();
        assert_eq!(list.summary(), "13 jobs · 1 running · 1 waiting · 4 failed");
        let back: Vec<Object<Job>> =
            serde_json::from_value(serde_json::to_value(list.json()).unwrap()).unwrap();
        assert_eq!(back, list.jobs);
    }

    #[test]
    fn job_views() {
        for job in jobs() {
            let name = format!("job_view_{}", job.id);
            let mut job = job;
            job.spec.parent = Some(metor_ci_types::JobId(1));
            if job.id.0 == 7 {
                job.spec.runner_selector = metor_ci_types::RunnerSelector::all([
                    metor_ci_types::RunnerSelector::exact("os", "linux"),
                    metor_ci_types::RunnerSelector::any([
                        metor_ci_types::RunnerSelector::contains("tags", "gpu"),
                        metor_ci_types::RunnerSelector::exact("core_count", 8),
                    ]),
                ]);
            }
            let view = JobView {
                job,
                runners: runner_names(),
            };
            insta::assert_snapshot!(name, all_formats(&view, 100));
        }
    }

    #[test]
    fn job_created() {
        let mut j = jobs().remove(0);
        j.spec.depends_on = vec![metor_ci_types::JobId(8), metor_ci_types::JobId(5)];
        insta::assert_snapshot!(all_formats(&JobCreated(j), 100));
    }

    #[test]
    fn runner_list() {
        let list = RunnerList(runners());
        insta::assert_snapshot!("runner_list_120", all_formats(&list, 120));
        insta::assert_snapshot!("runner_list_80", all_formats(&list, 80));
        let back: Vec<Object<Runner>> =
            serde_json::from_value(serde_json::to_value(list.json()).unwrap()).unwrap();
        assert_eq!(back, list.0);
    }

    #[test]
    fn queue_outputs() {
        let qs = queues();
        insta::assert_snapshot!("queue_list", all_formats(&QueueList(qs.clone()), 100));
        insta::assert_snapshot!("queue_view", all_formats(&QueueView(qs[0].clone()), 100));
        insta::assert_snapshot!(
            "queue_view_empty",
            all_formats(&QueueView(qs[1].clone()), 100)
        );
        let enqueued = JobEnqueued {
            enqueued: metor_ci_types::api::Enqueued {
                queue_id: metor_ci_types::QueueId(1),
                entry_id: metor_ci_types::QueueEntryId(95),
                position: 2,
            },
            queue: "hil-bench".into(),
        };
        insta::assert_snapshot!("job_enqueued", all_formats(&enqueued, 100));
    }

    #[test]
    fn webhook_outputs() {
        let hook: Object<metor_ci_types::Webhook> = serde_json::from_value(serde_json::json!({
            "id": 15, "name": "github-push", "version": 120,
            "created_at": "2026-11-17T11:06:40Z", "updated_at": "2026-11-18T11:00:00Z",
            "derived": {"secret_set": true},
            "spec": 4,
            "args": "{'ref': body.ref, 'sha': body.after}",
            "when": "headers['x-github-event'] == 'push'",
            "verify": {"kind": "github"},
            "body_format": "auto",
            "secret_set_at": "2026-11-18T10:06:40Z"
        }))
        .unwrap();
        let mut open = hook.clone();
        open.id = metor_ci_types::WebhookId(16);
        open.name = "anyone".into();
        open.spec.verify = metor_ci_types::Verify::None;
        open.spec.when = None;
        let mut unsecret = hook.clone();
        unsecret.id = metor_ci_types::WebhookId(17);
        unsecret.name = "gitlab".into();
        unsecret.spec.verify = metor_ci_types::Verify::Gitlab;
        unsecret.spec.secret_set_at = None;
        let list = WebhookList(vec![hook.clone(), open, unsecret]);
        insta::assert_snapshot!("webhook_list", all_formats(&list, 120));
        let view = WebhookView {
            hook,
            url: "https://ci.example/hooks/github-push".into(),
        };
        insta::assert_snapshot!("webhook_view", all_formats(&view, 100));
        let deliveries: Vec<metor_ci_types::api::Delivery> = serde_json::from_value(serde_json::json!([
            {"id": 3, "webhook_id": 15, "received_at": "2026-11-18T11:06:00Z", "headers": {},
             "outcome": {"kind": "rejected", "code": "MCI-2009"}, "job_id": null, "entry_id": null},
            {"id": 2, "webhook_id": 15, "received_at": "2026-11-18T11:05:00Z", "headers": {},
             "outcome": {"kind": "skipped"}, "job_id": null, "entry_id": null},
            {"id": 1, "webhook_id": 15, "received_at": "2026-11-18T11:00:00Z", "headers": {},
             "outcome": {"kind": "created"}, "run": 142, "job_id": 43, "entry_id": null}
        ]))
        .unwrap();
        insta::assert_snapshot!(
            "delivery_list",
            all_formats(&DeliveryListOut(deliveries), 100)
        );
    }

    #[test]
    fn runner_view() {
        insta::assert_snapshot!(all_formats(&RunnerView(runners().remove(0)), 100));
    }

    #[test]
    fn version_offline() {
        let v = VersionOut {
            client_version: "0.1.0".into(),
            server: None,
            skew_secs: None,
        };
        insta::assert_snapshot!(all_formats(&v, 100));
    }

    fn chunk(seq: i32, stream: LogStream, data: &str) -> LogChunk {
        LogChunk {
            seq,
            stream,
            data: data.into(),
            created_at: now(),
        }
    }

    #[test]
    fn logs_line_buffering_and_interleaving() {
        let (b, t) = (TaskKey::new("build").unwrap(), TaskKey::new("t").unwrap());
        let mut s = String::new();
        for (label, fmt, color) in [
            ("pretty", OutputFormat::Pretty, false),
            ("pretty+ansi", OutputFormat::Pretty, true),
            ("raw", OutputFormat::Raw, false),
            ("json", OutputFormat::Json, false),
        ] {
            let p = Printer::fixed(fmt, color, 100, now());
            let mut lp = LogPrinter::new(&p, &[b.clone(), t.clone()], None, vec![]);
            let mut out = Vec::new();
            lp.chunk(&b, &chunk(1, LogStream::Stdout, "Compil"), &mut out)
                .unwrap();
            lp.chunk(&t, &chunk(1, LogStream::Stderr, "warn: x\n"), &mut out)
                .unwrap();
            lp.chunk(&b, &chunk(2, LogStream::Stdout, "ing foo\nlast"), &mut out)
                .unwrap();
            lp.chunk(
                &t,
                &chunk(2, LogStream::System, "task t succeeded\n"),
                &mut out,
            )
            .unwrap();
            lp.eof(&b, &mut out).unwrap();
            lp.eof(&t, &mut out).unwrap();
            s.push_str(&format!(
                "--- {label} ---\n{}",
                String::from_utf8(out).unwrap()
            ));
        }
        insta::assert_snapshot!(s);
        // One task, raw: verbatim, no prefix.
        let p = Printer::fixed(OutputFormat::Raw, false, 100, now());
        let mut lp = LogPrinter::new(&p, std::slice::from_ref(&b), None, vec![LogStream::Stdout]);
        let mut out = Vec::new();
        lp.chunk(&b, &chunk(1, LogStream::Stdout, "a\nb"), &mut out)
            .unwrap();
        lp.chunk(&b, &chunk(2, LogStream::Stderr, "hidden"), &mut out)
            .unwrap();
        lp.eof(&b, &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "a\nb");
    }

    #[test]
    fn id_token_records() {
        use metor_ci_types::JobId;
        use metor_ci_types::api::IdTokenRecord;
        let at = |s: i64| now() + chrono::TimeDelta::seconds(s);
        let records = IdTokenRecords {
            items: vec![
                IdTokenRecord {
                    jti: "019aeb2c-6f1e-7a3b-9c4d-5e6f7a8b9c0d".into(),
                    job_id: JobId(4411),
                    task: Some(TaskKey::new("deploy").unwrap()),
                    audience: "sts.amazonaws.com".into(),
                    sub: "project:ci:spec:deploy:trigger:webhook:github-push".into(),
                    issued_at: at(-120),
                    expires_at: at(780),
                },
                IdTokenRecord {
                    jti: "019aeb2d-0a1b-7c2d-8e3f-4a5b6c7d8e9f".into(),
                    job_id: JobId(4411),
                    task: None,
                    audience: "https://ci.example.com/projects/ci".into(),
                    sub: "project:ci:spec:deploy:trigger:webhook:github-push".into(),
                    issued_at: at(-900),
                    expires_at: at(-600),
                },
            ],
            section: true,
        };
        insta::assert_snapshot!("id_token_records", all_formats(&records, 120));
    }
}
