//! Actions (plan 20 §8, D188): one per label and job, and the jobs each action's runs made.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for stmt in [
            "CREATE UNIQUE INDEX objects_action_label ON objects (((payload->>'job')::bigint), name) \
               WHERE type = 'artifact' AND payload->>'kind' = 'action'",
            "CREATE INDEX objects_job_action ON objects (((payload->'trigger'->>'artifact_id')::bigint)) \
               WHERE type = 'job' AND payload->'trigger'->>'kind' = 'action'",
        ] {
            db.execute_unprepared(stmt).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP INDEX objects_job_action; DROP INDEX objects_action_label")
            .await?;
        Ok(())
    }
}
