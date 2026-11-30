//! Metadata on specs, spec runs, jobs and tasks (plan 16, D150–D153).
//!
//! A map of keys to JSON values, like a runner's. Some keys are well known (D151) and some
//! values have a recognized shape (D152); [`Entry`] reads both, so every renderer, CLI or GUI,
//! agrees on what an entry means.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The most keys one object's metadata holds.
pub const MAX_KEYS: usize = 64;
/// The most bytes one object's metadata takes as compact JSON.
pub const MAX_BYTES: usize = 16 * 1024;
/// The longest key.
pub const MAX_KEY_LEN: usize = 64;

/// Well-known keys (D151).
pub mod well_known {
    pub const GIT_REPO: &str = "git.repo";
    pub const GIT_COMMIT: &str = "git.commit";
    pub const GIT_BRANCH: &str = "git.branch";
    pub const GIT_TAG: &str = "git.tag";
    pub const GITHUB_PR: &str = "github.pr";
    pub const GITHUB_ISSUE: &str = "github.issue";
    pub const GITHUB_ACTOR: &str = "github.actor";
}

/// Keys to JSON values. Serializes as a plain object.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(transparent)]
pub struct Metadata(pub BTreeMap<String, Value>);

impl Metadata {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.0.iter()
    }

    /// Applies a JSON merge patch to the top-level keys: `null` removes a key, anything else
    /// replaces it (D155).
    pub fn merge(&mut self, patch: &Metadata) {
        for (key, value) in &patch.0 {
            if value.is_null() {
                self.0.remove(key);
            } else {
                self.0.insert(key.clone(), value.clone());
            }
        }
    }

    /// Why this metadata is refused, if it is: a bad key, too many keys, or too many bytes.
    pub fn problem(&self) -> Option<String> {
        if let Some(key) = self.0.keys().find(|k| !is_key(k)) {
            return Some(format!(
                "key {key:?} must be 1-{MAX_KEY_LEN} characters of [a-z0-9_.-], starting with a letter or digit"
            ));
        }
        if self.0.len() > MAX_KEYS {
            return Some(format!("at most {MAX_KEYS} keys, not {}", self.0.len()));
        }
        let bytes = serde_json::to_vec(&self.0).map_or(0, |b| b.len());
        if bytes > MAX_BYTES {
            return Some(format!(
                "at most {} KiB, not {bytes} bytes",
                MAX_BYTES >> 10
            ));
        }
        None
    }

    /// Whether every `key = value` in `filter` is here: strings exactly, other values by their
    /// JSON text (D156).
    pub fn matches(&self, filter: &MetaFilter) -> bool {
        filter
            .0
            .iter()
            .all(|(k, want)| self.0.get(k).is_some_and(|v| value_matches(v, want)))
    }

    /// The entries, each read as [`Entry`].
    pub fn entries(&self) -> impl Iterator<Item = (&str, Entry)> {
        self.0.iter().map(|(k, v)| (k.as_str(), Entry::read(k, v)))
    }
}

impl From<BTreeMap<String, Value>> for Metadata {
    fn from(map: BTreeMap<String, Value>) -> Self {
        Self(map)
    }
}

impl FromIterator<(String, Value)> for Metadata {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

/// `meta.KEY=VALUE` query pairs: entries a job's or run's metadata must hold (D156).
///
/// Not a serde field of the filters that carry it, since a query string can't nest a map: the
/// client appends [`MetaFilter::pairs`] and the server reads [`MetaFilter::from_query`].
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(transparent)]
pub struct MetaFilter(pub BTreeMap<String, String>);

impl MetaFilter {
    /// The query key prefix.
    pub const PREFIX: &str = "meta.";

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The `meta.*` pairs of a raw query string.
    pub fn from_query(query: &str) -> Self {
        Self(
            form_urlencoded::parse(query.as_bytes())
                .filter_map(|(k, v)| {
                    Some((k.strip_prefix(Self::PREFIX)?.to_owned(), v.into_owned()))
                })
                .collect(),
        )
    }

    /// The filter as query pairs.
    pub fn pairs(&self) -> Vec<(String, String)> {
        self.0
            .iter()
            .map(|(k, v)| (format!("{}{k}", Self::PREFIX), v.clone()))
            .collect()
    }

