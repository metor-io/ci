//! Postgres schema, entities, raw SQL and row conversion.

use sea_orm::{DbBackend, Statement, Value as DbValue};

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
pub mod query;
pub mod sql;
pub mod tx;

pub use migration::Migrator;
pub use query::ObjectQueries;
pub use tx::{Tx, with_retry};

/// The single source of object versions and event seqs (D52).
pub const VERSION_SEQ: &str = "metor_version_seq";
pub const EVENTS_CHANNEL: &str = "metor_events";
pub const LOGS_CHANNEL: &str = "metor_logs";
/// The exact WHERE clause of the `objects_job_depends_on` GIN index (D54). Every dependents query
/// must include it verbatim, or the planner cannot use the index.
pub const DEPENDS_ON_INDEX_PREDICATE: &str = depends_on_index_predicate!();

/// A parameterized Postgres statement.
pub(crate) fn stmt(sql: &'static str, values: Vec<DbValue>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}
