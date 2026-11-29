//! Sign-in through identity providers (plan 10 §3–§5): the two object types, provider client
//! secrets, sessions and sign-in attempts.
//!
//! The object types' enum values come from the previous migration: a new enum value must be
//! committed before an index can name it.
//!
//! None of the tables is part of `objects`. Secrets must never reach events, sessions are
//! checked on every request, and attempts are a log. All go with their provider.

use sea_orm_migration::prelude::*;

const UP: &[&str] = &[
    "CREATE TABLE identity_provider_secrets (
       provider_id bigint PRIMARY KEY REFERENCES objects(id) ON DELETE CASCADE,
       secret      bytea NOT NULL,
       set_at      timestamptz NOT NULL DEFAULT now())",
    // Ids come from their own sequence so the server can mint the token, which names the
    // session, in the transaction that inserts the row.
    "CREATE SEQUENCE session_seq",
    "CREATE TABLE sessions (
       id           bigint PRIMARY KEY DEFAULT nextval('session_seq'),
       provider_id  bigint NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
       subject      text NOT NULL,
       name         text NOT NULL,
       email        text,
       granted      jsonb NOT NULL,
       created_at   timestamptz NOT NULL DEFAULT now(),
       expires_at   timestamptz NOT NULL,
       last_seen_at timestamptz,
       revoked_at   timestamptz)",
    "ALTER SEQUENCE session_seq OWNED BY sessions.id",
    "CREATE INDEX sessions_by_subject ON sessions (provider_id, subject, id DESC)",
    "CREATE INDEX sessions_expiry ON sessions (expires_at)",
    // A row is written when the redirect to the provider starts (`pending`, with the state,
    // nonce and PKCE verifier) and finished by the callback, which clears the secrets.
    "CREATE TABLE login_attempts (
       id            bigserial PRIMARY KEY,
       provider_id   bigint NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
       at            timestamptz NOT NULL DEFAULT now(),
       state         text UNIQUE,
       nonce         text,
       pkce_verifier text,
       return_to     text,
       outcome       jsonb NOT NULL,
       subject       text,
       name          text,
       email         text,
       groups        jsonb NOT NULL DEFAULT '[]',
       session_id    bigint)",
    "CREATE INDEX login_attempts_by_provider ON login_attempts (provider_id, id DESC)",
    "CREATE INDEX login_attempts_age ON login_attempts (at)",
    "CREATE INDEX objects_binding_provider ON objects (((payload->>'provider')::bigint)) \
     WHERE type = 'role_binding'",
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
                "DELETE FROM objects WHERE type IN ('identity_provider', 'role_binding'); \
                 DROP INDEX objects_binding_provider; DROP TABLE login_attempts; \
                 DROP TABLE sessions; DROP TABLE identity_provider_secrets",
            )
            .await?;
        Ok(())
    }
}
