//! Schema migrations, run by `serve` on startup and by the `metor-ci-migrate` binary.

use sea_orm_migration::prelude::*;

mod m20261126_000001_init;
mod m20261127_000002_depends_on_all;
mod m20261128_000003_job_queue;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261126_000001_init::Migration),
            Box::new(m20261127_000002_depends_on_all::Migration),
            Box::new(m20261128_000003_job_queue::Migration),
        ]
    }
}
