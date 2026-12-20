//! Artifact create, upload, completion, download links, updates and deletes (plan 20).

use chrono::{DateTime, Utc};
use metor_ci_types::api::{
    ActionRun, ApiError, CreateArtifact, DownloadLink, NewArtifact, Put, UploadUrl,
};
use metor_ci_types::artifact::DEFAULT_CONTEXT;
use metor_ci_types::codes::Code;
use metor_ci_types::spec::Input;
use metor_ci_types::validate::{validate_artifact_create, validate_artifact_update};
use metor_ci_types::{
    Artifact, ArtifactId, ArtifactKind, ArtifactKindName, BlobState, Job, JobId, Object,
    ValidationError, Violation,
};
use metor_ci_types::{Principal, Trigger};
use serde_json::json;
use sqlx::PgPool;

use super::precondition;
use crate::db::{LockMode, ObjectQueries, Tx, sql};
use crate::error::{Result, ServerError};
use crate::store::{ArtifactStore, Audience};

/// The content type a file without one is stored with.
const OCTET_STREAM: &str = "application/octet-stream";

/// What [`create`] did.
#[derive(Debug)]
pub enum Created {
    /// A new artifact.
    New(Object<Artifact>),
    /// The job's annotation with the same context, or action with the same label, replaced
    /// (D187, D188).
    Replaced(Object<Artifact>),
}

impl Created {
    /// The artifact, new or replaced.
    pub fn into_object(self) -> Object<Artifact> {
        match self {
            Self::New(o) | Self::Replaced(o) => o,
        }
    }
}

/// `POST /artifacts`: an artifact on a job, in the job's project.
///
/// Files and test reports need a store (D203) and start `uploading`. An annotation replaces
/// the job's annotation with the same context, and an action the job's action with the same
/// label. `inputs` are an action's, read from its program before the transaction.
pub async fn create(
    mut tx: Tx,
    store: Option<&ArtifactStore>,
    req: CreateArtifact,
    inputs: Vec<Input>,
) -> Result<Created> {
    validate_artifact_create(&req)?;
    // Keeps the job from being deleted meanwhile, without holding up its runner's updates.
    let job = tx.lock::<Job>(req.job, LockMode::KeyShare, None).await?;
    if let Some(key) = &req.task
        && !job.spec.tasks.iter().any(|t| &t.id == key)
    {
        return Err(violation(
            "/task",
            format!("job {} has no task {key:?}", job.id),
        ));
    }
    let blob = |size: u64, sha256: String| -> Result<BlobState> {
        let store = store.ok_or_else(disabled)?;
        if size > store.max_bytes {
            return Err(violation(
                "/size",
                format!(
                    "{size} bytes is over the server's limit of {}",
                    store.max_bytes
                ),
            ));
        }
        Ok(BlobState::Uploading { size, sha256 })
    };
    let kind = match req.kind {
        NewArtifact::File {
            path,
            content_type,
            size,
            sha256,
        } => ArtifactKind::File {
            path,
            content_type: content_type.unwrap_or_else(|| OCTET_STREAM.into()),
            blob: blob(size, sha256)?,
        },
        NewArtifact::TestReport {
            path,
            format,
            counts,
            size,
            sha256,
        } => ArtifactKind::TestReport {
            path,
            format,
            counts,
            blob: blob(size, sha256)?,
        },
        NewArtifact::Annotation {
            context,
            style,
            body,
        } => ArtifactKind::Annotation {
            context: context.unwrap_or_else(|| DEFAULT_CONTEXT.into()),
            style,
            body,
        },
        NewArtifact::Action {
            label,
            description,
            program,
        } => ArtifactKind::Action {
            label,
            description: description.unwrap_or_default(),
            program,
            inputs,
        },
    };
    let artifact = Artifact {
        job: job.id,
        task: req.task,
        spec_run: job.spec.spec_run,
        kind,
    };
    let name = artifact.name().to_owned();
    let kind = artifact.kind_name();
    if matches!(
        kind,
        ArtifactKindName::Annotation | ArtifactKindName::Action
    ) {
        let existing: Option<i64> = sqlx::query_scalar(sql::FIND_NAMED_ARTIFACT)
            .bind(job.id.0)
            .bind(&name)
            .bind(kind.as_str())
            .fetch_optional(tx.conn())
            .await?;
        if let Some(id) = existing {
            let old = tx
                .lock::<Artifact>(ArtifactId(id), LockMode::NoKeyUpdate, None)
                .await?;
            let new = if old.spec == artifact {
                old
            } else {
                tx.update(&old, name, &artifact).await?
            };
            tx.commit().await?;
            return Ok(Created::Replaced(new));
        }
    }
    let obj = tx.insert(job.project, name, &artifact).await?;
    tx.commit().await?;
    Ok(Created::New(obj))
}

