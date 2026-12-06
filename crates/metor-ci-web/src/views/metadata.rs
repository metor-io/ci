//! Metadata in the GUI (plan 16 §8, D158): pills for well-known and typed entries in list rows,
//! and one Metadata card on project, spec, run, job and task views listing every entry, its own
//! and inherited (D180).

use gpui::{App, ClipboardItem, Div, ElementId, SharedString, div, prelude::*, px};
use metor_ci_types::Metadata;
use metor_ci_types::metadata::{Entry, Tone, well_known};
use metor_gpui::{Pill, PillKind, StateTone, Theme, TooltipText, theme};

use crate::views::common::{heading, muted};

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

/// One entry as a pill: its glyph and text, and for status values a count pill in its tone's
/// color (D209).
pub fn pill(key: &str, entry: &Entry, repo: Option<&str>, theme: &Theme) -> Pill {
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
    Pill {
        kind: accent.map_or(PillKind::Meta, PillKind::Count),
        glyph: glyph.map(SharedString::from),
        key: None,
        text: text.into(),
        href: entry.href(repo).map(SharedString::from),
        tooltip: Some(key.to_owned().into()),
    }
}

/// The pills a list row shows: well-known and typed entries only, so rows stay short (D158).
pub fn row_pills(metadata: &Metadata, repo: Option<&str>, theme: &Theme) -> Vec<Pill> {
    metadata
        .entries()
        .filter(|(_, e)| e.is_rich())
        .map(|(k, e)| pill(k, &e, repo, theme))
        .collect()
}

/// One level of an object's metadata, and where it came from: `None` for the object's own,
/// otherwise a source such as "run", shown as "from run".
#[derive(Clone, Copy, Debug)]
pub struct Level<'a> {
    pub source: Option<&'static str>,
    pub metadata: &'a Metadata,
}

impl<'a> Level<'a> {
    /// The object's own metadata.
    pub fn own(metadata: &'a Metadata) -> Self {
        Self {
            source: None,
            metadata,
        }
    }

    /// Metadata inherited from `source`.
    pub fn from(source: &'static str, metadata: &'a Metadata) -> Self {
        Self {
            source: Some(source),
            metadata,
        }
    }
}

/// How an entry sorts in the card: well-known keys, then typed values, then plain pairs.
fn rank(entry: &Entry) -> u8 {
    match entry {
        Entry::Link { .. } | Entry::Status { .. } => 1,
        Entry::Plain(_) => 2,
        _ => 0,
    }
}

/// A card's entry: its key, its parsed form, its raw text for copying, and its source.
#[derive(Clone, Debug, PartialEq)]
pub struct CardEntry {
    pub key: String,
    pub entry: Entry,
    pub raw: String,
    pub source: Option<&'static str>,
}

/// The entries a card lists from `levels`, closest first: a key set closer hides the same key
/// further out. Sorted by [`rank`], then key.
pub fn card_entries(levels: &[Level]) -> Vec<CardEntry> {
    let mut seen = std::collections::BTreeSet::new();
    let mut entries = Vec::new();
    for level in levels {
        for (key, value) in level.metadata.iter() {
            if !seen.insert(key.clone()) {
                continue;
            }
            entries.push(CardEntry {
                key: key.clone(),
                entry: Entry::read(key, value),
                raw: match value {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                },
                source: level.source,
            });
        }
    }
    entries.sort_by(|a, b| (rank(&a.entry), &a.key).cmp(&(rank(&b.entry), &b.key)));
    entries
}

/// The Metadata card for an object whose metadata and inherited levels are `levels`, closest
/// first, or nothing when every level is empty (D180).
///
/// Rich entries show as pills and plain ones as key and value rows. Inherited entries carry
/// a muted "from …" tag. Clicking a value that isn't a link copies its raw text.
pub fn card(id: &str, levels: &[Level], cx: &App) -> Option<Div> {
    let entries = card_entries(levels);
    if entries.is_empty() {
        return None;
    }
    let theme = theme(cx);
    let repo = nearest_repo(levels.iter().map(|l| l.metadata));
    let id = SharedString::from(id.to_owned());
    let source_tag = |source: Option<&'static str>| {
        source.map(|s| {
            div()
                .text_size(px(11.0))
                .text_color(muted(cx))
                .child(format!("from {s}"))
        })
    };
    let copy = |raw: String| {
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            cx.write_to_clipboard(ClipboardItem::new_string(raw.clone()));
        }
    };
    let mut rich = div().flex().flex_row().flex_wrap().gap(px(6.0));
    let mut plain = div().flex().flex_col();
    for (ix, e) in entries.into_iter().enumerate() {
        if rank(&e.entry) < 2 {
            let pill = pill(&e.key, &e.entry, repo.as_deref(), &theme);
            let linked = pill.href.is_some();
            let element = pill
                .render(ElementId::from((id.clone(), ix)), &theme)
                .when(!linked, |p| {
                    p.cursor_pointer().on_click(copy(e.raw.clone()))
                });
            rich = rich.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(element)
                    .children(source_tag(e.source)),
            );
        } else {
            let key = e.key.clone();
            plain = plain.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .min_h(px(22.0))
                    .child(
                        div()
                            .w(px(140.0))
                            .flex_none()
                            .text_color(theme.text_tertiary)
                            .child(key),
                    )
                    .child(
                        div()
                            .id(ElementId::from((id.clone(), ix)))
                            .min_w_0()
                            .text_color(theme.text_primary)
                            .cursor_pointer()
                            .tooltip(|_, cx| TooltipText::build("Click to copy".into(), cx))
                            .on_click(copy(e.raw.clone()))
                            .child(e.entry.text()),
                    )
                    .children(source_tag(e.source)),
            );
        }
    }
    Some(
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(heading("Metadata", cx))
            .child(rich)
            .child(plain),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cards_list_own_entries_over_inherited_ones_in_rank_order() {
        let meta = |pairs: &[(&str, serde_json::Value)]| -> Metadata {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect()
        };
        let job = meta(&[("team", json!("ci")), ("git.branch", json!("feature"))]);
        let run = meta(&[
            ("git.branch", json!("main")),
            ("git.commit", json!("53ccffd9a1")),
            ("docs", json!({"url": "https://example.com"})),
            ("attempt", json!(2)),
        ]);
        let entries = card_entries(&[Level::own(&job), Level::from("run", &run)]);
        let listed: Vec<_> = entries
            .iter()
            .map(|e| (e.key.as_str(), e.source, e.raw.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                ("git.branch", None, "feature"),
                ("git.commit", Some("run"), "53ccffd9a1"),
                ("docs", Some("run"), "{\"url\":\"https://example.com\"}"),
                ("attempt", Some("run"), "2"),
                ("team", None, "ci"),
            ]
        );
    }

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
            (p.text.as_ref(), p.kind),
            (
                "coverage 87.2%",
                metor_gpui::PillKind::Count(theme.line_colors[6])
            )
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
