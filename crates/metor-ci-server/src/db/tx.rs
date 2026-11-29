//! Write transactions (plan 03 §4, D63).
//!
//! [`Tx`] is a thin wrapper around a Postgres transaction that knows how objects and events are
//! stored but nothing about any particular object type. Writes run immediately; every
//! version-bumping write also appends its event, and [`Tx::commit`] sends one `NOTIFY` for the
//! highest seq written.

use std::time::Duration;

use chrono::{DateTime, Utc};
use metor_ci_types::api::ApiError;
use metor_ci_types::codes::Code;
use metor_ci_types::{Object, ObjectType, Spec};
use sea_orm::sea_query::LockType;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    FromQueryResult, QueryFilter, QueryOrder, QuerySelect, TransactionTrait, Value as DbValue,
};
use serde_json::Value;

use super::convert::{ConvertError, event_payload, prev_state_of};
use super::entities::{DbObjectType, objects};
use super::{sql, stmt};
use crate::error::{Result, ServerError};

const MAX_ATTEMPTS: u32 = 4;

/// Runs `f` in a fresh transaction, retrying the whole thing on deadlocks and serialization
/// failures. `f` must call [`Tx::commit`] itself.
pub async fn with_retry<R, F, Fut>(db: &DatabaseConnection, mut f: F) -> Result<R>
where
    F: FnMut(Tx) -> Fut,
    Fut: Future<Output = Result<R>> + Send,
{
    let mut attempt = 1;
    loop {
        let tx = Tx::begin(db).await?;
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
    txn: DatabaseTransaction,
    /// The server clock, read once per transaction (D28).
    pub now: DateTime<Utc>,
    /// Whether the transaction has an xid yet; see [`Self::next_seq`].
    has_xid: bool,
    /// The highest event seq written so far.
    max_seq: Option<i64>,
    /// The highest id locked in ascending order, for the debug lock-order check.
    locked_max: i64,
}

impl Tx {
    pub async fn begin(db: &DatabaseConnection) -> Result<Self> {
        Ok(Self {
            txn: db.begin().await?,
            now: Utc::now(),
            has_xid: false,
            max_seq: None,
            locked_max: 0,
        })
    }

    /// The underlying transaction, for reads and type-specific statements.
    pub fn conn(&self) -> &DatabaseTransaction {
        &self.txn
    }

    /// Notifies watchers of the highest seq written, if any, and commits.
    pub async fn commit(self) -> Result<()> {
        if let Some(seq) = self.max_seq {
            self.txn
                .execute_raw(stmt(sql::NOTIFY_EVENTS, vec![seq.to_string().into()]))
                .await?;
        }
        self.txn.commit().await?;
        Ok(())
    }

    /// Locks the `T` with `id`, failing with 404 if there is none and with 409
    /// `version_conflict` if `expected` is given and differs from its version.
    pub async fn lock<T: Spec>(
        &mut self,
        id: T::Id,
        mode: LockType,
        expected: Option<i64>,
    ) -> Result<Object<T>> {
        let id: i64 = id.into();
        self.note_lock(id);
        let row = objects::Entity::find_by_id(id)
            .filter(objects::Column::Type.eq(DbObjectType::from(T::TYPE)))
            .lock(mode)
            .one(&self.txn)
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

    /// Locks the `T`s among `ids` in ascending id order, in one statement (the global lock order,
    /// plan 03 §4.3). Ids that are missing or name another type are absent from the result.
    pub async fn lock_many<T: Spec>(
        &mut self,
        ids: &[i64],
        mode: LockType,
    ) -> Result<Vec<Object<T>>> {
        let (Some(&first), Some(&last)) = (ids.iter().min(), ids.iter().max()) else {
            return Ok(Vec::new());
        };
        self.note_lock(first);
        self.locked_max = self.locked_max.max(last);
        let rows = objects::Entity::find()
            .filter(objects::Column::Id.is_in(ids.iter().copied()))
            .filter(objects::Column::Type.eq(DbObjectType::from(T::TYPE)))
            .order_by_asc(objects::Column::Id)
            .lock(mode)
            .all(&self.txn)
            .await?;
        Ok(rows
            .into_iter()
            .map(Object::try_from)
            .collect::<Result<_, _>>()?)
    }

    /// Like [`lock_many`](Self::lock_many), but out of ascending order: the plan 03 §5.2
    /// re-scan. A resulting deadlock (`40P01`) is retried by [`with_retry`].
    pub async fn lock_many_unordered<T: Spec>(
        &mut self,
        ids: &[i64],
        mode: LockType,
    ) -> Result<Vec<Object<T>>> {
        let saved = self.locked_max;
        self.locked_max = 0;
        let objects = self.lock_many(ids, mode).await;
        self.locked_max = self.locked_max.max(saved);
        objects
    }

    /// Forgets the ids locked so far, for a write that goes on to lock rows it just inserted,
    /// such as a spec run creating a child after its parent. Those rows are invisible to other
    /// transactions until commit, so locking them again can't deadlock. Any older row it then
    /// locks out of order may, and the deadlock is retried by [`with_retry`].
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

    /// Inserts a new object and its `create` event.
    pub async fn insert<T: Spec>(&mut self, name: String, spec: &T) -> Result<Object<T>> {
        let payload = serde_json::to_value(spec).map_err(ConvertError::Payload)?;
        let seq = self.next_seq().await?;
        let values = vec![
            T::TYPE.as_str().into(),
            name.into(),
            payload.into(),
            seq.into(),
        ];
        let row = self.returning(sql::INSERT_OBJECT, values).await?;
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

    /// Like [`update`](Self::update), but builds the spec from the seq the update takes, which
    /// becomes the object's new version. Queue entries take their id from it (D85).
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
        let values = vec![id.into(), name.into(), payload.into(), seq.into()];
        let row = self.returning(sql::UPDATE_OBJECT, values).await?;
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
        self.txn
            .execute_raw(stmt(sql::DELETE_OBJECT, vec![id.into()]))
            .await?;
        self.event(seq, T::TYPE, id, "delete", None, Some(prev_state))
            .await
    }

    /// Runs a statement returning one object row; 404 if it matched none.
    pub(crate) async fn returning(
        &self,
        sql: &'static str,
        values: Vec<DbValue>,
    ) -> Result<objects::Model> {
        let row = self
            .txn
            .query_one_raw(stmt(sql, values))
            .await?
            .ok_or_else(|| ServerError::api(Code::NotFound, "object vanished"))?;
        Ok(objects::Model::from_query_result(&row, "")?)
    }

    /// The next version / event seq.
    ///
    /// The transaction's xid is assigned before its first `nextval`. The watch horizon relies on
    /// this: any seq a still-open transaction holds belongs to an xid the horizon can see
    /// (D52, D61, plan 03 §7.1).
    async fn next_seq(&mut self) -> Result<i64> {
        if !self.has_xid {
            self.scalar(sql::ASSIGN_XID).await?;
            self.has_xid = true;
        }
        let seq = self.scalar(sql::NEXTVAL).await?;
        self.max_seq = Some(seq);
        Ok(seq)
    }

    async fn scalar(&self, sql: &'static str) -> Result<i64> {
        let row = self
            .txn
            .query_one_raw(stmt(sql, vec![]))
            .await?
            .ok_or_else(|| ServerError::api(Code::Internal, "no row"))?;
        Ok(row.try_get_by_index(0)?)
    }

    async fn event(
        &self,
        seq: i64,
        ty: ObjectType,
        id: i64,
        op: &str,
        payload: Option<Value>,
        prev_state: Option<Value>,
    ) -> Result<()> {
        let values = vec![
            seq.into(),
            ty.as_str().into(),
            id.into(),
            op.into(),
            payload.into(),
            prev_state.into(),
        ];
        self.txn
            .execute_raw(stmt(sql::INSERT_EVENT, values))
            .await?;
        Ok(())
    }
}
