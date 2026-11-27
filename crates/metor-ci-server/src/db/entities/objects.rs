//! The `objects` table: every job, runner, webhook and queue, as a typed JSON payload.

use sea_orm::entity::prelude::*;

use super::DbObjectType;

/// Inserts must leave `id` `NotSet` (`GENERATED ALWAYS`) and set `version` from `nextval` (D52).
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "objects")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub r#type: DbObjectType,
    pub name: String,
    pub version: i64,
    #[sea_orm(column_type = "JsonBinary")]
    pub payload: Json,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
