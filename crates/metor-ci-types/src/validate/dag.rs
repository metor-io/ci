use std::collections::{BTreeSet, HashMap};

use super::Violation;
use crate::codes::Code;
use crate::ids::TaskKey;
use crate::task::Task;

/// Checks task keys (format, uniqueness) and the dependency graph (known, unique, acyclic).
pub fn validate_task_graph(tasks: &[Task]) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut seen = HashMap::new();
    for (i, t) in tasks.iter().enumerate() {
        if !TaskKey::is_valid(t.id.as_str()) {
            out.push(Violation::new(
                format!("/tasks/{i}/id"),
                Code::BadTaskKey,
                format!("invalid task key {:?}", t.id.as_str()),
            ));
        }
        if seen.insert(t.id.as_str(), i).is_some() {
            out.push(Violation::new(
                format!("/tasks/{i}/id"),
                Code::DuplicateTaskKey,
                format!("duplicate task key {:?}", t.id.as_str()),
            ));
        }
    }
    for (i, t) in tasks.iter().enumerate() {
        let mut deps = BTreeSet::new();
        for (j, d) in t.depends_on.iter().enumerate() {
            let path = format!("/tasks/{i}/depends_on/{j}");
            if !deps.insert(d) {
                out.push(Violation::new(
                    path,
                    Code::DuplicateDependency,
                    format!("{:?} is listed twice", d.as_str()),
                ));
            } else if d == &t.id {
                out.push(Violation::new(
                    path,
                    Code::TaskCycle,
                    format!("task {:?} depends on itself", d.as_str()),
                ));
            } else if !seen.contains_key(d.as_str()) {
                out.push(Violation::new(
                    path,
                    Code::UnknownTaskDependency,
                    format!("no task {:?} in this job", d.as_str()),
                ));
            }
        }
    }
    if let Err(cycle) = topo_order(tasks) {
        let self_loops_only = cycle
            .iter()
            .all(|k| tasks.iter().any(|t| &t.id == k && t.depends_on.contains(k)));
        if !self_loops_only {
            let names: Vec<_> = cycle.iter().map(TaskKey::as_str).collect();
            out.push(Violation::new(
                "/tasks",
                Code::TaskCycle,
                format!("tasks form a cycle: {}", names.join(", ")),
            ));
        }
    }
    out
}

/// Task indices in dependency order (Kahn's algorithm). Unknown dependencies are ignored. On a
/// cycle, returns the keys of the tasks that are on a cycle, excluding those merely downstream.
pub fn topo_order(tasks: &[Task]) -> Result<Vec<usize>, Vec<TaskKey>> {
    let index: HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.as_str(), i))
        .collect();
    let deps: Vec<Vec<usize>> = tasks
        .iter()
        .map(|t| {
            t.depends_on
                .iter()
                .filter_map(|d| index.get(d.as_str()).copied())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        })
        .collect();
    let mut dependents = vec![Vec::new(); tasks.len()];
    for (i, ds) in deps.iter().enumerate() {
        for &d in ds {
            dependents[d].push(i);
        }
    }
    let mut indeg: Vec<usize> = deps.iter().map(Vec::len).collect();
    let mut ready: Vec<usize> = (0..tasks.len()).filter(|&i| indeg[i] == 0).rev().collect();
    let mut order = Vec::with_capacity(tasks.len());
    while let Some(i) = ready.pop() {
        order.push(i);
        for &j in dependents[i].iter().rev() {
            indeg[j] -= 1;
            if indeg[j] == 0 {
                ready.push(j);
            }
        }
    }
    if order.len() == tasks.len() {
        return Ok(order);
    }
    // Left over: tasks on cycles plus tasks downstream of them. Peel off the downstream ones,
    // which have no remaining dependents.
    let mut left: BTreeSet<usize> = (0..tasks.len()).filter(|&i| indeg[i] > 0).collect();
    loop {
        let sinks: Vec<usize> = left
            .iter()
            .copied()
            .filter(|&i| !dependents[i].iter().any(|j| left.contains(j)))
            .collect();
        if sinks.is_empty() {
            break;
        }
        for s in sinks {
            left.remove(&s);
        }
    }
    Err(left.into_iter().map(|i| tasks[i].id.clone()).collect())
}