    /// Two JSON objects for SQL's `@>`, either of which may match: every value as a string,
    /// and values that read as JSON numbers or booleans as those. A row matching neither isn't
    /// a match; [`Metadata::matches`] gives the exact answer.
    pub fn containment(&self) -> Option<[Value; 2]> {
        if self.0.is_empty() {
            return None;
        }
        let strings = self
            .0
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())));
        let typed = self.0.iter().map(|(k, v)| {
            let json = match serde_json::from_str::<Value>(v) {
                Ok(n @ (Value::Number(_) | Value::Bool(_))) => n,
                _ => Value::String(v.clone()),
            };
            (k.clone(), json)
        });
        Some([
            Value::Object(strings.collect()),
            Value::Object(typed.collect()),
        ])
    }
}

impl FromIterator<(String, String)> for MetaFilter {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

/// Whether a filter value names `v`: a string exactly, anything else by its JSON text.
pub fn value_matches(v: &Value, want: &str) -> bool {
    match v {
        Value::String(s) => s == want,
        v => serde_json::to_string(v).is_ok_and(|text| text == want),
    }
}

/// Whether `key` is a valid metadata key.
pub fn is_key(key: &str) -> bool {
    let mut chars = key.chars();
    key.len() <= MAX_KEY_LEN
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
}

/// A status value's unit, which decides how its number is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Percent,
    Bytes,
    Seconds,
    Millis,
    /// A unit metor-ci doesn't format, written after the number.
    Other,
}

/// A status value's color (D152).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Success,
    Failure,
    Warning,
    Neutral,
}

/// One metadata entry as renderers read it.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    /// `git.repo`: a repository URL.
    GitRepo(String),
    /// `git.commit`: a full SHA.
    GitCommit(String),
    /// `git.branch`.
    GitBranch(String),
    /// `git.tag`.
    GitTag(String),
    /// `github.pr`: a number and maybe a title.
    GithubPr(u64, Option<String>),
    /// `github.issue`.
    GithubIssue(u64, Option<String>),
    /// `github.actor`: a login.
    GithubActor(String),
    /// `{url, label?}` under any key.
    Link { url: String, label: Option<String> },
    /// `{value, unit?, label?, tone?}` under any key.
    Status {
        value: f64,
        unit: Option<(Unit, String)>,
        label: Option<String>,
        tone: Tone,
    },
    /// Anything else, shown as text.
    Plain(Value),
}

impl Entry {
    /// Reads `value` under `key`. A well-known key whose value doesn't fit reads as plain.
    pub fn read(key: &str, value: &Value) -> Self {
        use well_known::*;
        let string = || value.as_str().map(str::to_owned);
        let numbered = || match value {
            Value::Number(n) => n.as_u64().map(|n| (n, None)),
            Value::Object(o) => o.get("number").and_then(Value::as_u64).map(|n| {
                let title = o.get("title").and_then(Value::as_str).map(str::to_owned);
                (n, title)
            }),
            _ => None,
        };
        let known = match key {
            GIT_REPO => string().map(Self::GitRepo),
            GIT_COMMIT => string().map(Self::GitCommit),
            GIT_BRANCH => string().map(Self::GitBranch),
            GIT_TAG => string().map(Self::GitTag),
            GITHUB_PR => numbered().map(|(n, t)| Self::GithubPr(n, t)),
            GITHUB_ISSUE => numbered().map(|(n, t)| Self::GithubIssue(n, t)),
            GITHUB_ACTOR => string().map(Self::GithubActor),
            _ => None,
        };
        known
            .or_else(|| Self::typed(value))
            .unwrap_or_else(|| Self::Plain(value.clone()))
    }

    /// A link or status value, recognized by shape.
    fn typed(value: &Value) -> Option<Self> {
        let o = value.as_object()?;
        let label = o.get("label").and_then(Value::as_str).map(str::to_owned);
        if let Some(url) = o.get("url").and_then(Value::as_str) {
            let only_link = o.keys().all(|k| k == "url" || k == "label");
            return only_link.then(|| Self::Link {
                url: url.to_owned(),
                label,
            });
        }
        let v = o.get("value").and_then(Value::as_f64)?;
        let shaped = o
            .keys()
            .all(|k| matches!(k.as_str(), "value" | "unit" | "label" | "tone"));
        if !shaped {
            return None;
        }
        let unit = o.get("unit").and_then(Value::as_str).map(|u| {
            let kind = match u {
                "%" => Unit::Percent,
                "bytes" => Unit::Bytes,
                "s" => Unit::Seconds,
                "ms" => Unit::Millis,
                _ => Unit::Other,
            };
            (kind, u.to_owned())
        });
        let tone = match o.get("tone").and_then(Value::as_str) {
            Some("success") => Tone::Success,
            Some("failure") => Tone::Failure,
            Some("warning") => Tone::Warning,
            _ => Tone::Neutral,
        };
        Some(Self::Status {
            value: v,
            unit,
            label,
            tone,
        })
    }

