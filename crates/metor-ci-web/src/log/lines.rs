//! The line index of one task's log: chunks in, numbered lines out (plan 08 §6).
//!
//! Text lives in one append-only buffer, and each line is a byte range of it with the stream
//! it came from, the timestamp of the chunk that started it and the ANSI style in effect at its
//! start. A line is only indexed once its newline arrives, or when the task finishes; until then
//! it waits per stream, since stdout and stderr chunks interleave.

use std::collections::VecDeque;
use std::ops::Range;

use chrono::{DateTime, Utc};
use metor_ci_types::LogStream;
use metor_ci_types::api::LogChunk;

use super::ansi::{self, Style};

/// The text a viewer keeps per task before dropping the oldest lines.
pub const MAX_BYTES: usize = 64 << 20;

/// One complete line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// The line number, counted from 1 over the whole log, including dropped lines.
    pub number: u64,
    /// The line's bytes, without the newline, as absolute offsets into the log's text.
    range: Range<usize>,
    pub stream: LogStream,
    /// The server timestamp of the chunk the line started in.
    pub at: DateTime<Utc>,
    /// The ANSI style in effect where the line starts.
    pub style: Style,
}

/// A line still waiting for its newline.
#[derive(Clone, Debug)]
struct Partial {
    text: String,
    at: DateTime<Utc>,
}

/// The lines of one log.
#[derive(Clone, Debug)]
pub struct LineIndex {
    text: String,
    /// Bytes dropped from the front of `text`; line ranges are offset by it.
    base: usize,
    lines: VecDeque<Line>,
    /// The waiting partial line of each stream, by [`stream_slot`].
    partial: [Option<Partial>; 3],
    /// The ANSI style each stream ended in.
    styles: [Style; 3],
    /// The last chunk seq taken, for dropping replays.
    last_seq: Option<i32>,
    next_number: u64,
    /// Lines dropped to stay under the byte limit.
    dropped: u64,
    limit: usize,
}

impl Default for LineIndex {
    fn default() -> Self {
        Self::with_limit(MAX_BYTES)
    }
}

fn stream_slot(stream: LogStream) -> usize {
    match stream {
        LogStream::Stdout => 0,
        LogStream::Stderr => 1,
        LogStream::System => 2,
    }
}

