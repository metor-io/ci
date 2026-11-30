//! Projects (plan 17 §2, D159, D160): every job, spec, webhook and queue moves into a new
//! `default` project, and names become unique within a project instead of server-wide.

use sea_orm_migration::prelude::*;

const UP: &[&str] = &[
    "ALTER TABLE objects ADD COLUMN project_id bigint REFERENCES objects (id)",
    // The default project takes a version from the shared sequence like any other write (D52).
    "INSERT INTO objects (type, name, payload, version) \
       VALUES ('project', 'default', '{}', nextval('metor_version_seq'))",
    "UPDATE objects SET project_id = (SELECT id FROM objects WHERE type = 'project' AND name = 'default') \
       WHERE type IN ('job', 'job_spec', 'webhook', 'queue')",
    "DROP INDEX objects_type_name_uniq",
    // Objects outside projects (runners, access objects, projects) share project 0.
    "CREATE UNIQUE INDEX objects_type_name_uniq ON objects (type, coalesce(project_id, 0), name) \
       WHERE type <> 'job'",
    "CREATE INDEX objects_project ON objects (project_id, type, id) WHERE project_id IS NOT NULL",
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

    /// Fails if two projects hold objects of one type with the same name.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP INDEX objects_project; DROP INDEX objects_type_name_uniq; \
                 CREATE UNIQUE INDEX objects_type_name_uniq ON objects (type, name) WHERE type <> 'job'; \
                 ALTER TABLE objects DROP COLUMN project_id; \
                 DELETE FROM objects WHERE type = 'project'",
            )
            .await?;
        Ok(())
    }
}