    /// The entry as short text, without links: `53ccffd`, `#42 Fix it`, `87.2%`, `4.6 MiB`.
    pub fn text(&self) -> String {
        match self {
            Self::GitRepo(url) => repo_name(url).unwrap_or(url).to_owned(),
            Self::GitCommit(sha) => sha.chars().take(7).collect(),
            Self::GitBranch(s) | Self::GitTag(s) => s.clone(),
            Self::GithubPr(n, title) | Self::GithubIssue(n, title) => match title {
                Some(t) => format!("#{n} {t}"),
                None => format!("#{n}"),
            },
            Self::GithubActor(login) => format!("@{login}"),
            Self::Link { url, label } => label.clone().unwrap_or_else(|| url.clone()),
            Self::Status {
                value, unit, label, ..
            } => {
                let number = match unit {
                    Some((Unit::Percent, _)) => format!("{}%", trim(*value)),
                    Some((Unit::Bytes, _)) => bytes(*value),
                    Some((Unit::Seconds, _)) if *value < 1.0 => {
                        format!("{} ms", trim(value * 1000.0))
                    }
                    Some((Unit::Seconds, _)) => format!("{} s", trim(*value)),
                    Some((Unit::Millis, _)) => format!("{} ms", trim(*value)),
                    Some((Unit::Other, u)) => format!("{} {u}", trim(*value)),
                    None => trim(*value),
                };
                match label {
                    Some(l) => format!("{number} {l}"),
                    None => number,
                }
            }
            Self::Plain(Value::String(s)) => s.clone(),
            Self::Plain(v) => v.to_string(),
        }
    }

    /// Where the entry links to, given the nearest `git.repo` (D151).
    pub fn href(&self, repo: Option<&str>) -> Option<String> {
        let repo = repo.map(|r| r.trim_end_matches('/').trim_end_matches(".git"));
        let gitlab = repo.is_some_and(|r| r.contains("gitlab"));
        let sep = if gitlab { "/-" } else { "" };
        match self {
            Self::GitRepo(url) => url.starts_with("http").then(|| url.clone()),
            Self::GitCommit(sha) => repo.map(|r| format!("{r}{sep}/commit/{sha}")),
            Self::GitBranch(b) => repo.map(|r| format!("{r}{sep}/tree/{b}")),
            Self::GitTag(t) if gitlab => repo.map(|r| format!("{r}/-/tags/{t}")),
            Self::GitTag(t) => repo.map(|r| format!("{r}/releases/tag/{t}")),
            Self::GithubPr(n, _) => repo.map(|r| format!("{r}/pull/{n}")),
            Self::GithubIssue(n, _) => repo.map(|r| format!("{r}/issues/{n}")),
            Self::GithubActor(login) => Some(format!("https://github.com/{login}")),
            Self::Link { url, .. } => Some(url.clone()),
            _ => None,
        }
    }

    /// Whether the entry renders as more than plain text, so list rows show it (D158).
    pub fn is_rich(&self) -> bool {
        !matches!(self, Self::Plain(_) | Self::GitRepo(_))
    }
}

/// `owner/name` of a repository URL.
fn repo_name(url: &str) -> Option<&str> {
    let path = url.trim_end_matches('/').trim_end_matches(".git");
    let mut parts = path.rsplitn(3, '/');
    let name = parts.next()?;
    let owner = parts.next()?;
    let start = path.len() - name.len() - owner.len() - 1;
    Some(&path[start..])
}

/// A number without a trailing `.0`, to one decimal place.
fn trim(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_owned).unwrap_or(s)
}

