//! Pages as URLs: parsing a location into a [`Route`] and rendering it back.
//!
//! A location is the path with its query and fragment, as `window.location` splits them:
//! `/jobs/42/tasks/build#L120`. Rendering a parsed route gives back an equivalent location, so
//! the URL bar always shows the page.

use std::fmt;

use metor_ci_types::{JobId, JobStateKind, TaskKey};
use url::form_urlencoded;

/// One page of the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// `/`: what is running and waiting now, then what finished.
    Home,
    /// `/jobs`, with its filters in the query.
    Jobs(JobsFilter),
    /// `/jobs/{id}` and its tabs.
    Job(JobRoute),
    /// `/runners`.
    Runners,
    /// `/runners/{name}`.
    Runner(String),
    /// `/queues`.
    Queues,
    /// `/queues/{name}`.
    Queue(String),
    /// `/specs`.
    Specs,
    /// `/specs/{name}`.
    Spec(String),
    /// `/specs/{name}/runs/{n}`.
    SpecRun(String, u64),
    /// `/webhooks`.
    Webhooks,
    /// `/webhooks/{name}`.
    Webhook(String),
    /// `/access`, `/access/bindings` and `/access/sessions`.
    Access(AccessTab),
    /// `/access/providers/{name}`.
    Provider(String),
    /// `/settings`: this browser's preferences.
    Settings,
    /// `/projects/{p}/settings`: the project's description and metadata.
    ProjectSettings,
    /// Any other path, kept so the page can show it.
    NotFound(String),
}

/// Which projects a page shows (D166): one, under `/projects/{p}`, or all, under `/all`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Within {
    Project(String),
    All,
}

impl Within {
    /// The path prefix of the pages within: `/projects/{p}` or `/all`.
    pub fn prefix(&self) -> String {
        match self {
            Self::Project(p) => format!("/projects/{}", Segment(p)),
            Self::All => "/all".to_owned(),
        }
    }

    /// The project's name, unless this is every project.
    pub fn project(&self) -> Option<&str> {
        match self {
            Self::Project(p) => Some(p),
            Self::All => None,
        }
    }

    /// Splits a location into the projects its prefix names and the rest, which [`Route`]
    /// parses. Locations without a prefix name none.
    pub fn split(location: &str) -> (Option<Self>, String) {
        let rest = |r: &str| {
            if r.is_empty() {
                "/".to_owned()
            } else {
                r.to_owned()
            }
        };
        if let Some(r) = location.strip_prefix("/projects/") {
            let end = r.find(['/', '?', '#']).unwrap_or(r.len());
            return match decode_segment(&r[..end]) {
                Some(p) if !p.is_empty() => (Some(Self::Project(p)), rest(&r[end..])),
                _ => (None, location.to_owned()),
            };
        }
        match location.strip_prefix("/all") {
            Some(r) if r.is_empty() || r.starts_with(['/', '?', '#']) => (Some(Self::All), rest(r)),
            _ => (None, location.to_owned()),
        }
    }
}

/// One URL path segment, percent-encoded as it is displayed.
struct Segment<'a>(&'a str);

impl fmt::Display for Segment<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_segment(f, self.0)
    }
}

/// The tabs of the Access page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AccessTab {
    #[default]
    Providers,
    Bindings,
    Sessions,
}

impl AccessTab {
    /// The path segment after `/access`, empty for the first tab.
    pub fn segment(self) -> &'static str {
        match self {
            Self::Providers => "",
            Self::Bindings => "bindings",
            Self::Sessions => "sessions",
        }
    }
}

/// The filters of the jobs list, as the URL query `?state=…&name=…&runner=…&parent=…` carries
/// them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobsFilter {
    /// Show only jobs in these states; empty shows every state.
    pub states: Vec<JobStateKind>,
    /// An exact job name.
    pub name: Option<String>,
    /// The name of the runner that ran the job (`ran_by`).
    pub runner: Option<String>,
    /// Show the children of this job instead of root jobs.
    pub parent: Option<JobId>,
    /// Metadata entries the job must hold, `?meta.KEY=VALUE` (D156).
    pub meta: std::collections::BTreeMap<String, String>,
}

