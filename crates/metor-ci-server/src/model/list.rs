//! Paged, filtered reads (plan 03 §6).

use metor_ci_types::api::{JobFilter, ListResponse, Order, PageParams, RunnerFilter};
use metor_ci_types::{Job, Object, ObjectType, Runner, Spec};
use sea_orm::sea_query::{Condition, Expr};
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Select,
};

use crate::db::entities::{DbObjectType, objects};
use crate::error::Result;

/// `GET /jobs`: one page of jobs matching `f`.
pub async fn jobs(
    db: &DatabaseConnection,
    f: &JobFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<Job>>> {
    let mut q = base(ObjectType::Job);
    if let Some(states) = &f.state {
        let any = states.iter().fold(Condition::any(), |c, s| {
            c.add(Expr::cust_with_values(
                "payload->'state'->>'state' = $1",
                [s.as_str()],
            ))
        });
        q = q.filter(any);
    }
    if let Some(p) = f.parent {
        q = q.filter(Expr::cust_with_values(
            "(payload->>'parent')::bigint = $1",
            [p.0],
        ));
    }
    // Finished jobs keep their `runner_id` (D78), so the owner filter also checks the state.
    if let Some(r) = f.runner_id {
        q = q.filter(Expr::cust_with_values(
            "(payload->'state'->>'runner_id')::bigint = $1 \
             AND payload->'state'->>'state' IN ('claimed', 'running', 'cancelling')",
            [r.0],
        ));
    }
    if let Some(r) = f.ran_by {
        q = q.filter(Expr::cust_with_values(
            "(payload->'state'->>'runner_id')::bigint = $1",
            [r.0],
        ));
    }
    if let Some(n) = &f.name {
        q = q.filter(objects::Column::Name.eq(n.as_str()));
    }
    run(db, q, page, as_of).await
}

/// `GET /runners`: one page of runners matching `f`. `online` is judged against
/// `stale_after_secs` in SQL, so the page and the filter agree.
pub async fn runners(
    db: &DatabaseConnection,
    f: &RunnerFilter,
    page: &PageParams,
    as_of: i64,
    stale_after_secs: u64,
) -> Result<ListResponse<Object<Runner>>> {
    let mut q = base(ObjectType::Runner);
    if let Some(n) = &f.name {
        q = q.filter(objects::Column::Name.eq(n.as_str()));
    }
    if let Some(online) = f.online {
        let op = if online { ">" } else { "<=" };
        let sql = format!(
            "(payload->>'last_seen')::timestamptz {op} now() - make_interval(secs => $1::double precision)"
        );
        q = q.filter(Expr::cust_with_values(sql, [stale_after_secs as f64]));
    }
    run(db, q, page, as_of).await
}

fn base(ty: ObjectType) -> Select<objects::Entity> {
    objects::Entity::find().filter(objects::Column::Type.eq(DbObjectType::from(ty)))
}

async fn run<T: Spec>(
    db: &DatabaseConnection,
    mut q: Select<objects::Entity>,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<T>>> {
    let limit = page.limit();
    q = match (page.order(), page.after) {
        (Order::Desc, Some(a)) => q
            .filter(objects::Column::Id.lt(a))
            .order_by_desc(objects::Column::Id),
        (Order::Desc, None) => q.order_by_desc(objects::Column::Id),
        (Order::Asc, Some(a)) => q
            .filter(objects::Column::Id.gt(a))
            .order_by_asc(objects::Column::Id),
        (Order::Asc, None) => q.order_by_asc(objects::Column::Id),
    };
    let mut rows = q.limit(u64::from(limit) + 1).all(db).await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_after = if more {
        rows.last().map(|r| r.id)
    } else {
        None
    };
    let items = rows
        .into_iter()
        .map(Object::try_from)
        .collect::<Result<_, _>>()?;
    Ok(ListResponse {
        items,
        next_after,
        as_of,
    })
}
