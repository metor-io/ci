//! Write actions shared across views: cancelling jobs, rerunning jobs, and rerunning specs.

use gpui::{App, SharedString, Task};
use metor_ci_types::api::{CreateJob, CreateTask};
use metor_ci_types::{Job, JobId, JobState, JobStateKind, Object};

use crate::app::navigate;
use crate::route::{JobRoute, Route};
use crate::session::{Session, session};

/// What cancelling a job in `state` does, for the confirm dialog. Its child jobs are
/// cancelled too.
pub fn cancel_effect(state: JobStateKind) -> &'static str {
    match state {
        JobStateKind::Blocked | JobStateKind::Pending => {
            "The job hasn't started, so it ends as cancelled right away."
        }
        JobStateKind::AwaitingInput => {
            "Nobody has submitted it, so it ends as cancelled right away."
        }
        JobStateKind::Claimed | JobStateKind::Running => {
            "The runner stops its tasks, then the job ends as cancelled. Its child jobs are \
             cancelled too."
        }
        JobStateKind::Waiting => {
            "Its tasks are done, so it ends as cancelled right away, and its child jobs are \
             cancelled."
        }
        _ => "The job has already finished or is being cancelled.",
    }
}

/// Cancels job `id`, with the form its current state calls for. Resolves to the error message
/// on failure.
pub fn cancel(id: JobId, cx: &mut App) -> Task<Result<(), SharedString>> {
    let Some(client) = session(cx).client().cloned() else {
        return Task::ready(Err("not signed in".into()));
    };
    cx.spawn(async move |cx| match client.jobs().cancel(id).await {
        Ok(_) => Ok(()),
        Err(e) => {
            cx.update(|cx| Session::expire(&e, cx));
            Err(e.to_string().into())
        }
    })
}

/// The create request that re-runs `job`: the same name, tasks (with their outputs), runner
/// selector, `allow_failure` and metadata, without `depends_on` or `parent`.
pub fn rerun_request(job: &Object<Job>) -> CreateJob {
    CreateJob {
        // `rerun` has the server ask a gate again instead.
        gate: None,
        metadata: job.spec.metadata.clone(),
        name: Some(job.name.clone()),
        tasks: job
            .spec
            .tasks
            .iter()
            .map(|task| CreateTask {
                metadata: task.metadata.clone(),
                id: task.id.clone(),
                name: task.name.clone(),
                env_vars: task.env_vars.clone(),
                cmds: task.cmds.clone(),
                depends_on: task.depends_on.clone(),
                timeout_secs: task.timeout_secs,
                allow_failure: task.allow_failure,
                artifacts: task.artifacts.clone(),
                junit: task.junit.clone(),
                state: None,
            })
            .collect(),
        depends_on: Vec::new(),
        parent: None,
        runner_selector: job.spec.runner_selector.clone(),
        allow_failure: job.spec.allow_failure,
        queue: None,
        state: None,
    }
}

/// Runs run `number` of spec `spec` again: its exact jobs, or with `latest` the newest
/// revision with its arguments. Opens the new run's first job.
pub fn rerun_spec(
    spec: metor_ci_types::JobSpecId,
    number: u64,
    latest: bool,
    open: bool,
    cx: &mut App,
) -> Task<Result<(), SharedString>> {
    let Some(client) = session(cx).client().cloned() else {
        return Task::ready(Err("not signed in".into()));
    };
    cx.spawn(
        async move |cx| match client.job_specs().rerun(spec, number, latest).await {
            Ok(created) => {
                if open && let Some(first) = created.first_job() {
                    cx.update(|cx| navigate(Route::Job(JobRoute::new(first)), cx));
                }
                Ok(())
            }
            Err(e) => {
                cx.update(|cx| Session::expire(&e, cx));
                Err(e.to_string().into())
            }
        },
    )
}

