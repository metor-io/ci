//! A job's tasks as graph nodes for the family graph, and as a [`GanttModel`] for the Timeline
//! tab.

use chrono::{DateTime, Utc};
use metor_ci_types::{Job, Task};
use metor_gpui::StateTone;
use metor_gpui::gantt::{GanttBar, GanttLane, GanttModel};
use metor_gpui::graph::{EdgeStyle, GraphEdge, GraphNode};
use smallvec::SmallVec;

use crate::topo;
use crate::views::common::format_duration;

/// The tasks of `job` in topological order, declaration order breaking ties.
pub fn task_order(job: &Job) -> Vec<usize> {
    let nodes: Vec<_> = job
        .tasks
        .iter()
        .map(|t| (t.id.clone(), t.depends_on.clone()))
        .collect();
    topo::order(&nodes)
}

/// How long `task` ran, or has run so far.
pub fn task_duration(task: &Task, now: DateTime<Utc>) -> Option<chrono::TimeDelta> {
    let started = task.state.started_at()?;
    Some(task.state.finished_at().unwrap_or(now) - started)
}

/// The tasks of `job` as graph nodes, each with the id `id(index)`, and their `depends_on`
/// edges, for drawing inside the job's box.
pub fn task_graph(
    job: &Job,
    now: DateTime<Utc>,
    id: impl Fn(usize) -> u64,
) -> (Vec<GraphNode>, Vec<GraphEdge>) {
    let index = |key: &metor_ci_types::TaskKey| job.tasks.iter().position(|t| t.id == *key);
    let nodes = job
        .tasks
        .iter()
        .enumerate()
        .map(|(i, task)| GraphNode {
            state: Some(crate::tone::task_tone(task)),
            detail: task_duration(task, now).map(|d| format_duration(d).into()),
            ..GraphNode::new(id(i), task.id.as_str().to_string())
        })
        .collect();
    let (id, index) = (&id, &index);
    let edges = job
        .tasks
        .iter()
        .enumerate()
        .flat_map(|(i, task)| {
            task.depends_on.iter().filter_map(move |dep| {
                Some(GraphEdge {
                    from: id(index(dep)?),
                    to: id(i),
                    style: EdgeStyle::Solid,
                })
            })
        })
        .collect();
    (nodes, edges)
}

/// Microseconds since the epoch, the Gantt's time unit.
pub fn micros(at: DateTime<Utc>) -> i64 {
    at.timestamp_micros()
}

/// One lane per task in topological order: a faint queued bar from the job's start to the
/// task's, then the task's run, open-ended while it runs.
pub fn gantt_model(job: &Job, show_links: bool) -> GanttModel {
    let job_start = job.state.started_at();
    let order = task_order(job);
    let lanes = order
        .iter()
        .map(|&i| {
            let task = &job.tasks[i];
            let mut bars: SmallVec<[GanttBar; 1]> = SmallVec::new();
            let started = task.state.started_at();
            if let Some(job_start) = job_start {
                let queued_end = match started {
                    Some(started) => Some(micros(started)),
                    // Still waiting while the job runs: the queued bar grows to now.
                    None if !task.state.is_terminal() && !job.state.is_terminal() => None,
                    None => job.state.finished_at().map(micros),
                };
                if queued_end != Some(micros(job_start)) {
                    bars.push(GanttBar {
                        start: micros(job_start),
                        end: queued_end,
                        tone: StateTone::Queued,
                        faint: true,
                    });
                }
            }
            if let Some(started) = started {
                bars.push(GanttBar {
                    start: micros(started),
                    end: task.state.finished_at().map(micros),
                    tone: crate::tone::task_tone(task),
                    faint: false,
                });
            }
            GanttLane {
                id: i as u64,
                label: task.id.as_str().to_string().into(),
                bars,
            }
        })
        .collect();
    let links = if show_links {
        job.tasks
            .iter()
            .enumerate()
            .flat_map(|(i, task)| {
                task.depends_on.iter().filter_map(move |dep| {
                    let from = job.tasks.iter().position(|t| t.id == *dep)?;
                    Some((from as u64, i as u64))
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    GanttModel { lanes, links }
}

#[cfg(test)]
mod tests {
    use metor_ci_types::{JobState, RunnerId, TaskKey, TaskState};

    use super::*;

    fn task(key: &str, deps: &[&str], state: TaskState) -> Task {
        Task {
            metadata: Default::default(),
            id: TaskKey::new(key).unwrap(),
            name: None,
            env_vars: Default::default(),
            cmds: vec!["true".into()],
            depends_on: deps.iter().map(|d| TaskKey::new(*d).unwrap()).collect(),
            timeout_secs: None,
            allow_failure: false,
            artifacts: Vec::new(),
            junit: Vec::new(),
            state,
        }
    }

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    fn job() -> Job {
        Job {
            gate: None,
            metadata: Default::default(),
            subtree: None,
            tasks: vec![
                task("test", &["build"], TaskState::Pending),
                task("build", &[], TaskState::Running { started_at: at(10) }),
                task(
                    "lint",
                    &[],
                    TaskState::Succeeded {
                        started_at: Some(at(0)),
                        finished_at: at(5),
                    },
                ),
            ],
            state: JobState::Running {
                runner_id: RunnerId(1),
                started_at: at(0),
            },
            depends_on: vec![],
            parent: None,
            queue: None,
            queue_entry: None,
            enqueued_at: None,
            trigger: None,
            created_by: None,
            spec_run: None,
            runner_selector: Default::default(),
            allow_failure: false,
        }
    }

    #[test]
    fn graph_nodes_carry_state_and_duration_and_edges_follow_deps() {
        let (nodes, edges) = task_graph(&job(), at(70), |i| 100 + i as u64);
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[1].state, Some(StateTone::Active));
        assert_eq!(nodes[1].detail.as_deref(), Some("1m 00s"));
        assert_eq!(nodes[0].detail, None);
        assert_eq!(edges.len(), 1);
        assert_eq!((edges[0].from, edges[0].to), (101, 100));
    }

    #[test]
    fn gantt_lanes_are_topological_with_queued_bars() {
        let model = gantt_model(&job(), true);
        let labels: Vec<&str> = model.lanes.iter().map(|l| l.label.as_ref()).collect();
        assert_eq!(labels, ["build", "test", "lint"]);
        let build = &model.lanes[0];
        assert_eq!(build.bars.len(), 2);
        assert!(build.bars[0].faint && build.bars[0].end == Some(micros(at(10))));
        assert_eq!(build.bars[1].end, None);
        // The pending task is queued until now.
        let test = &model.lanes[1];
        assert_eq!(test.bars.len(), 1);
        assert!(test.bars[0].faint && test.bars[0].end.is_none());
        // Lint started with the job, so it has no queued bar.
        assert_eq!(model.lanes[2].bars.len(), 1);
        assert_eq!(model.links, [(1, 0)]);
        assert!(gantt_model(&job(), false).links.is_empty());
    }
}
