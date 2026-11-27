//! The mutation pipeline (plan 03 §4). Every write to `objects`/`events` goes through
//! [`MutationTx::commit`], the only caller of `nextval`.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use metor_ci_types::api::ApiError;
use metor_ci_types::codes::Code;
use metor_ci_types::{Job, Object, ObjectType, Spec};
use sea_orm::sea_query::LockType;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, EntityTrait,
    FromQueryResult, QueryFilter, QueryOrder, QuerySelect, Statement, TransactionTrait,
    Value as DbValue,
};
use serde_json::Value;

use super::convert::to_object;
use super::entities::{DbObjectType, objects};
use super::sql;
use crate::error::ServerError;

pub type Result<T, E = ServerError> = std::result::Result<T, E>;

const MAX_ATTEMPTS: u32 = 4;

/// A pending write, applied in order by [`MutationTx::commit`].
#[derive(Debug)]
pub enum Staged {
    Insert {
        ty: ObjectType,
        name: String,
        payload: Value,
    },
    Update {
        id: i64,
        name: String,
        payload: Value,
        prev_state: Option<Value>,
    },
    /// A heartbeat: `last_seen`/`updated_at` only, no version bump, no event (D35).
    Touch { id: i64, last_seen: DateTime<Utc> },
    Delete {
        id: i64,
        ty: ObjectType,
        prev_state: Option<Value>,
    },
}

/// One transaction's worth of staged writes.
pub struct MutationTx {
    txn: DatabaseTransaction,
    /// The server clock, read once per transaction (D28).
    pub now: DateTime<Utc>,
    staged: Vec<Staged>,
    /// Staged job states, read back by dependency propagation.
    pub overlay: HashMap<i64, Object<Job>>,
    locked_max: i64,
}

/// The row each staged op produced (`None` for deletes), in staging order.
#[derive(Debug, Default)]
pub struct CommitOutcome {
    pub rows: Vec<Option<objects::Model>>,
    /// Highest event seq written, if any.
    pub max_seq: Option<i64>,
}

impl CommitOutcome {
    /// The row produced by the staged op at `index`, converted.
    pub fn object<T: Spec>(&self, index: usize) -> Result<Object<T>> {
        let row = self
            .rows
            .get(index)
            .cloned()
            .flatten()
            .ok_or_else(|| ServerError::api(Code::Internal, "missing commit row"))?;
        Ok(to_object(row)?)
    }
}

