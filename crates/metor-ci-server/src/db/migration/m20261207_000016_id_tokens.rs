//! Job identity tokens (plan 23 §6, D245): what was issued, never the tokens themselves.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for stmt in [
            "CREATE TABLE id_tokens (
               jti        text PRIMARY KEY,
               job_id     bigint NOT NULL REFERENCES objects (id) ON DELETE CASCADE,
               task       text,
               audience   text NOT NULL,
               sub        text NOT NULL,
               issued_at  timestamptz NOT NULL,
               expires_at timestamptz NOT NULL
             )",
            "CREATE INDEX id_tokens_by_job ON id_tokens (job_id, issued_at)",
        ] {
            db.execute_unprepared(stmt).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE id_tokens")
            .await?;
        Ok(())
    }
}