impl JobsFilter {
    /// Whether no filter is set.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A job page: which job is the subject, which tab, and whose log is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobRoute {
    pub id: JobId,
    pub tab: JobTab,
    /// The task whose log is open: expanded on Tasks (`/jobs/{id}/tasks/{key}`), in the side
    /// panel on Graph and Timeline (`/jobs/{id}/graph/tasks/{key}`).
    pub task: Option<TaskKey>,
    /// The selected log line, `#L{n}`, counted from 1.
    pub line: Option<u32>,
}

impl JobRoute {
    /// The Graph tab of job `id`, the default, with nothing expanded.
    pub fn new(id: JobId) -> Self {
        Self {
            id,
            tab: JobTab::Graph,
            task: None,
            line: None,
        }
    }

    /// The same job and open task on `tab`, so a log open in the panel stays open inline.
    pub fn with_tab(self, tab: JobTab) -> Self {
        Self { tab, ..self }
    }

    /// The same tab with `task`'s log open, or none.
    pub fn with_open(self, task: Option<TaskKey>) -> Self {
        Self {
            task,
            line: None,
            ..self
        }
    }

    /// The Tasks tab with `task`'s log expanded.
    pub fn with_task(self, task: Option<TaskKey>) -> Self {
        Self {
            tab: JobTab::Tasks,
            task,
            line: None,
            ..self
        }
    }
}

/// The tabs of a job page. Graph shows the job's family and is the default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JobTab {
    Graph,
    Tasks,
    Timeline,
    /// Files and test reports (plan 20 §9).
    Artifacts,
    /// Test results from the job's reports.
    Tests,
}

impl JobTab {
    /// Every tab, in display order.
    pub const ALL: [Self; 5] = [
        Self::Graph,
        Self::Tasks,
        Self::Timeline,
        Self::Artifacts,
        Self::Tests,
    ];

    /// The path segment, which is also the label in lowercase.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tasks => "tasks",
            Self::Graph => "graph",
            Self::Timeline => "timeline",
            Self::Artifacts => "artifacts",
            Self::Tests => "tests",
        }
    }

    /// The tab's label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tasks => "Tasks",
            Self::Graph => "Graph",
            Self::Timeline => "Timeline",
            Self::Artifacts => "Artifacts",
            Self::Tests => "Tests",
        }
    }

    fn from_segment(segment: &str) -> Option<Self> {
        match segment {
            // The Related tab became the family graph; old links still open it.
            "related" => Some(Self::Graph),
            _ => Self::ALL.into_iter().find(|tab| tab.as_str() == segment),
        }
    }
}

impl Route {
    /// Returns the unfiltered jobs list route.
    pub fn jobs() -> Self {
        Self::Jobs(JobsFilter::default())
    }

    /// The browser tab title for this page.
    pub fn title(&self) -> String {
        let page = match self {
            Self::Home => "Home".to_string(),
            Self::SpecRun(name, n) => format!("{name} #{n}"),
            Self::Jobs(_) => "Jobs".to_string(),
            Self::Job(job) => match &job.task {
                Some(task) => format!("#{} {}", job.id, task.as_str()),
                None => format!("#{}", job.id),
            },
            Self::Runners => "Runners".to_string(),
            Self::Runner(name) | Self::Queue(name) | Self::Webhook(name) | Self::Spec(name) => {
                name.clone()
            }
            Self::Specs => "Specs".to_string(),
            Self::Queues => "Queues".to_string(),
            Self::Webhooks => "Webhooks".to_string(),
            Self::Access(AccessTab::Providers) => "Identity providers".to_string(),
            Self::Access(AccessTab::Bindings) => "Role bindings".to_string(),
            Self::Access(AccessTab::Sessions) => "Sessions".to_string(),
            Self::Provider(name) => name.clone(),
            Self::Settings => "Settings".to_string(),
            Self::ProjectSettings => "Project settings".to_string(),
            Self::NotFound(_) => "Not found".to_string(),
        };
        format!("{page} · metor-ci")
    }

