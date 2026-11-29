//! The `identity_provider` and `role_binding` object types (plan 10 §3).

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for value in ["identity_provider", "role_binding"] {
            db.execute_unprepared(&format!(
                "ALTER TYPE object_type ADD VALUE IF NOT EXISTS '{value}'"
            ))
            .await?;
        }
        Ok(())
    }

    /// Postgres can't drop enum values; they stay, unused.
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
