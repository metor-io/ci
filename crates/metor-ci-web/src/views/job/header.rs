//! The job page header: state, id and name, runner, times, relatives and actions.

use gpui::{Context, IntoElement, Window, div, prelude::*, px};
use metor_ci_types::{JobFailure, JobState};
use metor_gpui::row::PILL_RADIUS;
use metor_gpui::{Banner, SelectableText, StateTone, theme};

use crate::actions;
use crate::route::{JobRoute, JobsFilter, Route};
use crate::session::session;
use crate::views::common::{
    TimeStyle, button, field, format_duration, job_duration, link, muted, pill,
};
use crate::views::job::JobPage;

impl JobPage {
    pub(super) fn render_header(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = theme(cx);
        let now = session(cx).now();
        let time = TimeStyle::from_settings(cx);
        let Some(job) = self.job(cx).cloned() else {
            return div();
        };
        let state = &job.spec.state;
        let runner = state.ran_by().map(|id| {
            self.runners.read(cx).items.get(id).map_or_else(
                || (format!("#{id}"), id.to_string()),
                |r| (r.name.clone(), r.name.clone()),
            )
        });
        let stamp = |at: Option<chrono::DateTime<chrono::Utc>>| {
            at.map_or("—".to_string(), |at| {
                if time.relative {
                    format!("{} ({})", time.format(at, now), time.absolute(at))
                } else {
                    time.absolute(at)
                }
            })
        };

        let title = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(pill(state.kind(), cx))
            .children(state_note(state).map(|note| div().text_color(muted(cx)).child(note)))
            .child(
                div()
                    .text_size(px(16.0))
                    .text_color(theme.text_primary)
                    .child(SelectableText::new(
                        "job-title",
                        format!("#{} {}", job.id, job.name),
                    )),
            )
            .child(div().flex_1())
            .when(actions::can_cancel(state), |row| {
                row.child(button("job-cancel", "Cancel", cx).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.confirm_cancel = true;
                        cx.notify();
                    },
                )))
            })
            .child(
                button("job-rerun", "Re-run", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.rerun(false, cx))),
            )
            .when(job.spec.spec_run.is_some(), |row| {
                row.child(
                    button("job-rerun-latest", "Re-run with latest", cx)
                        .on_click(cx.listener(|this, _, _, cx| this.rerun(true, cx))),
                )
            });

        let runner_value = match runner {
            Some((label, target)) => {
                link("header-runner", label, Route::Runner(target), cx).into_any_element()
            }
            None => div().text_color(muted(cx)).child("—").into_any_element(),
        };
        let duration = job_duration(&job.spec, now).map_or("—".to_string(), format_duration);
        let left = div()
            .flex()
            .flex_col()
            .child(field("Runner", runner_value, cx))
            .child(field(
                "Created",
                SelectableText::new("job-created", stamp(Some(job.created_at))),
                cx,
            ))
            .child(field(
                "Started",
                SelectableText::new("job-started", stamp(state.started_at())),
                cx,
            ))
            .child(field(
                "Finished",
                SelectableText::new("job-finished", stamp(state.finished_at())),
                cx,
            ))
            .child(field(
                "Duration",
                SelectableText::new("job-duration", duration),
                cx,
            ))
            .when_some(job.spec.created_by.clone(), |col, by| {
                let label = match &by {
                    metor_ci_types::Principal::Session { name, provider, .. } => {
                        format!("{name} · {provider}")
                    }
                    other => other.label(),
                };
                col.child(field(
                    "Created by",
                    SelectableText::new("job-created-by", label),
                    cx,
                ))
            })
            .when_some(job.spec.spec_run, |col, run| {
                // The spec page takes an id too, for a spec whose name isn't loaded yet.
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
                col.child(field(
                    "Run",
                    link(
                        "header-spec-run",
                        format!("{label} #{}", run.number),
                        Route::SpecRun(target, run.number),
                        cx,
                    ),
                    cx,
                ))
            })
            .when_some(job.spec.trigger, |col, trigger| {
                let metor_ci_types::Trigger::Webhook {
                    webhook_id,
                    delivery_id,
                } = trigger;
                col.child(field(
                    "Trigger",
                    div()
                        .flex()
                        .flex_row()
                        .child(link(
                            "header-webhook",
                            format!("webhook #{webhook_id}"),
                            Route::Webhook(webhook_id.to_string()),
                            cx,
                        ))
                        .child(
                            div()
                                .text_color(muted(cx))
                                .child(format!(" · delivery {delivery_id}")),
                        ),
                    cx,
                ))
            })
            .when_some(job.spec.queue, |col, queue| {
                let waited = job
                    .spec
                    .enqueued_at
                    .map(|t| format!(" · waited {}", format_duration(job.created_at - t)))
                    .unwrap_or_default();
                col.child(field(
                    "Queue",
                    div()
                        .flex()
                        .flex_row()
                        .child(link(
                            "header-queue",
                            format!("#{queue}"),
                            Route::Queue(queue.to_string()),
                            cx,
                        ))
                        .child(div().text_color(muted(cx)).child(waited)),
                    cx,
                ))
            });

        let parent = match job.spec.parent {
            Some(parent) => link(
                "header-parent",
                format!("#{parent}"),
                Route::Job(JobRoute::new(parent)),
                cx,
            )
            .into_any_element(),
            None => div().text_color(muted(cx)).child("—").into_any_element(),
        };
        let children = match self.children {
            Some((0, _)) | None => div().text_color(muted(cx)).child("none").into_any_element(),
            Some((n, more)) => link(
                "header-children",
                format!("{n}{} children", if more { "+" } else { "" }),
                Route::Jobs(JobsFilter {
                    parent: Some(job.id),
                    ..Default::default()
                }),
                cx,
            )
            .into_any_element(),
        };
        let deps = if job.spec.depends_on.is_empty() {
            div().text_color(muted(cx)).child("none")
        } else {
            job.spec.depends_on.iter().fold(
                div().flex().flex_row().flex_wrap().gap(px(6.0)),
                |chips, dep| {
                    chips.child(
                        div()
                            .px(px(6.0))
                            .rounded(px(PILL_RADIUS))
                            .border_1()
                            .border_color(theme.border_primary)
                            .child(link(
                                ("header-dep", dep.0 as usize),
                                format!("#{dep}"),
                                Route::Job(JobRoute::new(*dep)),
                                cx,
                            )),
                    )
                },
            )
        };
        let right = div()
            .flex()
            .flex_col()
            .child(field("Parent", parent, cx))
            .child(field("Children", children, cx))
            .child(field("Depends on", deps, cx))
            .child(field(
                "Allow failure",
                if job.spec.allow_failure { "yes" } else { "no" },
                cx,
            ));

        div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .px(px(16.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .children(self.error.clone().map(|e| {
                Banner::new(StateTone::Failure, e).end(
                    button("job-dismiss", "Dismiss", cx).on_click(cx.listener(|this, _, _, cx| {
                        this.error = None;
                        cx.notify();
                    })),
                )
            }))
            .child(title)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(48.0))
                    .child(left)
                    .child(right),
            )
            .children({
                // Links use the job's own repository, else its spec's (D151).
                let spec_meta = job.spec.spec_run.and_then(|run| {
                    let specs = self.specs.read(cx);
                    specs
                        .items
                        .iter()
                        .find(|s| s.id == run.spec)
                        .map(|s| s.spec.metadata.clone())
                });
                let project_meta = job
                    .project
                    .and_then(|p| crate::project::Projects::metadata(p, cx));
                let repo = crate::views::metadata::nearest_repo(
                    std::iter::once(&job.spec.metadata)
                        .chain(spec_meta.as_ref())
                        .chain(project_meta.as_ref()),
                );
                crate::views::metadata::section("job-meta", &job.spec.metadata, repo.as_deref(), cx)
            })
    }
}

/// A note next to the state pill where the state alone doesn't say why.
fn state_note(state: &JobState) -> Option<&'static str> {
    match state {
        JobState::Waiting { failure: None, .. } => Some("tasks done, waiting for child jobs"),
        JobState::Waiting { .. } => Some("a task failed; waiting for child jobs"),
        JobState::Failed {
            reason: JobFailure::ChildFailed,
            ..
        } => Some("a child job failed"),
        _ => None,
    }
}
