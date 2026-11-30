//! Find in a log: which lines match, and stepping through them.
//!
//! Matches are kept as line numbers rather than positions, so they survive the viewer dropping
//! its oldest lines.

use super::ansi::{self, Style};
use super::lines::LineIndex;

/// Whether `text` contains `query`. Smart case: a query with an uppercase letter matches case
/// exactly, any other ignores case.
pub fn matches(text: &str, query: &str) -> bool {
    if query.is_empty() {
        return false;
    }
    if query.chars().any(char::is_uppercase) {
        text.contains(query)
    } else {
        text.to_lowercase().contains(query)
    }
}

/// The state of find in one log.
#[derive(Clone, Debug, Default)]
pub struct Search {
    query: String,
    /// The numbers of matching lines, ascending.
    hits: Vec<u64>,
    /// The index into `hits` of the current match.
    current: Option<usize>,
    /// The last line number searched, so new lines are searched incrementally.
    searched_to: u64,
}

impl Search {
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The matching line numbers, ascending.
    pub fn hits(&self) -> &[u64] {
        &self.hits
    }

    /// The line number of the current match.
    pub fn current(&self) -> Option<u64> {
        self.hits.get(self.current?).copied()
    }

    /// "3 of 12", or "no matches".
    pub fn summary(&self) -> String {
        match (self.current, self.hits.len()) {
            (_, 0) => "no matches".to_string(),
            (Some(at), n) => format!("{} of {n}", at + 1),
            (None, n) => format!("{n} matches"),
        }
    }

    /// Searches `index` for `query` from the start.
    pub fn set_query(&mut self, query: &str, index: &LineIndex) {
        self.query = query.to_string();
        self.hits.clear();
        self.current = None;
        self.searched_to = 0;
        self.extend(index);
        if !self.hits.is_empty() {
            self.current = Some(0);
        }
    }

    /// Searches the lines added since the last call.
    pub fn extend(&mut self, index: &LineIndex) {
        if self.query.is_empty() {
            return;
        }
        let first = self.searched_to + 1;
        if let Some(last) = index.len().checked_sub(1).and_then(|i| index.line(i))
            && last.number >= first
        {
            let start = index.position(first).unwrap_or(0);
            for ix in start..index.len() {
                let Some(line) = index.line(ix) else {
                    break;
                };
                if line.number < first {
                    continue;
                }
                let (styled, _) = ansi::parse(index.text(line), Style::default());
                if matches(&styled.text, &self.query) {
                    self.hits.push(line.number);
                }
                self.searched_to = line.number;
            }
        }
        // Forget hits on lines that were dropped.
        if let Some(first_kept) = index.line(0).map(|l| l.number) {
            let gone = self.hits.partition_point(|&n| n < first_kept);
            if gone > 0 {
                self.hits.drain(..gone);
                self.current = self.current.map(|c| c.saturating_sub(gone));
            }
        }
    }

    /// Moves to the next match (or the previous with `back`), wrapping around. Returns its line
    /// number.
    pub fn step(&mut self, back: bool) -> Option<u64> {
        let n = self.hits.len();
        if n == 0 {
            return None;
        }
        self.current = Some(match (self.current, back) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(c), false) => (c + 1) % n,
            (Some(c), true) => (c + n - 1) % n,
        });
        self.current()
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use metor_ci_types::LogStream;
    use metor_ci_types::api::LogChunk;

    use super::*;

    fn index(text: &str) -> LineIndex {
        let mut index = LineIndex::default();
        index.push(&LogChunk {
            seq: 1,
            stream: LogStream::Stdout,
            data: text.to_string(),
            created_at: DateTime::default(),
        });
        index
    }

    #[test]
    fn smart_case() {
        assert!(matches("Error: boom", "error"));
        assert!(matches("Error: boom", "Error"));
        assert!(!matches("error: boom", "Error"));
        assert!(!matches("anything", ""));
    }

    #[test]
    fn stepping_wraps_both_ways() {
        let log = index("ok\nerror one\nok\nerror two\nerror three\n");
        let mut search = Search::default();
        search.set_query("error", &log);
        assert_eq!(search.hits(), [2, 4, 5]);
        assert_eq!(search.current(), Some(2));
        assert_eq!(search.summary(), "1 of 3");
        assert_eq!(search.step(false), Some(4));
        assert_eq!(search.step(false), Some(5));
        assert_eq!(search.step(false), Some(2));
        assert_eq!(search.step(true), Some(5));
        search.set_query("nothing", &log);
        assert_eq!(search.step(false), None);
        assert_eq!(search.summary(), "no matches");
    }

    #[test]
    fn matching_ignores_escapes_and_new_lines_are_searched_incrementally() {
        let mut log = index("\u{1b}[31mERR\u{1b}[0mOR here\n");
        let mut search = Search::default();
        search.set_query("ERROR", &log);
        assert_eq!(search.hits(), [1]);
        log.push(&LogChunk {
            seq: 2,
            stream: LogStream::Stdout,
            data: "another ERROR\nfine\n".into(),
            created_at: DateTime::default(),
        });
        search.extend(&log);
        assert_eq!(search.hits(), [1, 2]);
        assert_eq!(search.current(), Some(1));
    }
}
