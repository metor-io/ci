//! The "schema module" (DESIGN.md): typed CRUD with side effects, on top of [`MutationTx`].
//!
//! [`MutationTx`]: crate::db::tx::MutationTx

pub mod deps;
pub mod job;
pub mod list;
pub mod runner;

use metor_ci_types::{Object, Spec};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Value as DbValue};

use crate::db::entities::{DbObjectType, objects};
use crate::db::stmt;
use crate::error::Result;

/// The object `id` as a `T`, or `None` if there is no `T` with that id.
pub(crate) async fn find<T: Spec>(
    conn: &impl ConnectionTrait,
    id: i64,
) -> Result<Option<Object<T>>> {
    let row = objects::Entity::find_by_id(id)
        .filter(objects::Column::Type.eq(DbObjectType::from(T::TYPE)))
        .one(conn)
        .await?;
    Ok(row.map(Object::try_from).transpose()?)
}

/// Runs a query returning one `bigint` column.
pub(crate) async fn ids(
    conn: &impl ConnectionTrait,
    sql: &'static str,
    values: Vec<DbValue>,
) -> Result<Vec<i64>> {
    let rows = conn.query_all_raw(stmt(sql, values)).await?;
    rows.iter()
        .map(|r| r.try_get_by_index::<i64>(0).map_err(Into::into))
        .collect()
}
