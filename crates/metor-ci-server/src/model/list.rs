//! Paged, filtered reads (plan 03 §6).

use metor_ci_types::api::{
    IdentityProviderFilter, JobFilter, ListResponse, Order, PageParams, QueueFilter,
    RoleBindingFilter, RunnerFilter, WebhookFilter,
};
use metor_ci_types::{
    IdentityProvider, Job, Object, ObjectType, Queue, RoleBinding, Runner, Spec, Webhook,
};
use sea_orm::sea_query::{Condition, Expr};
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Select,
};

use crate::db::entities::{DbObjectType, objects};
use crate::db::sql;
use crate::error::Result;

/// `GET /jobs`: one page of jobs matching `f`.
pub async fn jobs(
    db: &DatabaseConnection,
    f: &JobFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<Job>>> {
    run(db, job_query(f), page, as_of).await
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
    run(db, runner_query(f, stale_after_secs), page, as_of).await
}

/// `GET /queues`: one page of queues matching `f`.
pub async fn queues(
    db: &DatabaseConnection,
    f: &QueueFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<Queue>>> {
    run(db, queue_query(f), page, as_of).await
}

/// `GET /webhooks`: one page of webhooks matching `f`.
pub async fn webhooks(
    db: &DatabaseConnection,
    f: &WebhookFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<Webhook>>> {
    run(db, webhook_query(f), page, as_of).await
}

/// `GET /identity_providers`: one page of providers matching `f`.
pub async fn identity_providers(
    db: &DatabaseConnection,
    f: &IdentityProviderFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<IdentityProvider>>> {
    run(db, identity_provider_query(f), page, as_of).await
}

/// `GET /role_bindings`: one page of bindings matching `f`.
pub async fn role_bindings(
    db: &DatabaseConnection,
    f: &RoleBindingFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<RoleBinding>>> {
    run(db, role_binding_query(f), page, as_of).await
}

/// The ids of every object `q` selects, unpaged.
pub async fn ids(db: &DatabaseConnection, q: Select<objects::Entity>) -> Result<Vec<i64>> {
    Ok(q.select_only()
        .column(objects::Column::Id)
        .into_tuple()
        .all(db)
        .await?)
}

/// The jobs matching `f`.
pub fn job_query(f: &JobFilter) -> Select<objects::Entity> {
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
        q = q.filter(Expr::cust_with_values(sql::FILTER_PARENT, [p.0]));
    }
    if let Some(root) = f.root {
        // `->>` turns JSON null into SQL NULL, and the parent index covers the cast.
        let op = if root { "IS NULL" } else { "IS NOT NULL" };
        q = q.filter(Expr::cust(format!("(payload->>'parent')::bigint {op}")));
    }
    if let Some(d) = f.depends_on {
        q = q.filter(Expr::cust_with_values(sql::FILTER_DEPENDS_ON, [d.0]));
    }
    if let Some(r) = f.runner_id {
        q = q.filter(Expr::cust_with_values(sql::FILTER_OWNER, [r.0]));
    }
    if let Some(r) = f.ran_by {
        q = q.filter(Expr::cust_with_values(sql::FILTER_RAN_BY, [r.0]));
    }
    if let Some(n) = &f.name {
        q = q.filter(objects::Column::Name.eq(n.as_str()));
    }
    if let Some(queue) = f.queue {
        q = q.filter(Expr::cust_with_values(sql::FILTER_QUEUE, [queue.0]));
    }
    if let Some(hook) = f.webhook {
        q = q.filter(Expr::cust_with_values(sql::FILTER_WEBHOOK, [hook.0]));
    }
    if let Some(ids) = &f.ids {
        q = q.filter(objects::Column::Id.is_in(ids.iter().map(|i| i.0)));
    }
    if let Some(ids) = &f.linked_to {
        q = q.filter(linked_to(ids));
    }
    if let Some(spec) = f.spec {
        q = q.filter(Expr::cust_with_values(sql::FILTER_SPEC, [spec.0]));
    }
    if let Some(n) = f.spec_run {
        let n = i64::try_from(n).unwrap_or(i64::MAX);
        q = q.filter(Expr::cust_with_values(sql::FILTER_SPEC_RUN, [n]));
    }
    if let Some([strings, typed]) = f.meta.containment() {
        q = q.filter(Expr::cust_with_values(
            sql::FILTER_JOB_METADATA,
            [strings, typed],
        ));
    }
    q
}

/// The specs matching `f`.
pub fn job_spec_query(f: &metor_ci_types::api::JobSpecFilter) -> Select<objects::Entity> {
    let mut q = base(ObjectType::JobSpec);
    if let Some(n) = &f.name {
        q = q.filter(objects::Column::Name.eq(n.as_str()));
    }
    q
}

/// `GET /job_specs`: one page of specs matching `f`.
pub async fn job_specs(
    db: &DatabaseConnection,
    f: &metor_ci_types::api::JobSpecFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<metor_ci_types::spec::JobSpec>>> {
    run(db, job_spec_query(f), page, as_of).await
}

/// Jobs whose parent, or one of whose dependencies, is in `ids` (D122). The ids are integers,
/// so writing them into the SQL is safe.
fn linked_to(ids: &[metor_ci_types::JobId]) -> Condition {
    if ids.is_empty() {
        return Condition::all().add(Expr::cust("false"));
    }
    let list = ids
        .iter()
        .map(|i| i.0.to_string())
        .collect::<Vec<_>>()
        .join(",");
    Condition::any()
        .add(Expr::cust(format!(
            "(payload->>'parent')::bigint IN ({list})"
        )))
        .add(Expr::cust(format!(
            "EXISTS (SELECT 1 FROM jsonb_array_elements_text(payload->'depends_on') d \
             WHERE d::bigint IN ({list}))"
        )))
}

/// The webhooks matching `f`.
pub fn webhook_query(f: &WebhookFilter) -> Select<objects::Entity> {
    let mut q = base(ObjectType::Webhook);
    if let Some(n) = &f.name {
        q = q.filter(objects::Column::Name.eq(n.as_str()));
    }
    q
}

/// The identity providers matching `f`.
pub fn identity_provider_query(f: &IdentityProviderFilter) -> Select<objects::Entity> {
    let mut q = base(ObjectType::IdentityProvider);
    if let Some(n) = &f.name {
        q = q.filter(objects::Column::Name.eq(n.as_str()));
    }
    q
}

/// The role bindings matching `f`.
pub fn role_binding_query(f: &RoleBindingFilter) -> Select<objects::Entity> {
    let mut q = base(ObjectType::RoleBinding);
    if let Some(n) = &f.name {
        q = q.filter(objects::Column::Name.eq(n.as_str()));
    }
    if let Some(p) = f.provider {
        q = q.filter(Expr::cust_with_values(sql::FILTER_PROVIDER, [p.0]));
    }
    q
}

/// The queues matching `f`.
pub fn queue_query(f: &QueueFilter) -> Select<objects::Entity> {
    let mut q = base(ObjectType::Queue);
    if let Some(n) = &f.name {
        q = q.filter(objects::Column::Name.eq(n.as_str()));
    }
    q
}

/// The runners matching `f`; see [`runners`] for `stale_after_secs`.
pub fn runner_query(f: &RunnerFilter, stale_after_secs: u64) -> Select<objects::Entity> {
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
    q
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
