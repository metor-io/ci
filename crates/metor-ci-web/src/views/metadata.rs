//! Metadata in the GUI (plan 16 §8, D158): pills for well-known and typed entries in list rows,
//! and a Metadata section on run, job and spec pages listing every entry.

use gpui::{App, Div, ElementId, SharedString, div, prelude::*, px};
use metor_ci_types::Metadata;
use metor_ci_types::metadata::{Entry, Tone, well_known};
use metor_gpui::{MetaPill, StateTone, Theme, theme};

use crate::views::common::heading;

/// Nerd Font glyphs (Octicons) for the well-known entries.
mod glyph {
    pub const REPO: &str = "\u{f401}";
    pub const COMMIT: &str = "\u{f417}";
    pub const BRANCH: &str = "\u{f418}";
    pub const TAG: &str = "\u{f412}";
    pub const PULL_REQUEST: &str = "\u{f407}";
    pub const ISSUE: &str = "\u{f41b}";
    pub const GITHUB: &str = "\u{f408}";
    pub const LINK: &str = "\u{f44c}";
}

/// The nearest `git.repo` among `levels`, closest first: the object's own, then its job's, run's
/// and spec's (D151).
pub fn nearest_repo<'a>(levels: impl IntoIterator<Item = &'a Metadata>) -> Option<String> {
    levels
        .into_iter()
        .find_map(|m| m.get(well_known::GIT_REPO)?.as_str().map(str::to_owned))
}

/// One entry as a pill: its glyph, its text and, for status values, its tone's color.
pub fn pill(key: &str, entry: &Entry, repo: Option<&str>, theme: &Theme) -> MetaPill {
    let glyph = match entry {
        Entry::GitRepo(url) if url.contains("github.com") => Some(glyph::GITHUB),
        Entry::GitRepo(_) => Some(glyph::REPO),
        Entry::GitCommit(_) => Some(glyph::COMMIT),
        Entry::GitBranch(_) => Some(glyph::BRANCH),
        Entry::GitTag(_) => Some(glyph::TAG),
        Entry::GithubPr(..) => Some(glyph::PULL_REQUEST),
        Entry::GithubIssue(..) => Some(glyph::ISSUE),
        Entry::GithubActor(_) => Some(glyph::GITHUB),
        Entry::Link { .. } => Some(glyph::LINK),
        Entry::Status { .. } | Entry::Plain(_) => None,
    };
    // Entries that don't say what they are carry their key: "coverage 87.2%".
    let text = match entry {
        Entry::Status { label: None, .. } | Entry::Plain(_) => format!("{key} {}", entry.text()),
        _ => entry.text(),
    };
    let accent = match entry {
        Entry::Status { tone, .. } => match tone {
            Tone::Success => Some(theme.state_color(StateTone::Success)),
            Tone::Failure => Some(theme.state_color(StateTone::Failure)),
            // The palette's yellow: line colors are theme tokens, and every palette's sixth
            // is its yellow.
            Tone::Warning => Some(theme.line_colors[6]),
            Tone::Neutral => None,
        },
        _ => None,
    };
    MetaPill {
        glyph: glyph.map(SharedString::from),
        text: text.into(),
        accent,
        href: entry.href(repo).map(SharedString::from),
        tooltip: Some(key.to_owned().into()),
    }
}

/// The pills a list row shows: well-known and typed entries only, so rows stay short (D158).
pub fn row_pills(metadata: &Metadata, repo: Option<&str>, theme: &Theme) -> Vec<MetaPill> {
    metadata
        .entries()
        .filter(|(_, e)| e.is_rich())
        .map(|(k, e)| pill(k, &e, repo, theme))
        .collect()
}

/// Every entry as a wrapping row of pills, plain ones as `key value`.
pub fn pills(id: &str, metadata: &Metadata, repo: Option<&str>, cx: &App) -> Div {
    let theme = theme(cx);
    metadata.entries().enumerate().fold(
        div().flex().flex_row().flex_wrap().gap(px(4.0)),
        |row, (ix, (k, e))| {
            let id = ElementId::from((SharedString::from(id.to_owned()), ix));
            row.child(pill(k, &e, repo, &theme).render(id, &theme))
        },
    )
}

/// A page's Metadata section, or nothing when there is none.
pub fn section(id: &str, metadata: &Metadata, repo: Option<&str>, cx: &App) -> Option<Div> {
    if metadata.is_empty() {
        return None;
    }
    Some(
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(heading("Metadata", cx))
            .child(pills(id, metadata, repo, cx)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pills_link_through_the_nearest_repo() {
        let run: Metadata = [(
            "git.repo".to_owned(),
            json!("https://github.com/metor-io/ci"),
        )]
        .into_iter()
        .collect();
        let job: Metadata = [
            ("git.commit".to_owned(), json!("53ccffd9a1")),
            ("team".to_owned(), json!("ci")),
            (
                "coverage".to_owned(),
                json!({"value": 87.2, "unit": "%", "tone": "warning"}),
            ),
        ]
        .into_iter()
        .collect();
        let repo = nearest_repo([&job, &run]);
        assert_eq!(repo.as_deref(), Some("https://github.com/metor-io/ci"));
        let theme = metor_gpui::DARK.clone();
        let entries: Vec<_> = job.entries().collect();
        let commit = entries.iter().find(|(k, _)| *k == "git.commit").unwrap();
        let p = pill(commit.0, &commit.1, repo.as_deref(), &theme);
        assert_eq!(p.text.as_ref(), "53ccffd");
        assert_eq!(
            p.href.as_deref(),
            Some("https://github.com/metor-io/ci/commit/53ccffd9a1")
        );
        let cov = entries.iter().find(|(k, _)| *k == "coverage").unwrap();
        let p = pill(cov.0, &cov.1, None, &theme);
        assert_eq!(
            (p.text.as_ref(), p.accent),
            ("coverage 87.2%", Some(theme.line_colors[6]))
        );
        // Plain entries stay off rows.
        assert!(
            !entries
                .iter()
                .find(|(k, _)| *k == "team")
                .unwrap()
                .1
                .is_rich()
        );
    }
}
