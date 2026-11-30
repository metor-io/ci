//! Postgres schema, migrations, raw SQL, and row conversions.

macro_rules! depends_on_index_predicate {
    () => {
        "type = 'job' AND (payload->'state'->>'state') NOT IN ('succeeded','failed','cancelled','skipped')"
    };
    (o) => {
        "o.type = 'job' AND (o.payload->'state'->>'state') NOT IN ('succeeded','failed','cancelled','skipped')"
    };
}

pub mod convert;
pub mod migration;
pub mod query;
pub mod sql;
pub mod tx;

use sea_orm::SqlxPostgresConnector;
use sea_orm_migration::MigratorTrait;
use sqlx::PgPool;

pub use convert::{EventRow, ObjectRow};
pub use migration::Migrator;
pub use query::ObjectQueries;
pub use tx::{LockMode, Tx, with_retry};

use crate::error::{Result, ServerError};

/// The Postgres `LISTEN`/`NOTIFY` channel for object events.
pub const EVENTS_CHANNEL: &str = "metor_events";
/// The Postgres `LISTEN`/`NOTIFY` channel for log chunk wakeups.
pub const LOGS_CHANNEL: &str = "metor_logs";
/// The exact `WHERE` clause of the `objects_job_depends_on` GIN index. Every dependents query
/// must include it verbatim so the planner can use the index.
pub const DEPENDS_ON_INDEX_PREDICATE: &str = depends_on_index_predicate!();

/// Runs all pending SeaORM migrations against `pool`.
pub async fn migrate(pool: &PgPool) -> Result<()> {
    let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone());
    Migrator::up(&db, None)
        .await
        .map_err(ServerError::Migration)
}
