//! The job page header (D176): a breadcrumb ending in the title, with the state and actions,
//! then one row of compact fields, then the metadata card.

use chrono::{DateTime, Utc};
use gpui::{AnyElement, App, Context, Div, IntoElement, SharedString, Window, div, prelude::*, px};
use metor_ci_types::{Job, JobFailure, JobId, JobState, JobStateKind, Object};
use metor_gpui::{SelectableText, TooltipText, theme};

use crate::actions;
use crate::route::{JobRoute, Route};
use crate::session::session;
use crate::store::family::Family;
use crate::tone::Tone;
use crate::views::common::{
    H2, TimeStyle, button, format_duration, job_duration, link, muted, tone_pill,
};
use crate::views::job::JobPage;
use crate::views::metadata::{self, Level};

impl JobPage {
    pub(super) fn render_header(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = theme(cx);
        let Some(job) = self.job(cx).cloned() else {
            return div();
        };
        let family = self.family.read(cx).family().cloned();
        let state = &job.spec.state;

        let terminal = state.is_terminal();
        let cancel = match state.kind() {
            JobStateKind::AwaitingInput => "Decline",
            _ => "Cancel",
        };
        let header =
            crate::views::common::page_header(self.breadcrumb(&job, family.as_ref(), cx), cx)
                .after_title(tone_pill(
                    crate::tone::job_tone(&job.spec),
                    state.kind().label(),
                    cx,
                ))
                .after_title(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .children(self.tests_pill(&std::collections::BTreeSet::from([job.id]), cx)),
                )
                .after_title(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .when(job.spec.allow_failure, |row| {
                            row.child(
                                metor_gpui::Pill::new("allow failure")
                                    .render("job-allow-failure", &theme),
                            )
                        })
                        .children(
                            state_note(&job, family.as_ref())
                                .map(|note| div().text_color(muted(cx)).child(note)),
                        ),
                )
                // An active job can only be cancelled; re-running is for finished ones (D221).
                .actions(actions::can_cancel(state).then(|| {
                    button("job-cancel", cancel, cx).on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_cancel = true;
                        cx.notify();
                    }))
                }))
                .actions(self.action_buttons(job.id, cx))
                .actions(self.gate_buttons(cx))
                .actions(terminal.then(|| {
                    button("job-rerun", "Re-run", cx)
                        .on_click(cx.listener(|this, _, _, cx| this.rerun(false, cx)))
                }))
                .actions((terminal && job.spec.spec_run.is_some()).then(|| {
                    button("job-rerun-latest", "Re-run with latest", cx)
                        .on_click(cx.listener(|this, _, _, cx| this.rerun(true, cx)))
                }))
                .meta(Some(self.fields(&job, cx)));
        let cards: Vec<AnyElement> = self
            .metadata_card(&job, cx)
            .into_iter()
            .chain(self.id_token_rows(&job, cx))
            .map(IntoElement::into_any_element)
            .chain(
                self.render_cards(cx)
                    .into_iter()
                    .map(IntoElement::into_any_element),
            )
            .collect();

        div()
            .flex()
            .flex_col()
            .child(header)
            .when(!cards.is_empty(), |col| {
                col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .px(px(16.0))
                        .py(px(10.0))
                        .border_b_1()
                        .border_color(theme.border_primary)
                        .children(cards),
                )
            })
    }

    /// The run, then each ancestor, then the job's own `#id name` in primary text.
    fn breadcrumb(&self, job: &Object<Job>, family: Option<&Family>, cx: &App) -> Div {
        let theme = theme(cx);
        let separator = || div().text_color(muted(cx)).child("›");
        let mut crumbs = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .min_w_0();
        if let Some(run) = job.spec.spec_run {
            // The run page takes an id too, for a spec whose name isn't loaded yet.
            let (label, target) = self
                .specs
                .read(cx)
                .items
                .iter()
                .find(|s| s.id == run.spec)
                .map_or_else(
                    || (format!("spec #{}", run.spec), run.spec.to_string()),
                    |s| (s.name.clone(), s.name.clone()),
                );
            crumbs = crumbs
                .child(link(
                    "crumb-run",
                    format!("{label} #{}", run.number),
                    Route::SpecRun(target, run.number),
                    cx,
                ))
                .child(separator());
        }
        let ancestors = family.map(|f| f.ancestors(job.id)).unwrap_or_default();
        let base = self
            .route()
            .cloned()
            .unwrap_or_else(|| JobRoute::new(job.id))
            .with_open(None);
        for ancestor in ancestors {
            crumbs = crumbs
                .child(link(
                    ("crumb-job", ancestor.id.0 as usize),
                    job_label(ancestor),
                    Route::Job(JobRoute {
                        id: ancestor.id,
                        ..base.clone()
                    }),
                    cx,
                ))
                .child(separator());
        }
        crumbs.child(
            div()
                .text_size(px(H2))
                .text_color(theme.text_primary)
                .child(SelectableText::new("job-title", job_label(job))),
        )
    }

    /// One wrapping row of compact fields: runner, duration, started or finished, trigger,
    /// creator and queue.
    fn fields(&self, job: &Object<Job>, cx: &App) -> Div {
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let state = &job.spec.state;
        let mut fields: Vec<AnyElement> = Vec::new();
        if let Some(id) = state.ran_by() {
            let (label, target) = self.runners.read(cx).items.get(id).map_or_else(
                || (format!("#{id}"), id.to_string()),
                |r| (r.name.clone(), r.name.clone()),
            );
            fields.push(labelled(
                "runner",
                link("field-runner", label, Route::Runner(target), cx),
                cx,
            ));
        }
        if let Some(d) = job_duration(&job.spec, now) {
            fields.push(div().child(format_duration(d)).into_any_element());
        }
        let (word, at) = match state.finished_at() {
            Some(at) => ("finished", at),
            None => match state.started_at() {
                Some(at) => ("started", at),
                None => ("created", job.created_at),
            },
        };
        fields.push(labelled(word, stamp("field-time", at, &time, now), cx));
        if let Some(metor_ci_types::Trigger::Webhook {
            webhook_id,
            delivery_id,
        }) = job.spec.trigger
        {
            fields.push(labelled(
                "webhook",
                div()
                    .flex()
                    .flex_row()
                    .child(link(
                        "field-webhook",
                        format!("#{webhook_id}"),
                        Route::Webhook(webhook_id.to_string()),
                        cx,
                    ))
                    .child(
                        div()
                            .text_color(muted(cx))
                            .child(format!(" · delivery {delivery_id}")),
                    ),
                cx,
            ));
        }
        if let Some(metor_ci_types::Trigger::Action { artifact_id }) = job.spec.trigger {
            let shown = match self.made_by(cx) {
                Some(a) => link(
                    "field-action",
                    format!("{} · from #{}", a.spec.name(), a.spec.job),
                    Route::Job(JobRoute::new(a.spec.job).with_tab(crate::route::JobTab::Artifacts)),
                    cx,
                )
                .into_any_element(),
                None => div().child(format!("#{artifact_id}")).into_any_element(),
            };
            fields.push(labelled("action", shown, cx));
        }
        if let Some(by) = &job.spec.created_by {
            let label = match by {
                metor_ci_types::Principal::Session { name, provider, .. } => {
                    format!("{name} · {provider}")
                }
                other => other.label(),
            };
            fields.push(labelled("by", div().child(label), cx));
        }
        if let Some(queue) = job.spec.queue {
            let waited = job
                .spec
                .enqueued_at
                .map(|t| format!(" · waited {}", format_duration(job.created_at - t)))
                .unwrap_or_default();
            fields.push(labelled(
                "queue",
                div()
                    .flex()
                    .flex_row()
                    .child(link(
                        "field-queue",
                        format!("#{queue}"),
                        Route::Queue(queue.to_string()),
                        cx,
                    ))
                    .child(div().text_color(muted(cx)).child(waited)),
                cx,
            ));
        }
        // The subject's tree, counted from the family; a root's own count until it loads.
        let counts = match self.family.read(cx).family() {
            Some(f) if f.jobs.contains_key(&job.id) => Some(f.subtree_counts(job.id)),
            _ => job.spec.subtree,
        };
        if let Some(bar) = counts.and_then(|c| crate::views::common::progress(&c, 96.0, cx)) {
            fields.push(bar.into_any_element());
        }
        field_row(fields, cx)
    }

    /// The metadata card: the job's own entries, then its run's, spec's and project's (D180).
    fn metadata_card(&self, job: &Object<Job>, cx: &App) -> Option<Div> {
        let spec_meta = job.spec.spec_run.and_then(|run| {
            self.specs
                .read(cx)
                .items
                .iter()
                .find(|s| s.id == run.spec)
                .map(|s| s.spec.metadata.clone())
        });
        let project_meta = job
            .project
            .and_then(|p| crate::project::Projects::metadata(p, cx));
        let mut levels = vec![Level::own(&job.spec.metadata)];
        if let Some(run) = self.job_run(job) {
            levels.push(Level::from("run", &run.metadata));
        }
        if let Some(m) = &spec_meta {
            levels.push(Level::from("spec", m));
        }
        if let Some(m) = &project_meta {
            levels.push(Level::from("project", m));
        }
        metadata::card("job-meta", &levels, &[], cx)
    }
}

