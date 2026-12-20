//! Job identity tokens (plan 23): building a job's claims from what the server recorded about
//! it, signing them, and the audit list.

use chrono::{DateTime, TimeDelta, Utc};
use metor_ci_auth::OidcKeys;
use metor_ci_types::api::{CreateIdToken, IdTokenList, IdTokenRecord, IssuedIdToken};
use metor_ci_types::codes::Code;
use metor_ci_types::id_token::{
    DEFAULT_LIFETIME_SECS, IdTokenClaims, RootTrigger, RunClaims, RunnerScope,
};
use metor_ci_types::spec::JobSpec;
use metor_ci_types::validate::validate_id_token_request;
use metor_ci_types::{Job, JobId, Object, Principal, Project, Runner, TaskKey, Trigger, Webhook};
use sqlx::PgPool;

use crate::db::{ObjectQueries, sql};
use crate::error::{Result, ServerError};
use crate::model;

/// The most parents walked to find a job's root. Far deeper than any real tree; it only stops a
/// corrupt parent cycle.
const MAX_DEPTH: usize = 1024;

/// What signs ID tokens: the keys, the issuer URL and the lifetime cap.
#[derive(Debug)]
pub struct Issuer {
    pub keys: OidcKeys,
    /// `public_url`, without a trailing slash.
    pub issuer: String,
    pub max_lifetime_secs: u32,
}

/// Mints an ID token for job `id`, which must be claimed, running or cancelling. The caller has
/// already been checked to hold the job's own token.
pub async fn issue(
    pool: &PgPool,
    issuer: &Issuer,
    id: JobId,
    req: &CreateIdToken,
) -> Result<IssuedIdToken> {
    validate_id_token_request(req, issuer.max_lifetime_secs)?;
    let job = pool.get::<Job>(id).await?;
    let Some(runner_id) = job.spec.state.owner() else {
        return Err(ServerError::api(
            Code::IdTokenJobInactive,
            format!("job {id} is {}", job.spec.state.kind().as_str()),
        ));
    };
    let project = pool
        .get::<Project>(
            job.project.ok_or_else(|| {
                ServerError::api(Code::Internal, format!("job {id} has no project"))
            })?,
        )
        .await?;
    let root = root_of(pool, &job).await?;
    let (trigger, trigger_name, trigger_id) = root_trigger(pool, &root).await?;
    let runner = pool.get::<Runner>(runner_id).await?;
    let run = match job.spec.spec_run {
        None => None,
        Some(r) => {
            let spec = pool.get::<JobSpec>(r.spec).await?;
            let run = model::spec::get_run(pool, r.spec, r.number).await?;
            Some(RunClaims {
                spec: spec.name,
                spec_id: r.spec,
                spec_revision: r.revision,
                run_number: r.number,
                run_trigger: run.trigger.into(),
                run_args: run.args,
            })
        }
    };

    let now = Utc::now();
    let lifetime = req.lifetime_secs.unwrap_or(DEFAULT_LIFETIME_SECS);
    let expires_at = now + TimeDelta::seconds(lifetime.into());
    let mut claims = IdTokenClaims {
        iss: issuer.issuer.clone(),
        sub: String::new(),
        aud: req
            .audience
            .clone()
            .unwrap_or_else(|| IdTokenClaims::default_audience(&issuer.issuer, &project.name)),
        iat: now.timestamp(),
        nbf: now.timestamp(),
        exp: expires_at.timestamp(),
        jti: uuid::Uuid::now_v7().to_string(),
        project: project.name.clone(),
        project_id: project.id,
        job_id: id,
        job_name: job.name.clone(),
        parent_job_id: job.spec.parent,
        root_job_id: root.id,
        trigger,
        trigger_name,
        trigger_id,
        created_by: responsible(&root).map(|p| p.claim()),
        run,
        runner_name: runner.name,
        runner_id,
        // Every runner is global until plan 18 gives runners projects (D246).
        runner_scope: RunnerScope::Global,
    };
    claims.sub = claims.subject(project.spec.id_token_sub.as_deref());
    let token = issuer.keys.current.sign(&claims)?;

    sqlx::query(sql::ID_TOKEN_INSERT)
        .bind(&claims.jti)
        .bind(id.0)
        .bind(req.task.as_ref().map(TaskKey::as_str))
        .bind(&claims.aud)
        .bind(&claims.sub)
        .bind(DateTime::from_timestamp(claims.iat, 0).unwrap_or(now))
        .bind(expires_at)
        .execute(pool)
        .await?;
    tracing::info!(job = %id, jti = %claims.jti, aud = %claims.aud, sub = %claims.sub, "issued ID token");
    Ok(IssuedIdToken {
        token,
        jti: claims.jti,
        expires_at,
    })
}

/// The root of a job's tree: the job itself, or its furthest ancestor.
async fn root_of(pool: &PgPool, job: &Object<Job>) -> Result<Object<Job>> {
    let mut root = job.clone();
    for _ in 0..MAX_DEPTH {
        let Some(parent) = root.spec.parent else {
            return Ok(root);
        };
        match pool.find::<Job>(parent).await? {
            Some(p) => root = p,
            // A deleted ancestor (D89): the oldest one left stands in as the root.
            None => return Ok(root),
        }
    }
    Err(ServerError::api(
        Code::Internal,
        format!("job {}'s ancestors form a cycle", job.id),
    ))
}

/// Who `root`'s jobs run for: whoever submitted an optional gate (D299), or else its creator.
fn responsible(root: &Object<Job>) -> Option<&Principal> {
    let gate = root.spec.gate.as_ref().filter(|g| g.optional);
    match gate.and_then(|g| g.submission.as_ref()) {
        Some(submission) => Some(&submission.submitted_by),
        None => root.spec.created_by.as_ref(),
    }
}

/// How the root started, with the webhook's or the gate's name and id. An optional gate is a root
/// that someone submitted (D299), whatever run it came from. A webhook
/// run's jobs carry its delivery as their trigger, so a root from such a run is a webhook root.
async fn root_trigger(
    pool: &PgPool,
    root: &Object<Job>,
) -> Result<(RootTrigger, Option<String>, Option<i64>)> {
    if root.spec.is_optional_gate() {
        return Ok((RootTrigger::Gate, Some(root.name.clone()), Some(root.id.0)));
    }
    Ok(match root.spec.trigger {
        None => (RootTrigger::Manual, None, None),
        Some(Trigger::Webhook { webhook_id, .. }) => {
            let name = pool.find::<Webhook>(webhook_id).await?.map(|w| w.name);
            (RootTrigger::Webhook, name, Some(webhook_id.0))
        }
    })
}

/// Every ID token issued to job `id`, oldest first.
pub async fn list(pool: &PgPool, id: JobId) -> Result<IdTokenList> {
    type Row = (
        String,
        i64,
        Option<String>,
        String,
        String,
        DateTime<Utc>,
        DateTime<Utc>,
    );
    let rows: Vec<Row> = sqlx::query_as(sql::ID_TOKEN_LIST)
        .bind(id.0)
        .fetch_all(pool)
        .await?;
    let items = rows
        .into_iter()
        .map(
            |(jti, job_id, task, audience, sub, issued_at, expires_at)| IdTokenRecord {
                jti,
                job_id: JobId(job_id),
                task: task.and_then(|t| TaskKey::new(&t).ok()),
                audience,
                sub,
                issued_at,
                expires_at,
            },
        )
        .collect();
    Ok(IdTokenList { items })
}
