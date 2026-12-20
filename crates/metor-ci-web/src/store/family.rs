//! A job's family: what `GET /jobs/{id}/family` returned, kept live by two
//! watches. One watches every member by id. The other watches for jobs linked to a Down member,
//! which are new children and dependents.

use std::collections::{BTreeMap, BTreeSet};

use metor_ci_types::api::{JobFamily, JobFilter, MAX_FAMILY};
use metor_ci_types::spec::SpecRunRef;
use metor_ci_types::{Job, JobId, JobStateKind, Object, TaskCounts};

/// How one job relates to another in a family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Link {
    /// `to` lists `from` in its `depends_on`.
    DependsOn,
    /// `from` is `to`'s parent.
    Parent,
}

/// Where a job sits in the job list (D174).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// The root and its descendants.
    Tree,
    /// Jobs below the root that depend on a member without being its descendant, and their
    /// children.
    Dependents,
    /// Upstream context: what the tree depends on.
    Upstream,
}

/// One row of the job list: a member, how deep it nests under its parent, and its group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub id: JobId,
    pub depth: usize,
    pub group: Group,
}

/// The jobs of one family.
#[derive(Clone, Debug, PartialEq)]
pub struct Family {
    pub root: JobId,
    pub jobs: BTreeMap<JobId, Object<Job>>,
    /// The members reached walking down from the root; the rest are upstream context, whose
    /// new children and dependents don't join.
    pub down: BTreeSet<JobId>,
    /// The family outgrew [`MAX_FAMILY`].
    pub truncated: bool,
    /// The spec run whose jobs these are, when the family is a whole run (D192). Every
    /// top-level job of a run then belongs to the tree.
    pub run: Option<SpecRunRef>,
}

impl From<JobFamily> for Family {
    fn from(f: JobFamily) -> Self {
        Self {
            root: f.root,
            jobs: f.jobs.into_iter().map(|j| (j.id, j)).collect(),
            down: f.down.into_iter().collect(),
            truncated: f.truncated,
            run: None,
        }
    }
}

impl Family {
    /// The links between members, as `(from, to, link)`: from a dependency to its dependent and
    /// from a parent to its child.
    ///
    /// A child that depends on another member gets no parent link: its dependencies already tie
    /// it into the family, and a parent's link to every child would cross most of the graph
    /// (D274).
    pub fn links(&self) -> Vec<(JobId, JobId, Link)> {
        let mut links = Vec::new();
        for job in self.jobs.values() {
            let before = links.len();
            for dep in &job.spec.depends_on {
                if self.jobs.contains_key(dep) {
                    links.push((*dep, job.id, Link::DependsOn));
                }
            }
            if let Some(parent) = job.spec.parent
                && links.len() == before
                && self.jobs.contains_key(&parent)
            {
                links.push((parent, job.id, Link::Parent));
            }
        }
        links
    }

    /// Whether `job` is one of the run's jobs, when the family is a run. Its optional gates and
    /// their jobs are members too, but outside it (D288).
    pub fn in_run(&self, job: &Job) -> bool {
        self.run.is_none() || job.spec_run.is_some()
    }

    /// The gates waiting for a submission, the required ones first.
    pub fn open_gates(&self) -> Vec<&Object<Job>> {
        let mut gates: Vec<&Object<Job>> = self
            .jobs
            .values()
            .filter(|j| j.spec.state.kind() == JobStateKind::AwaitingInput)
            .collect();
        gates.sort_by_key(|j| j.spec.is_optional_gate());
        gates
    }

    /// The members whose parent is `id`, by id.
    pub fn children(&self, id: JobId) -> impl Iterator<Item = &Object<Job>> {
        self.jobs
            .values()
            .filter(move |j| j.spec.parent == Some(id))
    }

    /// `id`'s ancestors in the family, the root first.
    pub fn ancestors(&self, id: JobId) -> Vec<&Object<Job>> {
        let mut chain = Vec::new();
        let mut at = self.jobs.get(&id).and_then(|j| j.spec.parent);
        while let Some(parent) = at.and_then(|p| self.jobs.get(&p)) {
            if chain.len() > self.jobs.len() {
                break;
            }
            chain.push(parent);
            at = parent.spec.parent;
        }
        chain.reverse();
        chain
    }

    /// The task counts of `id` and every descendant in the family.
    pub fn subtree_counts(&self, id: JobId) -> TaskCounts {
        let mut stack = vec![id];
        let mut counts = TaskCounts::default();
        let mut seen = BTreeSet::new();
        while let Some(at) = stack.pop() {
            if !seen.insert(at) {
                continue;
            }
            let Some(job) = self.jobs.get(&at) else {
                continue;
            };
            counts += job.spec.task_counts();
            stack.extend(self.children(at).map(|c| c.id));
        }
        counts
    }