/// `POST /artifacts/{id}/upload`: a presigned `PUT` for an uploading artifact's bytes.
pub async fn upload_url(
    pool: &PgPool,
    store: Option<&ArtifactStore>,
    who: Audience,
    id: ArtifactId,
) -> Result<UploadUrl> {
    let obj = get(pool, id).await?;
    let (size, sha256) = match obj.spec.blob() {
        Some(BlobState::Uploading { size, sha256 }) => (*size, sha256),
        Some(_) => {
            return Err(ServerError::api(
                Code::BlobAlreadyUploaded,
                format!("artifact {id} is already complete"),
            ));
        }
        None => return Err(no_bytes(id)),
    };
    let store = store.ok_or_else(disabled)?;
    Ok(store.upload_url(
        who,
        &store.key(obj.spec.job, obj.id),
        size,
        sha256,
        obj.spec.content_type(),
        Utc::now(),
    ))
}

/// `POST /artifacts/{id}/complete`: checks the store holds the declared bytes and marks the
/// artifact `ready`. Completing a ready artifact returns it unchanged.
pub async fn complete(
    pool: &PgPool,
    store: Option<&ArtifactStore>,
    id: ArtifactId,
) -> Result<Object<Artifact>> {
    let obj = get(pool, id).await?;
    let (size, sha256) = match obj.spec.blob() {
        Some(BlobState::Uploading { size, sha256 }) => (*size, sha256.clone()),
        Some(BlobState::Ready { .. }) => return Ok(obj),
        Some(BlobState::Expired { .. }) => return Err(expired(id)),
        None => return Err(no_bytes(id)),
    };
    let store = store.ok_or_else(disabled)?;
    let stored = store.head(&store.key(obj.spec.job, obj.id)).await?;
    let mismatch = |why: String| -> ServerError {
        ApiError::new(Code::ArtifactUploadMismatch, why)
            .with_details(json!({ "size": size, "sha256": sha256 }))
            .into()
    };
    let Some(stored) = stored else {
        return Err(mismatch(format!("nothing was uploaded for artifact {id}")));
    };
    if stored.size != size {
        return Err(mismatch(format!(
            "the store holds {} bytes; {size} were declared",
            stored.size
        )));
    }
    // The upload URL signs the checksum, so a store that doesn't report it still checked it.
    if stored.sha256.as_ref().is_some_and(|s| *s != sha256) {
        return Err(mismatch("the stored bytes have a different sha256".into()));
    }
    let mut tx = Tx::begin(pool).await?;
    let old = tx.lock::<Artifact>(id, LockMode::NoKeyUpdate, None).await?;
    let mut spec = old.spec.clone();
    match spec.blob_mut() {
        Some(blob @ BlobState::Uploading { .. }) => {
            *blob = BlobState::Ready { size, sha256 };
        }
        _ => return Ok(old),
    }
    let new = tx.update(&old, old.name.clone(), &spec).await?;
    tx.commit().await?;
    Ok(new)
}

