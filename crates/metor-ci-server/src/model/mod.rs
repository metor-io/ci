//! The "schema module" (DESIGN.md): typed CRUD with side effects, on top of [`MutationTx`].
//!
//! [`MutationTx`]: crate::db::tx::MutationTx

pub mod deps;
pub mod job;
pub mod list;
pub mod runner;

use sea_orm::{ConnectionTrait, DbBackend, Statement, Value as DbValue};

use crate::db::tx::Result;

/// Runs a query returning one `bigint` column.
pub(crate) async fn ids(
    conn: &impl ConnectionTrait,
    sql: &'static str,
    values: Vec<DbValue>,
) -> Result<Vec<i64>> {
    let rows = conn
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await?;
    rows.iter()
        .map(|r| r.try_get_by_index::<i64>(0).map_err(Into::into))
        .collect()
}