/// Runs `f` in a fresh transaction, retrying the whole thing on deadlocks and serialization
/// failures. `f` must call [`MutationTx::commit`] itself.
pub async fn with_retry<R, F, Fut>(db: &DatabaseConnection, mut f: F) -> Result<R>
where
    F: FnMut(MutationTx) -> Fut,
    Fut: Future<Output = Result<R>> + Send,
{
    let mut attempt = 0;
    loop {
        attempt += 1;
        let tx = MutationTx::begin(db).await?;
        match f(tx).await {
            Err(e) if e.is_retryable() && attempt < MAX_ATTEMPTS => {
                let ms = rand::random_range(5..50) * u64::from(attempt);
                tracing::debug!(attempt, error = %e, "retrying transaction");
                tokio::time::sleep(Duration::from_millis(ms)).await;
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

impl MutationTx {
    pub async fn begin(db: &DatabaseConnection) -> Result<Self> {
        Ok(Self {
            txn: db.begin().await?,
            now: Utc::now(),
            staged: Vec::new(),
            overlay: HashMap::new(),
            locked_max: 0,
        })
    }

    pub fn conn(&self) -> &DatabaseTransaction {
        &self.txn
    }

    /// Locks one object of type `ty`; 404 if absent.
    pub async fn lock_one(
        &mut self,
        id: i64,
        ty: ObjectType,
        mode: LockType,
    ) -> Result<objects::Model> {
        self.note_lock(id);
        objects::Entity::find_by_id(id)
            .filter(objects::Column::Type.eq(DbObjectType::from(ty)))
            .lock(mode)
            .one(&self.txn)
            .await?
            .ok_or_else(|| ServerError::not_found(format!("{} {id}", ty.as_str())))
    }

    /// Locks `ids` in ascending order in one statement (the global lock order, §4.3). Missing ids
    /// are simply absent from the result.
    pub async fn lock_many(&mut self, ids: &[i64], mode: LockType) -> Result<Vec<objects::Model>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(&first) = ids.iter().min() {
            self.note_lock(first);
        }
        if let Some(&last) = ids.iter().max() {
            self.locked_max = self.locked_max.max(last);
        }
        Ok(objects::Entity::find()
            .filter(objects::Column::Id.is_in(ids.iter().copied()))
            .order_by_asc(objects::Column::Id)
            .lock(mode)
            .all(&self.txn)
            .await?)
    }

    /// Locks taken out of ascending order (the §5.2 re-scan); 40P01 is retried.
    pub async fn lock_many_unordered(
        &mut self,
        ids: &[i64],
        mode: LockType,
    ) -> Result<Vec<objects::Model>> {
        let saved = self.locked_max;
        self.locked_max = 0;
        let rows = self.lock_many(ids, mode).await;
        self.locked_max = self.locked_max.max(saved);
        rows
    }

    fn note_lock(&mut self, id: i64) {
        debug_assert!(
            id > self.locked_max || self.locked_max == 0,
            "lock order violated: {id} after {}",
            self.locked_max
        );
        self.locked_max = self.locked_max.max(id);
    }

    /// 409 `version_conflict` with the current object, unless `row.version == expected`.
    pub fn check_version<T: Spec>(row: &objects::Model, expected: i64) -> Result<()> {
        if row.version == expected {
            return Ok(());
        }
        let current = to_object::<T>(row.clone())?;
        Err(ApiError::new(
            Code::VersionConflict,
            format!(
                "{} {} is at version {}",
                T::TYPE.as_str(),
                row.id,
                row.version
            ),
        )
        .with_details(serde_json::json!({ "expected": expected, "current": current }))
        .into())
    }

    /// Stages a write and returns its index in [`CommitOutcome::rows`].
    pub fn stage(&mut self, s: Staged) -> usize {
        self.staged.push(s);
        self.staged.len() - 1
    }

    async fn scalar(&self, sql: &'static str, values: Vec<DbValue>) -> Result<i64> {
        let row = self
            .txn
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                values,
            ))
            .await?
            .ok_or_else(|| ServerError::api(Code::Internal, "no row"))?;
        Ok(row.try_get_by_index(0)?)
    }

    async fn returning(&self, sql: &'static str, values: Vec<DbValue>) -> Result<objects::Model> {
        let row = self
            .txn
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                values,
            ))
            .await?
            .ok_or_else(|| ServerError::api(Code::NotFound, "object vanished"))?;
        Ok(objects::Model::from_query_result(&row, "")?)
    }

    async fn event(
        &self,
        seq: i64,
        ty: ObjectType,
        id: i64,
        op: &str,
        payload: Option<Value>,
        prev: Option<Value>,
    ) -> Result<()> {
        let values = vec![
            seq.into(),
            ty.as_str().into(),
            id.into(),
            op.into(),
            payload.into(),
            prev.into(),
        ];
        self.txn
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql::INSERT_EVENT,
                values,
            ))
            .await?;
        Ok(())
    }

    /// Applies the staged writes with their events, notifies, and commits.
    pub async fn commit(self) -> Result<CommitOutcome> {
        // The xid must exist before any nextval: the watch horizon relies on it (D52, §7.1).
        self.scalar(sql::ASSIGN_XID, vec![]).await?;
        let mut out = CommitOutcome::default();
        for s in &self.staged {
            let row = match s {
                Staged::Insert { ty, name, payload } => {
                    let v = self.scalar(sql::NEXTVAL, vec![]).await?;
                    let values = vec![
                        ty.as_str().into(),
                        name.clone().into(),
                        payload.clone().into(),
                        v.into(),
                    ];
                    let row = self.returning(sql::INSERT_OBJECT, values).await?;
                    self.event(v, *ty, row.id, "create", Some(event_payload(&row)), None)
                        .await?;
                    out.max_seq = Some(v);
                    Some(row)
                }
                Staged::Update {
                    id,
                    name,
                    payload,
                    prev_state,
                } => {
                    let v = self.scalar(sql::NEXTVAL, vec![]).await?;
                    let values = vec![
                        (*id).into(),
                        name.clone().into(),
                        payload.clone().into(),
                        v.into(),
                    ];
                    let row = self.returning(sql::UPDATE_OBJECT, values).await?;
                    let ty = ObjectType::from(row.r#type);
                    self.event(
                        v,
                        ty,
                        row.id,
                        "update",
                        Some(event_payload(&row)),
                        prev_state.clone(),
                    )
                    .await?;
                    out.max_seq = Some(v);
                    Some(row)
                }
                Staged::Touch { id, last_seen } => Some(
                    self.returning(sql::TOUCH_OBJECT, vec![(*id).into(), (*last_seen).into()])
                        .await?,
                ),
                Staged::Delete { id, ty, prev_state } => {
                    let v = self.scalar(sql::NEXTVAL, vec![]).await?;
                    self.txn
                        .execute_raw(Statement::from_sql_and_values(
                            DbBackend::Postgres,
                            sql::DELETE_OBJECT,
                            vec![(*id).into()],
                        ))
                        .await?;
                    self.event(v, *ty, *id, "delete", None, prev_state.clone())
                        .await?;
                    out.max_seq = Some(v);
                    None
                }
            };
            out.rows.push(row);
        }
        if let Some(seq) = out.max_seq {
            self.txn
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    sql::NOTIFY_EVENTS,
                    vec![seq.to_string().into()],
                ))
                .await?;
        }
        self.txn.commit().await?;
        Ok(out)
    }
}

/// `events.payload`: the object envelope plus spec, without `derived`.
fn event_payload(row: &objects::Model) -> Value {
    let mut m = match &row.payload {
        Value::Object(m) => m.clone(),
        _ => serde_json::Map::new(),
    };
    m.insert("id".into(), row.id.into());
    m.insert("name".into(), row.name.clone().into());
    m.insert("version".into(), row.version.into());
    m.insert(
        "created_at".into(),
        serde_json::to_value(row.created_at).unwrap_or(Value::Null),
    );
    m.insert(
        "updated_at".into(),
        serde_json::to_value(row.updated_at).unwrap_or(Value::Null),
    );
    Value::Object(m)
}