/// `POST /artifacts/{id}/link`: a presigned download URL for a ready artifact (D191).
pub async fn link(
    pool: &PgPool,
    store: Option<&ArtifactStore>,
    who: Audience,
    id: ArtifactId,
) -> Result<DownloadLink> {
    let obj = get(pool, id).await?;
    match obj.spec.blob() {
        Some(BlobState::Ready { .. }) => {}
        Some(BlobState::Uploading { .. }) => {
            return Err(ServerError::api(
                Code::ArtifactNotReady,
                format!("artifact {id} hasn't been completed"),
            ));
        }
        Some(BlobState::Expired { .. }) => return Err(expired(id)),
        None => return Err(no_bytes(id)),
    }
    let store = store.ok_or_else(disabled)?;
    let filename = obj.name.rsplit('/').next().unwrap_or(&obj.name);
    Ok(store.download_link(
        who,
        &store.key(obj.spec.job, obj.id),
        filename,
        obj.spec.content_type(),
        Utc::now(),
    ))
}

/// `PUT /artifacts/{id}`: replaces an annotation's style and body.
pub async fn update(mut tx: Tx, id: ArtifactId, put: Put<Artifact>) -> Result<Object<Artifact>> {
    let expected = precondition(&put)?;
    let old = tx
        .lock::<Artifact>(id, LockMode::NoKeyUpdate, Some(expected))
        .await?;
    validate_artifact_update(&old.spec, &put.spec)?;
    if put.spec == old.spec {
        return Ok(old);
    }
    let new = tx.update(&old, old.name.clone(), &put.spec).await?;
    tx.commit().await?;
    Ok(new)
}

/// `DELETE /artifacts/{id}`: the object now, its bytes at the next sweep.
pub async fn delete(mut tx: Tx, id: ArtifactId, expected: Option<i64>) -> Result<()> {
    let old = tx.lock::<Artifact>(id, LockMode::Update, expected).await?;
    drop_artifact(&mut tx, &old).await?;
    tx.commit().await
}

/// Deletes every artifact of `job`, which the caller has locked, inside `tx` (D182).
pub async fn delete_for_job(tx: &mut Tx, job: JobId) -> Result<()> {
    let ids: Vec<i64> = sqlx::query_scalar(sql::ARTIFACTS_OF_JOB)
        .bind(job.0)
        .fetch_all(tx.conn())
        .await?;
    for old in tx.lock_many::<Artifact>(&ids, LockMode::Update).await? {
        drop_artifact(tx, &old).await?;
    }
    Ok(())
}

/// Moves ready artifacts older than `cutoff` to `expired` and queues their bytes for deletion
/// (D185). Returns how many expired.
pub async fn expire(pool: &PgPool, cutoff: DateTime<Utc>, limit: i64) -> Result<u64> {
    let ids: Vec<i64> = sqlx::query_scalar(sql::ARTIFACTS_IN_STATE_BEFORE)
        .bind("ready")
        .bind(cutoff)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    let mut n = 0;
    for id in ids {
        let mut tx = Tx::begin(pool).await?;
        let old = tx
            .lock::<Artifact>(ArtifactId(id), LockMode::NoKeyUpdate, None)
            .await?;
        let mut spec = old.spec.clone();
        let Some(blob @ BlobState::Ready { .. }) = spec.blob_mut() else {
            continue;
        };
        *blob = BlobState::Expired {
            size: blob.size(),
            sha256: blob.sha256().to_owned(),
            expired_at: tx.now,
        };
        tx.update(&old, old.name.clone(), &spec).await?;
        queue_bytes(&mut tx, &old).await?;
        tx.commit().await?;
        n += 1;
    }
    Ok(n)
}

/// Deletes artifacts still uploading since before `cutoff`, whose upload URLs have long
/// expired. Returns how many.
pub async fn abandon(pool: &PgPool, cutoff: DateTime<Utc>, limit: i64) -> Result<u64> {
    let ids: Vec<i64> = sqlx::query_scalar(sql::ARTIFACTS_IN_STATE_BEFORE)
        .bind("uploading")
        .bind(cutoff)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    let mut n = 0;
    for id in ids {
        let mut tx = Tx::begin(pool).await?;
        let old = tx
            .lock::<Artifact>(ArtifactId(id), LockMode::Update, None)
            .await?;
        if !matches!(old.spec.blob(), Some(BlobState::Uploading { .. })) {
            continue;
        }
        drop_artifact(&mut tx, &old).await?;
        tx.commit().await?;
        n += 1;
    }
    Ok(n)
}

