//! Schema migrations, run by `serve` on startup and by the `metor-ci-migrate` binary.

use sea_orm_migration::prelude::*;

mod m20261126_000001_init;
mod m20261127_000002_depends_on_all;
mod m20261128_000003_job_queue;
mod m20261128_000004_webhooks;
mod m20261128_000005_access_types;
mod m20261128_000006_sign_in;
mod m20261129_000007_spec_type;
mod m20261129_000008_job_specs;
mod m20261129_000009_webhook_triggers;
mod m20261130_000010_metadata;
mod m20261201_000011_project_type;
mod m20261201_000012_projects;
mod m20261206_000013_artifact_type;
mod m20261206_000014_artifacts;
mod m20261206_000015_actions;
mod m20261207_000016_id_tokens;
mod m20261220_000017_drop_actions;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261126_000001_init::Migration),
            Box::new(m20261127_000002_depends_on_all::Migration),
            Box::new(m20261128_000003_job_queue::Migration),
            Box::new(m20261128_000004_webhooks::Migration),
            Box::new(m20261128_000005_access_types::Migration),
            Box::new(m20261128_000006_sign_in::Migration),
            Box::new(m20261129_000007_spec_type::Migration),
            Box::new(m20261129_000008_job_specs::Migration),
            Box::new(m20261129_000009_webhook_triggers::Migration),
            Box::new(m20261130_000010_metadata::Migration),
            Box::new(m20261201_000011_project_type::Migration),
            Box::new(m20261201_000012_projects::Migration),
            Box::new(m20261206_000013_artifact_type::Migration),
            Box::new(m20261206_000014_artifacts::Migration),
            Box::new(m20261206_000015_actions::Migration),
            Box::new(m20261207_000016_id_tokens::Migration),
            Box::new(m20261220_000017_drop_actions::Migration),
        ]
    }
}