/// Bytes in the largest binary unit that keeps the number at least 1.
fn bytes(v: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = v;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    format!("{} {}", trim(v), UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn well_known_keys_and_shapes_read_as_entries() {
        let repo = Some("https://github.com/metor-io/ci");
        let commit = Entry::read("git.commit", &json!("53ccffd9a1c4"));
        assert_eq!(commit.text(), "53ccffd");
        assert_eq!(
            commit.href(repo).as_deref(),
            Some("https://github.com/metor-io/ci/commit/53ccffd9a1c4")
        );
        let pr = Entry::read("github.pr", &json!({"number": 42, "title": "Fix it"}));
        assert_eq!(pr.text(), "#42 Fix it");
        assert_eq!(
            pr.href(repo).as_deref(),
            Some("https://github.com/metor-io/ci/pull/42")
        );
        assert_eq!(
            Entry::read("git.repo", &json!("https://github.com/metor-io/ci.git")).text(),
            "metor-io/ci"
        );
        // A well-known key whose value doesn't fit is plain, not an error.
        assert_eq!(
            Entry::read("github.pr", &json!("42")),
            Entry::Plain(json!("42"))
        );
        let link = Entry::read(
            "dashboard",
            &json!({"url": "https://g/d", "label": "Grafana"}),
        );
        assert_eq!(
            (link.text(), link.href(None)),
            ("Grafana".into(), Some("https://g/d".into()))
        );
        let size = Entry::read("binary", &json!({"value": 4812731, "unit": "bytes"}));
        assert_eq!(size.text(), "4.6 MiB");
        let cov = Entry::read(
            "coverage",
            &json!({"value": 87.2, "unit": "%", "tone": "success"}),
        );
        assert!(matches!(
            cov,
            Entry::Status {
                tone: Tone::Success,
                ..
            }
        ));
        assert_eq!(cov.text(), "87.2%");
        let gitlab = Entry::read("git.commit", &json!("abc"));
        assert_eq!(
            gitlab.href(Some("https://gitlab.com/a/b")).as_deref(),
            Some("https://gitlab.com/a/b/-/commit/abc")
        );
    }

    #[test]
    fn merges_replace_and_null_removes() {
        let mut m: Metadata = [("a".into(), json!(1)), ("b".into(), json!(2))]
            .into_iter()
            .collect();
        m.merge(
            &[("a".into(), Value::Null), ("c".into(), json!("x"))]
                .into_iter()
                .collect(),
        );
        assert_eq!(
            m,
            [("b".into(), json!(2)), ("c".into(), json!("x"))]
                .into_iter()
                .collect()
        );
    }

    #[test]
    fn keys_and_sizes_are_limited() {
        assert!(is_key("git.commit") && is_key("a-b_c.1"));
        assert!(!is_key("") && !is_key("Git") && !is_key(".x") && !is_key(&"a".repeat(65)));
        let many: Metadata = (0..65).map(|i| (format!("k{i}"), json!(i))).collect();
        assert!(many.problem().unwrap().contains("64 keys"));
        let big: Metadata = [("k".into(), json!("x".repeat(MAX_BYTES)))]
            .into_iter()
            .collect();
        assert!(big.problem().unwrap().contains("KiB"));
    }

    #[test]
    fn filters_match_strings_and_json_text() {
        let m: Metadata = [
            ("team".into(), json!("ci")),
            ("github.pr".into(), json!(42)),
        ]
        .into_iter()
        .collect();
        let f = |k: &str, v: &str| MetaFilter(BTreeMap::from([(k.to_owned(), v.to_owned())]));
        assert!(m.matches(&f("team", "ci")) && m.matches(&f("github.pr", "42")));
        assert!(!m.matches(&f("team", "\"ci\"")) && !m.matches(&f("nope", "1")));
        let q = MetaFilter::from_query("state=running&meta.git.branch=main&meta.team=c%20i");
        assert_eq!(q.0.len(), 2);
        assert_eq!(q.pairs()[1], ("meta.team".to_owned(), "c i".to_owned()));
        let [strings, typed] = q.containment().expect("probes");
        assert_eq!(strings, typed);
        let [s, t] = f("github.pr", "42").containment().unwrap();
        assert_eq!(
            (s["github.pr"].clone(), t["github.pr"].clone()),
            (serde_json::json!("42"), serde_json::json!(42))
        );
    }
}