/// Deletes queued bytes from the store, up to `limit` keys. Returns how many were deleted.
pub async fn drain_deletions(pool: &PgPool, store: &ArtifactStore, limit: i64) -> Result<u64> {
    let keys: Vec<String> = sqlx::query_scalar(sql::QUEUED_BLOB_DELETIONS)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    let mut n = 0;
    for key in keys {
        store.delete(&store.prefixed(&key)).await?;
        sqlx::query(sql::DELETE_BLOB_DELETION)
            .bind(&key)
            .execute(pool)
            .await?;
        n += 1;
    }
    Ok(n)
}

/// Deletes `old`, which must be locked, and queues its bytes for deletion.
async fn drop_artifact(tx: &mut Tx, old: &Object<Artifact>) -> Result<()> {
    tx.delete(old).await?;
    queue_bytes(tx, old).await
}

/// Queues an artifact's bytes for the next sweep, if it may have any. Keys are queued without
/// the store's prefix, so they survive a store being unconfigured meanwhile.
async fn queue_bytes(tx: &mut Tx, a: &Object<Artifact>) -> Result<()> {
    if a.spec.blob().is_none() {
        return Ok(());
    }
    sqlx::query(sql::QUEUE_BLOB_DELETION)
        .bind(ArtifactStore::relative_key(a.spec.job, a.id))
        .execute(tx.conn())
        .await?;
    Ok(())
}

async fn get(pool: &PgPool, id: ArtifactId) -> Result<Object<Artifact>> {
    pool.find::<Artifact>(id)
        .await?
        .ok_or_else(|| ServerError::not_found(format!("artifact {id}")))
}

fn violation(path: &str, message: String) -> ServerError {
    match ValidationError::check(vec![Violation::new(path, Code::BadArtifact, message)]) {
        Err(e) => e.into(),
        Ok(()) => unreachable!("one violation always fails"),
    }
}

fn disabled() -> ServerError {
    ServerError::api(
        Code::ArtifactsDisabled,
        "this server has no artifact store, so it takes no files or test reports",
    )
}

fn expired(id: ArtifactId) -> ServerError {
    ServerError::api(
        Code::ArtifactExpired,
        format!("artifact {id}'s bytes have expired"),
    )
}

fn no_bytes(id: ArtifactId) -> ServerError {
    ServerError::api(
        Code::BadRequest,
        format!("artifact {id} is an annotation and has no bytes"),
    )
}

/// `POST /artifacts/{id}/run`: evaluates an action's program with `args` and creates its jobs
/// as plain root jobs in the action's project, with `trigger: action` and no spec run (D188).
/// The program sees the publishing job as `ctx.action.job`.
pub async fn run(
    mut tx: Tx,
    id: ArtifactId,
    args: serde_json::Map<String, serde_json::Value>,
    created_by: Principal,
) -> Result<ActionRun> {
    // Keeps the action, and so its job, from being deleted while its jobs are created.
    let action = tx.lock::<Artifact>(id, LockMode::KeyShare, None).await?;
    let ArtifactKind::Action { label, program, .. } = &action.spec.kind else {
        return Err(ServerError::api(
            Code::BadAction,
            format!("artifact {id} isn't an action"),
        ));
    };
    let project = action
        .project
        .ok_or_else(|| ServerError::api(Code::Internal, "the action has no project"))?;
    let ctx = json!({
        "action": {"id": id.0, "label": label, "job": action.spec.job.0},
        "trigger": {"kind": "action", "artifact_id": id.0},
    });
    let program = program.clone();
    let evaluated =
        super::spec::blocking(move || metor_ci_starlark::Program::new(program).run(&args, &ctx))
            .await?;
    let origin = super::job::Origin {
        trigger: Some(Trigger::Action { artifact_id: id }),
        created_by: Some(created_by),
        spec_run: None,
        gate: None,
    };
    let jobs = super::spec::create_tree(
        &mut tx,
        project,
        &evaluated.output,
        None,
        &origin,
        Default::default(),
    )
    .await?;
    tx.commit().await?;
    Ok(ActionRun {
        jobs,
        printed: evaluated.printed,
    })
}
