//! An index on a job's queue, for the `queue` list filter (plan 09 §1.2).
//!
//! Most jobs have no queue, so the index covers only those that do. The filter's
//! `(payload->>'queue')::bigint = $1` implies the predicate, so the planner can use it.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE INDEX objects_job_queue ON objects (((payload->>'queue')::bigint)) \
                 WHERE type = 'job' AND (payload->>'queue')::bigint IS NOT NULL",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP INDEX objects_job_queue")
            .await?;
        Ok(())
    }
}
