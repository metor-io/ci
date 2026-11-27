//! Log chunk rendering: line buffering, task prefixes and stream filters.

use std::collections::HashMap;
use std::io::{self, Write};

use metor_ci_types::api::LogChunk;
use metor_ci_types::{LogStream, TaskKey};
use owo_colors::Style;
use serde::Serialize;

use super::Printer;
use crate::OutputFormat;
use crate::style::{self, DIM};

/// Renders log chunks of one or more tasks; only whole lines are prefixed (plan 04 §4.7).
pub struct LogPrinter {
    p: Printer,
    prefix: bool,
    pad: usize,
    streams: Vec<LogStream>,
    bufs: HashMap<(TaskKey, LogStream), String>,
}

#[derive(Serialize)]
struct JsonChunk<'a> {
    task_key: &'a str,
    #[serde(flatten)]
    chunk: &'a LogChunk,
}

impl LogPrinter {
    /// `prefix` overrides the default (prefix only when more than one task is shown). An empty
    /// `streams` shows every stream.
    pub fn new(
        p: &Printer,
        keys: &[TaskKey],
        prefix: Option<bool>,
        streams: Vec<LogStream>,
    ) -> Self {
        Self {
            p: p.clone(),
            prefix: prefix.unwrap_or(keys.len() > 1),
            pad: keys.iter().map(|k| k.as_str().len()).max().unwrap_or(0),
            streams,
            bufs: HashMap::new(),
        }
    }

    pub fn chunk(&mut self, key: &TaskKey, c: &LogChunk, w: &mut dyn Write) -> io::Result<()> {
        if !self.streams.is_empty() && !self.streams.contains(&c.stream) {
            return Ok(());
        }
        match self.p.fmt {
            OutputFormat::Json => {
                serde_json::to_writer(
                    &mut *w,
                    &JsonChunk {
                        task_key: key.as_str(),
                        chunk: c,
                    },
                )?;
                writeln!(w)
            }
            OutputFormat::Raw if !self.prefix => w.write_all(c.data.as_bytes()),
            _ => {
                let buf = self.bufs.entry((key.clone(), c.stream)).or_default();
                buf.push_str(&c.data);
                let Some(end) = buf.rfind('\n') else {
                    return Ok(());
                };
                let rest = buf.split_off(end + 1);
                let whole = std::mem::replace(buf, rest);
                for line in whole.lines() {
                    self.line(key, c.stream, line, w)?;
                }
                Ok(())
            }
        }
    }

    /// Flushes any partial lines of `key` (at `Eof` or when a read completes).
    pub fn eof(&mut self, key: &TaskKey, w: &mut dyn Write) -> io::Result<()> {
        for stream in [LogStream::Stdout, LogStream::Stderr, LogStream::System] {
            if let Some(rest) = self.bufs.remove(&(key.clone(), stream))
                && !rest.is_empty()
            {
                self.line(key, stream, &rest, w)?;
            }
        }
        w.flush()
    }

    fn line(
        &self,
        key: &TaskKey,
        stream: LogStream,
        line: &str,
        w: &mut dyn Write,
    ) -> io::Result<()> {
        let c = self.p.color_out;
        if self.p.fmt == OutputFormat::Raw {
            return writeln!(w, "{key}\t{line}");
        }
        let text = match stream {
            LogStream::System => style::paint(c, Style::new().dimmed().italic(), line),
            _ => line.to_string(),
        };
        if !self.prefix {
            return writeln!(w, "{text}");
        }
        let bar = match stream {
            LogStream::Stderr => style::paint(c, Style::new().red().dimmed(), "│"),
            _ => style::paint(c, DIM, "│"),
        };
        let k = format!("{:<pad$}", key.as_str(), pad = self.pad);
        writeln!(
            w,
            "{} {bar} {text}",
            style::paint(c, style::task_color(key.as_str()), k)
        )
    }
}
