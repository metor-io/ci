//! Write transactions over `objects` and `events`.
//!
//! [`Tx`] is a thin wrapper around a sqlx Postgres transaction that knows how objects and events
//! are stored but nothing about any particular object type. Writes run immediately; every
//! version-bumping write also appends its event, and [`Tx::commit`] sends one `NOTIFY` for the
//! highest sequence number written.

use std::collections::BTreeSet;
use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Utc};
use metor_ci_types::api::ApiError;
use metor_ci_types::codes::Code;
use metor_ci_types::spec::{JobSpec, LastRun};
use metor_ci_types::{Job, JobStateKind, Object, ObjectType, ProjectId, Spec, TaskCounts};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use super::convert::{ConvertError, ObjectRow, event_payload, prev_state_of};
use super::sql;
use crate::error::{Result, ServerError};

const MAX_ATTEMPTS: u32 = 4;

/// Row-level lock mode for [`Tx::lock`] and [`Tx::lock_many`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockMode {
    /// `FOR KEY SHARE`: prevents deletes only, so updates go on (a reference held while
    /// writing something that points at the row).
    KeyShare,
    /// `FOR SHARE`: prevents concurrent updates or deletes while allowing other shared locks.
    Share,
    /// `FOR NO KEY UPDATE`: serializes payload updates while allowing `FOR KEY SHARE` FKs.
    NoKeyUpdate,
    /// `FOR UPDATE`: exclusive row lock used before deletes.
    Update,
}

impl LockMode {
    fn lock_one_sql(self) -> &'static str {
        match self {
            Self::KeyShare => sql::LOCK_OBJECT_KEY_SHARE,
            Self::Share => sql::LOCK_OBJECT_SHARE,
            Self::NoKeyUpdate => sql::LOCK_OBJECT_NO_KEY_UPDATE,
            Self::Update => sql::LOCK_OBJECT_UPDATE,
        }
    }

    fn lock_many_sql(self) -> &'static str {
        match self {
            Self::KeyShare => sql::LOCK_MANY_KEY_SHARE,
            Self::Share => sql::LOCK_MANY_SHARE,
            Self::NoKeyUpdate => sql::LOCK_MANY_NO_KEY_UPDATE,
            Self::Update => sql::LOCK_MANY_UPDATE,
        }
    }
}

/// Runs `f` in a fresh transaction, retrying on deadlocks and serialization failures.
///
/// `f` must call [`Tx::commit`] itself.
pub async fn with_retry<R, F, Fut>(pool: &PgPool, mut f: F) -> Result<R>
where
    F: FnMut(Tx) -> Fut,
    Fut: Future<Output = Result<R>> + Send,
{
    let mut attempt = 1;
    loop {
        let tx = Tx::begin(pool).await?;
        match f(tx).await {
            Err(e) if e.is_retryable() && attempt < MAX_ATTEMPTS => {
                let ms = rand::random_range(5..50) * u64::from(attempt);
                tracing::debug!(attempt, error = %e, "retrying transaction");
                tokio::time::sleep(Duration::from_millis(ms)).await;
                attempt += 1;
            }
            Err(e) if e.is_retryable() => {
                return Err(ServerError::api(
                    Code::Unavailable,
                    "too much contention; retry",
                ));
            }
            other => return other,
        }
    }
}

/// A write transaction over `objects` and `events`.
///
/// Dropping a `Tx` without calling [`commit`](Self::commit) rolls it back.
pub struct Tx {
    txn: Transaction<'static, Postgres>,
    /// The server clock, read once per transaction.
    pub now: DateTime<Utc>,
    /// Whether the transaction has an xid yet; see [`Self::next_seq`].
    has_xid: bool,
    /// The highest event seq written so far.
    max_seq: Option<i64>,
    /// The highest id locked in ascending order, for the debug lock-order check.
    locked_max: i64,
    /// Jobs whose tasks may have changed, or the parents of deleted ones, whose roots get
    /// their subtree counts recomputed at commit (D178).
    jobs_written: BTreeSet<i64>,
    /// Specs with a run whose jobs were written, whose `last_run` is refreshed at commit
    /// (D224).
    spec_runs_written: BTreeSet<i64>,
}