/// The most ID tokens listed in the header; the rest are counted.
const MAX_ID_TOKENS: usize = 5;

impl JobPage {
    /// The ID tokens the job was issued (plan 23 §7), newest first, as property rows in the
    /// metadata section's style: the audience, then the task and times. Hovering shows the
    /// subject, and clicking copies it. Hidden when there are none.
    fn id_token_rows(&self, job: &Object<Job>, cx: &App) -> Option<Div> {
        let tokens = self.id_tokens.as_ref()?;
        let items = &tokens.items;
        if tokens.job != job.id || items.is_empty() {
            return None;
        }
        let theme = theme(cx);
        let time = TimeStyle::from_settings(cx);
        let now = Utc::now();
        let mut list = div().flex().flex_col();
        for (ix, t) in items.iter().rev().take(MAX_ID_TOKENS).enumerate() {
            let expiry = if t.expires_at > now {
                format!("expires {}", time.format(t.expires_at, now))
            } else {
                "expired".to_owned()
            };
            let detail = [
                t.task.as_ref().map(|k| format!("task {k}")),
                Some(format!("issued {}", time.format(t.issued_at, now))),
                Some(expiry),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let sub: SharedString = t.sub.clone().into();
            let copy = t.sub.clone();
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .min_h(px(22.0))
                    .child(
                        div()
                            .w(px(metadata::LABEL_WIDTH))
                            .flex_none()
                            .text_color(theme.text_tertiary)
                            .child(if ix == 0 { "ID tokens" } else { "" }),
                    )
                    .child(
                        div()
                            .id(("id-token", ix))
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .cursor_pointer()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.text_primary)
                                    .child(t.audience.clone()),
                            )
                            .child(div().flex_none().text_color(muted(cx)).child(detail))
                            .tooltip(move |_, cx| {
                                TooltipText::build(
                                    format!("{sub}\nClick to copy the subject").into(),
                                    cx,
                                )
                            })
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                            }),
                    ),
            );
        }
        let more = items.len().saturating_sub(MAX_ID_TOKENS);
        Some(list.when(more > 0, |l| {
            l.child(
                div()
                    .pl(px(metadata::LABEL_WIDTH + 8.0))
                    .text_color(muted(cx))
                    .child(format!(
                        "and {more} older; `metor-ci oidc list --job {}` lists all",
                        job.id
                    )),
            )
        }))
    }

    /// The page's run, when `job` came from it.
    pub(super) fn job_run(&self, job: &Object<Job>) -> Option<&metor_ci_types::spec::SpecRun> {
        let of = job.spec.spec_run?;
        self.run
            .as_ref()
            .filter(|r| r.spec == of.spec && r.number == of.number)
    }
}

