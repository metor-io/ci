//! Optional gates replace actions (D291): published actions are dropped, and the jobs they made
//! stay as plain root jobs.

use sea_orm_migration::prelude::*;

/// Clears `trigger: {"kind": "action"}` in a `jsonb` column of `table`, which no longer parses.
/// It works on the text so that it also reaches the entries of a queue. That text is canonical,
/// and quotes inside strings are escaped, so it can't match part of a command.
macro_rules! clear_trigger {
    ($table:literal, $type:literal) => {
        concat!(
            "UPDATE ",
            $table,
            " SET payload = regexp_replace(payload::text, \
               '\"trigger\": \\{\"kind\": \"action\", \"artifact_id\": [0-9]+\\}', \
               '\"trigger\": null', 'g')::jsonb \
             WHERE ",
            $type,
            " IN ('job', 'queue') \
               AND payload::text LIKE '%\"trigger\": {\"kind\": \"action\"%'"
        )
    };
}

const UP: &[&str] = &[
    "DROP INDEX objects_job_action",
    "DROP INDEX objects_action_label",
    "DELETE FROM events WHERE object_type = 'artifact' AND payload->>'kind' = 'action'",
    // Watchers that still hold an action learn that it is gone.
    "INSERT INTO events (seq, object_type, object_id, op, prev_state) \
       SELECT nextval('metor_version_seq'), 'artifact', id, 'delete', '{}' FROM objects \
       WHERE type = 'artifact' AND payload->>'kind' = 'action'",
    "DELETE FROM objects WHERE type = 'artifact' AND payload->>'kind' = 'action'",
    clear_trigger!("objects", "type"),
    clear_trigger!("events", "object_type"),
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

    /// Restores the indexes. The dropped actions stay dropped.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE UNIQUE INDEX objects_action_label ON objects (((payload->>'job')::bigint), name) \
                   WHERE type = 'artifact' AND payload->>'kind' = 'action'; \
                 CREATE INDEX objects_job_action ON objects (((payload->'trigger'->>'artifact_id')::bigint)) \
                   WHERE type = 'job' AND payload->'trigger'->>'kind' = 'action'",
            )
            .await?;
        Ok(())
    }
}
