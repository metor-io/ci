use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    // CACHE 1: the hub's horizon relies on it (plan 03 §7.1).
    "CREATE SEQUENCE metor_version_seq AS bigint CACHE 1",
    "CREATE TYPE object_type AS ENUM ('job', 'runner', 'webhook', 'queue')",
    // version has NO default (D52): only commit() assigns it.
    "CREATE TABLE objects (
       id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, type object_type NOT NULL, name text NOT NULL,
       version bigint NOT NULL, payload jsonb NOT NULL,
       created_at timestamptz NOT NULL DEFAULT now(), updated_at timestamptz NOT NULL DEFAULT now())",
    "CREATE UNIQUE INDEX objects_type_name_uniq ON objects (type, name) WHERE type <> 'job'",
    "CREATE INDEX objects_job_state ON objects ((payload->'state'->>'state')) WHERE type = 'job'",
    "CREATE INDEX objects_job_parent ON objects (((payload->>'parent')::bigint)) WHERE type = 'job'",
    "CREATE INDEX objects_job_runner ON objects (((payload->'state'->>'runner_id')::bigint)) WHERE type = 'job'",
    // D54: covers all non-terminal jobs. Dependents queries must repeat DEPENDS_ON_INDEX_PREDICATE.
    concat!(
        "CREATE INDEX objects_job_depends_on ON objects USING gin ((payload->'depends_on') jsonb_path_ops) WHERE ",
        depends_on_index_predicate!()
    ),
    "CREATE TABLE events (
       seq bigint PRIMARY KEY,
       xid xid8 NOT NULL DEFAULT pg_current_xact_id(),
       object_type object_type NOT NULL, object_id bigint NOT NULL,
       op text NOT NULL CHECK (op IN ('create','update','delete')),
       payload jsonb,
       prev_state jsonb,
       created_at timestamptz NOT NULL DEFAULT now(),
       CHECK ((op = 'delete') = (payload IS NULL)))",
    "CREATE INDEX events_object ON events (object_type, object_id, seq)",
    "CREATE INDEX events_created_at ON events (created_at)",
    "CREATE TABLE event_watermark (
       id boolean PRIMARY KEY DEFAULT true CHECK (id), pruned_through bigint NOT NULL DEFAULT 0)",
    "INSERT INTO event_watermark DEFAULT VALUES",
    "CREATE TABLE log_chunks (
       job_id bigint NOT NULL REFERENCES objects (id) ON DELETE CASCADE,
       task_key text NOT NULL, seq integer NOT NULL CHECK (seq >= 0),
       stream text NOT NULL CHECK (stream IN ('stdout','stderr','system')), data text NOT NULL,
       created_at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY (job_id, task_key, seq))",
];

const DOWN: &[&str] = &[
    "DROP TABLE log_chunks",
    "DROP TABLE event_watermark",
    "DROP TABLE events",
    "DROP TABLE objects",
    "DROP TYPE object_type",
    "DROP SEQUENCE metor_version_seq",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, DOWN).await
    }
}

async fn run(manager: &SchemaManager<'_>, stmts: &[&str]) -> Result<(), DbErr> {
    let conn = manager.get_connection();
    for s in stmts {
        conn.execute_unprepared(s).await?;
    }
    Ok(())
}
