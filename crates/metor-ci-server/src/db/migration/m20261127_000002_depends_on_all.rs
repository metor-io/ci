//! A GIN index on `depends_on` over every job, for the `depends_on` list filter.
//!
//! The partial index covers only non-terminal jobs and stays for readiness and delete-guard
//! queries; this one lets list filters find finished dependents too.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE INDEX objects_job_depends_on_all ON objects \
                 USING gin ((payload->'depends_on') jsonb_path_ops) WHERE type = 'job'",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP INDEX objects_job_depends_on_all")
            .await?;
        Ok(())
    }
}
