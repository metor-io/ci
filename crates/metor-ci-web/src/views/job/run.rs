//! The page while its run is the subject (D192): the run's header and its Jobs tab.

use gpui::{App, Context, Div, IntoElement, div, prelude::*, px};
use metor_ci_types::spec::{RunTrigger, SpecRun};
use metor_ci_types::{Job, JobId, Object, TaskCounts};
use metor_gpui::{ListRow, SelectableText, StateTone, theme};

use crate::route::{JobRoute, Route};
use crate::session::session;
use crate::tone::Tone;
use crate::views::common::{
    TimeStyle, arg_pairs, button, link, muted, primary_button, progress, tone_pill,
};
use crate::views::items::{Item, Line};
use crate::views::job::JobPage;
use crate::views::job::graph::task_order;
use crate::views::job::header::{field_row, labelled, stamp};
use crate::views::jobs::rows::JobLabels;
use crate::views::metadata::{Level, card};

impl JobPage {
    /// The run's top-level jobs, those whose parent isn't in the run, by id.
    pub(super) fn top_level<'a>(&self, cx: &'a App) -> Vec<&'a Object<Job>> {
        let Some(family) = self.family.read(cx).family() else {
            return Vec::new();
        };
        family
            .jobs
            .values()
            .filter(|j| family.in_run(&j.spec))
            .filter(|j| j.spec.parent.is_none_or(|p| !family.jobs.contains_key(&p)))
            .collect()
    }

    /// The worst state among the run's top-level jobs, as Home shows the run.
    pub(super) fn run_state(&self, cx: &App) -> Option<(StateTone, &'static str)> {
        self.top_level(cx)
            .iter()
            .map(|j| j.spec.state.kind())
            .min_by_key(|&k| crate::views::home::severity(k.tone()))
            .map(|k| (k.tone(), k.label()))
    }

    /// The task counts of every job of the run.
    pub(super) fn run_counts(&self, cx: &App) -> Option<TaskCounts> {
        let family = self.family.read(cx).family()?;
        let own = family.jobs.values().filter(|j| family.in_run(&j.spec));
        Some(own.map(|j| j.spec.task_counts()).sum())
    }

    /// Whether any job of the run is unfinished, so Cancel has something to do.
    pub(super) fn run_active(&self, cx: &App) -> bool {
        self.family.read(cx).family().is_some_and(|f| {
            let mut own = f.jobs.values().filter(|j| f.in_run(&j.spec));
            own.any(|j| !j.spec.state.is_terminal())
        })
    }

    /// Refreshes the Jobs tab: the run's top-level jobs, each expanding to its tasks, and an open
    /// gate to its planned stages (D301).
    pub(super) fn sync_run_list(&mut self, cx: &mut Context<Self>) {
        let labels = JobLabels::new(self.runners.read(cx), self.specs.read(cx), cx);
        let items: Vec<Item> = self
            .top_level(cx)
            .into_iter()
            .map(|job| Item {
                target: Some(crate::views::menus::Target::job(job)),
                hover: None,
                within: None,
                key: format!("job-{}", job.id).into(),
                route: Route::Job(JobRoute::new(job.id)),
                lines: task_order(&job.spec)
                    .into_iter()
                    .map(|ix| {
                        let task = &job.spec.tasks[ix];
                        Line::new(task.display_name().to_owned())
                            .with_tone(crate::tone::task_tone(task))
                            .with_route(Route::Job(
                                JobRoute::new(job.id).with_task(Some(task.id.clone())),
                            ))
                    })
                    .chain(self.family.read(cx).gate_lines(job.id, &self.family, cx))
                    .collect(),
                row: {
                    let mut row = ListRow {
                        badge: None,
                        ..labels.row(job)
                    };
                    // The test totals of the job and its children (D190).
                    let outputs = self.outputs_of(None, cx);
                    let subtree = self.subtree(job.id, cx);
                    if let Some(counts) = crate::views::job::outputs::total_counts(
                        outputs.iter().filter(|a| subtree.contains(&a.spec.job)),
                    ) {
                        row.tags
                            .push(crate::views::job::outputs::counts_pill(&counts));
                    }
                    row
                },
            })
            .collect();
        let family = self.family.read(cx);
        let open: Vec<JobId> = self
            .top_level(cx)
            .iter()
            .map(|j| j.id)
            .filter(|id| family.gate(*id).is_some())
            .collect();
        let new: Vec<JobId> = open
            .into_iter()
            .filter(|id| self.expanded_gates.insert(*id))
            .collect();
        self.run_list.update(cx, |list, cx| {
            list.delegate_mut().set_items(items);
            for id in new {
                list.delegate_mut().expand(format!("job-{id}").into());
            }
            cx.notify();
        });
    }

    /// The run's header, laid out as a job's (D176): the spec and run number with the state
    /// and actions, a row of compact fields, the arguments, and the metadata card.
    pub(super) fn render_run_header(&self, run: &SpecRun, cx: &mut Context<Self>) -> Div {
        let theme = theme(cx);
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let spec = self
            .spec_name(run.spec, cx)
            .map_or_else(|| run.spec.to_string(), str::to_owned);
        let trigger = match &run.trigger {
            RunTrigger::Manual => "manual".to_string(),
            RunTrigger::Webhook { delivery_id, .. } => format!("webhook delivery {delivery_id}"),
            RunTrigger::Job { job_id } => format!("job #{job_id}"),
        };
        let mut fields = vec![
            labelled("revision", div().child(run.revision.to_string()), cx),
            labelled("trigger", div().child(trigger), cx),
        ];
        if let Some(by) = &run.created_by {
            fields.push(labelled("by", div().child(by.label()), cx));
        }
        fields.push(labelled(
            "created",
            stamp("run-created", run.created_at, &time, now),
            cx,
        ));
        if let Some(bar) = self.run_counts(cx).and_then(|c| progress(&c, 96.0, cx)) {
            fields.push(bar.into_any_element());
        }
        if let Some(n) = run.rerun_of {
            fields.push(labelled(
                "re-run of",
                link(
                    "run-rerun-of",
                    format!("#{n}"),
                    Route::SpecRun(spec.clone(), n),
                    cx,
                ),
                cx,
            ));
        }
        let spec_meta = self
            .specs
            .read(cx)
            .items
            .iter()
            .find(|s| s.id == run.spec)
            .map(|s| s.spec.metadata.clone());
        let mut levels = vec![Level::own(&run.metadata)];
        levels.extend(spec_meta.as_ref().map(|m| Level::from("spec", m)));
        let project_meta = self
            .top_level(cx)
            .first()
            .and_then(|j| j.project)
            .and_then(|p| crate::project::Projects::metadata(p, cx));
        levels.extend(project_meta.as_ref().map(|m| Level::from("project", m)));
        let crumbs = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .child(link(
                "crumb-spec",
                spec.clone(),
                Route::Spec(spec.clone()),
                cx,
            ))
            .child(div().text_color(muted(cx)).child("›"))
            .child(
                div()
                    .text_color(theme.text_primary)
                    .child(SelectableText::new("run-title", format!("#{}", run.number))),
            );
        let jobs = self
            .family
            .read(cx)
            .family()
            .map(|f| f.jobs.keys().copied().collect())
            .unwrap_or_default();
        let active = self.run_active(cx);
        let header = crate::views::common::page_header(crumbs, cx)
            .after_title(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .children(
                        self.run_state(cx)
                            .map(|(tone, label)| tone_pill(tone, label, cx)),
                    )
                    .children(self.tests_pill(&jobs, cx)),
            )
            .actions(self.gate_buttons(cx))
            .actions(active.then(|| {
                button("run-cancel", "Cancel", cx).on_click(cx.listener(|this, _, _, cx| {
                    this.confirm_cancel = true;
                    cx.notify();
                }))
            }))
            // Re-running is for finished runs (D221).
            .actions((!active).then(|| {
                button("run-rerun", "Re-run", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.rerun(false, cx)))
            }))
            .actions((!active).then(|| {
                primary_button("run-rerun-latest", "Re-run with latest", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.rerun(true, cx)))
            }))
            .meta(Some(field_row(fields, cx)));
        div().flex().flex_col().child(header).child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .px(px(16.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(theme.border_primary)
                .children(card("run-meta", &levels, &arg_pairs(&run.args), cx))
                .children(self.render_cards(cx)),
        )
    }
}
