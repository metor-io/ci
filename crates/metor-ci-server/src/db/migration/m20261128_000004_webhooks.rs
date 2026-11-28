//! Webhook secrets and delivery history (plan 09 §2.3, D94, D95), and an index for listing a
//! webhook's jobs.
//!
//! Neither table is part of `objects`: secrets must never reach events, and deliveries are a
//! log, not state. Both go with their webhook.

use sea_orm_migration::prelude::*;

const UP: &[&str] = &[
    "CREATE TABLE webhook_secrets (
       webhook_id bigint PRIMARY KEY REFERENCES objects(id) ON DELETE CASCADE,
       secret     bytea NOT NULL,
       set_at     timestamptz NOT NULL DEFAULT now())",
    // Ids come from their own sequence so the server can take one before rendering the
    // template, which sees `delivery.id`.
    "CREATE SEQUENCE webhook_delivery_seq",
    "CREATE TABLE webhook_deliveries (
       id          bigint PRIMARY KEY DEFAULT nextval('webhook_delivery_seq'),
       webhook_id  bigint NOT NULL REFERENCES objects(id) ON DELETE CASCADE,
       received_at timestamptz NOT NULL DEFAULT now(),
       headers     jsonb NOT NULL,
       body        bytea,
       outcome     jsonb NOT NULL,
       job_id      bigint,
       entry_id    bigint)",
    "ALTER SEQUENCE webhook_delivery_seq OWNED BY webhook_deliveries.id",
    "CREATE INDEX webhook_deliveries_by_hook ON webhook_deliveries (webhook_id, id DESC)",
    "CREATE INDEX webhook_deliveries_age ON webhook_deliveries (received_at)",
    "CREATE INDEX objects_job_webhook ON objects (((payload->'trigger'->>'webhook_id')::bigint)) \
     WHERE type = 'job' AND (payload->'trigger'->>'webhook_id')::bigint IS NOT NULL",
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
                "DROP INDEX objects_job_webhook; DROP TABLE webhook_deliveries; \
                 DROP TABLE webhook_secrets",
            )
            .await?;
        Ok(())
    }
}