/// A job's `#id name`, or `#id` when it has no name.
pub fn job_label(job: &Object<Job>) -> String {
    match job.name.as_str() {
        "" => format!("#{}", job.id),
        name => format!("#{} {name}", job.id),
    }
}

/// A muted word, then its value.
pub fn labelled(label: &'static str, value: impl IntoElement, cx: &App) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .child(div().text_color(muted(cx)).child(label))
        .child(value)
        .into_any_element()
}

/// Fields in one wrapping row, separated by dots.
pub fn field_row(fields: Vec<AnyElement>, cx: &App) -> Div {
    let mut row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .text_color(theme(cx).text_primary);
    for (ix, field) in fields.into_iter().enumerate() {
        if ix > 0 {
            row = row.child(div().text_color(muted(cx)).child("·"));
        }
        row = row.child(field);
    }
    row
}

/// A time in the chosen style, with the absolute time on hover.
pub fn stamp(
    id: &'static str,
    at: DateTime<Utc>,
    time: &TimeStyle,
    now: DateTime<Utc>,
) -> impl IntoElement {
    let absolute: SharedString = time.absolute(at).into();
    div()
        .id(id)
        .child(time.format(at, now))
        .tooltip(move |_, cx| TooltipText::build(absolute.clone(), cx))
}

/// A note beside the state pill where the state alone doesn't say why, counted from the family
/// when it has loaded.
fn state_note(job: &Object<Job>, family: Option<&Family>) -> Option<String> {
    let waiting_on = |family: &Family| {
        family
            .children(job.id)
            .filter(|c| !c.spec.state.is_terminal())
            .count()
    };
    let children = |n: usize| match n {
        1 => "1 child job".to_string(),
        n => format!("{n} child jobs"),
    };
    match &job.spec.state {
        JobState::Waiting { failure, .. } => {
            let on = family.map_or_else(|| "child jobs".to_string(), |f| children(waiting_on(f)));
            Some(match failure {
                None => format!("Waiting on {on}"),
                Some(_) => format!("A task failed; waiting on {on}"),
            })
        }
        JobState::Failed {
            reason: JobFailure::ChildFailed,
            ..
        } => Some(match family.and_then(|f| failed_child(f, job.id)) {
            Some(id) => format!("Child job #{id} failed"),
            None => "A child job failed".to_string(),
        }),
        _ => None,
    }
}

/// The first child of `id` that failed or was cancelled.
fn failed_child(family: &Family, id: JobId) -> Option<JobId> {
    use metor_ci_types::JobStateKind::{Cancelled, Failed};
    family
        .children(id)
        .find(|c| !c.spec.allow_failure && matches!(c.spec.state.kind(), Failed | Cancelled))
        .map(|c| c.id)
}