impl std::fmt::Debug for Tx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tx")
            .field("now", &self.now)
            .field("max_seq", &self.max_seq)
            .finish_non_exhaustive()
    }
}

impl Tx {
    /// Begins a new write transaction on `pool`.
    pub async fn begin(pool: &PgPool) -> Result<Self> {
        Ok(Self {
            txn: pool.begin().await?,
            now: Utc::now(),
            has_xid: false,
            max_seq: None,
            locked_max: 0,
            jobs_written: BTreeSet::new(),
            spec_runs_written: BTreeSet::new(),
        })
    }

    /// Returns the underlying connection, for reads and type-specific statements.
    pub fn conn(&mut self) -> &mut PgConnection {
        &mut self.txn
    }

    /// Brings the subtree counts of the root jobs written under up to date, notifies watchers
    /// of the highest sequence number written, if any, and commits.
    pub async fn commit(mut self) -> Result<()> {
        self.roll_up().await?;
        self.refresh_last_runs().await?;
        if let Some(seq) = self.max_seq {
            sqlx::query(sql::NOTIFY_EVENTS)
                .bind(seq.to_string())
                .execute(&mut *self.txn)
                .await?;
        }
        self.txn.commit().await?;
        Ok(())
    }

    /// Locks the `T` with `id`, failing with 404 if absent and with 409 `version_conflict` if
    /// `expected` is given and differs from its version.
    pub async fn lock<T: Spec>(
        &mut self,
        id: T::Id,
        mode: LockMode,
        expected: Option<i64>,
    ) -> Result<Object<T>> {
        let id: i64 = id.into();
        self.note_lock(id);
        let row = sqlx::query_as::<_, ObjectRow>(mode.lock_one_sql())
            .bind(id)
            .bind(T::TYPE.as_str())
            .fetch_optional(&mut *self.txn)
            .await?
            .ok_or_else(|| ServerError::not_found(format!("{} {id}", T::TYPE.as_str())))?;
        let version = row.version;
        let object = Object::<T>::try_from(row)?;
        match expected {
            Some(v) if v != version => Err(ApiError::new(
                Code::VersionConflict,
                format!("{} {id} is at version {version}", T::TYPE.as_str()),
            )
            .with_details(serde_json::json!({ "expected": v, "current": object }))
            .into()),
            _ => Ok(object),
        }
    }

    /// Locks the `T`s among `ids` in ascending id order in one statement.
    ///
    /// Ids that are missing or name another type are absent from the result.
    pub async fn lock_many<T: Spec>(
        &mut self,
        ids: &[i64],
        mode: LockMode,
    ) -> Result<Vec<Object<T>>> {
        let (Some(&first), Some(&last)) = (ids.iter().min(), ids.iter().max()) else {
            return Ok(Vec::new());
        };
        self.note_lock(first);
        self.locked_max = self.locked_max.max(last);
        let rows = sqlx::query_as::<_, ObjectRow>(mode.lock_many_sql())
            .bind(ids)
            .bind(T::TYPE.as_str())
            .fetch_all(&mut *self.txn)
            .await?;
        Ok(rows
            .into_iter()
            .map(Object::try_from)
            .collect::<Result<_, _>>()?)
    }

    /// Like [`lock_many`](Self::lock_many), but out of ascending order.
    ///
    /// A resulting deadlock (`40P01`) is retried by [`with_retry`].
    pub async fn lock_many_unordered<T: Spec>(
        &mut self,
        ids: &[i64],
        mode: LockMode,
    ) -> Result<Vec<Object<T>>> {
        let saved = self.locked_max;
        self.locked_max = 0;
        let objects = self.lock_many(ids, mode).await;
        self.locked_max = self.locked_max.max(saved);
        objects
    }

