//! A job's family: its root's descendants and dependents all the way down, and everything they
//! descend from or depend on all the way up.

use metor_ci_types::api::{JobFamily, JobFilter, MAX_FAMILY, Order, PageParams};
use metor_ci_types::{Job, JobId};
use sqlx::PgPool;

use crate::db::{ObjectQueries, sql};
use crate::error::Result;

/// `GET /jobs/{id}/family`; returns 404 if job `id` does not exist.
///
/// `as_of` is read before the query so a watch from it misses nothing.
pub async fn family(pool: &PgPool, id: JobId, as_of: i64) -> Result<JobFamily> {
    pool.get::<Job>(id).await?;
    let cap = i64::try_from(MAX_FAMILY).unwrap_or(i64::MAX) + 1;
    let rows: Vec<(i64, bool, bool)> = sqlx::query_as(sql::JOB_FAMILY)
        .bind(id.0)
        .bind(cap)
        .fetch_all(pool)
        .await?;
    let mut root = id;
    let mut down = Vec::new();
    let mut up = Vec::new();
    for (member, is_down, is_root) in rows {
        let member = JobId(member);
        if is_root {
            root = member;
        }
        if is_down {
            down.push(member);
        } else {
            up.push(member);
        }
    }
    let truncated = down.len() + up.len() > MAX_FAMILY;
    // Keep `root`, `id`, and downstream members before upstream ancestors when truncating.
    down.sort_unstable();
    up.sort_unstable();
    let mut ids = Vec::with_capacity((down.len() + up.len()).min(MAX_FAMILY));
    for must in [root, id] {
        if !ids.contains(&must) {
            ids.push(must);
        }
    }
    for member in down.iter().chain(up.iter()).copied() {
        if ids.len() >= MAX_FAMILY {
            break;
        }
        if !ids.contains(&member) {
            ids.push(member);
        }
    }
    ids.sort_unstable();
    down.retain(|d| ids.binary_search(d).is_ok());
    // Up walks may name parents or dependencies that were deleted; loading drops them.
    let filter = JobFilter {
        ids: Some(ids),
        ..JobFilter::default()
    };
    let page = PageParams {
        limit: Some(metor_ci_types::api::list::MAX_LIMIT),
        order: Some(Order::Asc),
        ..PageParams::default()
    };
    let jobs = super::list::jobs(pool, &filter, &page, as_of).await?.items;
    Ok(JobFamily {
        root,
        down,
        jobs,
        truncated,
        as_of,
    })
}