    /// The members in job list order: the root's tree depth-first, then dependents that aren't
    /// descendants, then upstream context, each subtree under its parent.
    pub fn places(&self) -> Vec<Place> {
        let mut places = Vec::with_capacity(self.jobs.len());
        let mut seen = BTreeSet::new();
        let mut walk = |start: JobId, group: Group, places: &mut Vec<Place>| {
            let mut stack = vec![(start, 0)];
            while let Some((id, depth)) = stack.pop() {
                if !seen.insert(id) {
                    continue;
                }
                places.push(Place { id, depth, group });
                let children: Vec<JobId> = self.children(id).map(|c| c.id).collect();
                stack.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
            }
        };
        if self.run.is_some() {
            // A run's top-level jobs are its tree, in the order they were created.
            let tops: Vec<JobId> = self
                .jobs
                .values()
                .filter(|j| self.in_run(&j.spec))
                .filter(|j| j.spec.parent.is_none_or(|p| !self.jobs.contains_key(&p)))
                .map(|j| j.id)
                .collect();
            for top in tops {
                walk(top, Group::Tree, &mut places);
            }
        } else if self.jobs.contains_key(&self.root) {
            walk(self.root, Group::Tree, &mut places);
        }
        // Start each remaining subtree at its top: a job whose parent isn't a member.
        for (group, down) in [(Group::Dependents, true), (Group::Upstream, false)] {
            let tops: Vec<JobId> = self
                .jobs
                .values()
                .filter(|j| self.down.contains(&j.id) == down)
                .filter(|j| j.spec.parent.is_none_or(|p| !self.jobs.contains_key(&p)))
                .map(|j| j.id)
                .collect();
            for top in tops {
                walk(top, group, &mut places);
            }
        }
        // Anything left has a parent chain outside the walks above.
        for &id in self.jobs.keys() {
            if !seen.contains(&id) {
                let group = if self.down.contains(&id) {
                    Group::Dependents
                } else {
                    Group::Upstream
                };
                places.push(Place {
                    id,
                    depth: 0,
                    group,
                });
                seen.insert(id);
            }
        }
        places
    }

    /// The watch on every member.
    pub fn members_filter(&self) -> JobFilter {
        JobFilter {
            ids: Some(self.jobs.keys().copied().collect()),
            ..JobFilter::default()
        }
    }

    /// The watch for new children and dependents of Down members.
    pub fn linked_filter(&self) -> JobFilter {
        JobFilter {
            linked_to: Some(self.down.iter().copied().collect()),
            ..JobFilter::default()
        }
    }