    /// Forgets the ids locked so far, for a write that goes on to lock rows it just inserted
    /// (such as a spec run creating a child after its parent).
    ///
    /// Newly inserted rows are invisible to other transactions until commit, so locking them again
    /// cannot deadlock. Any older row then locked out of order may, and is retried by
    /// [`with_retry`].
    pub fn restart_lock_order(&mut self) {
        self.locked_max = 0;
    }

    fn note_lock(&mut self, id: i64) {
        debug_assert!(
            id > self.locked_max || self.locked_max == 0,
            "lock order violated: {id} after {}",
            self.locked_max
        );
        self.locked_max = self.locked_max.max(id);
    }

    /// Inserts a new object and appends its `create` event. `project` must be set exactly for
    /// the types that belong to one ([`ObjectType::in_project`]).
    pub async fn insert<T: Spec>(
        &mut self,
        project: Option<ProjectId>,
        name: String,
        spec: &T,
    ) -> Result<Object<T>> {
        debug_assert_eq!(
            project.is_some(),
            T::TYPE.in_project(),
            "{:?} project",
            T::TYPE
        );
        let mut payload = serde_json::to_value(spec).map_err(ConvertError::Payload)?;
        self.note_spec_run(T::TYPE, &payload);
        let root = T::TYPE == ObjectType::Job && is_root(&payload);
        if root {
            // A new root has no descendants yet.
            let counts = task_counts(&own_task_states(&payload));
            set_subtree(&mut payload, counts);
        }
        let seq = self.next_seq().await?;
        let row = sqlx::query_as::<_, ObjectRow>(sql::INSERT_OBJECT)
            .bind(T::TYPE.as_str())
            .bind(&name)
            .bind(&payload)
            .bind(seq)
            .bind(project.map(|p| p.0))
            .fetch_optional(&mut *self.txn)
            .await?
            .ok_or_else(|| ServerError::api(Code::NotFound, "object vanished"))?;
        self.event(
            seq,
            T::TYPE,
            row.id,
            "create",
            Some(event_payload(&row)),
            None,
        )
        .await?;
        if T::TYPE == ObjectType::Job && !root {
            self.jobs_written.insert(row.id);
        }
        Ok(Object::try_from(row)?)
    }

    /// Replaces the name and spec of `old`, which must be locked, and appends its `update` event.
    pub async fn update<T: Spec>(
        &mut self,
        old: &Object<T>,
        name: String,
        spec: &T,
    ) -> Result<Object<T>> {
        self.update_at_seq(old, name, |_| spec.clone()).await
    }

    /// Like [`update`](Self::update), but builds the spec from the sequence number assigned to the
    /// update, which becomes the object's new version.
    pub async fn update_at_seq<T: Spec>(
        &mut self,
        old: &Object<T>,
        name: String,
        build: impl FnOnce(i64) -> T,
    ) -> Result<Object<T>> {
        let prev_state = prev_state_of(&old.spec)?;
        let id: i64 = old.id.into();
        let seq = self.next_seq().await?;
        let mut payload = serde_json::to_value(build(seq)).map_err(ConvertError::Payload)?;
        self.note_spec_run(T::TYPE, &payload);
        let root = T::TYPE == ObjectType::Job && is_root(&payload);
        if root {
            let mut states = own_task_states(&payload);
            let below: Vec<(Option<String>, i64)> = sqlx::query_as(sql::DESCENDANT_TASK_STATES)
                .bind(id)
                .fetch_all(&mut *self.txn)
                .await?;
            states.extend(below);
            set_subtree(&mut payload, task_counts(&states));
        }
        let row = sqlx::query_as::<_, ObjectRow>(sql::UPDATE_OBJECT)
            .bind(id)
            .bind(&name)
            .bind(&payload)
            .bind(seq)
            .fetch_optional(&mut *self.txn)
            .await?
            .ok_or_else(|| ServerError::api(Code::NotFound, "object vanished"))?;
        self.event(
            seq,
            T::TYPE,
            row.id,
            "update",
            Some(event_payload(&row)),
            Some(prev_state),
        )
        .await?;
        if T::TYPE == ObjectType::Job && !root {
            self.jobs_written.insert(row.id);
        }
        Ok(Object::try_from(row)?)
    }

