//! A job's family: what `GET /jobs/{id}/family` returned, kept live by two
//! watches. One watches every member by id. The other watches for jobs linked to a Down member,
//! which are new children and dependents.

use std::collections::{BTreeMap, BTreeSet};

use metor_ci_types::api::{JobFamily, JobFilter, MAX_FAMILY};
use metor_ci_types::{Job, JobId, Object};

/// How one job relates to another in a family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Link {
    /// `to` lists `from` in its `depends_on`.
    DependsOn,
    /// `from` is `to`'s parent.
    Parent,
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
}

impl From<JobFamily> for Family {
    fn from(f: JobFamily) -> Self {
        Self {
            root: f.root,
            jobs: f.jobs.into_iter().map(|j| (j.id, j)).collect(),
            down: f.down.into_iter().collect(),
            truncated: f.truncated,
        }
    }
}

impl Family {
    /// The links between members, as `(from, to, link)`: from a dependency to its dependent and
    /// from a parent to its child.
    pub fn links(&self) -> Vec<(JobId, JobId, Link)> {
        let mut links = Vec::new();
        for job in self.jobs.values() {
            for dep in &job.spec.depends_on {
                if self.jobs.contains_key(dep) {
                    links.push((*dep, job.id, Link::DependsOn));
                }
            }
            if let Some(parent) = job.spec.parent
                && self.jobs.contains_key(&parent)
            {
                links.push((parent, job.id, Link::Parent));
            }
        }
        links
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
