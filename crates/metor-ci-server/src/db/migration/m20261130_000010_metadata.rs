//! Metadata on spec runs, and the indexes that filter jobs and runs by it (plan 16, D153,
//! D156).
//!
//! Jobs, tasks and specs keep their metadata in their payloads; a run's lives in its row, with
//! `updated_at` bumped by each merge so the GUI can tell a run changed.

use sea_orm_migration::prelude::*;

const UP: &[&str] = &[
    "ALTER TABLE job_spec_runs \
       ADD COLUMN metadata jsonb NOT NULL DEFAULT '{}', \
       ADD COLUMN updated_at timestamptz NOT NULL DEFAULT now()",
    "CREATE INDEX job_spec_runs_metadata ON job_spec_runs USING gin (metadata jsonb_path_ops)",
    "CREATE INDEX objects_job_metadata ON objects \
       USING gin ((payload->'metadata') jsonb_path_ops) WHERE type = 'job'",
];

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for stmt in UP {
            db.execute_unprepared(stmt).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP INDEX objects_job_metadata; DROP INDEX job_spec_runs_metadata; \
                 ALTER TABLE job_spec_runs DROP COLUMN metadata, DROP COLUMN updated_at",
            )
            .await?;
        Ok(())
    }
}
