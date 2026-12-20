//! Home: what is running and waiting now, then what finished recently.
//!
//! A spec run is one row however many jobs it made; jobs outside specs get their own rows, and
//! queue entries still waiting show beside them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use gpui::{Context, Entity, IntoElement, Render, Subscription, Task, Window, div, prelude::*};
use metor_ci_types::api::{JobFilter, JobSpecFilter, QueueFilter, RunnerFilter};
use metor_ci_types::spec::{JobSpec, SpecRun, SpecRunRef};
use metor_ci_types::{Job, JobSpecId, JobStateKind, Object, Queue, Runner};
use metor_gpui::{List, ListRow, StateTone};

use crate::route::{JobRoute, Route};
use crate::session::{Session, session};
use crate::store::{Scope, Store, Stores};
use crate::views::common::{args_pill, format_duration, job_duration, message};
use crate::views::items::{Item, Items, Line, More};
use crate::views::job::graph::{task_duration, task_order};
use crate::views::jobs::ACTIVE;
use crate::views::jobs::rows::JobLabels;
use crate::views::menus::Target;
use crate::views::metadata::row_pills;

/// A run, by spec and number.
type RunKey = (JobSpecId, u64);

/// How bad a state is, so a run shows its worst job's: a failure first, then work in progress,
/// then the finished states.
pub fn severity(tone: StateTone) -> u8 {
    match tone {
        StateTone::Failure => 0,
        StateTone::Active => 1,
        StateTone::Queued => 2,
        StateTone::Idle => 3,
        StateTone::Cancelled => 4,
        StateTone::Success => 5,
        StateTone::Allowed => 6,
        StateTone::Skipped => 7,
    }
}

/// One row of Home before it is labelled.
enum Entry<'a> {
    Run(SpecRunRef, Vec<&'a Object<Job>>),
    Job(&'a Object<Job>),
    Waiting(&'a Object<Queue>, usize),
}

impl Entry<'_> {
    /// Whether someone has to submit a gate before it goes on.
    fn awaits(&self) -> bool {
        let jobs: &[&Object<Job>] = match self {
            Self::Run(_, jobs) => jobs,
            Self::Job(job) => std::slice::from_ref(job),
            Self::Waiting(..) => &[],
        };
        jobs.iter()
            .any(|j| j.spec.state.kind() == JobStateKind::AwaitingInput)
    }

    /// When the row last started something, for newest-first order.
    fn at(&self) -> DateTime<Utc> {
        match self {
            Self::Run(_, jobs) => jobs.iter().map(|j| j.created_at).max().unwrap_or_default(),
            Self::Job(job) => job.created_at,
            Self::Waiting(q, ix) => q.spec.entries[*ix].enqueued_at,
        }
    }

    /// When the row finished, for the finished section's order.
    fn finished_at(&self) -> DateTime<Utc> {
        match self {
            Self::Run(_, jobs) => jobs
                .iter()
                .filter_map(|j| j.spec.state.finished_at())
                .max()
                .unwrap_or_default(),
            Self::Job(job) => job.spec.state.finished_at().unwrap_or(job.created_at),
            Self::Waiting(..) => self.at(),
        }
    }
}

/// What Home is built from: the stores' contents and what is known about runs.
pub struct HomeData<'a> {
    /// Active root jobs.
    pub active: &'a [Object<Job>],
    /// Recently finished root jobs.
    pub finished: &'a [Object<Job>],
    /// Open gates inside other jobs, which the root jobs alone wouldn't show.
    pub gates: &'a [Object<Job>],
    pub queues: &'a [Object<Queue>],
    /// Runs fetched so far, for their arguments.
    pub runs: &'a HashMap<RunKey, SpecRun>,
    pub labels: &'a JobLabels,
}

