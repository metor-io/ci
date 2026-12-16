//! What the page's jobs produced (plan 20 §9, D190): one live store of the artifacts of every
//! job the page holds, what each subject shows of it, the pills that sum it up, and the
//! Artifacts tab.
//!
//! A run shows every job's outputs, labelled by job. A job shows its own, or with the toggle
//! also those of its child jobs, all the way down.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gpui::{App, Context, Div, Entity, IntoElement, SharedString, div, prelude::*, px};
use metor_ci_types::api::{ArtifactFilter, JobFilter};
use metor_ci_types::artifact::{AnnotationStyle, ArtifactKind, BlobState, TestCounts};
use metor_ci_types::test_report::TestCase;
use metor_ci_types::{
    Artifact, ArtifactId, ArtifactKindName, Job, JobId, Object, TaskKey, Trigger,
};
use metor_gpui::{CONTROL_RADIUS, Markdown, Pill, SelectableText, StateTone, Theme, theme};

use crate::platform;
use crate::route::{JobRoute, Route};
use crate::session::{Session, session};
use crate::store::{Scope, Status, Stores};
use crate::views::common::{
    CARD_RADIUS, SMALL, TimeStyle, button, error_message, link, message, muted, tone_pill,
};
use crate::views::job::JobPage;
use crate::views::job::family::Members;
use crate::views::job::header::job_label;
use crate::views::specs::run_dialog::{RunDialog, RunEvent};

/// How many cards show before the rest collapse behind a button.
const COLLAPSED_CARDS: usize = 3;

/// A test report's cases as the Tests tab has them.
#[derive(Clone, Debug)]
pub enum Cases {
    Loading,
    Loaded(Rc<Vec<TestCase>>),
    /// Fetching or parsing them failed, such as a store without the CORS rule (§2).
    Failed(SharedString),
}

/// `2 failed · 120 passed · 3 skipped`: failures first, leaving out the zero counts other
/// than passed (D232).
pub fn counts_label(c: &TestCounts) -> String {
    [
        (c.failed, "failed"),
        (c.errored, "errored"),
        (c.passed, "passed"),
        (c.skipped, "skipped"),
    ]
    .into_iter()
    .filter(|(n, what)| *n > 0 || *what == "passed")
    .map(|(n, what)| format!("{n} {what}"))
    .collect::<Vec<_>>()
    .join(" · ")
}

/// The tone of a set of test results: failure when any failed or errored.
pub fn counts_tone(c: &TestCounts) -> StateTone {
    if c.failed + c.errored > 0 {
        StateTone::Failure
    } else {
        StateTone::Success
    }
}

/// The test counts of `artifacts`' reports, summed, or `None` without any.
pub fn total_counts<'a>(
    artifacts: impl IntoIterator<Item = &'a Object<Artifact>>,
) -> Option<TestCounts> {
    let mut total: Option<TestCounts> = None;
    for a in artifacts {
        if let ArtifactKind::TestReport { counts, .. } = &a.spec.kind {
            let t = total.get_or_insert_default();
            t.passed += counts.passed;
            t.failed += counts.failed;
            t.errored += counts.errored;
            t.skipped += counts.skipped;
            if let Some(ms) = counts.duration_ms {
                *t.duration_ms.get_or_insert(0) += ms;
            }
        }
    }
    total
}

