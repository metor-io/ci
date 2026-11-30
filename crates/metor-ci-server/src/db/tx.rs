//! Write transactions over `objects` and `events`.
//!
//! [`Tx`] is a thin wrapper around a sqlx Postgres transaction that knows how objects and events
//! are stored but nothing about any particular object type. Writes run immediately; every
//! version-bumping write also appends its event, and [`Tx::commit`] sends one `NOTIFY` for the
//! highest sequence number written.

use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Utc};
use metor_ci_types::api::ApiError;
use metor_ci_types::codes::Code;
use metor_ci_types::{Object, ObjectType, ProjectId, Spec};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use super::convert::{ConvertError, ObjectRow, event_payload, prev_state_of};
use super::sql;
use crate::error::{Result, ServerError};

const MAX_ATTEMPTS: u32 = 4;

/// Row-level lock mode for [`Tx::lock`] and [`Tx::lock_many`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockMode {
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
            Self::Share => sql::LOCK_OBJECT_SHARE,
            Self::NoKeyUpdate => sql::LOCK_OBJECT_NO_KEY_UPDATE,
            Self::Update => sql::LOCK_OBJECT_UPDATE,
        }
    }

    fn lock_many_sql(self) -> &'static str {
        match self {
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
        })
    }

    /// Returns the underlying connection, for reads and type-specific statements.
    pub fn conn(&mut self) -> &mut PgConnection {
        &mut self.txn
    }

    /// Notifies watchers of the highest sequence number written, if any, and commits.
    pub async fn commit(mut self) -> Result<()> {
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
        let payload = serde_json::to_value(spec).map_err(ConvertError::Payload)?;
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
        let payload = serde_json::to_value(build(seq)).map_err(ConvertError::Payload)?;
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
        self.event(seq, T::TYPE, id, "delete", None, Some(prev_state))
            .await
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