impl HomeData<'_> {
    /// Home's rows: Now, with what waits for a submission first and then the newest, then Recently
    /// finished, newest first. An optional gate shows only once someone submits it.
    pub fn items(&self) -> Vec<Item> {
        // The newest copy of each root job, since one finishing sits in both stores for a moment.
        let mut jobs: BTreeMap<_, &Object<Job>> = BTreeMap::new();
        let held = self.active.iter().chain(self.finished).chain(self.gates);
        let unasked = |j: &&Object<Job>| {
            j.spec.is_optional_gate()
                && j.spec.gate.as_ref().is_some_and(|g| g.submission.is_none())
        };
        for job in held.filter(|j| !unasked(j)) {
            match jobs.get(&job.id) {
                Some(held) if held.version >= job.version => {}
                _ => {
                    jobs.insert(job.id, job);
                }
            }
        }
        let mut runs: BTreeMap<RunKey, (SpecRunRef, Vec<&Object<Job>>)> = BTreeMap::new();
        let mut alone = Vec::new();
        for job in jobs.values() {
            match &job.spec.spec_run {
                Some(r) => runs
                    .entry((r.spec, r.number))
                    .or_insert_with(|| (*r, Vec::new()))
                    .1
                    .push(job),
                None => alone.push(*job),
            }
        }
        let active_run = |jobs: &[&Object<Job>]| jobs.iter().any(|j| !j.spec.state.is_terminal());
        let (mut now, mut done): (Vec<Entry>, Vec<Entry>) = (Vec::new(), Vec::new());
        for (r, jobs) in runs.into_values() {
            if active_run(&jobs) {
                now.push(Entry::Run(r, jobs));
            } else {
                done.push(Entry::Run(r, jobs));
            }
        }
        for job in alone {
            if job.spec.state.is_terminal() {
                done.push(Entry::Job(job));
            } else {
                now.push(Entry::Job(job));
            }
        }
        for q in self.queues {
            now.extend((0..q.spec.entries.len()).map(|ix| Entry::Waiting(q, ix)));
        }
        now.sort_by_key(|e| (!e.awaits(), std::cmp::Reverse(e.at())));
        done.sort_by_key(|e| std::cmp::Reverse(e.finished_at()));
        let mut items: Vec<Item> = Vec::new();
        for (ix, e) in now.iter().enumerate() {
            let mut item = self.item(e);
            if ix == 0 {
                item.row.section = Some("Now".into());
            }
            items.push(item);
        }
        for (ix, e) in done.iter().enumerate() {
            let mut item = self.item(e);
            if ix == 0 {
                item.row.section = Some("Recently finished".into());
            }
            items.push(item);
        }
        items
    }

    fn item(&self, entry: &Entry) -> Item {
        let labels = self.labels;
        match entry {
            Entry::Run(r, jobs) => self.run_item(r, jobs),
            Entry::Job(job) => Item {
                target: Some(Target::job(job)),
                hover: None,
                within: None,
                key: format!("job-{}", job.id).into(),
                row: labels.row(job),
                route: Route::Job(JobRoute::new(job.id)),
                lines: task_order(&job.spec)
                    .into_iter()
                    .map(|ix| {
                        let task = &job.spec.tasks[ix];
                        let mut line = Line::new(task.display_name().to_owned())
                            .with_tone(crate::tone::task_tone(task))
                            .with_route(Route::Job(
                                JobRoute::new(job.id).with_task(Some(task.id.clone())),
                            ));
                        if let Some(d) = task_duration(task, labels.now) {
                            line = line.with_note(format_duration(d));
                        }
                        line
                    })
                    .collect(),
            },
            Entry::Waiting(q, ix) => {
                let e = &q.spec.entries[*ix];
                let name = e
                    .job
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("entry {}", e.id));
                Item {
                    target: None,
                    hover: None,
                    within: labels.within(q.project),
                    key: format!("entry-{}", e.id).into(),
                    route: Route::Queue(q.name.clone()),
                    lines: Vec::new(),
                    row: ListRow {
                        state: Some(StateTone::Queued),
                        badge: e.spec_run.as_ref().map(|r| labels.run_label(r).into()),
                        subtitle: Some(
                            format!("waiting in {} · position {}", q.name, ix + 1).into(),
                        ),
                        meta: vec![labels.time.format(e.enqueued_at, labels.now).into()],
                        ..ListRow::new(name)
                    },
                }
            }
        }
    }

    fn run_item(&self, r: &SpecRunRef, jobs: &[&Object<Job>]) -> Item {
        let labels = self.labels;
        let tone = jobs
            .iter()
            .map(|j| crate::tone::job_tone(&j.spec))
            .min_by_key(|&t| severity(t))
            .unwrap_or(StateTone::Idle);
        let running = jobs
            .iter()
            .filter(|j| crate::tone::job_tone(&j.spec) == StateTone::Active)
            .count();
        let failed = jobs
            .iter()
            .filter(|j| j.spec.state.kind() == JobStateKind::Failed)
            .count();
        let mut subtitle = match jobs.len() {
            1 => "1 job".to_string(),
            n => format!("{n} jobs"),
        };
        if running > 0 {
            subtitle.push_str(&format!(" · {running} running"));
        }
        if jobs
            .iter()
            .any(|j| j.spec.state.kind() == JobStateKind::AwaitingInput)
        {
            subtitle.push_str(" · awaiting input");
        }
        if failed > 0 {
            subtitle.push_str(&format!(" · {failed} failed"));
        }
        let started = jobs.iter().filter_map(|j| j.spec.state.started_at()).min();
        let end = if jobs.iter().any(|j| !j.spec.state.is_terminal()) {
            Some(labels.now)
        } else {
            jobs.iter().filter_map(|j| j.spec.state.finished_at()).max()
        };
        let mut meta = Vec::new();
        if let (Some(s), Some(e)) = (started, end) {
            meta.push(format_duration((e - s).max(TimeDelta::zero())).into());
        }
        let at = jobs
            .iter()
            .map(|j| j.created_at)
            .max()
            .unwrap_or(labels.now);
        meta.push(labels.time.format(at, labels.now).into());
        let route = match labels.specs.get(&r.spec) {
            Some(name) => Route::SpecRun(name.clone(), r.number),
            None => Route::Job(JobRoute::new(jobs[0].id)),
        };
        Item {
            hover: None,
            target: Some(Target::Run {
                spec: r.spec,
                name: labels.specs.get(&r.spec).cloned(),
                number: r.number,
                active: jobs.iter().any(|j| !j.spec.state.is_terminal()),
                project: labels.run_project(r),
            }),
            within: labels.within(labels.run_project(r)),
            key: format!("run-{}-{}", r.spec, r.number).into(),
            route,
            lines: jobs
                .iter()
                .map(|j| {
                    let mut line = Line::new(format!("#{} {}", j.id, j.name))
                        .with_tone(crate::tone::job_tone(&j.spec))
                        .with_route(Route::Job(JobRoute::new(j.id)));
                    if let Some(d) = job_duration(&j.spec, labels.now) {
                        line = line.with_note(format_duration(d));
                    }
                    line
                })
                .collect(),
            row: ListRow {
                state: Some(tone),
                subtitle: Some(subtitle.into()),
                // The run's progress is its root jobs' subtrees together (D178).
                progress: jobs.iter().any(|j| j.spec.subtree.is_some()).then(|| {
                    crate::views::common::progress_bar(
                        &jobs.iter().filter_map(|j| j.spec.subtree).sum(),
                        labels.pulse,
                    )
                }),
                // Metadata, then the arguments as one hashed pill (D177).
                tags: labels
                    .project_pill(labels.run_project(r))
                    .into_iter()
                    .chain(
                        self.runs
                            .get(&(r.spec, r.number))
                            .map(|run| {
                                let repo = labels.repo(&run.metadata, Some(r), None);
                                let mut pills =
                                    row_pills(&run.metadata, repo.as_deref(), &labels.theme);
                                pills.extend(args_pill(&run.args));
                                pills
                            })
                            .unwrap_or_default(),
                    )
                    .collect(),
                meta,
                ..ListRow::new(labels.run_label(r))
            },
        }
    }
}