    /// Deletes `old`, which must be locked, and appends its `delete` event.
    pub async fn delete<T: Spec>(&mut self, old: &Object<T>) -> Result<()> {
        let prev_state = prev_state_of(&old.spec)?;
        let id: i64 = old.id.into();
        let seq = self.next_seq().await?;
        sqlx::query(sql::DELETE_OBJECT)
            .bind(id)
            .execute(&mut *self.txn)
            .await?;
        // The deleted job's tasks leave its root's counts; its parent leads to that root.
        if T::TYPE == ObjectType::Job
            && let Some(parent) = serde_json::to_value(&old.spec)
                .ok()
                .and_then(|v| v.get("parent")?.as_i64())
        {
            self.jobs_written.insert(parent);
        }
        self.event(seq, T::TYPE, id, "delete", None, Some(prev_state))
            .await
    }

    /// Brings the subtree counts of the roots above the child jobs written up to date (D178).
    ///
    /// A root's own writes count its tree as they go, so only roots whose descendants changed
    /// are left; each is rewritten only if its counts moved. The roots are locked out of order,
    /// after their descendants: two writers meeting on one root wait for each other, and a
    /// deadlock with a cascade holding the root is retried by [`with_retry`].
    async fn roll_up(&mut self) -> Result<()> {
        let written = std::mem::take(&mut self.jobs_written);
        let mut roots = BTreeSet::new();
        for id in written {
            let top: Option<(i64, Option<i64>)> = sqlx::query_as(sql::TOP_OF_JOB)
                .bind(id)
                .fetch_optional(&mut *self.txn)
                .await?;
            if let Some((root, None)) = top {
                roots.insert(root);
            }
        }
        let roots: Vec<i64> = roots.into_iter().collect();
        for old in self
            .lock_many_unordered::<Job>(&roots, LockMode::NoKeyUpdate)
            .await?
        {
            let rows: Vec<(Option<String>, i64)> = sqlx::query_as(sql::SUBTREE_TASK_STATES)
                .bind(old.id.0)
                .fetch_all(&mut *self.txn)
                .await?;
            if old.spec.subtree != Some(task_counts(&rows)) {
                // The write counts the tree again, the same way.
                self.update(&old, old.name.clone(), &old.spec).await?;
            }
        }
        Ok(())
    }

    /// Notes the spec of a job payload that belongs to a spec run, for
    /// [`Self::refresh_last_runs`].
    fn note_spec_run(&mut self, ty: ObjectType, payload: &Value) {
        if ty == ObjectType::Job
            && let Some(spec) = payload.pointer("/spec_run/spec").and_then(Value::as_i64)
        {
            self.spec_runs_written.insert(spec);
        }
    }

    /// Brings the `last_run` of the specs whose run jobs were written up to date (D224). A spec
    /// is rewritten only if its newest run's number or state moved, so a watch sees one event
    /// per change. Specs locked after jobs, like [`Self::roll_up`]'s roots.
    async fn refresh_last_runs(&mut self) -> Result<()> {
        let specs: Vec<i64> = std::mem::take(&mut self.spec_runs_written)
            .into_iter()
            .collect();
        if specs.is_empty() {
            return Ok(());
        }
        for old in self
            .lock_many_unordered::<JobSpec>(&specs, LockMode::NoKeyUpdate)
            .await?
        {
            let last = self.last_run(old.id.0).await?;
            if old.spec.last_run != last {
                let mut spec = old.spec.clone();
                spec.last_run = last;
                self.update(&old, old.name.clone(), &spec).await?;
            }
        }
        Ok(())
    }

