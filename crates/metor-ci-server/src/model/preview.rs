//! Each job's place in line, for previews (D295). Reads only, and stores nothing.

use std::collections::HashMap;

use chrono::{TimeDelta, Utc};
use metor_ci_types::api::{Place, PreviewJob};
use metor_ci_types::codes::Code;
use metor_ci_types::spec::{SpecJob, SpecOutput};
use metor_ci_types::{
    Object, ProjectId, Queue, Runner, RunnerSelector, ValidationError, Violation,
};
use serde_json::Value as Json;
use sqlx::PgConnection;

use crate::db::{ObjectQueries, sql};
use crate::error::{Result, ServerError};

/// The jobs waiting for a runner with one selector, and the runners that could take them.
struct Line {
    /// By position in [`Lines::runners`].
    takers: Vec<bool>,
    waiting: u32,
}

/// The pending jobs and online runners, as a new job would find them.
struct Lines {
    /// Each online runner, with how many jobs it is working on.
    runners: Vec<(Runner, u32)>,
    /// By selector, as JSON text.
    lines: HashMap<String, Line>,
    /// Each queue named so far, with the entries and slots earlier jobs of the preview took.
    queues: HashMap<String, (Object<Queue>, u32, u32)>,
}

fn corrupt(e: serde_json::Error) -> ServerError {
    ServerError::api(Code::DbCorruptPayload, e.to_string())
}

fn takers(runners: &[(Runner, u32)], selector: &RunnerSelector) -> Vec<bool> {
    let matches = |(r, _): &(Runner, u32)| selector.matches(&r.metadata);
    runners.iter().map(matches).collect()
}

impl Lines {
    async fn load(conn: &mut PgConnection, stale_after: TimeDelta) -> Result<Self> {
        let busy: HashMap<i64, i64> = sqlx::query_as::<_, (i64, i64)>(sql::JOBS_PER_RUNNER)
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect();
        let now = Utc::now();
        let mut runners = Vec::new();
        let rows: Vec<(i64, Json)> = sqlx::query_as(sql::ALL_RUNNERS)
            .fetch_all(&mut *conn)
            .await?;
        for (id, payload) in rows {
            let runner: Runner = serde_json::from_value(payload).map_err(corrupt)?;
            if runner.is_online(now, stale_after) {
                let running = busy.get(&id).copied().unwrap_or_default();
                runners.push((runner, u32::try_from(running).unwrap_or(u32::MAX)));
            }
        }
        let mut lines = HashMap::new();
        let pending: Vec<(Json, i64)> = sqlx::query_as(sql::PENDING_BY_SELECTOR)
            .fetch_all(&mut *conn)
            .await?;
        for (selector, n) in pending {
            let selector: RunnerSelector = serde_json::from_value(selector).map_err(corrupt)?;
            let line = Line {
                takers: takers(&runners, &selector),
                waiting: u32::try_from(n).unwrap_or(u32::MAX),
            };
            lines.insert(Self::key(&selector)?, line);
        }
        Ok(Self {
            runners,
            lines,
            queues: HashMap::new(),
        })
    }

    fn key(selector: &RunnerSelector) -> Result<String> {
        serde_json::to_string(selector).map_err(corrupt)
    }

    /// Where a job with `selector` would wait for a runner: behind every pending job that some
    /// runner it could run on could also take, since runners claim the oldest first. With `join`
    /// it counts for the jobs after it.
    fn runner_place(&mut self, selector: &RunnerSelector, join: bool) -> Result<Place> {
        let key = Self::key(selector)?;
        let mine = match self.lines.get(&key) {
            Some(line) => line.takers.clone(),
            None => takers(&self.runners, selector),
        };
        let ahead = self
            .lines
            .values()
            .filter(|l| l.takers.iter().zip(&mine).any(|(a, b)| *a && *b))
            .fold(0u32, |n, l| n.saturating_add(l.waiting));
        let matching: Vec<u32> = self
            .runners
            .iter()
            .zip(&mine)
            .filter(|(_, m)| **m)
            .map(|((_, running), _)| *running)
            .collect();
        if join {
            let line = self.lines.entry(key).or_insert(Line {
                takers: mine,
                waiting: 0,
            });
            line.waiting = line.waiting.saturating_add(1);
        }
        if matching.is_empty() {
            return Ok(Place::NoRunner);
        }
        Ok(Place::Runner {
            position: ahead.saturating_add(1),
            runners: u32::try_from(matching.len()).unwrap_or(u32::MAX),
            running: matching.iter().fold(0u32, |n, r| n.saturating_add(*r)),
        })
    }

    async fn place(
        &mut self,
        conn: &mut PgConnection,
        project: ProjectId,
        job: &SpecJob,
        join: bool,
    ) -> Result<Place> {
        let Some(r) = &job.job.queue else {
            return self.runner_place(&job.job.runner_selector, join);
        };
        let name = r.to_string();
        if !self.queues.contains_key(&name) {
            let queue = conn.find_ref_in::<Queue>(Some(project), r).await?;
            let queue = queue.ok_or_else(|| {
                let v = Violation::new("/queue", Code::UnknownQueue, format!("no queue {r}"));
                ServerError::from(ValidationError::from(v))
            })?;
            self.queues.insert(name.clone(), (queue, 0, 0));
        }
        let Some((queue, entries, slots)) = self.queues.get_mut(&name) else {
            return Err(ServerError::api(Code::Internal, "the queue was just added"));
        };
        let held = u32::try_from(queue.spec.active.len()).unwrap_or(u32::MAX);
        let active = held.saturating_add(*slots);
        // A free slot lets it straight through to wait for a runner.
        if queue.spec.admits_directly() && *entries == 0 && active < queue.spec.concurrency {
            *slots += u32::from(join);
            return self.runner_place(&job.job.runner_selector, join);
        }
        let waiting = u32::try_from(queue.spec.entries.len()).unwrap_or(u32::MAX);
        let position = waiting.saturating_add(*entries).saturating_add(1);
        *entries += u32::from(join);
        Ok(Place::Queue {
            queue: queue.id,
            name: queue.name.clone(),
            position,
            active,
        })
    }
}

/// Where each job of `output` would stand if it were created now. Jobs that start now stand
/// behind those before them.
pub(super) async fn places(
    conn: &mut PgConnection,
    project: ProjectId,
    output: &SpecOutput,
    stale_after: TimeDelta,
) -> Result<Vec<PreviewJob>> {
    fn flatten<'a>(
        jobs: &'a [SpecJob],
        parent: Option<u32>,
        stage: Option<&'a str>,
        out: &mut Vec<(&'a SpecJob, Option<u32>, Option<&'a str>)>,
    ) {
        for j in jobs {
            // A stage's child jobs belong to it too.
            let stage = j.stage.as_deref().or(stage);
            out.push((j, parent, stage));
            flatten(&j.children, Some(j.key), stage, out);
        }
    }
    let mut all = Vec::new();
    flatten(&output.jobs, None, None, &mut all);
    let mut lines = Lines::load(conn, stale_after).await?;
    let mut out = Vec::with_capacity(all.len());
    for (j, parent, stage) in all {
        let starts_now = j.after.is_empty() && j.job.depends_on.is_empty();
        let place = match j.job.gate {
            Some(_) => None,
            None => Some(lines.place(conn, project, j, starts_now).await?),
        };
        out.push(PreviewJob {
            key: j.key,
            name: j.job.name.clone().unwrap_or_else(|| "job".into()),
            parent,
            after: j.after.clone(),
            stage: stage.map(str::to_owned),
            starts_now,
            place,
        });
    }
    Ok(out)
}
