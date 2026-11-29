//! Webhooks become triggers for specs (plan 14 §4, D128, D132).
//!
//! A webhook's payload changes shape: `job`, a jinja-templated job, gives way to `spec` and a
//! Starlark `args`. Old webhooks can't be converted, so they are deleted, with their secrets and
//! deliveries. Each is logged first, so it can be recreated by hand. Deliveries record the spec
//! run they started.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let old = db
            .query_all_raw(sea_orm::Statement::from_string(
                manager.get_database_backend(),
                "SELECT name, payload::text FROM objects \
                 WHERE type = 'webhook' AND payload ? 'job'",
            ))
            .await?;
        for row in &old {
            let name: String = row.try_get_by_index(0)?;
            let payload: String = row.try_get_by_index(1)?;
            tracing::warn!(
                webhook = %name,
                payload = %payload,
                "deleting a jinja webhook; recreate it as a trigger for a spec (plan 14)"
            );
        }
        db.execute_unprepared(
            "DELETE FROM objects WHERE type = 'webhook' AND payload ? 'job'; \
             ALTER TABLE webhook_deliveries ADD COLUMN run_number bigint",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE webhook_deliveries DROP COLUMN run_number")
            .await?;
        Ok(())
    }
}