    /// The newest run of spec `id` and how it stands, if it has run.
    async fn last_run(&mut self, id: i64) -> Result<Option<LastRun>> {
        let row: Option<(i64, DateTime<Utc>, Value)> = sqlx::query_as(sql::LAST_SPEC_RUN)
            .bind(id)
            .fetch_optional(&mut *self.txn)
            .await?;
        let Some((number, created_at, jobs)) = row else {
            return Ok(None);
        };
        let ids: Vec<i64> = serde_json::from_value(jobs).unwrap_or_default();
        let states: Vec<(Option<String>, bool)> = sqlx::query_as(sql::JOB_STATES)
            .bind(&ids)
            .fetch_all(&mut *self.txn)
            .await?;
        let state = LastRun::state_of(
            states
                .into_iter()
                .filter_map(|(s, allowed)| Some((s?.parse::<JobStateKind>().ok()?, allowed))),
        );
        Ok(state.map(|state| LastRun {
            number: u64::try_from(number).unwrap_or_default(),
            state,
            created_at,
        }))
    }

    /// Allocates the next version / event sequence number.
    ///
    /// The transaction's xid is assigned before its first `nextval`. The watch horizon relies on
    /// this so that any sequence number held by an open transaction belongs to an xid visible to
    /// the horizon probe.
    async fn next_seq(&mut self) -> Result<i64> {
        if !self.has_xid {
            let _: i64 = sqlx::query_scalar(sql::ASSIGN_XID)
                .fetch_one(&mut *self.txn)
                .await?;
            self.has_xid = true;
        }
        let seq: i64 = sqlx::query_scalar(sql::NEXTVAL)
            .fetch_one(&mut *self.txn)
            .await?;
        self.max_seq = Some(seq);
        Ok(seq)
    }

    async fn event(
        &mut self,
        seq: i64,
        ty: ObjectType,
        id: i64,
        op: &str,
        payload: Option<Value>,
        prev_state: Option<Value>,
    ) -> Result<()> {
        sqlx::query(sql::INSERT_EVENT)
            .bind(seq)
            .bind(ty.as_str())
            .bind(id)
            .bind(op)
            .bind(payload)
            .bind(prev_state)
            .execute(&mut *self.txn)
            .await?;
        Ok(())
    }
}

/// Whether a job payload is a root job's: it has no parent.
fn is_root(payload: &Value) -> bool {
    payload.get("parent").is_none_or(Value::is_null)
}

/// A job payload's own task states, as `(state, 1)` rows, with allowed failures as `allowed`.
fn own_task_states(payload: &Value) -> Vec<(Option<String>, i64)> {
    payload
        .get("tasks")
        .and_then(Value::as_array)
        .map(|tasks| {
            tasks
                .iter()
                .map(|t| {
                    let state = t.pointer("/state/state").and_then(Value::as_str);
                    let allowed = t.get("allow_failure").and_then(Value::as_bool) == Some(true)
                        && matches!(state, Some("failed" | "cancelled"));
                    let state = if allowed { Some("allowed") } else { state };
                    (state.map(str::to_owned), 1)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Sets a root job payload's server-owned `subtree`.
fn set_subtree(payload: &mut Value, counts: TaskCounts) {
    if let Some(map) = payload.as_object_mut() {
        map.insert(
            "subtree".to_owned(),
            serde_json::to_value(counts).unwrap_or(Value::Null),
        );
    }
}

/// Task counts from `(state, count)` rows.
fn task_counts(rows: &[(Option<String>, i64)]) -> TaskCounts {
    let mut c = TaskCounts::default();
    for (state, n) in rows {
        let n = u32::try_from(*n).unwrap_or(u32::MAX);
        match state.as_deref() {
            Some("allowed") => c.allowed += n,
            Some("running") => c.running += n,
            Some("succeeded") => c.succeeded += n,
            Some("failed") => c.failed += n,
            Some("cancelled") => c.cancelled += n,
            Some("skipped") => c.skipped += n,
            _ => c.pending += n,
        }
    }
    c
}
