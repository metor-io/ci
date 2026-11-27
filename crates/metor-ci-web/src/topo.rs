//! Topological order with declaration order breaking ties, for task lists, timeline lanes and
//! the related-jobs Gantt.

use std::collections::HashMap;
use std::hash::Hash;

/// The indices of `nodes` in dependency order: every node after the nodes it depends on, and
/// among nodes that are ready together, the one declared first.
///
/// Dependencies on keys not in `nodes` are ignored. Nodes on a cycle, which the server rejects
/// for tasks but which jobs' `depends_on` could in theory form across a partial view, come last
/// in declaration order.
pub fn order<K: Eq + Hash>(nodes: &[(K, Vec<K>)]) -> Vec<usize> {
    let at: HashMap<&K, usize> = nodes.iter().enumerate().map(|(i, (k, _))| (k, i)).collect();
    let mut waiting: Vec<usize> = vec![0; nodes.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (i, (_, deps)) in nodes.iter().enumerate() {
        for dep in deps {
            if let Some(&d) = at.get(dep)
                && d != i
            {
                waiting[i] += 1;
                dependents[d].push(i);
            }
        }
    }
    // A min-heap on declaration index keeps ties in declaration order.
    let mut ready: std::collections::BinaryHeap<std::cmp::Reverse<usize>> = waiting
        .iter()
        .enumerate()
        .filter(|(_, w)| **w == 0)
        .map(|(i, _)| std::cmp::Reverse(i))
        .collect();
    let mut out = Vec::with_capacity(nodes.len());
    while let Some(std::cmp::Reverse(i)) = ready.pop() {
        out.push(i);
        for &d in &dependents[i] {
            waiting[d] -= 1;
            if waiting[d] == 0 {
                ready.push(std::cmp::Reverse(d));
            }
        }
    }
    if out.len() < nodes.len() {
        let mut placed = vec![false; nodes.len()];
        for &i in &out {
            placed[i] = true;
        }
        out.extend((0..nodes.len()).filter(|&i| !placed[i]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(nodes: &[(&'static str, Vec<&'static str>)]) -> Vec<&'static str> {
        order(nodes).into_iter().map(|i| nodes[i].0).collect()
    }

    #[test]
    fn dependencies_first_then_declaration_order() {
        let nodes = vec![
            ("deploy", vec!["test", "lint"]),
            ("lint", vec![]),
            ("build", vec![]),
            ("test", vec!["build"]),
        ];
        assert_eq!(keys(&nodes), ["lint", "build", "test", "deploy"]);
    }

    #[test]
    fn unknown_dependencies_and_cycles_do_not_lose_nodes() {
        let nodes = vec![
            ("a", vec!["gone"]),
            ("b", vec!["c"]),
            ("c", vec!["b"]),
            ("d", vec!["a"]),
        ];
        assert_eq!(keys(&nodes), ["a", "d", "b", "c"]);
    }
}