/// The home page.
pub struct HomePage {
    active: Entity<Store<Job>>,
    gates: Entity<Store<Job>>,
    finished: Entity<Store<Job>>,
    queues: Entity<Store<Queue>>,
    specs: Entity<Store<JobSpec>>,
    runners: Entity<Store<Runner>>,
    /// Runs fetched, for their arguments and metadata, and those being fetched.
    runs: HashMap<RunKey, SpecRun>,
    fetching: HashSet<RunKey>,
    /// The sum of each run's job versions when it was last fetched.
    run_versions: HashMap<RunKey, i64>,
    list: Entity<List<Items>>,
    _subscriptions: Vec<Subscription>,
    _tick: Task<()>,
}

impl HomePage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let active = Stores::open(
            Scope::All(JobFilter {
                root: Some(true),
                state: Some(ACTIVE.to_vec()),
                project: crate::project::here(cx).id(),
                ..JobFilter::default()
            }),
            cx,
        );
        let gates = Stores::open(
            Scope::All(JobFilter {
                root: Some(false),
                state: Some(vec![JobStateKind::AwaitingInput]),
                project: crate::project::here(cx).id(),
                ..JobFilter::default()
            }),
            cx,
        );
        let finished = Stores::open(
            Scope::Paged(JobFilter {
                root: Some(true),
                state: Some(JobStateKind::TERMINAL.to_vec()),
                project: crate::project::here(cx).id(),
                ..JobFilter::default()
            }),
            cx,
        );
        let project = crate::project::here(cx).id();
        let queues = Stores::open(
            Scope::All(QueueFilter {
                project,
                ..QueueFilter::default()
            }),
            cx,
        );
        let specs = Stores::open(
            Scope::All(JobSpecFilter {
                project,
                ..JobSpecFilter::default()
            }),
            cx,
        );
        let runners = Stores::open(Scope::All(RunnerFilter::default()), cx);
        let list = cx.new(|cx| {
            List::new(
                Items::new("No active or recent jobs. Run a spec or create a job to get started."),
                cx,
            )
        });
        let subscriptions = vec![
            cx.observe(&active, |this, _, cx| this.sync(cx)),
            cx.observe(&gates, |this, _, cx| this.sync(cx)),
            cx.observe(&finished, |this, _, cx| this.sync(cx)),
            cx.observe(&queues, |this, _, cx| this.sync(cx)),
            cx.observe(&specs, |this, _, cx| this.sync(cx)),
            cx.observe(&runners, |this, _, cx| this.sync(cx)),
        ];
        // Durations of running work grow, so redraw once a second while anything runs.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if !this.active.read(cx).items.is_empty() {
                        this.sync(cx);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        });
        let mut page = Self {
            active,
            gates,
            finished,
            queues,
            specs,
            runners,
            runs: HashMap::new(),
            fetching: HashSet::new(),
            run_versions: HashMap::new(),
            list,
            _subscriptions: subscriptions,
            _tick: tick,
        };
        page.sync(cx);
        page
    }

    /// The list of rows, for tests.
    pub fn list(&self) -> &Entity<List<Items>> {
        &self.list
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let active: Vec<Object<Job>> = self.active.read(cx).items.iter().cloned().collect();
        let finished: Vec<Object<Job>> = self.finished.read(cx).items.iter().cloned().collect();
        let gates: Vec<Object<Job>> = self.gates.read(cx).items.iter().cloned().collect();
        let queues: Vec<Object<Queue>> = self.queues.read(cx).items.iter().cloned().collect();
        let labels = JobLabels::new(self.runners.read(cx), self.specs.read(cx), cx);
        let items = HomeData {
            active: &active,
            finished: &finished,
            gates: &gates,
            queues: &queues,
            runs: &self.runs,
            labels: &labels,
        }
        .items();
        // A run is fetched once, and again whenever one of its jobs changes: a job that merges
        // into its run's metadata changes too, so the run's pills follow (plan 16 §8).
        let mut versions: HashMap<RunKey, i64> = HashMap::new();
        for j in active.iter().chain(&finished) {
            if let Some(r) = j.spec.spec_run {
                *versions.entry((r.spec, r.number)).or_default() += j.version;
            }
        }
        for (key, version) in versions {
            if self.run_versions.insert(key, version) != Some(version) {
                self.fetch_run(key, cx);
            }
        }
        let finished = self.finished.read(cx);
        let more = finished.has_more().then(|| {
            let store = self.finished.downgrade();
            More {
                busy: finished.busy,
                load: Rc::new(move |cx| {
                    if let Some(store) = store.upgrade() {
                        store.update(cx, |s, cx| s.load_more(cx));
                    }
                }),
            }
        });
        self.list.update(cx, |list, cx| {
            let d = list.delegate_mut();
            d.set_items(items);
            d.set_more(more);
            cx.notify();
        });
        cx.notify();
    }

    /// Fetches a run's arguments once.
    fn fetch_run(&mut self, key: RunKey, cx: &mut Context<Self>) {
        if !self.fetching.insert(key) {
            return;
        }
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = client.job_specs().spec_run(key.0, key.1).await;
            this.update(cx, |this, cx| match result {
                Ok(run) => {
                    this.fetching.remove(&key);
                    this.runs.insert(key, run);
                    this.sync(cx);
                }
                Err(e) => {
                    Session::expire(&e, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Handles a page key: `j`/`k` move the selection and `enter` opens it.
    pub fn key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        match key {
            "j" | "k" => {
                let by = if key == "j" { 1 } else { -1 };
                self.list.update(cx, |list, cx| list.select_next(by, cx));
                true
            }
            "enter" => {
                let list = self.list.read(cx);
                let Some(ix) = list.selected() else {
                    return false;
                };
                let item = list.delegate().items().get(ix).cloned();
                if let Some(item) = item {
                    item.open(cx);
                }
                true
            }
            _ => false,
        }
    }
}

impl Render for HomePage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let loading = self.active.read(cx).status == crate::store::Status::Loading;
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(crate::views::common::page_header("Home", cx))
            .child(div().flex_1().min_h_0().child(if loading {
                message("Loading", cx).into_any_element()
            } else {
                self.list.clone().into_any_element()
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::common::TimeStyle;
    use metor_ci_types::{JobId, JobState};

    fn job(id: i64, run: Option<u64>, state: JobState) -> Object<Job> {
        let at = DateTime::from_timestamp(1_800_000_000 + id, 0).unwrap();
        Object {
            project: None,
            id: JobId(id),
            name: format!("j{id}"),
            version: 1,
            created_at: at,
            updated_at: at,
            derived: Default::default(),
            spec: Job {
                gate: None,
                state,
                spec_run: run.map(|number| SpecRunRef {
                    spec: JobSpecId(1),
                    revision: 2,
                    number,
                }),
                ..serde_json::from_value(
                    serde_json::json!({"tasks": [], "state": {"state": "pending"}}),
                )
                .expect("a job")
            },
        }
    }

    #[test]
    fn runs_are_one_row_and_loose_jobs_their_own() {
        let labels = JobLabels {
            runners: HashMap::new(),
            specs: [(JobSpecId(1), "release".to_string())].into(),
            spec_repos: HashMap::new(),
            spec_projects: HashMap::new(),
            projects: HashMap::new(),
            project_repos: HashMap::new(),
            show_projects: false,
            pulse: false,
            show_runner: true,
            now: DateTime::from_timestamp(1_800_000_100, 0).unwrap(),
            time: TimeStyle {
                relative: true,
                offset: None,
            },
            theme: std::sync::Arc::new(metor_gpui::DARK.clone()),
        };
        let pending =
            || serde_json::from_value::<JobState>(serde_json::json!({"state": "pending"})).unwrap();
        let active = [
            job(1, Some(3), pending()),
            job(2, Some(3), pending()),
            job(3, None, pending()),
        ];
        let data = HomeData {
            active: &active,
            finished: &[],
            gates: &[],
            queues: &[],
            runs: &HashMap::new(),
            labels: &labels,
        };
        let items = data.items();
        let titles: Vec<&str> = items.iter().map(|i| i.row.title.as_ref()).collect();
        assert_eq!(titles, ["j3", "release #3"]);
        assert_eq!(items[0].row.section.as_deref(), Some("Now"));
        assert_eq!(items[1].lines.len(), 2);
        assert_eq!(items[1].route, Route::SpecRun("release".into(), 3));
    }
}