    /// The sidebar section the page belongs to.
    pub fn section(&self) -> Section {
        match self {
            Self::Home => Section::Home,
            Self::Jobs(_) | Self::Job(_) | Self::NotFound(_) => Section::Jobs,
            Self::Runners | Self::Runner(_) => Section::Runners,
            Self::Queues | Self::Queue(_) => Section::Queues,
            Self::Specs | Self::Spec(_) | Self::SpecRun(..) => Section::Specs,
            Self::Webhooks | Self::Webhook(_) => Section::Webhooks,
            Self::Access(_) | Self::Provider(_) => Section::Access,
            Self::Settings => Section::Settings,
            Self::ProjectSettings => Section::Project,
        }
    }

    /// Whether the page lives under a project's prefix. Runners, Access and Settings are the
    /// server's (D166).
    pub fn in_project(&self) -> bool {
        !matches!(
            self,
            Self::Runners | Self::Runner(_) | Self::Access(_) | Self::Provider(_) | Self::Settings
        )
    }

    /// Whether the All projects view has the page: Home, Jobs and jobs (D166).
    pub fn in_all(&self) -> bool {
        matches!(self, Self::Home | Self::Jobs(_) | Self::Job(_))
    }

    /// The page to show after switching project: the same kind of page, with a detail page
    /// replaced by its list, since its object belongs to the old project.
    pub fn after_switch(&self, to: &Within) -> Self {
        let page = match self {
            Self::Job(_) => Self::jobs(),
            Self::Jobs(filter) => Self::Jobs(filter.clone()),
            Self::Spec(_) | Self::SpecRun(..) => Self::Specs,
            Self::Queue(_) => Self::Queues,
            Self::Webhook(_) => Self::Webhooks,
            Self::NotFound(_) => Self::Home,
            other => other.clone(),
        };
        match to {
            Within::All if page.in_project() && !page.in_all() => Self::Home,
            Within::Project(_) | Within::All => page,
        }
    }

    /// Reads a location under a project's prefix, where `/settings` is the project's.
    pub fn within(location: &str) -> Self {
        match Self::from(location) {
            Self::Settings => Self::ProjectSettings,
            route => route,
        }
    }
}

/// The entries of the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Home,
    Jobs,
    Specs,
    Runners,
    Webhooks,
    Queues,
    Access,
    Settings,
    /// The project's own settings page, reached from the project selector.
    Project,
}

