//! The `events` table: one row per object create, update or delete, keyed by seq.

use sea_orm::entity::prelude::*;

use super::DbObjectType;

/// `xid` (xid8) is not mapped; read it with raw sqlx as `xid::text::bigint`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "events")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub seq: i64,
    pub object_type: DbObjectType,
    pub object_id: i64,
    pub op: String,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub payload: Option<Json>,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub prev_state: Option<Json>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