impl LineIndex {
    /// An index that keeps up to `limit` bytes of text.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            text: String::new(),
            base: 0,
            lines: VecDeque::new(),
            partial: Default::default(),
            styles: Default::default(),
            last_seq: None,
            next_number: 1,
            dropped: 0,
            limit,
        }
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The last chunk seq taken.
    pub fn last_seq(&self) -> Option<i32> {
        self.last_seq
    }

    /// Lines dropped from the front to stay under the byte limit.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The line at `ix`, counting kept lines from 0.
    pub fn line(&self, ix: usize) -> Option<&Line> {
        self.lines.get(ix)
    }

    /// The text of `line`.
    pub fn text(&self, line: &Line) -> &str {
        &self.text[line.range.start - self.base..line.range.end - self.base]
    }

    /// The kept index of line number `number`, if it is kept.
    pub fn position(&self, number: u64) -> Option<usize> {
        let first = self.lines.front()?.number;
        let ix = number.checked_sub(first)? as usize;
        (ix < self.lines.len()).then_some(ix)
    }

    /// Takes one chunk. Chunks at or below the last seq are replays and are ignored.
    pub fn push(&mut self, chunk: &LogChunk) {
        if self.last_seq.is_some_and(|last| chunk.seq <= last) {
            return;
        }
        self.last_seq = Some(chunk.seq);
        let slot = stream_slot(chunk.stream);
        let mut rest = chunk.data.as_str();
        while let Some(newline) = rest.find('\n') {
            let (head, tail) = rest.split_at(newline);
            let line = match self.partial[slot].take() {
                Some(mut partial) => {
                    partial.text.push_str(head);
                    partial
                }
                None => Partial {
                    text: head.to_string(),
                    at: chunk.created_at,
                },
            };
            self.add_line(chunk.stream, line);
            rest = &tail[1..];
        }
        if !rest.is_empty() {
            match &mut self.partial[slot] {
                Some(partial) => partial.text.push_str(rest),
                None => {
                    self.partial[slot] = Some(Partial {
                        text: rest.to_string(),
                        at: chunk.created_at,
                    });
                }
            }
        }
        self.trim();
    }

    /// Indexes the waiting partial lines, for a task that has finished.
    pub fn finish(&mut self) {
        for (slot, stream) in [LogStream::Stdout, LogStream::Stderr, LogStream::System]
            .into_iter()
            .enumerate()
        {
            if let Some(partial) = self.partial[slot].take() {
                self.add_line(stream, partial);
            }
        }
    }

    fn add_line(&mut self, stream: LogStream, line: Partial) {
        let slot = stream_slot(stream);
        let style = self.styles[slot];
        self.styles[slot] = ansi::parse(&line.text, style).1;
        let start = self.base + self.text.len();
        self.text.push_str(&line.text);
        self.lines.push_back(Line {
            number: self.next_number,
            range: start..self.base + self.text.len(),
            stream,
            at: line.at,
            style,
        });
        self.next_number += 1;
    }

    /// Drops the oldest lines once the text passes the limit, down to nine tenths of it, so
    /// trimming happens in batches.
    fn trim(&mut self) {
        if self.text.len() <= self.limit {
            return;
        }
        let target = self.limit / 10 * 9;
        let mut cut = 0;
        while self.text.len() - cut > target {
            let Some(line) = self.lines.pop_front() else {
                break;
            };
            cut = line.range.end - self.base;
            self.dropped += 1;
        }
        self.text.drain(..cut);
        self.base += cut;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(seq: i32, stream: LogStream, data: &str) -> LogChunk {
        LogChunk {
            seq,
            stream,
            data: data.to_string(),
            created_at: DateTime::from_timestamp(seq as i64, 0).unwrap(),
        }
    }

    fn texts(index: &LineIndex) -> Vec<String> {
        (0..index.len())
            .map(|ix| index.text(index.line(ix).unwrap()).to_string())
            .collect()
    }

    #[test]
    fn chunks_split_into_lines_and_partials_wait() {
        let mut index = LineIndex::default();
        index.push(&chunk(1, LogStream::Stdout, "one\ntw"));
        assert_eq!(texts(&index), ["one"]);
        index.push(&chunk(2, LogStream::Stdout, "o\nthree\n"));
        assert_eq!(texts(&index), ["one", "two", "three"]);
        // A line keeps the timestamp of the chunk it started in.
        assert_eq!(index.line(1).unwrap().at.timestamp(), 1);
        assert_eq!(index.line(2).unwrap().at.timestamp(), 2);
        assert_eq!(index.line(2).unwrap().number, 3);
    }

    #[test]
    fn streams_keep_separate_partials() {
        let mut index = LineIndex::default();
        index.push(&chunk(1, LogStream::Stdout, "out-"));
        index.push(&chunk(2, LogStream::Stderr, "err line\n"));
        index.push(&chunk(3, LogStream::Stdout, "done\n"));
        assert_eq!(texts(&index), ["err line", "out-done"]);
        assert_eq!(index.line(0).unwrap().stream, LogStream::Stderr);
        assert_eq!(index.line(1).unwrap().stream, LogStream::Stdout);
    }

    #[test]
    fn finishing_flushes_partials_and_replays_are_ignored() {
        let mut index = LineIndex::default();
        index.push(&chunk(1, LogStream::Stdout, "a\nno newline"));
        index.push(&chunk(1, LogStream::Stdout, "a\nno newline"));
        assert_eq!(texts(&index), ["a"]);
        index.finish();
        assert_eq!(texts(&index), ["a", "no newline"]);
        assert_eq!(index.last_seq(), Some(1));
        // Empty lines count.
        index.push(&chunk(2, LogStream::Stdout, "\n\n"));
        assert_eq!(index.len(), 4);
    }

    #[test]
    fn ansi_styles_carry_to_the_next_line_of_the_same_stream() {
        let mut index = LineIndex::default();
        index.push(&chunk(1, LogStream::Stdout, "\u{1b}[31mred\nstill red\n"));
        assert!(index.line(0).unwrap().style.is_plain());
        assert!(!index.line(1).unwrap().style.is_plain());
        index.push(&chunk(2, LogStream::Stderr, "plain\n"));
        assert!(index.line(2).unwrap().style.is_plain());
    }

    #[test]
    fn the_oldest_lines_drop_past_the_limit() {
        let mut index = LineIndex::with_limit(100);
        for seq in 1..=30 {
            index.push(&chunk(seq, LogStream::Stdout, "0123456789\n"));
        }
        assert!(index.dropped() > 0);
        let kept = index.len() as u64;
        assert_eq!(index.dropped() + kept, 30);
        let first = index.line(0).unwrap();
        assert_eq!(first.number, index.dropped() + 1);
        assert_eq!(index.text(first), "0123456789");
        assert_eq!(index.position(30), Some(index.len() - 1));
        assert_eq!(index.position(1), None);
    }
}