impl From<&str> for Route {
    /// Parses a location. Paths that name no page become [`Route::NotFound`].
    fn from(location: &str) -> Self {
        let (rest, fragment) = location.split_once('#').unwrap_or((location, ""));
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let not_found = || Self::NotFound(path.to_string());
        match segments.as_slice() {
            // Before Home, `/` was the jobs list; its filtered links still lead there.
            [] if query.is_empty() => Self::Home,
            [] | ["jobs"] => Self::Jobs(JobsFilter::from_query(query)),
            ["jobs", id, rest @ ..] => {
                let Some(id) = parse_id(id) else {
                    return not_found();
                };
                let mut job = JobRoute::new(id);
                match rest {
                    [] => {}
                    [tab] => match JobTab::from_segment(tab) {
                        Some(tab) => job.tab = tab,
                        None => return not_found(),
                    },
                    ["tasks", key] | [_, "tasks", key] => match TaskKey::new(*key) {
                        Ok(key) => {
                            job.tab = match rest {
                                [tab, _, _] => match JobTab::from_segment(tab) {
                                    Some(tab) => tab,
                                    None => return not_found(),
                                },
                                _ => JobTab::Tasks,
                            };
                            job.task = Some(key);
                            job.line = fragment
                                .strip_prefix('L')
                                .and_then(|n| n.parse().ok())
                                .filter(|&n| n > 0);
                        }
                        Err(_) => return not_found(),
                    },
                    _ => return not_found(),
                }
                Self::Job(job)
            }
            ["runners"] => Self::Runners,
            ["runners", name] => decode_segment(name).map_or_else(not_found, Self::Runner),
            ["specs"] => Self::Specs,
            ["specs", name] => decode_segment(name).map_or_else(not_found, Self::Spec),
            ["specs", name, "runs", n] => match (decode_segment(name), n.parse()) {
                (Some(name), Ok(n)) if n > 0 => Self::SpecRun(name, n),
                _ => not_found(),
            },
            ["queues"] => Self::Queues,
            ["queues", name] => decode_segment(name).map_or_else(not_found, Self::Queue),
            ["webhooks"] => Self::Webhooks,
            ["webhooks", name] => decode_segment(name).map_or_else(not_found, Self::Webhook),
            ["access"] => Self::Access(AccessTab::Providers),
            ["access", "bindings"] => Self::Access(AccessTab::Bindings),
            ["access", "sessions"] => Self::Access(AccessTab::Sessions),
            ["access", "providers", name] => {
                decode_segment(name).map_or_else(not_found, Self::Provider)
            }
            ["settings"] => Self::Settings,
            _ => not_found(),
        }
    }
}

/// Percent-encodes one URL path segment, leaving RFC 3986 unreserved bytes literal.
fn write_segment(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            f.write_str(std::str::from_utf8(&[b]).unwrap())?;
        } else {
            write!(f, "%{b:02X}")?;
        }
    }
    Ok(())
}

/// Percent-decodes one URL path segment into UTF-8.
fn decode_segment(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = (bytes.get(i + 1).copied()? as char).to_digit(16)?;
            let lo = (bytes.get(i + 2).copied()? as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

impl fmt::Display for Route {
    /// Renders the location: path, then query and fragment when there are any.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Home => f.write_str("/"),
            Self::SpecRun(name, n) => {
                f.write_str("/specs/")?;
                write_segment(f, name)?;
                write!(f, "/runs/{n}")
            }
            Self::Jobs(filter) => {
                f.write_str("/jobs")?;
                let query = filter.to_query();
                if !query.is_empty() {
                    write!(f, "?{query}")?;
                }
                Ok(())
            }
            Self::Job(job) => {
                write!(f, "/jobs/{}", job.id)?;
                match (&job.task, job.tab) {
                    (Some(task), tab) => {
                        if tab != JobTab::Tasks {
                            write!(f, "/{}", tab.as_str())?;
                        }
                        write!(f, "/tasks/{}", task.as_str())?;
                        if let Some(line) = job.line {
                            write!(f, "#L{line}")?;
                        }
                        Ok(())
                    }
                    (None, JobTab::Graph) => Ok(()),
                    (None, tab) => write!(f, "/{}", tab.as_str()),
                }
            }
            Self::Runners => f.write_str("/runners"),
            Self::Runner(name) => {
                f.write_str("/runners/")?;
                write_segment(f, name)
            }
            Self::Specs => f.write_str("/specs"),
            Self::Spec(name) => {
                f.write_str("/specs/")?;
                write_segment(f, name)
            }
            Self::Queues => f.write_str("/queues"),
            Self::Queue(name) => {
                f.write_str("/queues/")?;
                write_segment(f, name)
            }
            Self::Webhooks => f.write_str("/webhooks"),
            Self::Webhook(name) => {
                f.write_str("/webhooks/")?;
                write_segment(f, name)
            }
            Self::Access(AccessTab::Providers) => f.write_str("/access"),
            Self::Access(tab) => write!(f, "/access/{}", tab.segment()),
            Self::Provider(name) => {
                f.write_str("/access/providers/")?;
                write_segment(f, name)
            }
            Self::Settings | Self::ProjectSettings => f.write_str("/settings"),
            Self::NotFound(path) => f.write_str(path),
        }
    }
}