/// Cancels run `number` of `spec`: its unfinished jobs and its waiting queue entries (D179).
/// Resolves to the error message on failure.
pub fn cancel_run(
    spec: metor_ci_types::JobSpecId,
    number: u64,
    cx: &mut App,
) -> Task<Result<(), SharedString>> {
    let Some(client) = session(cx).client().cloned() else {
        return Task::ready(Err("not signed in".into()));
    };
    cx.spawn(
        async move |cx| match client.job_specs().cancel_run(spec, number).await {
            Ok(_) => Ok(()),
            Err(e) => {
                cx.update(|cx| Session::expire(&e, cx));
                Err(e.to_string().into())
            }
        },
    )
}

/// Re-runs job `id`, opening the new job when `open`. Resolves to the error message on
/// failure.
pub fn rerun(id: JobId, open: bool, cx: &mut App) -> Task<Result<(), SharedString>> {
    let Some(client) = session(cx).client().cloned() else {
        return Task::ready(Err("not signed in".into()));
    };
    cx.spawn(async move |cx| {
        let job = match client.jobs().get(id).await {
            Ok(job) => job,
            Err(e) => {
                cx.update(|cx| Session::expire(&e, cx));
                return Err(e.to_string().into());
            }
        };
        let created = if job.spec.gate.is_some() {
            // The server asks again, prefilled with the last submission (D290).
            client.jobs().rerun(id).await
        } else {
            // Creating a job takes its project's route, so the copy goes into the same project.
            let project = job
                .project
                .and_then(|p| cx.update(|cx| crate::project::Projects::name(p, cx)));
            let Some(project) = project else {
                return Err(format!("job #{id}'s project isn't loaded").into());
            };
            let copy = rerun_request(&job);
            client.project(&project).jobs().create(&copy).await
        };
        match created {
            Ok(job) => {
                if open {
                    cx.update(|cx| navigate(Route::Job(JobRoute::new(job.id)), cx));
                }
                Ok(())
            }
            Err(e) => {
                cx.update(|cx| Session::expire(&e, cx));
                Err(e.to_string().into())
            }
        }
    })
}

/// Whether a job in `state` can be cancelled from the GUI.
pub fn can_cancel(state: &JobState) -> bool {
    can_cancel_kind(state.kind())
}

/// Whether a job in a state of `kind` can be cancelled: not finished and not already
/// cancelling.
pub fn can_cancel_kind(kind: JobStateKind) -> bool {
    !kind.is_terminal() && kind != JobStateKind::Cancelling
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use metor_ci_types::{RunnerId, Task, TaskKey, TaskState};

    use super::*;

    #[test]
    fn a_rerun_drops_dependencies_parent_and_state() {
        let job = Object {
            project: None,
            id: JobId(9),
            name: "nightly".into(),
            version: 3,
            created_at: DateTime::default(),
            updated_at: DateTime::default(),
            derived: Default::default(),
            spec: Job {
                gate: None,
                metadata: Default::default(),
                subtree: None,
                tasks: vec![Task {
                    metadata: Default::default(),
                    id: TaskKey::new("build").unwrap(),
                    name: Some("Build".into()),
                    env_vars: [("A".to_string(), "1".to_string())].into(),
                    cmds: vec!["make".into()],
                    depends_on: vec![],
                    timeout_secs: Some(60),
                    allow_failure: true,
                    artifacts: Vec::new(),
                    junit: Vec::new(),
                    state: TaskState::Running {
                        started_at: DateTime::default(),
                    },
                }],
                state: JobState::Running {
                    runner_id: RunnerId(1),
                    started_at: DateTime::default(),
                },
                depends_on: vec![JobId(1)],
                parent: Some(JobId(2)),
                queue: None,
                queue_entry: None,
                enqueued_at: None,
                trigger: None,
                created_by: None,
                spec_run: None,
                runner_selector: Default::default(),
                allow_failure: true,
            },
        };
        let req = rerun_request(&job);
        assert_eq!(req.name.as_deref(), Some("nightly"));
        assert!(req.depends_on.is_empty() && req.parent.is_none() && req.state.is_none());
        assert!(req.allow_failure);
        let task = &req.tasks[0];
        assert_eq!(task.name.as_deref(), Some("Build"));
        assert_eq!(task.timeout_secs, Some(60));
        assert!(task.allow_failure && task.state.is_none());
        assert!(can_cancel(&job.spec.state));
    }
}
