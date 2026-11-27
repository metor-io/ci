//! A GIN index on `depends_on` over every job, for the `depends_on` list filter (D79).
//!
//! The D54 index covers only non-terminal jobs and stays for the readiness and delete-guard
//! queries; this one lets the filter find finished dependents too.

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
