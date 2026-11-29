//! JobSpec revisions and runs (plan 14 §2–§3, D136, D138), and the index for the jobs a spec's
//! runs created.
//!
//! Neither table is part of `objects`: a run doesn't change its spec, so it bumps no version
//! and emits no spec event, and revisions are history. Both go with their spec. A run's number
//! is the spec's next one, taken under the spec's row lock.

use sea_orm_migration::prelude::*;

const UP: &[&str] = &[
    "CREATE TABLE job_spec_revisions (
       spec_id  bigint NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
       revision integer NOT NULL,
       program  text NOT NULL,
       saved_at timestamptz NOT NULL DEFAULT now(),
       saved_by jsonb,
       PRIMARY KEY (spec_id, revision))",
    "CREATE TABLE job_spec_runs (
       spec_id    bigint NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
       number     bigint NOT NULL,
       revision   integer NOT NULL,
       args       jsonb NOT NULL,
       output     jsonb NOT NULL,
       trigger    jsonb NOT NULL,
       created_by jsonb,
       created_at timestamptz NOT NULL DEFAULT now(),
       jobs       jsonb NOT NULL,
       rerun_of   bigint,
       PRIMARY KEY (spec_id, number))",
    "CREATE INDEX objects_job_spec_run ON objects \
       (((payload->'spec_run'->>'spec')::bigint), ((payload->'spec_run'->>'number')::bigint)) \
       WHERE type = 'job'",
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
                "DROP INDEX objects_job_spec_run; DROP TABLE job_spec_runs; \
                 DROP TABLE job_spec_revisions; DELETE FROM objects WHERE type = 'job_spec'",
            )
            .await?;
        Ok(())
    }
}
