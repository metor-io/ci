//! Pages as URLs (D70): parsing a location into a [`Route`] and rendering it back.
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
    /// `/`: what is running and waiting now, then what finished (D147).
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
    /// `/specs` (plan 14).
    Specs,
    /// `/specs/{name}`.
    Spec(String),
    /// `/specs/{name}/runs/{n}` (D148).
    SpecRun(String, u64),
    /// `/webhooks`.
    Webhooks,
    /// `/webhooks/{name}`.
    Webhook(String),
    /// `/access`, `/access/bindings` and `/access/sessions` (plan 10 §7).
    Access(AccessTab),
    /// `/access/providers/{name}`.
    Provider(String),
    /// `/settings`.
    Settings,
    /// Any other path, kept so the page can show it.
    NotFound(String),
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
/// them (plan 08 §5.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobsFilter {
    /// Show only jobs in these states; empty shows every state.
    pub states: Vec<JobStateKind>,
    /// An exact job name.
    pub name: Option<String>,
    /// The name of the runner that ran the job (`ran_by`, D78).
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

/// A job page: which job, which tab, and on the Tasks tab which task's log is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobRoute {
    pub id: JobId,
    pub tab: JobTab,
    /// The expanded task, `/jobs/{id}/tasks/{key}`.
    pub task: Option<TaskKey>,
    /// The selected log line, `#L{n}`, counted from 1.
    pub line: Option<u32>,
}

impl JobRoute {
    /// The Graph tab of job `id`, the default (D123), with nothing expanded.
    pub fn new(id: JobId) -> Self {
        Self {
            id,
            tab: JobTab::Graph,
            task: None,
            line: None,
        }
    }

    /// The same job on `tab`.
    pub fn with_tab(self, tab: JobTab) -> Self {
        Self {
            tab,
            task: None,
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

/// The tabs of a job page (D72, D123). Graph shows the job's family and is the default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JobTab {
    Graph,
    Tasks,
    Timeline,
}

impl JobTab {
    /// Every tab, in display order.
    pub const ALL: [Self; 3] = [Self::Graph, Self::Tasks, Self::Timeline];

    /// The path segment, which is also the label in lowercase.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tasks => "tasks",
            Self::Graph => "graph",
            Self::Timeline => "timeline",
        }
    }

    /// The tab's label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tasks => "Tasks",
            Self::Graph => "Graph",
            Self::Timeline => "Timeline",
        }
    }

    fn from_segment(segment: &str) -> Option<Self> {
        match segment {
            // The Related tab became the family graph (D123); old links still open it.
            "related" => Some(Self::Graph),
            _ => Self::ALL.into_iter().find(|tab| tab.as_str() == segment),
        }
    }
}

impl Route {
    /// The jobs list without filters, where the app starts.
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
        }
    }
}

/// The entries of the sidebar (D70).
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
                    ["tasks", key] => match TaskKey::new(*key) {
                        Ok(key) => {
                            job.tab = JobTab::Tasks;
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
            ["runners", name] => Self::Runner((*name).to_string()),
            ["specs"] => Self::Specs,
            ["specs", name] => Self::Spec((*name).to_string()),
            ["specs", name, "runs", n] => match n.parse() {
                Ok(n) if n > 0 => Self::SpecRun((*name).to_string(), n),
                _ => not_found(),
            },
            ["queues"] => Self::Queues,
            ["queues", name] => Self::Queue((*name).to_string()),
            ["webhooks"] => Self::Webhooks,
            ["webhooks", name] => Self::Webhook((*name).to_string()),
            ["access"] => Self::Access(AccessTab::Providers),
            ["access", "bindings"] => Self::Access(AccessTab::Bindings),
            ["access", "sessions"] => Self::Access(AccessTab::Sessions),
            ["access", "providers", name] => Self::Provider((*name).to_string()),
            ["settings"] => Self::Settings,
            _ => not_found(),
        }
    }
}

impl fmt::Display for Route {
    /// Renders the location: path, then query and fragment when there are any.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Home => f.write_str("/"),
            Self::SpecRun(name, n) => write!(f, "/specs/{name}/runs/{n}"),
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
                    (Some(task), _) => {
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
            Self::Runner(name) => write!(f, "/runners/{name}"),
            Self::Specs => f.write_str("/specs"),
            Self::Spec(name) => write!(f, "/specs/{name}"),
            Self::Queues => f.write_str("/queues"),
            Self::Queue(name) => write!(f, "/queues/{name}"),
            Self::Webhooks => f.write_str("/webhooks"),
            Self::Webhook(name) => write!(f, "/webhooks/{name}"),
            Self::Access(AccessTab::Providers) => f.write_str("/access"),
            Self::Access(tab) => write!(f, "/access/{}", tab.segment()),
            Self::Provider(name) => write!(f, "/access/providers/{name}"),
            Self::Settings => f.write_str("/settings"),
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
        // The graph is the job's root path, and Related's old links open it (D123).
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
}
