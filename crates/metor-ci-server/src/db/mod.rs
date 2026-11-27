//! Postgres schema, entities and row conversion.
use sea_orm::{DatabaseConnection, DbErr, SqlxPostgresConnector};
use sqlx::PgPool;

macro_rules! depends_on_index_predicate {
    () => {
        "type = 'job' AND (payload->'state'->>'state') NOT IN ('succeeded','failed','cancelled','skipped')"
    };
    (o) => {
        "o.type = 'job' AND (o.payload->'state'->>'state') NOT IN ('succeeded','failed','cancelled','skipped')"
    };
}

pub mod convert;
pub mod entities;
pub mod migration;
pub mod sql;
pub mod tx;

pub use migration::Migrator;

/// The single source of object versions and event seqs (D52).
pub const VERSION_SEQ: &str = "metor_version_seq";
pub const EVENTS_CHANNEL: &str = "metor_events";
pub const LOGS_CHANNEL: &str = "metor_logs";
/// The exact WHERE clause of the `objects_job_depends_on` GIN index (D54). Every dependents query
/// must include it verbatim, or the planner cannot use the index.
pub const DEPENDS_ON_INDEX_PREDICATE: &str = depends_on_index_predicate!();

/// Opens one sqlx pool and wraps it for SeaORM, so both share connections.
pub async fn connect(url: &str) -> Result<(DatabaseConnection, PgPool), DbErr> {
    let pool = PgPool::connect(url)
        .await
        .map_err(|e| DbErr::Conn(sea_orm::RuntimeErr::SqlxError(e.into())))?;
    Ok((
        SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone()),
        pool,
    ))
}
