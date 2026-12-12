//! Paged, filtered reads over `objects`.

use metor_ci_types::api::{
    ArtifactFilter, IdentityProviderFilter, JobFilter, JobSpecFilter, ListResponse, Order,
    PageParams, ProjectFilter, QueueFilter, RoleBindingFilter, RunnerFilter, WebhookFilter,
};
use metor_ci_types::spec::JobSpec;
use metor_ci_types::{
    Artifact, IdentityProvider, Job, Object, ObjectType, Project, ProjectId, Queue, RoleBinding,
    Runner, Spec, Webhook,
};
use sqlx::{PgPool, Postgres, QueryBuilder};

use crate::db::ObjectRow;
use crate::db::sql;
use crate::error::Result;

/// `GET /jobs`: returns one page of jobs matching `f`.
pub async fn jobs(
    pool: &PgPool,
    f: &JobFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<Job>>> {
    run(pool, job_query(f), page, as_of).await
}

/// `GET /runners`: returns one page of runners matching `f`.
///
/// `online` is evaluated against `stale_after_secs` in SQL so the page and filter agree.
pub async fn runners(
    pool: &PgPool,
    f: &RunnerFilter,
    page: &PageParams,
    as_of: i64,
    stale_after_secs: u64,
) -> Result<ListResponse<Object<Runner>>> {
    run(pool, runner_query(f, stale_after_secs), page, as_of).await
}

/// `GET /queues`: returns one page of queues matching `f`.
pub async fn queues(
    pool: &PgPool,
    f: &QueueFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<Queue>>> {
    run(pool, queue_query(f), page, as_of).await
}

/// `GET /webhooks`: returns one page of webhooks matching `f`.
pub async fn webhooks(
    pool: &PgPool,
    f: &WebhookFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<Webhook>>> {
    run(pool, webhook_query(f), page, as_of).await
}

/// `GET /identity_providers`: returns one page of providers matching `f`.
pub async fn identity_providers(
    pool: &PgPool,
    f: &IdentityProviderFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<IdentityProvider>>> {
    run(pool, identity_provider_query(f), page, as_of).await
}

/// `GET /role_bindings`: returns one page of bindings matching `f`.
pub async fn role_bindings(
    pool: &PgPool,
    f: &RoleBindingFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<RoleBinding>>> {
    run(pool, role_binding_query(f), page, as_of).await
}

/// `GET /job_specs`: returns one page of specs matching `f`.
pub async fn job_specs(
    pool: &PgPool,
    f: &JobSpecFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<JobSpec>>> {
    run(pool, job_spec_query(f), page, as_of).await
}

/// `GET /artifacts`: returns one page of artifacts matching `f`.
pub async fn artifacts(
    pool: &PgPool,
    f: &ArtifactFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<Artifact>>> {
    run(pool, artifact_query(f), page, as_of).await
}

/// Builds a query selecting artifacts matching `f`.
pub fn artifact_query(f: &ArtifactFilter) -> QueryBuilder<Postgres> {
    let mut qb = select_objects(ObjectType::Artifact);
    push_project_where(&mut qb, f.project);
    push_artifact_where(&mut qb, f);
    qb
}

/// Returns the ids of every object selected by `qb`, unpaged.
pub async fn ids(pool: &PgPool, mut qb: QueryBuilder<Postgres>) -> Result<Vec<i64>> {
    Ok(qb.build_query_scalar::<i64>().fetch_all(pool).await?)
}

/// Builds a query selecting jobs matching `f`.
pub fn job_query(f: &JobFilter) -> QueryBuilder<Postgres> {
    let mut qb = select_objects(ObjectType::Job);
    push_project_where(&mut qb, f.project);
    push_job_where(&mut qb, f);
    qb
}

/// Builds a query selecting specs matching `f`.
pub fn job_spec_query(f: &JobSpecFilter) -> QueryBuilder<Postgres> {
    let mut qb = select_objects(ObjectType::JobSpec);
    push_project_where(&mut qb, f.project);
    push_name_where(&mut qb, f.name.as_deref());
    qb
}

/// Builds a query selecting webhooks matching `f`.
pub fn webhook_query(f: &WebhookFilter) -> QueryBuilder<Postgres> {
    let mut qb = select_objects(ObjectType::Webhook);
    push_project_where(&mut qb, f.project);
    push_name_where(&mut qb, f.name.as_deref());
    qb
}

/// Builds a query selecting identity providers matching `f`.
pub fn identity_provider_query(f: &IdentityProviderFilter) -> QueryBuilder<Postgres> {
    let mut qb = select_objects(ObjectType::IdentityProvider);
    push_name_where(&mut qb, f.name.as_deref());
    qb
}

/// Builds a query selecting role bindings matching `f`.
pub fn role_binding_query(f: &RoleBindingFilter) -> QueryBuilder<Postgres> {
    let mut qb = select_objects(ObjectType::RoleBinding);
    push_role_binding_where(&mut qb, f);
    qb
}

/// Builds a query selecting queues matching `f`.
pub fn queue_query(f: &QueueFilter) -> QueryBuilder<Postgres> {
    let mut qb = select_objects(ObjectType::Queue);
    push_project_where(&mut qb, f.project);
    push_name_where(&mut qb, f.name.as_deref());
    qb
}

/// Builds a query selecting runners matching `f`.
pub fn runner_query(f: &RunnerFilter, stale_after_secs: u64) -> QueryBuilder<Postgres> {
    let mut qb = select_objects(ObjectType::Runner);
    push_runner_where(&mut qb, f, stale_after_secs);
    qb
}

pub(crate) fn select_ids(ty: ObjectType) -> QueryBuilder<Postgres> {
    let mut qb = QueryBuilder::new("SELECT id FROM objects WHERE type = ");
    push_type(&mut qb, ty);
    qb
}

fn select_objects(ty: ObjectType) -> QueryBuilder<Postgres> {
    let mut qb = QueryBuilder::new("SELECT ");
    qb.push(sql::OBJECT_COLUMNS)
        .push(" FROM objects WHERE type = ");
    push_type(&mut qb, ty);
    qb
}

/// Pushes `ty` as a literal rather than a bind. The planner can't fold a bound text-to-enum
/// cast, so a bind would keep it from matching the partial indexes on `type = 'job'`.
/// `as_str` returns one of a fixed set of identifiers, so the literal needs no escaping.
fn push_type(qb: &mut QueryBuilder<Postgres>, ty: ObjectType) {
    qb.push("'").push(ty.as_str()).push("'::object_type");
}

/// Narrows a query to one project, when there is one (D165).
pub(crate) fn push_project_where(qb: &mut QueryBuilder<Postgres>, project: Option<ProjectId>) {
    if let Some(p) = project {
        qb.push(" AND project_id = ").push_bind(p.0);
    }
}

/// Builds a query selecting projects matching `f`.
pub fn project_query(f: &ProjectFilter) -> QueryBuilder<Postgres> {
    let mut qb = select_objects(ObjectType::Project);
    push_name_where(&mut qb, f.name.as_deref());
    qb
}

/// `GET /projects`: returns one page of projects matching `f`.
pub async fn projects(
    pool: &PgPool,
    f: &ProjectFilter,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<Project>>> {
    run(pool, project_query(f), page, as_of).await
}

pub(crate) fn push_name_where(qb: &mut QueryBuilder<Postgres>, name: Option<&str>) {
    if let Some(n) = name {
        qb.push(" AND name = ").push_bind(n.to_owned());
    }
}

pub(crate) fn push_job_where(qb: &mut QueryBuilder<Postgres>, f: &JobFilter) {
    if let Some(states) = &f.state {
        if states.is_empty() {
            qb.push(" AND false");
        } else {
            let list: Vec<String> = states.iter().map(|s| s.as_str().to_owned()).collect();
            qb.push(" AND payload->'state'->>'state' = ANY(")
                .push_bind(list)
                .push(")");
        }
    }
    if let Some(p) = f.parent {
        qb.push(" AND (payload->>'parent')::bigint = ")
            .push_bind(p.0);
    }
    if let Some(root) = f.root {
        // `->>` turns JSON null into SQL NULL, and the parent index covers the cast.
        let op = if root { "IS NULL" } else { "IS NOT NULL" };
        qb.push(" AND (payload->>'parent')::bigint ").push(op);
    }
    if let Some(d) = f.depends_on {
        qb.push(" AND payload->'depends_on' @> jsonb_build_array(")
            .push_bind(d.0)
            .push("::bigint)");
    }
    if let Some(r) = f.runner_id {
        qb.push(" AND (payload->'state'->>'runner_id')::bigint = ")
            .push_bind(r.0)
            .push(" AND payload->'state'->>'state' IN ('claimed', 'running', 'cancelling')");
    }
    if let Some(r) = f.ran_by {
        qb.push(" AND (payload->'state'->>'runner_id')::bigint = ")
            .push_bind(r.0);
    }
    push_name_where(qb, f.name.as_deref());
    if let Some(queue) = f.queue {
        qb.push(" AND (payload->>'queue')::bigint = ")
            .push_bind(queue.0);
    }
    if let Some(hook) = f.webhook {
        qb.push(" AND (payload->'trigger'->>'webhook_id')::bigint = ")
            .push_bind(hook.0);
    }
    if let Some(action) = f.action {
        qb.push(" AND payload->'trigger'->>'kind' = 'action' AND (payload->'trigger'->>'artifact_id')::bigint = ")
            .push_bind(action.0);
    }
    if let Some(ids) = &f.ids {
        let raw: Vec<i64> = ids.iter().map(|i| i.0).collect();
        qb.push(" AND id = ANY(").push_bind(raw).push(")");
    }
    if let Some(ids) = &f.linked_to {
        if ids.is_empty() {
            qb.push(" AND false");
        } else {
            let raw: Vec<i64> = ids.iter().map(|i| i.0).collect();
            qb.push(" AND ((payload->>'parent')::bigint = ANY(")
                .push_bind(raw.clone())
                .push(") OR EXISTS (SELECT 1 FROM jsonb_array_elements_text(payload->'depends_on') d WHERE d::bigint = ANY(")
                .push_bind(raw)
                .push(")))");
        }
    }
    if let Some(spec) = f.spec {
        qb.push(" AND (payload->'spec_run'->>'spec')::bigint = ")
            .push_bind(spec.0);
    }
    if let Some(n) = f.spec_run {
        let n = i64::try_from(n).unwrap_or(i64::MAX);
        qb.push(" AND (payload->'spec_run'->>'number')::bigint = ")
            .push_bind(n);
    }
    if let Some([strings, typed]) = f.meta.containment() {
        qb.push(" AND (payload->'metadata' @> ")
            .push_bind(strings)
            .push("::jsonb OR payload->'metadata' @> ")
            .push_bind(typed)
            .push("::jsonb)");
    }
}

pub(crate) fn push_artifact_where(qb: &mut QueryBuilder<Postgres>, f: &ArtifactFilter) {
    if let Some(jobs) = &f.job {
        let raw: Vec<i64> = jobs.iter().map(|j| j.0).collect();
        qb.push(" AND (payload->>'job')::bigint = ANY(")
            .push_bind(raw)
            .push(")");
    }
    if let Some(task) = &f.task {
        qb.push(" AND payload->>'task' = ")
            .push_bind(task.as_str().to_owned());
    }
    if let Some(kinds) = &f.kind {
        let list: Vec<String> = kinds.iter().map(|k| k.as_str().to_owned()).collect();
        qb.push(" AND payload->>'kind' = ANY(")
            .push_bind(list)
            .push(")");
    }
    if let Some(spec) = f.spec {
        qb.push(" AND (payload->'spec_run'->>'spec')::bigint = ")
            .push_bind(spec.0);
    }
    if let Some(n) = f.spec_run {
        let n = i64::try_from(n).unwrap_or(i64::MAX);
        qb.push(" AND (payload->'spec_run'->>'number')::bigint = ")
            .push_bind(n);
    }
}

pub(crate) fn push_role_binding_where(qb: &mut QueryBuilder<Postgres>, f: &RoleBindingFilter) {
    push_name_where(qb, f.name.as_deref());
    if let Some(p) = f.provider {
        qb.push(" AND (payload->>'provider')::bigint = ")
            .push_bind(p.0);
    }
}

pub(crate) fn push_runner_where(
    qb: &mut QueryBuilder<Postgres>,
    f: &RunnerFilter,
    stale_after_secs: u64,
) {
    push_name_where(qb, f.name.as_deref());
    if let Some(online) = f.online {
        let op = if online { ">" } else { "<=" };
        qb.push(" AND (payload->>'last_seen')::timestamptz ")
            .push(op)
            .push(" now() - make_interval(secs => ")
            .push_bind(stale_after_secs as f64)
            .push("::double precision)");
    }
}

async fn run<T: Spec>(
    pool: &PgPool,
    mut qb: QueryBuilder<Postgres>,
    page: &PageParams,
    as_of: i64,
) -> Result<ListResponse<Object<T>>> {
    let limit = page.limit();
    match (page.order(), page.after) {
        (Order::Desc, Some(a)) => {
            qb.push(" AND id < ").push_bind(a).push(" ORDER BY id DESC");
        }
        (Order::Desc, None) => {
            qb.push(" ORDER BY id DESC");
        }
        (Order::Asc, Some(a)) => {
            qb.push(" AND id > ").push_bind(a).push(" ORDER BY id ASC");
        }
        (Order::Asc, None) => {
            qb.push(" ORDER BY id ASC");
        }
    }
    qb.push(" LIMIT ").push_bind(i64::from(limit) + 1);
    let mut rows = qb.build_query_as::<ObjectRow>().fetch_all(pool).await?;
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