impl JobsFilter {
    /// Reads the filters from a query string. Unknown keys and unparsable values are ignored.
    pub fn from_query(query: &str) -> Self {
        let mut filter = Self::default();
        for (key, value) in form_urlencoded::parse(query.as_bytes()) {
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match &*key {
                "state" => {
                    filter.states = value.split(',').filter_map(|s| s.parse().ok()).collect()
                }
                "name" => filter.name = Some(value.to_string()),
                "runner" => filter.runner = Some(value.to_string()),
                "parent" => filter.parent = parse_id(value),
                key => {
                    if let Some(k) = key.strip_prefix(metor_ci_types::metadata::MetaFilter::PREFIX)
                    {
                        filter.meta.insert(k.to_owned(), value.to_owned());
                    }
                }
            }
        }
        filter
    }

    /// The query string for these filters, without the leading `?`; empty when none is set.
    pub fn to_query(&self) -> String {
        let mut query = form_urlencoded::Serializer::new(String::new());
        if !self.states.is_empty() {
            let states: Vec<&str> = self.states.iter().map(|s| s.as_str()).collect();
            query.append_pair("state", &states.join(","));
        }
        if let Some(name) = &self.name {
            query.append_pair("name", name);
        }
        if let Some(runner) = &self.runner {
            query.append_pair("runner", runner);
        }
        if let Some(parent) = self.parent {
            query.append_pair("parent", &parent.to_string());
        }
        for (k, v) in &self.meta {
            query.append_pair(
                &format!("{}{k}", metor_ci_types::metadata::MetaFilter::PREFIX),
                v,
            );
        }
        query.finish()
    }
}

