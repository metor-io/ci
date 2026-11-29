//! A job's family (plan 12 §1, D120, D122): its root's descendants and dependents all the way
//! down, and everything they descend from or depend on all the way up.

use metor_ci_types::api::{JobFamily, JobFilter, MAX_FAMILY, Order, PageParams};
use metor_ci_types::{Job, JobId};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::db::{ObjectQueries, sql, stmt};
use crate::error::Result;

/// `GET /jobs/{id}/family`; 404 if job `id` doesn't exist. `as_of` is read before the query,
/// so a watch from it misses nothing.
pub async fn family(db: &DatabaseConnection, id: JobId, as_of: i64) -> Result<JobFamily> {
    db.get::<Job>(id).await?;
    let cap = i64::try_from(MAX_FAMILY).unwrap_or(i64::MAX) + 1;
    let rows = db
        .query_all_raw(stmt(sql::JOB_FAMILY, vec![id.0.into(), cap.into()]))
        .await?;
    let mut root = id;
    let mut down = Vec::new();
    let mut ids = Vec::new();
    for row in &rows {
        let member = JobId(row.try_get_by_index::<i64>(0)?);
        if row.try_get_by_index::<bool>(1)? {
            down.push(member);
        }
        if row.try_get_by_index::<bool>(2)? {
            root = member;
        }
        ids.push(member);
    }
    let truncated = ids.len() > MAX_FAMILY;
    ids.sort_unstable();
    ids.truncate(MAX_FAMILY);
    down.retain(|d| ids.binary_search(d).is_ok());
    down.sort_unstable();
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
    let jobs = super::list::jobs(db, &filter, &page, as_of).await?.items;
    Ok(JobFamily {
        root,
        down,
        jobs,
        truncated,
        as_of,
    })
}
