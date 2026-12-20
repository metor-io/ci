//! Metadata in the GUI (plan 16 §8, D158): pills for well-known and typed entries in list rows,
//! and one metadata section on project, spec, run, job and task views listing every entry, its
//! own and inherited (D180), as a line of git pills over a property list (D233).

use gpui::{App, ClipboardItem, Div, ElementId, SharedString, div, prelude::*, px};
use metor_ci_types::Metadata;
use metor_ci_types::metadata::{Entry, Tone, well_known};
use metor_gpui::{Pill, PillKind, StateTone, Theme, TooltipText, theme};

use crate::views::common::{SMALL, muted};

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
        Entry::Status { tone, .. } => tone_color(*tone, theme),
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

/// The width of the property list's label column.
pub const LABEL_WIDTH: f32 = 120.0;

/// `key` as a property label: its first letter capitalized, as every label in the list is
/// (D233).
fn label(key: &str) -> String {
    let mut chars = key.chars();
    chars
        .next()
        .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// The metadata section for an object whose metadata and inherited levels are `levels`,
/// closest first, and whose run took `args`, or nothing when there is neither (D180, D233).
///
/// Git and GitHub entries show as one line of pills, the way CI pages lead with the branch
/// and commit. Everything else, the arguments first, is one property list: a muted label
/// column, the value, and a muted "from …" column for inherited entries. Clicking a value
/// that isn't a link copies its raw text.
pub fn card(
    id: &str,
    levels: &[Level],
    args: &[(SharedString, SharedString)],
    cx: &App,
) -> Option<Div> {
    let entries = card_entries(levels);
    if entries.is_empty() && args.is_empty() {
        return None;
    }
    let theme = theme(cx);
    let repo = nearest_repo(levels.iter().map(|l| l.metadata));
    let id = SharedString::from(id.to_owned());
    let copy = |raw: String| {
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            cx.write_to_clipboard(ClipboardItem::new_string(raw.clone()));
        }
    };
    let (git, rest): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| rank(&e.entry) == 0);

    let mut line = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0));
    for (ix, e) in git.iter().enumerate() {
        let mut pill = pill(&e.key, &e.entry, repo.as_deref(), &theme);
        // Provenance rides in the tooltip, so the line stays one row of pills.
        pill.tooltip = Some(
            match e.source {
                Some(source) => format!("{}, from {source}", e.key),
                None => e.key.clone(),
            }
            .into(),
        );
        let linked = pill.href.is_some();
        line = line.child(
            pill.render(ElementId::from((id.clone(), ix)), &theme)
                .when(!linked, |p| {
                    p.cursor_pointer().on_click(copy(e.raw.clone()))
                }),
        );
    }

    let row = |ix: usize,
               key: &str,
               value: gpui::AnyElement,
               raw: String,
               href: Option<String>,
               source: Option<&'static str>| {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .min_h(px(22.0))
            .child(
                div()
                    .w(px(LABEL_WIDTH))
                    .flex_none()
                    .truncate()
                    .text_color(theme.text_tertiary)
                    .child(label(key)),
            )
            .child(
                div()
                    .id(ElementId::from((id.clone(), git.len() + ix)))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .cursor_pointer()
                    .map(|v| match href {
                        Some(href) => v
                            .text_color(theme.link())
                            .on_click(move |_, _, cx| cx.open_url(&href)),
                        None => v
                            .text_color(theme.text_primary)
                            .tooltip(|_, cx| TooltipText::build("Click to copy".into(), cx))
                            .on_click(copy(raw)),
                    })
                    .child(value),
            )
            .children(source.map(|s| {
                div()
                    .flex_none()
                    .text_size(px(SMALL))
                    .text_color(muted(cx))
                    .child(format!("from {s}"))
            }))
    };
    let mut list = div().flex().flex_col();
    for (ix, (key, value)) in args.iter().enumerate() {
        let text = value.clone().into_any_element();
        list = list.child(row(ix, key, text, value.to_string(), None, None));
    }
    for (ix, e) in rest.iter().enumerate() {
        let value = match &e.entry {
            // A status keeps its tone as a dot before its value.
            Entry::Status { tone, .. } => div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .children(
                    tone_color(*tone, &theme)
                        .map(|c| div().flex_none().size(px(6.0)).rounded(px(1.5)).bg(c)),
                )
                .child(e.entry.text())
                .into_any_element(),
            entry => entry.text().into_any_element(),
        };
        let href = e.entry.href(repo.as_deref());
        list = list.child(row(
            args.len() + ix,
            &e.key,
            value,
            e.raw.clone(),
            href,
            e.source,
        ));
    }
    Some(
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .when(!git.is_empty(), |c| c.child(line))
            .when(!args.is_empty() || !rest.is_empty(), |c| c.child(list)),
    )
}

/// A status tone's color, or `None` for neutral.
fn tone_color(tone: Tone, theme: &Theme) -> Option<gpui::Hsla> {
    match tone {
        Tone::Success => Some(theme.state_color(StateTone::Success)),
        Tone::Failure => Some(theme.state_color(StateTone::Failure)),
        // The palette's yellow: line colors are theme tokens, and every palette's sixth is its
        // yellow.
        Tone::Warning => Some(theme.line_colors[6]),
        Tone::Neutral => None,
    }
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
    fn labels_are_capitalized_like_every_other() {
        assert_eq!(
            ["team", "pr", "git.commit", ""].map(label),
            ["Team", "Pr", "Git.commit", ""]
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
