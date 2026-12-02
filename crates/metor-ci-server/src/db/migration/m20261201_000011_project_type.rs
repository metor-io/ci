//! The `project` object type (plan 17 §1). Its column and the default project come in the
//! next migration, since a new enum value must be committed before it can be used.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TYPE object_type ADD VALUE IF NOT EXISTS 'project'")
            .await?;
        Ok(())
    }

    /// Postgres can't drop enum values; it stays, unused.
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