    /// Folds in jobs from the watches: newer versions of members replace them, and a job linked
    /// to a Down member joins Down, while there is room. Returns whether membership changed, so
    /// the watches need their filters updated.
    pub fn merge(&mut self, jobs: impl IntoIterator<Item = Object<Job>>) -> bool {
        let mut joined = false;
        for job in jobs {
            match self.jobs.get(&job.id) {
                Some(held) if held.version >= job.version => {}
                Some(_) => {
                    self.jobs.insert(job.id, job);
                }
                None => {
                    let linked = job.spec.parent.is_some_and(|p| self.down.contains(&p))
                        || job.spec.depends_on.iter().any(|d| self.down.contains(d));
                    if !linked {
                        continue;
                    }
                    if self.jobs.len() >= MAX_FAMILY {
                        self.truncated = true;
                        continue;
                    }
                    self.down.insert(job.id);
                    self.jobs.insert(job.id, job);
                    joined = true;
                }
            }
        }
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metor_ci_types::JobState;

    fn job(id: i64, parent: Option<i64>, deps: &[i64], version: i64) -> Object<Job> {
        let spec = Job {
            gate: None,
            parent: parent.map(JobId),
            depends_on: deps.iter().copied().map(JobId).collect(),
            state: JobState::Pending,
            ..serde_json::from_value(serde_json::json!({"tasks": []})).unwrap()
        };
        Object {
            project: None,
            id: JobId(id),
            name: format!("j{id}"),
            version,
            created_at: Default::default(),
            updated_at: Default::default(),
            derived: Default::default(),
            spec,
        }
    }

    fn family(jobs: Vec<Object<Job>>, down: &[i64]) -> Family {
        Family {
            root: JobId(1),
            jobs: jobs.into_iter().map(|j| (j.id, j)).collect(),
            down: down.iter().copied().map(JobId).collect(),
            truncated: false,
            run: None,
        }
    }

    #[test]
    fn places_list_the_tree_then_dependents_then_upstream() {
        // 9 is upstream of the root 1; 2 and 3 are its children, 4 is 2's; 5 depends on 1 and
        // 6 is 5's child.
        let f = family(
            vec![
                job(1, None, &[9], 1),
                job(2, Some(1), &[], 1),
                job(3, Some(1), &[], 1),
                job(4, Some(2), &[], 1),
                job(5, None, &[1], 1),
                job(6, Some(5), &[], 1),
                job(9, None, &[], 1),
            ],
            &[1, 2, 3, 4, 5, 6],
        );
        let places: Vec<_> = f
            .places()
            .into_iter()
            .map(|p| (p.id.0, p.depth, p.group))
            .collect();
        assert_eq!(
            places,
            [
                (1, 0, Group::Tree),
                (2, 1, Group::Tree),
                (4, 2, Group::Tree),
                (3, 1, Group::Tree),
                (5, 0, Group::Dependents),
                (6, 1, Group::Dependents),
                (9, 0, Group::Upstream),
            ]
        );
        let ancestors: Vec<_> = f.ancestors(JobId(4)).iter().map(|j| j.id.0).collect();
        assert_eq!(ancestors, [1, 2]);
        assert!(f.ancestors(JobId(1)).is_empty());
    }

    #[test]
    fn a_run_lists_every_top_level_job_in_its_tree() {
        let mut f = family(
            vec![
                job(1, None, &[], 1),
                job(2, Some(1), &[], 1),
                job(3, None, &[1], 1),
            ],
            &[1, 2, 3],
        );
        let run = SpecRunRef {
            spec: metor_ci_types::JobSpecId(7),
            revision: 1,
            number: 1,
        };
        f.run = Some(run);
        for job in f.jobs.values_mut() {
            job.spec.spec_run = Some(run);
        }
        // An optional gate on the run is a member outside it.
        f.jobs.insert(JobId(4), job(4, None, &[3], 1));
        f.down.insert(JobId(4));
        let places: Vec<_> = f
            .places()
            .into_iter()
            .map(|p| (p.id.0, p.depth, p.group))
            .collect();
        assert_eq!(
            places,
            [
                (1, 0, Group::Tree),
                (2, 1, Group::Tree),
                (3, 0, Group::Tree),
                (4, 0, Group::Dependents),
            ]
        );
    }

    #[test]
    fn subtree_counts_sum_descendants() {
        let with_tasks = |mut j: Object<Job>, n: usize| {
            j.spec.tasks = (0..n)
                .map(|i| {
                    serde_json::from_value(serde_json::json!({
                        "id": format!("t{i}"), "cmds": [], "state": {"state": "pending"}
                    }))
                    .unwrap()
                })
                .collect();
            j
        };
        let f = family(
            vec![
                with_tasks(job(1, None, &[], 1), 2),
                with_tasks(job(2, Some(1), &[], 1), 3),
                with_tasks(job(3, Some(2), &[], 1), 1),
                with_tasks(job(4, None, &[1], 1), 5),
            ],
            &[1, 2, 3, 4],
        );
        assert_eq!(f.subtree_counts(JobId(1)).total(), 6);
        assert_eq!(f.subtree_counts(JobId(2)).pending, 4);
        assert_eq!(f.subtree_counts(JobId(4)).total(), 5);
    }

    #[test]
    fn new_children_and_dependents_of_down_members_join() {
        // 1 is the root, 2 its child; 9 is upstream context.
        let mut f = Family {
            root: JobId(1),
            jobs: [
                job(1, None, &[9], 1),
                job(2, Some(1), &[], 1),
                job(9, None, &[], 1),
            ]
            .into_iter()
            .map(|j| (j.id, j))
            .collect(),
            down: [JobId(1), JobId(2)].into_iter().collect(),
            truncated: false,
            run: None,
        };
        assert!(
            !f.merge([job(2, Some(1), &[], 1)]),
            "an old version changes nothing"
        );
        assert!(!f.merge([job(2, Some(1), &[], 3)]));
        assert_eq!(f.jobs[&JobId(2)].version, 3);
        // A new dependent of upstream context isn't family.
        assert!(!f.merge([job(10, None, &[9], 1)]));
        assert!(f.merge([job(11, Some(2), &[], 1), job(12, None, &[1], 1)]));
        assert!(f.down.contains(&JobId(11)) && f.down.contains(&JobId(12)));
        assert_eq!(f.linked_filter().linked_to.unwrap().len(), 4);
        assert_eq!(f.members_filter().ids.unwrap().len(), 5);
    }
}