/// `1.5 MiB`.
pub fn size_label(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

/// A state pill of test totals in their worst tone, like the job's own state pill (D232).
pub fn counts_pill(c: &TestCounts) -> Pill {
    Pill::state(counts_tone(c), format!("tests: {}", counts_label(c)))
}

impl JobPage {
    /// The store's filter for what the page holds: the run's jobs, or the family's, or the
    /// subject alone until the family loads.
    fn outputs_filter(&self, cx: &App) -> Option<ArtifactFilter> {
        let family = self.family.read(cx);
        if let Some(Members::Run(run)) = family.members() {
            return Some(ArtifactFilter {
                spec: Some(run.spec),
                spec_run: Some(run.number),
                ..ArtifactFilter::default()
            });
        }
        let jobs: Vec<JobId> = match family.family() {
            Some(f) => f.jobs.keys().copied().collect(),
            None => vec![self.id()?],
        };
        Some(ArtifactFilter {
            job: Some(jobs),
            ..ArtifactFilter::default()
        })
    }

    /// Opens the store for what the page holds now, when that changed.
    pub(super) fn sync_outputs(&mut self, cx: &mut Context<Self>) {
        let Some(filter) = self.outputs_filter(cx) else {
            return;
        };
        if self
            .outputs
            .as_ref()
            .is_some_and(|s| matches!(s.read(cx).scope(), Scope::All(f) if *f == filter))
        {
            return;
        }
        let store = Stores::open(Scope::All(filter), cx);
        self.outputs_sub = Some(cx.observe(&store, |this, _, cx| {
            this.sync_cards(cx);
            this.sync_action_jobs(cx);
            this.sync_run_list(cx);
            cx.notify();
        }));
        self.outputs = Some(store);
        self.sync_cards(cx);
        self.sync_action_jobs(cx);
    }

    /// Keeps a live list of the jobs each held action made, for the Artifacts tab.
    fn sync_action_jobs(&mut self, cx: &mut Context<Self>) {
        let Some(store) = &self.outputs else {
            return;
        };
        let actions: Vec<ArtifactId> = store
            .read(cx)
            .items
            .iter()
            .filter(|a| a.spec.kind_name() == ArtifactKindName::Action)
            .map(|a| a.id)
            .collect();
        self.action_jobs.retain(|id, _| actions.contains(id));
        for id in actions {
            if self.action_jobs.contains_key(&id) {
                continue;
            }
            let jobs = Stores::open(
                Scope::Paged(JobFilter {
                    action: Some(id),
                    ..JobFilter::default()
                }),
                cx,
            );
            cx.observe(&jobs, |_, _, cx| cx.notify()).detach();
            self.action_jobs.insert(id, jobs);
        }
    }

    /// Follows the action that made the subject, when one did, for the header.
    pub(super) fn follow_made_by(&mut self, job: &Object<Job>, cx: &mut Context<Self>) {
        let Some(Trigger::Action { artifact_id }) = job.spec.trigger else {
            self.made_by = None;
            return;
        };
        if self
            .made_by
            .as_ref()
            .is_some_and(|s| matches!(s.read(cx).scope(), Scope::One(id) if *id == artifact_id))
        {
            return;
        }
        let store = Stores::open(Scope::One(artifact_id), cx);
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        self.made_by = Some(store);
    }

    /// The action that made the subject, once loaded.
    pub(super) fn made_by<'a>(&self, cx: &'a App) -> Option<&'a Object<Artifact>> {
        self.made_by.as_ref()?.read(cx).object()
    }

    /// The actions of `job`, in label order.
    pub fn actions_of(&self, job: JobId, cx: &App) -> Vec<Object<Artifact>> {
        let mut actions: Vec<Object<Artifact>> = self
            .outputs_of(Some(job), cx)
            .into_iter()
            .filter(|a| a.spec.kind_name() == ArtifactKindName::Action)
            .collect();
        actions.sort_by(|a, b| a.spec.name().cmp(b.spec.name()));
        actions
    }

    /// Opens the Run dialog of `action` (D188).
    pub fn open_action(&mut self, action: &Object<Artifact>, cx: &mut Context<Self>) {
        let ArtifactKind::Action { label, inputs, .. } = &action.spec.kind else {
            return;
        };
        let (id, label, inputs) = (action.id, label.clone(), inputs.clone());
        let dialog = cx.new(|cx| RunDialog::for_action(id, label, &inputs, cx));
        self.run_dialog_sub = Some(cx.subscribe(&dialog, |this, _, _: &RunEvent, cx| {
            this.run_dialog = None;
            this.run_dialog_sub = None;
            cx.notify();
        }));
        self.run_dialog = Some(dialog);
        cx.notify();
    }

    /// The open Run dialog of an action, for tests.
    pub fn run_dialog(&self) -> Option<&Entity<RunDialog>> {
        self.run_dialog.as_ref()
    }

    /// The header's buttons for the subject's own actions, beside Re-run.
    pub(super) fn action_buttons(
        &self,
        job: JobId,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        self.actions_of(job, cx)
            .into_iter()
            .map(|a| {
                let label = a.spec.name().to_string();
                button(("action", a.id.0 as usize), label, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_action(&a, cx)))
                    .into_any_element()
            })
            .collect()
    }

    /// Refreshes the annotation cards from the store, parsing only new versions.
    fn sync_cards(&mut self, cx: &App) {
        let Some(store) = &self.outputs else {
            return;
        };
        let mut old: std::collections::HashMap<ArtifactId, (Object<Artifact>, Markdown)> = self
            .cards
            .drain(..)
            .map(|(a, md)| (a.id, (a, md)))
            .collect();
        let mut cards: Vec<(Object<Artifact>, Markdown)> = store
            .read(cx)
            .items
            .iter()
            .filter_map(|a| {
                let ArtifactKind::Annotation { body, .. } = &a.spec.kind else {
                    return None;
                };
                let md = match old.remove(&a.id) {
                    Some((held, md)) if held.version == a.version => md,
                    _ => Markdown::parse(body),
                };
                Some((a.clone(), md))
            })
            .collect();
        cards.sort_by_key(|(a, _)| (a.created_at, a.id));
        self.cards = cards;
    }

    /// The cards the subject shows, oldest first: every held job's for the run; a job's own,
    /// and for a root job its family's too.
    pub fn shown_cards(&self, cx: &App) -> Vec<&(Object<Artifact>, Markdown)> {
        let jobs: Option<BTreeSet<JobId>> = self.id().map(|id| {
            let root = self
                .family
                .read(cx)
                .job(id)
                .or_else(|| self.job(cx))
                .is_some_and(|j| j.spec.parent.is_none());
            if root {
                self.subtree(id, cx)
            } else {
                BTreeSet::from([id])
            }
        });
        self.cards
            .iter()
            .filter(|(a, _)| jobs.as_ref().is_none_or(|j| j.contains(&a.spec.job)))
            .collect()
    }

    /// The cards under the header (D187): every held job's for the run; a job's own, and for a
    /// root job its family's too. Cards of other jobs are labelled with theirs. More than
    /// [`COLLAPSED_CARDS`] collapse behind a button.
    pub(super) fn render_cards(&self, cx: &mut Context<Self>) -> Option<Div> {
        let subject = self.id();
        let shown = self.shown_cards(cx);
        if shown.is_empty() {
            return None;
        }
        let theme = theme(cx);
        let total = shown.len();
        let collapse = total > COLLAPSED_CARDS + 1 && !self.cards_expanded;
        let mut column = div().flex().flex_col().gap(px(6.0));
        for (a, md) in shown
            .into_iter()
            .take(if collapse { COLLAPSED_CARDS } else { total })
        {
            let ArtifactKind::Annotation { context, style, .. } = &a.spec.kind else {
                continue;
            };
            let accent = match style {
                AnnotationStyle::Info => theme.state_color(StateTone::Active),
                AnnotationStyle::Success => theme.state_color(StateTone::Success),
                AnnotationStyle::Warning => theme.line_colors[6],
                AnnotationStyle::Error => theme.state_color(StateTone::Failure),
            };
            let job = (subject != Some(a.spec.job)).then(|| {
                self.family
                    .read(cx)
                    .job(a.spec.job)
                    .map_or_else(|| format!("#{}", a.spec.job), job_label)
            });
            let label = match job {
                Some(job) => format!("{job} · {context}"),
                None => context.clone(),
            };
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(CARD_RADIUS))
                    .border_1()
                    .border_color(Theme::dim(accent, 0.5))
                    .bg(Theme::dim(accent, 0.08))
                    .text_color(theme.text_primary)
                    .child(
                        div()
                            .text_size(px(SMALL))
                            .text_color(theme.text_tertiary)
                            .child(label),
                    )
                    .child(md.render(format!("card-{}", a.id), cx)),
            );
        }
        if total > COLLAPSED_CARDS + 1 {
            let expanded = self.cards_expanded;
            let label = if expanded {
                "Show fewer".to_string()
            } else {
                format!("Show {} more", total - COLLAPSED_CARDS)
            };
            column = column.child(div().flex().flex_row().child(
                button("cards-more", label, cx).on_click(cx.listener(move |this, _, _, cx| {
                    this.cards_expanded = !expanded;
                    cx.notify();
                })),
            ));
        }
        Some(column)
    }

    /// `id` and its descendants among the held jobs.
    pub(super) fn subtree(&self, id: JobId, cx: &App) -> BTreeSet<JobId> {
        let mut jobs = BTreeSet::from([id]);
        if let Some(family) = self.family.read(cx).family() {
            let mut stack = vec![id];
            while let Some(at) = stack.pop() {
                for child in family.children(at) {
                    if jobs.insert(child.id) {
                        stack.push(child.id);
                    }
                }
            }
        }
        jobs
    }

    /// The jobs whose outputs the subject shows: every held job for the run, else the job, and
    /// with the toggle its descendants.
    fn output_jobs(&self, cx: &App) -> Option<BTreeSet<JobId>> {
        let id = self.id()?;
        Some(if self.with_children {
            self.subtree(id, cx)
        } else {
            BTreeSet::from([id])
        })
    }

    /// The files and test reports the subject shows, by job, task and path.
    pub fn shown_outputs(&self, cx: &App) -> Vec<Object<Artifact>> {
        let Some(store) = &self.outputs else {
            return Vec::new();
        };
        let jobs = self.output_jobs(cx);
        let mut shown: Vec<Object<Artifact>> = store
            .read(cx)
            .items
            .iter()
            .filter(|a| a.spec.blob().is_some())
            .filter(|a| jobs.as_ref().is_none_or(|j| j.contains(&a.spec.job)))
            .cloned()
            .collect();
        shown.sort_by(|a, b| {
            (a.spec.job, &a.spec.task, a.spec.name()).cmp(&(
                b.spec.job,
                &b.spec.task,
                b.spec.name(),
            ))
        });
        shown
    }

    /// Whether the subject's outputs come from more than one job, so each is labelled.
    pub(super) fn outputs_span_jobs(&self) -> bool {
        self.shows_run() || self.with_children
    }

    /// The artifacts of `job`, or of every held job with `None`.
    pub(super) fn outputs_of(&self, job: Option<JobId>, cx: &App) -> Vec<Object<Artifact>> {
        let Some(store) = &self.outputs else {
            return Vec::new();
        };
        store
            .read(cx)
            .items
            .iter()
            .filter(|a| job.is_none_or(|j| a.spec.job == j))
            .cloned()
            .collect()
    }

    /// The test totals of `jobs`' reports, for a header or row pill.
    pub(super) fn tests_pill(&self, jobs: &BTreeSet<JobId>, cx: &App) -> Option<Div> {
        let store = self.outputs.as_ref()?.read(cx);
        let counts = total_counts(store.items.iter().filter(|a| jobs.contains(&a.spec.job)))?;
        // A count pill, so it doesn't read as a second state beside the job's (D219).
        Some(
            div()
                .flex_none()
                .child(counts_pill(&counts).render("tests-pill", &theme(cx))),
        )
    }

    /// The pills of one task's row: how many files it uploaded, and its test totals.
    pub fn task_output_pills(&self, job: JobId, task: &TaskKey, cx: &App) -> Vec<Pill> {
        let Some(store) = &self.outputs else {
            return Vec::new();
        };
        let store = store.read(cx);
        let mine: Vec<&Object<Artifact>> = store
            .items
            .iter()
            .filter(|a| a.spec.job == job && a.spec.task.as_ref() == Some(task))
            .collect();
        let files = mine
            .iter()
            .filter(|a| a.spec.kind_name() == ArtifactKindName::File)
            .count();
        let mut pills = Vec::new();
        if files > 0 {
            pills.push(Pill::new(match files {
                1 => "1 file".to_string(),
                n => format!("{n} files"),
            }));
        }
        if let Some(counts) = total_counts(mine.iter().copied()) {
            pills.push(counts_pill(&counts));
        }
        pills
    }

    /// Asks for a download link and opens it, so the browser downloads straight from the
    /// store (D191). The link is fetched on the click, never ahead of it.
    pub fn download(&mut self, id: ArtifactId, cx: &mut Context<Self>) {
        let Some(client) = session(cx).client().cloned() else {
            return;
        };
        cx.spawn(
            async move |this, cx| match client.artifacts().link(id).await {
                Ok(link) => platform::open(&link.url),
                Err(e) => {
                    this.update(cx, |_, cx| {
                        if !Session::expire(&e, cx) {
                            metor_gpui::Toasts::push(
                                metor_gpui::StateTone::Failure,
                                format!("Couldn't download #{id}: {e}"),
                                cx,
                            );
                        }
                    })
                    .ok();
                }
            },
        )
        .detach();
    }

    /// The toggle between a job's own outputs and its child jobs' too, for a job subject.
    pub(super) fn children_toggle(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let id = self.id()?;
        let has_children = self
            .family
            .read(cx)
            .family()
            .is_some_and(|f| f.children(id).next().is_some());
        if !has_children {
            return None;
        }
        let with = self.with_children;
        Some(
            button(
                "outputs-children",
                if with {
                    "Only this job"
                } else {
                    "Include child jobs"
                },
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.with_children = !with;
                this.case_rows_key = None;
                cx.notify();
            })),
        )
    }

    /// The note for a tab whose store hasn't loaded or failed, if it hasn't loaded.
    pub(super) fn outputs_status(&self, cx: &App) -> Option<Div> {
        match &self.outputs.as_ref()?.read(cx).status {
            Status::Loading => Some(message("Loading…", cx)),
            Status::Failed(e) => Some(error_message(format!("Couldn't list artifacts: {e}"), cx)),
            Status::Live | Status::Reconnecting => None,
        }
    }

    /// One action: its label, description and job, a Run button, and the jobs its runs made.
    fn action_row(
        &self,
        a: Object<Artifact>,
        now: chrono::DateTime<chrono::Utc>,
        time: &TimeStyle,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = theme(cx);
        let ArtifactKind::Action { description, .. } = &a.spec.kind else {
            return div();
        };
        let description = description.clone();
        let id = a.id;
        let made: Vec<Object<Job>> = self
            .action_jobs
            .get(&id)
            .map(|s| s.read(cx).items.iter().take(5).cloned().collect())
            .unwrap_or_default();
        let source = self.outputs_span_jobs().then(|| {
            self.family
                .read(cx)
                .job(a.spec.job)
                .map_or_else(|| format!("#{}", a.spec.job), job_label)
        });
        let label = a.spec.name().to_string();
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .p(px(10.0))
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(theme.border_primary)
            .bg(theme.bg_primary)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(div().text_color(theme.text_primary).child(label))
                    .children(source.map(|s| div().text_color(muted(cx)).child(s)))
                    .child(div().flex_1())
                    .child(
                        button(("action-run", id.0 as usize), "Run", cx)
                            .on_click(cx.listener(move |this, _, _, cx| this.open_action(&a, cx))),
                    ),
            )
            .when(!description.is_empty(), |c| {
                c.child(div().text_color(muted(cx)).child(description))
            })
            .children(made.into_iter().enumerate().map(|(ix, j)| {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(crate::views::common::pill(j.spec.state.kind(), cx))
                    .child(link(
                        ("action-job", id.0 as usize * 8 + ix),
                        job_label(&j),
                        Route::Job(JobRoute::new(j.id)),
                        cx,
                    ))
                    .child(
                        div()
                            .text_color(muted(cx))
                            .child(time.format(j.created_at, now)),
                    )
            }))
    }

    /// A group's heading: the job, when outputs span jobs, and the task.
    fn group_heading(&self, job: JobId, task: Option<&TaskKey>, ix: usize, cx: &App) -> Div {
        let task_name = task.map_or_else(|| "job".to_string(), |t| t.as_str().to_string());
        let mut heading = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .pt(px(10.0))
            .pb(px(2.0))
            .text_size(px(SMALL))
            .text_color(theme(cx).text_tertiary);
        if self.outputs_span_jobs() {
            let label = self
                .family
                .read(cx)
                .job(job)
                .map_or_else(|| format!("#{job}"), job_label);
            heading = heading
                .child(link(
                    ("outputs-job", ix),
                    label,
                    Route::Job(JobRoute::new(job).with_tab(crate::route::JobTab::Artifacts)),
                    cx,
                ))
                .child("›");
        }
        heading.child(task_name)
    }

    /// The Artifacts tab: files and test reports grouped by job and task, each with its size,
    /// age and a download button.
    pub(super) fn render_artifacts(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let mut list = div()
            .id("artifacts")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(px(16.0))
            .gap(px(4.0));
        if let Some(toggle) = self.children_toggle(cx) {
            list = list.child(div().flex().flex_row().child(toggle));
        }
        if let Some(note) = self.outputs_status(cx) {
            return list.child(note);
        }
        let actions: Vec<Object<Artifact>> = match self.output_jobs(cx) {
            Some(jobs) => jobs.iter().flat_map(|j| self.actions_of(*j, cx)).collect(),
            None => self
                .outputs_of(None, cx)
                .into_iter()
                .filter(|a| a.spec.kind_name() == ArtifactKindName::Action)
                .collect(),
        };
        if !actions.is_empty() {
            list = list.child(
                div()
                    .pt(px(4.0))
                    .text_size(px(SMALL))
                    .text_color(theme.text_tertiary)
                    .child("Actions"),
            );
            for a in actions {
                list = list.child(self.action_row(a, now, &time, cx));
            }
        }
        let shown = self.shown_outputs(cx);
        if shown.is_empty() {
            return list.child(message(
                "No artifacts. Tasks upload files that match their `artifacts` and `junit` \
                 globs, and `metor-ci artifact upload` uploads more.",
                cx,
            ));
        }
        let mut groups: BTreeMap<(JobId, Option<TaskKey>), Vec<Object<Artifact>>> = BTreeMap::new();
        for a in shown {
            groups
                .entry((a.spec.job, a.spec.task.clone()))
                .or_default()
                .push(a);
        }
        for (gx, ((job, task), artifacts)) in groups.into_iter().enumerate() {
            list = list.child(self.group_heading(job, task.as_ref(), gx, cx));
            for a in artifacts {
                let id = a.id;
                let Some(blob) = a.spec.blob().cloned() else {
                    continue;
                };
                let expired = matches!(blob, BlobState::Expired { .. });
                let detail = match &a.spec.kind {
                    ArtifactKind::TestReport { counts, .. } => {
                        Some(counts_pill(counts).render(("artifact-counts", id.0 as usize), &theme))
                    }
                    _ => None,
                };
                let action = match &blob {
                    BlobState::Ready { .. } => {
                        button(("artifact-download", id.0 as usize), "Download", cx)
                            .on_click(cx.listener(move |this, _, _, cx| this.download(id, cx)))
                            .into_any_element()
                    }
                    BlobState::Uploading { .. } => {
                        tone_pill(StateTone::Active, "uploading", cx).into_any_element()
                    }
                    BlobState::Expired { .. } => div()
                        .text_color(theme.text_tertiary)
                        .child("expired")
                        .into_any_element(),
                };
                let row = div()
                    .id(("artifact", id.0 as usize))
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .h(px(34.0))
                    .px(px(10.0))
                    .rounded(px(CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border_primary)
                    .bg(theme.bg_primary)
                    .when(expired, |row| row.opacity(0.55))
                    .child(div().min_w_0().text_color(theme.text_primary).child(
                        SelectableText::new(
                            ("artifact-path", id.0 as usize),
                            a.spec.name().to_string(),
                        ),
                    ))
                    .children(detail)
                    .child(div().flex_1())
                    .child(div().text_color(muted(cx)).child(size_label(blob.size())))
                    .child(
                        div()
                            .w(px(72.0))
                            .flex()
                            .justify_end()
                            .text_color(muted(cx))
                            .child(time.format(a.created_at, now)),
                    )
                    .child(div().w(px(84.0)).flex().justify_end().child(action));
                list = list.child(row);
            }
        }
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_leave_out_zeros() {
        let c = TestCounts {
            passed: 120,
            failed: 2,
            errored: 0,
            skipped: 3,
            duration_ms: None,
        };
        assert_eq!(counts_label(&c), "2 failed · 120 passed · 3 skipped");
        assert_eq!(counts_tone(&c), StateTone::Failure);
        assert_eq!(size_label(1536), "1.5 KiB");
    }
}
