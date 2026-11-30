//! Log shipping: one [`TaskLog`] per running task cuts the task's output into
//! chunks, assigns seqs and ships them in order, retrying forever and blocking the task when the
//! buffer is full.

use std::collections::VecDeque;
use std::future::Future;
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use metor_ci_client::{Backoff, Error as ClientError};
use metor_ci_types::api::logs::{MAX_APPEND_BYTES, MAX_CHUNKS_PER_APPEND};
use metor_ci_types::api::{AppendLogsResponse, LogChunkIn};
use metor_ci_types::{Code, Coded, JobId, LogStream, TaskKey};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::executor::{OutputChunk, OutputStream};

/// Where log chunks go: `POST /jobs/{id}/tasks/{key}/logs`. Implemented for the real client and
/// for test fakes.
pub trait LogSink: Clone + Send + Sync + 'static {
    fn append(
        &self,
        job: JobId,
        task: &TaskKey,
        chunks: &[LogChunkIn],
    ) -> impl Future<Output = Result<AppendLogsResponse, ClientError>> + Send;
}

impl LogSink for metor_ci_client::Client {
    async fn append(
        &self,
        job: JobId,
        task: &TaskKey,
        chunks: &[LogChunkIn],
    ) -> Result<AppendLogsResponse, ClientError> {
        self.logs(job, task.clone()).append(chunks).await
    }
}

/// The `log_*` settings of the runner config.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LogConfig {
    pub chunk_max_bytes: usize,
    pub flush_after: Duration,
    pub buffer_max_bytes: usize,
}

/// How a flush ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlushOutcome {
    /// Every chunk was accepted.
    Complete,
    /// The server stopped accepting logs: the task finished or the job was reaped and is no
    /// longer this runner's. The rest was dropped.
    TaskTerminal,
}

/// Capacity of the channel from the executor's output readers into the pipeline.
pub(crate) const OUTPUT_CHANNEL_CAPACITY: usize = 64;
/// Retry policy for appends: 250 ms to 10 s.
const BACKOFF: Backoff = Backoff::new(Duration::from_millis(250), Duration::from_secs(10));

/// The log pipeline of one task.
///
/// Dropping a `TaskLog` without awaiting [`flush`](Self::flush) to completion aborts its
/// background shipping task so an unreachable API cannot leak or deadlock shutdown.
pub(crate) struct TaskLog {
    system: Option<mpsc::UnboundedSender<String>>,
    task: Option<JoinHandle<FlushOutcome>>,
}

impl Drop for TaskLog {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl TaskLog {
    /// Starts the pipeline. The returned sender is the task's `TaskSpec::output`.
    pub(crate) fn start<S: LogSink>(
        sink: S,
        job: JobId,
        task: TaskKey,
        cfg: LogConfig,
    ) -> (Self, mpsc::Sender<OutputChunk>) {
        let (out_tx, out_rx) = mpsc::channel(OUTPUT_CHANNEL_CAPACITY);
        let (sys_tx, sys_rx) = mpsc::unbounded_channel();
        let pipeline = Pipeline::new(sink, job, task, cfg);
        let task = tokio::spawn(pipeline.run(out_rx, sys_rx));
        (
            TaskLog {
                system: Some(sys_tx),
                task: Some(task),
            },
            out_tx,
        )
    }

    /// Appends a runner-generated line to the `system` stream, which shares the seq counter with
    /// stdout and stderr.
    ///
    /// Output the executor already queued is chunked first, so a line written after `wait()`
    /// returned follows all of the task's output.
    pub(crate) fn system(&self, line: &str) {
        // Fails only after the pipeline ended, when nothing can be shipped anyway.
        if let Some(sys) = &self.system {
            let _ = sys.send(line.to_owned());
        }
    }

    /// Closes the input and waits until every chunk is acked, retrying forever.
    pub(crate) async fn flush(mut self) -> FlushOutcome {
        self.system.take();
        let res = match self.task.as_mut() {
            Some(task) => task.await,
            None => return FlushOutcome::Complete,
        };
        self.task = None;
        res.unwrap_or_else(|e| {
            tracing::error!(error = %e, "log pipeline task failed");
            FlushOutcome::Complete
        })
    }
}

/// How much of a stream buffer to cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    /// The flush latency passed: up to the last `\n`, else everything but an incomplete code point.
    Latency,
    /// Before a system line: everything but an incomplete code point.
    All,
    /// The input closed: everything.
    Close,
}

