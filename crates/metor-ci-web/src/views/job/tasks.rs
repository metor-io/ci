//! The Tasks tab: the job's tasks in topological order, each expanding to its log inline.

use gpui::{App, Context, Entity, IntoElement, Window, div, prelude::*, px};
use metor_ci_types::{Task, TaskFailure, TaskState};
use metor_gpui::{CONTROL_RADIUS, Icon, SelectableText, StateTone, Theme, theme};

use crate::app::navigate;
use crate::route::Route;
use crate::session::session;
use crate::views::common::{format_duration, muted, pill, tone_pill};
use crate::views::job::JobPage;
use crate::views::job::graph::{task_duration, task_order};
use crate::views::job::log_view::LogView;

/// Height of an expanded log.
const LOG_HEIGHT: f32 = 520.0;

/// Why a finished task failed, or its exit status, in a few words.
pub fn outcome(task: &Task) -> Option<String> {
    match &task.state {
        TaskState::Failed { reason, .. } => Some(match reason {
            TaskFailure::ExitCode { code } => format!("exit {code}"),
            TaskFailure::Signal { signal } => format!("signal {signal}"),
            TaskFailure::Timeout => "timed out".to_string(),
            TaskFailure::RunnerLost => "runner lost".to_string(),
            TaskFailure::RunnerError { code, message } => format!("{code}: {message}"),
        }),
        TaskState::Succeeded { .. } => Some("exit 0".to_string()),
        _ => None,
    }
}

/// An expanded log in its bordered frame, below its task's row.
fn log_frame(log: Entity<LogView>, cx: &App) -> impl IntoElement {
    div()
        .flex_none()
        .h(px(LOG_HEIGHT))
        .rounded(px(CONTROL_RADIUS))
        .overflow_hidden()
        .border_1()
        .border_color(theme(cx).border_primary)
        .child(log)
}

impl JobPage {
    pub(super) fn render_tasks(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = theme(cx);
        let now = session(cx).now();
        let (Some(job), Some(at)) = (self.job(cx).cloned(), self.route().cloned()) else {
            return div().id("tasks");
        };
        let mut list = div()
            .id("tasks")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(px(16.0))
            .gap(px(4.0));
        for ix in task_order(&job.spec) {
            let task = &job.spec.tasks[ix];
            let open = at.task.as_ref() == Some(&task.id);
            let route = at.clone().with_task((!open).then(|| task.id.clone()));
            let duration = task_duration(task, now).map(format_duration);
            let row = div()
                .id(("task", ix))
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
                .bg(if open {
                    theme.selection_bg
                } else {
                    theme.bg_secondary
                })
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg))
                .child(
                    if open {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    }
                    .svg(12.0, theme.text_secondary),
                )
                .child(pill(task.state.kind(), cx))
                .child(
                    div()
                        .text_color(theme.text_primary)
                        .child(SelectableText::new(
                            ("task-id", ix),
                            task.id.as_str().to_string(),
                        )),
                )
                .children(task.name.clone().map(|name| {
                    div()
                        .text_color(muted(cx))
                        .child(SelectableText::new(("task-name", ix), name))
                }))
                .when(task.allow_failure, |row| {
                    row.child(tone_pill(StateTone::Skipped, "allow failure", cx))
                })
                // The task's labels, linked through its own or its job's repository (D158).
                .children({
                    let project_meta = job
                        .project
                        .and_then(|p| crate::project::Projects::metadata(p, cx));
                    let repo = crate::views::metadata::nearest_repo(
                        [&task.metadata, &job.spec.metadata]
                            .into_iter()
                            .chain(project_meta.as_ref()),
                    );
                    crate::views::metadata::row_pills(&task.metadata, repo.as_deref(), &theme)
                        .into_iter()
                        .chain(self.task_output_pills(job.id, &task.id, cx))
                        .enumerate()
                        .map(|(i, p)| p.render(("task-meta", ix * 64 + i), &theme))
                        .collect::<Vec<_>>()
                })
                .child(div().flex_1())
                .children(outcome(task).map(|text| {
                    let failed = matches!(task.state, TaskState::Failed { .. });
                    div()
                        .text_color(if failed {
                            Theme::dim(theme.state_color(StateTone::Failure), 0.9)
                        } else {
                            muted(cx)
                        })
                        .child(SelectableText::new(("task-outcome", ix), text))
                }))
                .child(
                    div()
                        .w(px(72.0))
                        .flex()
                        .justify_end()
                        .child(duration.unwrap_or_else(|| "—".to_string())),
                )
                .on_click(move |_, _, cx| navigate(Route::Job(route.clone()), cx));
            list = list.child(row);
            if open && !task.metadata.is_empty() {
                list = list.children(self.task_card(&job, task, cx));
            }
            if open && let Some(log) = self.log.clone() {
                list = list.children(self.log_reveal.render(log_frame(log, cx), window, cx));
            }
            if let Some((_, log, reveal)) = self
                .closing_log
                .as_mut()
                .filter(|(closing, ..)| *closing == task.id)
            {
                let frame = log_frame(log.clone(), cx);
                match reveal.render(frame, window, cx) {
                    Some(frame) => list = list.child(frame),
                    None => self.closing_log = None,
                }
            }
        }
        list
    }
}

impl JobPage {
    /// A task's metadata card: its own entries, then its job's, run's, spec's and project's
    /// (D180).
    fn task_card(
        &self,
        job: &metor_ci_types::Object<metor_ci_types::Job>,
        task: &Task,
        cx: &App,
    ) -> Option<gpui::Div> {
        use crate::views::metadata::{Level, card};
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
        let mut levels = vec![
            Level::own(&task.metadata),
            Level::from("job", &job.spec.metadata),
        ];
        levels.extend(self.job_run(job).map(|r| Level::from("run", &r.metadata)));
        levels.extend(spec_meta.as_ref().map(|m| Level::from("spec", m)));
        levels.extend(project_meta.as_ref().map(|m| Level::from("project", m)));
        card(&format!("task-meta-{}", task.id.as_str()), &levels, &[], cx)
            .map(|c| c.flex_none().px(px(10.0)).py(px(6.0)))
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use metor_ci_types::TaskKey;

    use super::*;

    fn failed(reason: TaskFailure) -> Task {
        Task {
            metadata: Default::default(),
            id: TaskKey::new("t").unwrap(),
            name: None,
            env_vars: Default::default(),
            cmds: vec![],
            depends_on: vec![],
            timeout_secs: None,
            allow_failure: false,
            artifacts: Vec::new(),
            junit: Vec::new(),
            state: TaskState::Failed {
                reason,
                started_at: None,
                finished_at: DateTime::default(),
            },
        }
    }

    #[test]
    fn outcomes_name_the_failure() {
        assert_eq!(
            outcome(&failed(TaskFailure::ExitCode { code: 3 })).unwrap(),
            "exit 3"
        );
        assert_eq!(outcome(&failed(TaskFailure::Timeout)).unwrap(), "timed out");
        let runner = failed(TaskFailure::RunnerError {
            code: "MCI-4002".into(),
            message: "spawn failed".into(),
        });
        assert_eq!(outcome(&runner).unwrap(), "MCI-4002: spawn failed");
    }
}
