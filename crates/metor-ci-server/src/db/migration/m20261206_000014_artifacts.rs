//! Artifacts (plan 20 §1, D182): names that aren't unique, lookups by job, one annotation per
//! context and job, and the queue of store keys whose bytes are to be deleted.

use sea_orm_migration::prelude::*;

const UP: &[&str] = &[
    // Artifact names are paths and contexts, unique only per annotation and job (below).
    "DROP INDEX objects_type_name_uniq",
    "CREATE UNIQUE INDEX objects_type_name_uniq ON objects (type, coalesce(project_id, 0), name) \
       WHERE type NOT IN ('job', 'artifact')",
    "CREATE INDEX objects_artifact_job ON objects (((payload->>'job')::bigint), id) \
       WHERE type = 'artifact'",
    "CREATE UNIQUE INDEX objects_annotation_context ON objects (((payload->>'job')::bigint), name) \
       WHERE type = 'artifact' AND payload->>'kind' = 'annotation'",
    // The reaper finds blobs to expire and uploads never completed by state and age.
    "CREATE INDEX objects_artifact_blob ON objects ((payload->'blob'->>'state'), created_at) \
       WHERE type = 'artifact'",
    // Store keys to delete, written in the transaction that drops their objects, so bytes
    // never outlive their objects for longer than one sweep, even across a crash.
    "CREATE TABLE blob_deletions (\
       key text PRIMARY KEY, \
       queued_at timestamptz NOT NULL DEFAULT now())",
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

    /// Drops every artifact; their bytes stay in the store.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP TABLE blob_deletions; DROP INDEX objects_artifact_blob; \
                 DROP INDEX objects_annotation_context; DROP INDEX objects_artifact_job; \
                 DELETE FROM events WHERE object_type = 'artifact'; \
                 DELETE FROM objects WHERE type = 'artifact'; \
                 DROP INDEX objects_type_name_uniq; \
                 CREATE UNIQUE INDEX objects_type_name_uniq ON objects (type, coalesce(project_id, 0), name) \
                   WHERE type <> 'job'",
            )
            .await?;
        Ok(())
    }
}