/// The not yet chunked bytes of one output stream.
#[derive(Default)]
struct StreamBuf {
    data: Vec<u8>,
    /// When the oldest buffered byte arrived.
    first_at: Option<Instant>,
}

impl StreamBuf {
    /// Removes `data[..end]`, decodes it and appends the pieces, capped at `max` bytes, to `out`.
    fn take(
        &mut self,
        end: usize,
        now: Instant,
        stream: LogStream,
        max: usize,
        out: &mut Vec<(LogStream, String)>,
    ) {
        out.extend(
            split_capped(decode(&self.data[..end]), max)
                .into_iter()
                .map(|s| (stream, s)),
        );
        self.data.drain(..end);
        self.first_at = if self.data.is_empty() {
            None
        } else {
            Some(now)
        };
    }
}

/// Splits raw stream bytes into UTF-8 chunk payloads of at most `max` bytes.
struct Chunker {
    max: usize,
    flush_after: Duration,
    stdout: StreamBuf,
    stderr: StreamBuf,
}

impl Chunker {
    fn new(max: usize, flush_after: Duration) -> Self {
        Self {
            max: max.max(4),
            flush_after,
            stdout: StreamBuf::default(),
            stderr: StreamBuf::default(),
        }
    }

    fn bufs_mut(&mut self) -> [(LogStream, &mut StreamBuf); 2] {
        [
            (LogStream::Stdout, &mut self.stdout),
            (LogStream::Stderr, &mut self.stderr),
        ]
    }

    fn pending_bytes(&self) -> usize {
        self.stdout.data.len() + self.stderr.data.len()
    }

    /// Appends bytes and returns every chunk the size limit forces out, each cut at the last
    /// newline within the limit, or at a char boundary if there is none.
    fn push(
        &mut self,
        stream: OutputStream,
        bytes: &[u8],
        now: Instant,
    ) -> Vec<(LogStream, String)> {
        let max = self.max;
        let buf = match stream {
            OutputStream::Stdout => &mut self.stdout,
            OutputStream::Stderr => &mut self.stderr,
        };
        if bytes.is_empty() {
            return Vec::new();
        }
        buf.data.extend_from_slice(bytes);
        buf.first_at.get_or_insert(now);
        let mut out = Vec::new();
        while buf.data.len() >= max {
            let window = &buf.data[..max];
            let end = match window.iter().rposition(|&b| b == b'\n') {
                Some(p) => p + 1,
                None => max - incomplete_tail(window),
            };
            let end = if end == 0 { max } else { end };
            buf.take(end, now, stream.into(), max, &mut out);
        }
        out
    }

    /// When the oldest buffered byte reaches the flush latency.
    fn deadline(&self) -> Option<Instant> {
        [self.stdout.first_at, self.stderr.first_at]
            .into_iter()
            .flatten()
            .min()
            .map(|t| t + self.flush_after)
    }

    /// Cuts buffers: with [`Cut::Latency`] only those past their deadline, else all of them.
    fn flush(&mut self, cut: Cut, now: Instant) -> Vec<(LogStream, String)> {
        let mut out = Vec::new();
        let (max, flush_after) = (self.max, self.flush_after);
        for (stream, buf) in self.bufs_mut() {
            if buf.data.is_empty()
                || (cut == Cut::Latency && buf.first_at.is_none_or(|t| t + flush_after > now))
            {
                continue;
            }
            let end = match cut {
                Cut::Close => buf.data.len(),
                Cut::Latency if buf.data.contains(&b'\n') => buf
                    .data
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(0, |p| p + 1),
                _ => buf.data.len() - incomplete_tail(&buf.data),
            };
            if end > 0 {
                buf.take(end, now, stream, max, &mut out);
            } else if cut == Cut::Latency {
                // Only an incomplete code point is buffered; wait for the rest.
                buf.first_at = Some(now);
            }
        }
        out
    }
}

/// Lossy UTF-8 with NUL replaced, since the API rejects NUL bytes.
fn decode(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    if s.contains('\0') {
        s.replace('\0', "\u{FFFD}")
    } else {
        s.into_owned()
    }
}