fn parse_id(s: &str) -> Option<JobId> {
    let s = s.strip_prefix('#').unwrap_or(s);
    s.parse::<i64>().ok().filter(|&n| n > 0).map(JobId)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(s: &str) -> TaskKey {
        TaskKey::new(s).unwrap()
    }

    #[test]
    fn every_page_round_trips() {
        for location in [
            "/jobs",
            "/jobs?state=running%2Cpending&name=nightly+build&runner=local-1&parent=7",
            "/jobs?meta.git.branch=main&meta.team=ci",
            "/jobs/42",
            "/jobs/42/tasks",
            "/jobs/42/timeline",
            "/jobs/42/tasks/build",
            "/jobs/42/tasks/build#L120",
            "/jobs/42/graph/tasks/build#L7",
            "/jobs/42/timeline/tasks/build",
            "/runners",
            "/runners/local-1",
            "/queues",
            "/queues/hil-bench",
            "/specs",
            "/specs/release",
            "/webhooks",
            "/webhooks/github-push",
            "/access",
            "/access/bindings",
            "/access/sessions",
            "/access/providers/corp",
            "/settings",
        ] {
            assert_eq!(Route::from(location).to_string(), location, "{location}");
        }
    }

    #[test]
    fn root_opens_home_and_trailing_slashes_are_dropped() {
        assert_eq!(Route::from("/"), Route::Home);
        assert_eq!(
            Route::from("/?state=running").to_string(),
            "/jobs?state=running"
        );
        assert_eq!(
            Route::from("/specs/release/runs/3"),
            Route::SpecRun("release".into(), 3)
        );
        assert_eq!(
            Route::SpecRun("release".into(), 3).to_string(),
            "/specs/release/runs/3"
        );
        assert_eq!(Route::from(""), Route::Home);
        assert_eq!(Route::from("/jobs/"), Route::jobs());
        assert_eq!(Route::from("/jobs/42/").to_string(), "/jobs/42");
    }

    #[test]
    fn job_routes_carry_tab_task_and_line() {
        let Route::Job(job) = Route::from("/jobs/42/tasks/unit-tests#L7") else {
            panic!("not a job route");
        };
        assert_eq!(job.id, JobId(42));
        assert_eq!(job.tab, JobTab::Tasks);
        assert_eq!(job.task, Some(key("unit-tests")));
        assert_eq!(job.line, Some(7));
        // The graph is the job's root path, and Related's old links open it.
        for old in ["/jobs/42/graph", "/jobs/42/related"] {
            assert_eq!(Route::from(old).to_string(), "/jobs/42");
        }
        let Route::Job(job) = Route::from("/jobs/42") else {
            panic!("not a job route");
        };
        assert_eq!(job.tab, JobTab::Graph);
    }

    #[test]
    fn unknown_paths_are_not_found() {
        for location in [
            "/nope",
            "/jobs/abc",
            "/jobs/0",
            "/jobs/42/logs",
            "/jobs/42/tasks/Bad Key",
            "/runners/a/b",
        ] {
            assert!(
                matches!(Route::from(location), Route::NotFound(_)),
                "{location}"
            );
        }
        assert_eq!(Route::from("/nope?x=1").to_string(), "/nope");
    }

    #[test]
    fn filters_ignore_junk_and_render_in_a_fixed_order() {
        let filter = JobsFilter::from_query("parent=x&state=running,bogus&zzz=1&name=&runner=r1");
        assert_eq!(filter.states, [JobStateKind::Running]);
        assert_eq!(filter.parent, None);
        assert_eq!(filter.name, None);
        assert_eq!(filter.runner.as_deref(), Some("r1"));
        assert_eq!(filter.to_query(), "state=running&runner=r1");
        assert!(JobsFilter::from_query("").is_empty());
    }

    #[test]
    fn line_fragments_need_a_positive_number() {
        let line = |loc: &str| match Route::from(loc) {
            Route::Job(job) => job.line,
            _ => panic!("not a job route"),
        };
        assert_eq!(line("/jobs/1/tasks/a#L0"), None);
        assert_eq!(line("/jobs/1/tasks/a#Lx"), None);
        assert_eq!(line("/jobs/1/tasks/a#12"), None);
        assert_eq!(line("/jobs/1/tasks/a#L3"), Some(3));
    }

    #[test]
    fn titles_name_the_page() {
        assert_eq!(Route::from("/jobs/42").title(), "#42 · metor-ci");
        assert_eq!(
            Route::from("/jobs/42/tasks/build").title(),
            "#42 build · metor-ci"
        );
        assert_eq!(Route::Settings.title(), "Settings · metor-ci");
    }

    #[test]
    fn named_segments_percent_round_trip() {
        let route = Route::Runner("gpu 1#a/b?c".into());
        let encoded = route.to_string();
        assert_eq!(encoded, "/runners/gpu%201%23a%2Fb%3Fc");
        assert_eq!(Route::from(encoded.as_str()), route);
        assert!(matches!(Route::from("/runners/%ZZ"), Route::NotFound(_)));
    }

    #[test]
    fn project_prefixes_split_off_the_page() {
        assert_eq!(
            Within::split("/projects/fsw/specs/release"),
            (Some(Within::Project("fsw".into())), "/specs/release".into())
        );
        assert_eq!(
            Within::split("/projects/fsw"),
            (Some(Within::Project("fsw".into())), "/".into())
        );
        assert_eq!(
            Within::split("/all/jobs?state=running"),
            (Some(Within::All), "/jobs?state=running".into())
        );
        assert_eq!(Within::split("/allegro"), (None, "/allegro".into()));
        assert_eq!(Within::split("/runners"), (None, "/runners".into()));
        assert_eq!(Within::Project("a b".into()).prefix(), "/projects/a%20b");
        assert_eq!(Route::within("/settings"), Route::ProjectSettings);
        assert!(!Route::Runners.in_project() && Route::Specs.in_project());
        assert_eq!(
            Route::Spec("release".into()).after_switch(&Within::Project("fsw".into())),
            Route::Specs
        );
        assert_eq!(Route::Specs.after_switch(&Within::All), Route::Home);
    }
}
