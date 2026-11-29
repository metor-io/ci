//! The neighbourhood of a job (D73, plan 08 §5.4): its dependencies, dependents, parent and
//! children, a few hops out.

use std::collections::{BTreeMap, HashSet, VecDeque};

use metor_ci_client::{Client, Error};
use metor_ci_types::api::{JobFilter, Order, PageParams, Ref};
use metor_ci_types::{Job, JobId, Object};

/// The most jobs a neighbourhood holds; past it the walk stops and says so.
pub const MAX_JOBS: usize = 200;

/// How one job relates to another in a neighbourhood.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Link {
    /// `to` lists `from` in its `depends_on`.
    DependsOn,
    /// `from` is `to`'s parent.
    Parent,
}

/// The jobs around an anchor.
#[derive(Clone, Debug, Default)]
pub struct Neighbourhood {
    pub jobs: BTreeMap<JobId, Object<Job>>,
    /// The walk stopped at [`MAX_JOBS`].
    pub truncated: bool,
}

impl Neighbourhood {
    /// The links between the jobs held, as `(from, to, link)`: from a dependency to its
    /// dependent and from a parent to its child.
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

    /// Adds or updates jobs from a live watch, while there is room.
    pub fn merge(&mut self, jobs: impl IntoIterator<Item = Object<Job>>) {
        for job in jobs {
            let room = self.jobs.len() < MAX_JOBS;
            match self.jobs.get(&job.id) {
                Some(held) if held.version >= job.version => {}
                Some(_) => {
                    self.jobs.insert(job.id, job);
                }
                None if room => {
                    self.jobs.insert(job.id, job);
                }
                None => self.truncated = true,
            }
        }
    }

    /// Walks out from `anchor` breadth first, `hops` deep.
    // The client's `Error` is large by design.
    #[allow(clippy::result_large_err)]
    pub async fn fetch(client: &Client, anchor: JobId, hops: u8) -> Result<Self, Error> {
        let api = client.jobs();
        let mut out = Self::default();
        let first = api.get(Ref::Id(anchor)).await?;
        out.jobs.insert(anchor, first);
        let mut queue = VecDeque::from([(anchor, 0u8)]);
        let mut expanded = HashSet::new();
        let page = PageParams {
            limit: Some(MAX_JOBS as u32),
            after: None,
            order: Some(Order::Asc),
        };
        while let Some((id, depth)) = queue.pop_front() {
            if depth >= hops || !expanded.insert(id) {
                continue;
            }
            let Some(job) = out.jobs.get(&id).cloned() else {
                continue;
            };
            let mut found: Vec<Object<Job>> = Vec::new();
            let upstream = job.spec.depends_on.iter().copied().chain(job.spec.parent);
            for up in upstream {
                if !out.jobs.contains_key(&up) {
                    match api.get(Ref::Id(up)).await {
                        Ok(job) => found.push(job),
                        // A deleted dependency or parent is just absent.
                        Err(e) if e.is_not_found() => {}
                        Err(e) => return Err(e),
                    }
                }
            }
            for filter in [
                JobFilter {
                    depends_on: Some(id),
                    ..Default::default()
                },
                JobFilter {
                    parent: Some(id),
                    ..Default::default()
                },
            ] {
                found.extend(api.list(&filter, &page).await?.items);
            }
            for job in found {
                if out.jobs.contains_key(&job.id) {
                    continue;
                }
                if out.jobs.len() >= MAX_JOBS {
                    out.truncated = true;
                    return Ok(out);
                }
                queue.push_back((job.id, depth + 1));
                out.jobs.insert(job.id, job);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;

    use super::*;

    fn job(id: i64, version: i64, deps: &[i64], parent: Option<i64>) -> Object<Job> {
        Object {
            id: JobId(id),
            name: format!("j{id}"),
            version,
            created_at: DateTime::default(),
            updated_at: DateTime::default(),
            derived: Default::default(),
            spec: Job {
                tasks: vec![],
                state: Default::default(),
                depends_on: deps.iter().map(|d| JobId(*d)).collect(),
                parent: parent.map(JobId),
                queue: None,
                queue_entry: None,
                enqueued_at: None,
                trigger: None,
                created_by: None,
                runner_selector: Default::default(),
                allow_failure: false,
            },
        }
    }

    #[test]
    fn links_cover_only_held_jobs() {
        let mut n = Neighbourhood::default();
        n.merge([
            job(1, 1, &[], None),
            job(2, 1, &[1, 9], Some(1)),
            job(3, 1, &[2], None),
        ]);
        let mut links = n.links();
        links.sort_by_key(|(from, to, _)| (from.0, to.0));
        assert_eq!(
            links,
            [
                (JobId(1), JobId(2), Link::DependsOn),
                (JobId(1), JobId(2), Link::Parent),
                (JobId(2), JobId(3), Link::DependsOn),
            ]
        );
    }

    #[test]
    fn merging_keeps_newer_versions_and_respects_the_cap() {
        let mut n = Neighbourhood::default();
        n.merge([job(1, 5, &[], None)]);
        n.merge([job(1, 3, &[7], None)]);
        assert!(n.jobs[&JobId(1)].spec.depends_on.is_empty());
        n.merge((2..=MAX_JOBS as i64 + 5).map(|id| job(id, 1, &[], None)));
        assert_eq!(n.jobs.len(), MAX_JOBS);
        assert!(n.truncated);
    }
}