/// Splits `s` into pieces of at most `max` bytes at char boundaries (lossy decoding can grow it).
fn split_capped(mut s: String, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    while s.len() > max {
        let mut at = max;
        while !s.is_char_boundary(at) {
            at -= 1;
        }
        let rest = s.split_off(at);
        out.push(std::mem::replace(&mut s, rest));
    }
    if !s.is_empty() {
        out.push(s);
    }
    out
}

/// The length of an incomplete UTF-8 sequence at the end of `s` (0 if it ends complete).
fn incomplete_tail(s: &[u8]) -> usize {
    for back in 1..=s.len().min(3) {
        let b = s[s.len() - back];
        if b & 0xC0 == 0x80 {
            continue;
        }
        let width = match b {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        return if width > back { back } else { 0 };
    }
    0
}

type AppendFuture = BoxFuture<'static, Result<AppendLogsResponse, ClientError>>;

/// The chunker plus the shipper: one task owns the seq counter and the unacked FIFO.
struct Pipeline<S> {
    sink: S,
    job: JobId,
    task: TaskKey,
    cfg: LogConfig,
    chunker: Chunker,
    next_seq: i32,
    /// Chunks not yet acked, in seq order. A failed append re-sends the same chunks.
    queue: VecDeque<LogChunkIn>,
    queued_bytes: usize,
    /// The in-flight append and how many queue entries it carries.
    inflight: Option<(usize, AppendFuture)>,
    /// No append goes out before this instant.
    retry_at: Option<Instant>,
    backoff: Backoff,
    /// The task is terminal on the server; nothing more is accepted or queued.
    terminal: bool,
    /// Backpressure is on; logged once per episode.
    lagging: bool,
}

async fn opt_future(
    f: &mut Option<(usize, AppendFuture)>,
) -> Result<AppendLogsResponse, ClientError> {
    match f {
        Some((_, f)) => f.await,
        None => std::future::pending().await,
    }
}

impl<S: LogSink> Pipeline<S> {
    fn new(sink: S, job: JobId, task: TaskKey, cfg: LogConfig) -> Self {
        Self {
            sink,
            job,
            task,
            cfg,
            chunker: Chunker::new(cfg.chunk_max_bytes, cfg.flush_after),
            next_seq: 0,
            queue: VecDeque::new(),
            queued_bytes: 0,
            inflight: None,
            retry_at: None,
            backoff: BACKOFF,
            terminal: false,
            lagging: false,
        }
    }

    /// Pulls output and system lines until both inputs close and the queue is empty.
    async fn run(
        mut self,
        mut out: mpsc::Receiver<OutputChunk>,
        mut sys: mpsc::UnboundedReceiver<String>,
    ) -> FlushOutcome {
        let (mut out_open, mut sys_open) = (true, true);
        loop {
            self.maybe_send();
            if !out_open && !sys_open && self.queue.is_empty() && self.inflight.is_none() {
                return if self.terminal {
                    FlushOutcome::TaskTerminal
                } else {
                    FlushOutcome::Complete
                };
            }
            let used = self.queued_bytes + self.chunker.pending_bytes();
            let can_pull = out_open && used < self.cfg.buffer_max_bytes;
            if out_open && !can_pull && !self.lagging {
                tracing::warn!(job = %self.job, task = self.task.as_str(), used, "log upload lagging; blocking task output");
            }
            self.lagging = out_open && !can_pull;
            let deadline = self.chunker.deadline();
            let retry_at = self.retry_at;
            tokio::select! {
                biased;
                r = opt_future(&mut self.inflight) => self.on_result(r),
                () = crate::sleep_until(retry_at) => self.retry_at = None,
                line = sys.recv(), if sys_open => match line {
                    Some(line) => {
                        while let Ok(c) = out.try_recv() {
                            self.push(c);
                        }
                        let now = Instant::now();
                        let flushed = self.chunker.flush(Cut::All, now);
                        self.enqueue(flushed);
                        let mut line = line;
                        if !line.ends_with('\n') {
                            line.push('\n');
                        }
                        let pieces = split_capped(decode(line.as_bytes()), self.chunker.max);
                        self.enqueue(pieces.into_iter().map(|s| (LogStream::System, s)).collect());
                    }
                    None => {
                        sys_open = false;
                        out.close();
                    }
                },
                c = out.recv(), if can_pull => match c {
                    Some(c) => self.push(c),
                    None => {
                        out_open = false;
                        let flushed = self.chunker.flush(Cut::Close, Instant::now());
                        self.enqueue(flushed);
                    }
                },
                () = crate::sleep_until(deadline) => {
                    let flushed = self.chunker.flush(Cut::Latency, Instant::now());
                    self.enqueue(flushed);
                }
            }
        }
    }

    fn push(&mut self, c: OutputChunk) {
        let chunks = self.chunker.push(c.stream, &c.bytes, Instant::now());
        self.enqueue(chunks);
    }

    /// Assigns seqs and queues; after a terminal rejection everything is dropped.
    fn enqueue(&mut self, chunks: Vec<(LogStream, String)>) {
        for (stream, data) in chunks {
            if self.terminal {
                continue;
            }
            self.queued_bytes += data.len();
            self.queue.push_back(LogChunkIn {
                seq: self.next_seq,
                stream,
                data,
            });
            self.next_seq = self.next_seq.saturating_add(1);
        }
    }

    /// Starts an append of the queue head (at most 256 chunks or 1 MiB) if none is in flight.
    fn maybe_send(&mut self) {
        if self.inflight.is_some() || self.retry_at.is_some() || self.queue.is_empty() {
            return;
        }
        let (mut n, mut bytes) = (0, 0);
        for c in &self.queue {
            if n == MAX_CHUNKS_PER_APPEND || (n > 0 && bytes + c.data.len() > MAX_APPEND_BYTES) {
                break;
            }
            n += 1;
            bytes += c.data.len();
        }
        let batch: Vec<LogChunkIn> = self.queue.iter().take(n).cloned().collect();
        let (sink, job, task) = (self.sink.clone(), self.job, self.task.clone());
        self.inflight = Some((
            n,
            async move { sink.append(job, &task, &batch).await }.boxed(),
        ));
    }

    fn pop(&mut self, n: usize) {
        for c in self.queue.drain(..n.min(self.queue.len())) {
            self.queued_bytes -= c.data.len();
        }
    }

    fn on_result(&mut self, r: Result<AppendLogsResponse, ClientError>) {
        let Some((n, _)) = self.inflight.take() else {
            return;
        };
        let err = match r {
            Ok(_) => {
                self.pop(n);
                self.backoff.reset();
                return;
            }
            Err(e) => e,
        };
        let (job, task) = (self.job, self.task.as_str());
        match Coded::code(&err) {
            // `forbidden` means this runner may not append to the job, usually because the
            // reaper gave it up (runner lost); like a finished task, that never heals.
            Code::TaskTerminal | Code::NotFound | Code::Forbidden | Code::NotOwner => {
                tracing::warn!(%job, task, error = %err, dropped = self.queue.len(), "task no longer accepts logs; dropping the rest");
                self.terminal = true;
                self.pop(self.queue.len());
            }
            Code::LogSeqConflict => {
                let seq = match &err {
                    ClientError::Api { error, .. } => {
                        error.details.get("seq").and_then(|v| v.as_i64())
                    }
                    _ => None,
                };
                let pos = seq
                    .and_then(|s| {
                        self.queue
                            .iter()
                            .take(n)
                            .position(|c| i64::from(c.seq) == s)
                    })
                    .unwrap_or(0);
                tracing::error!(%job, task, ?seq, error = %err, "log seq conflict (runner bug); dropping the chunk");
                if let Some(c) = self.queue.remove(pos) {
                    self.queued_bytes -= c.data.len();
                }
            }
            _ => {
                if err.is_transient() {
                    tracing::debug!(%job, task, error = %err, "log append failed; retrying");
                } else {
                    tracing::error!(%job, task, error = %err, "log append rejected; retrying");
                }
                self.retry_at = Some(Instant::now() + self.backoff.next_delay());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::fake::FakeLogSink;

    const MS: Duration = Duration::from_millis(1);

    fn cfg(max: usize, buffer: usize) -> LogConfig {
        LogConfig {
            chunk_max_bytes: max,
            flush_after: 250 * MS,
            buffer_max_bytes: buffer,
        }
    }

    fn chunk(stream: OutputStream, s: &[u8]) -> OutputChunk {
        OutputChunk {
            stream,
            bytes: Bytes::copy_from_slice(s),
        }
    }

    fn key() -> TaskKey {
        TaskKey::new("t").unwrap()
    }

    #[test]
    fn chunk_splits_on_last_newline() {
        let now = Instant::now();
        let mut c = Chunker::new(10, 250 * MS);
        let out = c.push(OutputStream::Stdout, b"ab\ncd\nefghij", now);
        assert_eq!(out, vec![(LogStream::Stdout, "ab\ncd\n".to_owned())]);
        assert_eq!(c.pending_bytes(), 6);
        // A latency flush also cuts at the last newline and keeps the partial line.
        c.push(OutputStream::Stdout, b"\nxy", now);
        let out = c.flush(Cut::Latency, now + 250 * MS);
        assert_eq!(out, vec![(LogStream::Stdout, "efghij\n".to_owned())]);
        assert_eq!(
            c.flush(Cut::Close, now),
            vec![(LogStream::Stdout, "xy".to_owned())]
        );
    }

    #[test]
    fn chunk_splits_at_max_bytes_on_utf8_boundary() {
        let now = Instant::now();
        let mut c = Chunker::new(8, 250 * MS);
        // "aaaaaaa" + the first byte of "é": the incomplete code point is held back.
        let out = c.push(OutputStream::Stdout, "aaaaaaaé".as_bytes(), now);
        assert_eq!(out, vec![(LogStream::Stdout, "aaaaaaa".to_owned())]);
        assert_eq!(
            c.flush(Cut::Close, now),
            vec![(LogStream::Stdout, "é".to_owned())]
        );
        // Invalid bytes grow under lossy decoding; the cap holds on the decoded string.
        let out = c.push(OutputStream::Stderr, &[0xFF; 8], now);
        assert!(
            out.iter()
                .all(|(_, s)| s.len() <= 8 && s.chars().all(|ch| ch == '\u{FFFD}'))
        );
        assert_eq!(out.iter().map(|(_, s)| s.chars().count()).sum::<usize>(), 8);
        // NUL is replaced.
        assert_eq!(decode(b"a\0b"), "a\u{FFFD}b");
        assert_eq!(incomplete_tail("€".as_bytes()), 0);
        assert_eq!(incomplete_tail(&"€".as_bytes()[..2]), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn chunk_flushes_after_latency() {
        let sink = FakeLogSink::default();
        let (log, tx) = TaskLog::start(sink.clone(), JobId(1), key(), cfg(1024, 1 << 20));
        tx.send(chunk(OutputStream::Stdout, b"partial"))
            .await
            .unwrap();
        tokio::time::sleep(200 * MS).await;
        assert!(sink.accepted().is_empty());
        tokio::time::sleep(100 * MS).await;
        assert_eq!(sink.text(LogStream::Stdout), "partial");
        drop(tx);
        assert_eq!(log.flush().await, FlushOutcome::Complete);
    }

    #[tokio::test(start_paused = true)]
    async fn seq_strictly_increasing_across_streams() {
        let sink = FakeLogSink::default();
        let (log, tx) = TaskLog::start(sink.clone(), JobId(1), key(), cfg(1024, 1 << 20));
        log.system("started");
        tokio::time::sleep(MS).await;
        tx.send(chunk(OutputStream::Stdout, b"out1\n"))
            .await
            .unwrap();
        tx.send(chunk(OutputStream::Stderr, b"err1\n"))
            .await
            .unwrap();
        tokio::time::sleep(300 * MS).await;
        tx.send(chunk(OutputStream::Stdout, b"out2")).await.unwrap();
        drop(tx);
        log.system("exited");
        assert_eq!(log.flush().await, FlushOutcome::Complete);
        let got = sink.accepted();
        let seqs: Vec<i32> = got.iter().map(|c| c.seq).collect();
        assert_eq!(seqs, (0..got.len() as i32).collect::<Vec<_>>());
        let streams: Vec<LogStream> = got.iter().map(|c| c.stream).collect();
        assert_eq!(streams.first(), Some(&LogStream::System));
        assert_eq!(got.last().map(|c| c.data.as_str()), Some("exited\n"));
        assert!(streams.contains(&LogStream::Stdout) && streams.contains(&LogStream::Stderr));
        assert_eq!(sink.text(LogStream::Stdout), "out1\nout2");
    }

    #[tokio::test(start_paused = true)]
    async fn retry_resends_identical_chunk() {
        let sink = FakeLogSink::default();
        sink.fail_transient(3);
        let (log, tx) = TaskLog::start(sink.clone(), JobId(1), key(), cfg(1024, 1 << 20));
        tx.send(chunk(OutputStream::Stdout, b"hello\n"))
            .await
            .unwrap();
        drop(tx);
        assert_eq!(log.flush().await, FlushOutcome::Complete);
        let attempts = sink.attempts();
        assert_eq!(attempts.len(), 4);
        assert!(attempts.windows(2).all(|w| w[0] == w[1]));
        assert_eq!(sink.text(LogStream::Stdout), "hello\n");
    }

    #[tokio::test(start_paused = true)]
    async fn conflict_drops_chunk_and_terminal_drops_rest() {
        let sink = FakeLogSink::default();
        sink.fail_next(FakeLogSink::api_error(Code::LogSeqConflict, Some(0)));
        let (log, tx) = TaskLog::start(sink.clone(), JobId(1), key(), cfg(1024, 1 << 20));
        log.system("a");
        tokio::time::sleep(10 * MS).await;
        log.system("b");
        drop(tx);
        assert_eq!(log.flush().await, FlushOutcome::Complete);
        assert_eq!(sink.text(LogStream::System), "b\n");

        let sink = FakeLogSink::default();
        sink.fail_next(FakeLogSink::api_error(Code::TaskTerminal, None));
        let (log, tx) = TaskLog::start(sink.clone(), JobId(1), key(), cfg(1024, 1 << 20));
        log.system("a");
        tokio::time::sleep(10 * MS).await;
        log.system("b");
        drop(tx);
        assert_eq!(log.flush().await, FlushOutcome::TaskTerminal);
        assert!(sink.accepted().is_empty());

        // A job the reaper took away answers `forbidden`, which no retry fixes.
        let sink = FakeLogSink::default();
        sink.fail_next(FakeLogSink::api_error(Code::Forbidden, None));
        let (log, tx) = TaskLog::start(sink.clone(), JobId(1), key(), cfg(1024, 1 << 20));
        log.system("a");
        drop(tx);
        assert_eq!(log.flush().await, FlushOutcome::TaskTerminal);
        assert!(sink.accepted().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn backpressure_blocks_at_buffer_limit() {
        let sink = FakeLogSink::default();
        sink.hold();
        let (log, tx) = TaskLog::start(sink.clone(), JobId(1), key(), cfg(100, 1000));
        let line = [b'x'; 99].iter().chain(b"\n").copied().collect::<Vec<u8>>();
        let mut sent = 0usize;
        loop {
            match tx.try_send(chunk(OutputStream::Stdout, &line)) {
                Ok(()) => sent += 1,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    // Give the pipeline a chance to pull; if it still is full, we're blocked.
                    tokio::time::sleep(MS).await;
                    if tx.capacity() == 0 {
                        break;
                    }
                }
                Err(e) => panic!("{e}"),
            }
            assert!(sent < 10_000, "never blocked");
        }
        // 1000 bytes in the pipeline (+ one chunk of slack) plus a full channel.
        assert!(
            sent <= 1000 / 100 + 1 + OUTPUT_CHANNEL_CAPACITY,
            "sent {sent}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(tx.capacity(), 0, "still blocked while the sink holds");
        sink.release();
        drop(tx);
        assert_eq!(log.flush().await, FlushOutcome::Complete);
        assert_eq!(
            sink.text(LogStream::Stdout).len(),
            sent * 100,
            "nothing dropped"
        );
    }

    #[tokio::test]
    async fn batches_respect_limits() {
        let sink = FakeLogSink::default();
        sink.hold();
        let (log, tx) = TaskLog::start(sink.clone(), JobId(1), key(), cfg(65536, 64 << 20));
        for _ in 0..40 {
            tx.send(chunk(OutputStream::Stdout, &[b'y'; 65536]))
                .await
                .unwrap();
        }
        drop(tx);
        sink.release();
        assert_eq!(log.flush().await, FlushOutcome::Complete);
        for a in sink.attempts() {
            assert!(a.len() <= MAX_CHUNKS_PER_APPEND);
            assert!(a.iter().map(|c| c.data.len()).sum::<usize>() <= MAX_APPEND_BYTES);
        }
        assert_eq!(sink.text(LogStream::Stdout).len(), 40 * 65536);
    }
}
