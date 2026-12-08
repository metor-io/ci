//! Plan 20 O1–O2: artifacts over real HTTP against the dev shell's MinIO (`just s3-up`).

mod common;

use common::*;
use metor_ci_auth::{Role, attenuate_for_job};
use metor_ci_client::Error;
use metor_ci_server::store::ArtifactStore;
use metor_ci_server::tasks::artifacts::sweep_once;
use metor_ci_server::testing::{spawn_test_server, spawn_test_server_with, test_store};
use metor_ci_types::api::{ArtifactFilter, CreateArtifact, NewArtifact};
use metor_ci_types::*;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn file(job: JobId, path: &str, bytes: &[u8]) -> CreateArtifact {
    CreateArtifact {
        job,
        task: Some(TaskKey::new("a").unwrap()),
        kind: NewArtifact::File {
            path: path.into(),
            content_type: Some("text/plain".into()),
            size: bytes.len() as u64,
            sha256: sha256(bytes),
        },
    }
}

fn note(job: JobId, context: &str, body: &str) -> CreateArtifact {
    CreateArtifact {
        job,
        task: None,
        kind: NewArtifact::Annotation {
            context: Some(context.into()),
            style: AnnotationStyle::Warning,
            body: body.into(),
        },
    }
}

#[sqlx::test(migrations = false)]
async fn db_file_uploads_and_downloads_through_presigned_urls(pool: PgPool) {
    let store = test_store().await;
    let server = spawn_test_server_with(pool, |c| c.artifacts = Some(store)).await;
    let c = client(&server, &server.admin_token);
    let job = c
        .project("default")
        .jobs()
        .create(&create_job(&[("a", &[])], &[]))
        .await
        .unwrap();
    let bytes = b"hello, artifact".to_vec();
    let a = c
        .artifacts()
        .upload(&file(job.id, "dist/hello world.txt", &bytes), bytes.clone())
        .await
        .unwrap();
    assert_eq!(a.name, "dist/hello world.txt");
    assert_eq!(a.project, job.project);
    assert_eq!(
        a.spec.blob(),
        Some(&BlobState::Ready {
            size: bytes.len() as u64,
            sha256: sha256(&bytes)
        })
    );
    // Completing again is harmless; a new upload URL isn't.
    assert_eq!(c.artifacts().complete(a.id).await.unwrap(), a);
    let e = c.artifacts().upload_url(a.id).await.unwrap_err();
    assert!(e.is(Code::BlobAlreadyUploaded), "{e}");

    let resp = c.artifacts().download(a.id).await.unwrap();
    let disposition = resp.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        disposition.contains("filename=\"hello world.txt\""),
        "{disposition}"
    );
    assert_eq!(resp.headers()["content-type"], "text/plain");
    assert_eq!(resp.bytes().await.unwrap().as_ref(), bytes.as_slice());
}

#[sqlx::test(migrations = false)]
async fn db_store_rejects_other_bytes(pool: PgPool) {
    let store = test_store().await;
    let server = spawn_test_server_with(pool, |c| c.artifacts = Some(store)).await;
    let c = client(&server, &server.admin_token);
    let job = new_job_http(&c).await;
    let declared = b"declared bytes".to_vec();
    let a = c
        .artifacts()
        .create(&file(job, "out.txt", &declared))
        .await
        .unwrap();
    assert!(matches!(a.spec.blob(), Some(BlobState::Uploading { .. })));
    // Nothing uploaded yet.
    let e = c.artifacts().complete(a.id).await.unwrap_err();
    assert!(e.is(Code::ArtifactUploadMismatch), "{e}");
    let e = c.artifacts().link(a.id).await.unwrap_err();
    assert!(e.is(Code::ArtifactNotReady), "{e}");

    // The same length with other bytes, and other lengths, are refused by the store itself.
    let url = c.artifacts().upload_url(a.id).await.unwrap();
    let e = c
        .artifacts()
        .put_blob(&url, b"DECLARED BYTES".to_vec())
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Store { .. }), "{e}");
    // A body shorter than the signed length doesn't even leave the client.
    c.artifacts()
        .put_blob(&url, b"declared".to_vec())
        .await
        .unwrap_err();
    let e = c.artifacts().complete(a.id).await.unwrap_err();
    assert!(e.is(Code::ArtifactUploadMismatch), "{e}");
    c.artifacts().put_blob(&url, declared).await.unwrap();
    assert!(
        c.artifacts()
            .complete(a.id)
            .await
            .unwrap()
            .spec
            .blob()
            .unwrap()
            .is_ready()
    );

    // Over the size limit, and paths that leave the work directory.
    let mut big = file(job, "big", b"");
    if let NewArtifact::File { size, .. } = &mut big.kind {
        *size = (1 << 30) + 1;
    }
    let e = c.artifacts().create(&big).await.unwrap_err();
    assert!(e.is(Code::BadArtifact), "{e}");
    let e = c
        .artifacts()
        .create(&file(job, "../etc/passwd", b"x"))
        .await
        .unwrap_err();
    assert!(e.is(Code::BadArtifact), "{e}");
    let mut stray = file(job, "a", b"x");
    stray.task = Some(TaskKey::new("nope").unwrap());
    let e = c.artifacts().create(&stray).await.unwrap_err();
    assert!(e.is(Code::BadArtifact), "{e}");
}

#[sqlx::test(migrations = false)]
async fn db_annotations_replace_by_context_without_a_store(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let c = client(&server, &server.admin_token);
    let job = new_job_http(&c).await;
    // No store: files are disabled, annotations aren't.
    let e = c
        .artifacts()
        .create(&file(job, "a.txt", b"x"))
        .await
        .unwrap_err();
    assert!(e.is(Code::ArtifactsDisabled), "{e}");
    assert_eq!(e.http_status(), 501);

    let first = c
        .artifacts()
        .create(&note(job, "clippy", "**3 warnings**"))
        .await
        .unwrap();
    let second = c
        .artifacts()
        .create(&note(job, "clippy", "clean"))
        .await
        .unwrap();
    assert_eq!(second.id, first.id, "the same context replaces the card");
    assert!(second.version > first.version);
    c.artifacts()
        .create(&note(job, "deploy", "ok"))
        .await
        .unwrap();
    let page = c
        .artifacts()
        .list(
            &ArtifactFilter {
                job: Some(vec![job]),
                kind: Some(vec![ArtifactKindName::Annotation]),
                ..Default::default()
            },
            &Default::default(),
        )
        .await
        .unwrap();
    let names: Vec<&str> = page.items.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["deploy", "clippy"]);

    // A PUT changes the body; the context is fixed.
    let mut edited = second.clone();
    if let ArtifactKind::Annotation { body, .. } = &mut edited.spec.kind {
        *body = "edited".into();
    }
    let edited = c.artifacts().update(&edited).await.unwrap();
    let mut renamed = edited.clone();
    if let ArtifactKind::Annotation { context, .. } = &mut renamed.spec.kind {
        *context = "other".into();
    }
    let e = c.artifacts().update(&renamed).await.unwrap_err();
    assert!(e.is(Code::ServerOwnedField), "{e}");
    let e = c.artifacts().link(edited.id).await.unwrap_err();
    assert!(e.is(Code::BadRequest), "{e}");
}

#[sqlx::test(migrations = false)]
async fn db_deleting_a_job_deletes_its_artifacts_and_bytes(pool: PgPool) {
    let store_cfg = test_store().await;
    let store = ArtifactStore::new(&store_cfg).unwrap();
    let server = spawn_test_server_with(pool.clone(), |c| c.artifacts = Some(store_cfg)).await;
    let c = client(&server, &server.admin_token);
    let job = new_job_http(&c).await;
    let bytes = b"bytes".to_vec();
    let a = c
        .artifacts()
        .upload(&file(job, "a.txt", &bytes), bytes.clone())
        .await
        .unwrap();
    c.artifacts().create(&note(job, "n", "x")).await.unwrap();
    let key = store.key(job, a.id);
    assert!(store.head(&key).await.unwrap().is_some());

    finish_job(&c, job).await;
    c.jobs().delete(job).await.unwrap();
    let left = c
        .artifacts()
        .list(
            &ArtifactFilter {
                job: Some(vec![job]),
                ..Default::default()
            },
            &Default::default(),
        )
        .await
        .unwrap();
    assert!(left.items.is_empty());
    let swept = sweep_once(&pool, &store).await.unwrap().unwrap();
    assert_eq!(swept.deleted, 1, "{swept:?}");
    assert_eq!(store.head(&key).await.unwrap(), None);
}

#[sqlx::test(migrations = false)]
async fn db_expired_bytes_are_deleted_and_the_artifact_kept(pool: PgPool) {
    let store_cfg = test_store().await;
    let store = ArtifactStore::new(&store_cfg).unwrap();
    let server = spawn_test_server_with(pool.clone(), |c| c.artifacts = Some(store_cfg)).await;
    let c = client(&server, &server.admin_token);
    let job = new_job_http(&c).await;
    let bytes = b"old".to_vec();
    let a = c
        .artifacts()
        .upload(&file(job, "old.txt", &bytes), bytes.clone())
        .await
        .unwrap();
    let stuck = c
        .artifacts()
        .create(&file(job, "stuck.txt", b"never sent"))
        .await
        .unwrap();
    let later = chrono::Utc::now() + chrono::TimeDelta::seconds(5);
    use metor_ci_server::model::artifact;
    assert_eq!(artifact::expire(&pool, later, 100).await.unwrap(), 1);
    assert_eq!(artifact::abandon(&pool, later, 100).await.unwrap(), 1);
    let expired = c.artifacts().get(a.id).await.unwrap();
    assert!(
        matches!(
            expired.spec.blob(),
            Some(BlobState::Expired { size: 3, .. })
        ),
        "{expired:?}"
    );
    let e = c.artifacts().link(a.id).await.unwrap_err();
    assert!(e.is(Code::ArtifactExpired), "{e}");
    assert_eq!(e.http_status(), 410);
    assert!(
        c.artifacts()
            .get(stuck.id)
            .await
            .unwrap_err()
            .is_not_found()
    );
    let swept = sweep_once(&pool, &store).await.unwrap().unwrap();
    assert_eq!(swept.deleted, 2, "{swept:?}");
    assert_eq!(store.head(&store.key(job, a.id)).await.unwrap(), None);
}

#[sqlx::test(migrations = false)]
async fn db_job_tokens_write_only_their_own_jobs_artifacts(pool: PgPool) {
    let server = spawn_test_server(pool).await;
    let admin = client(&server, &server.admin_token);
    let runner_tok = server.mint(Role::Runner, Some("box"));
    let runner = client(&server, &runner_tok);
    let me = runner
        .runners()
        .register("box", Default::default())
        .await
        .unwrap();
    let mine = new_job_http(&admin).await;
    let other = new_job_http(&admin).await;
    http_claim_running(&runner, mine, me.id).await;
    let job_tok = attenuate_for_job(&runner_tok, mine.0, std::time::SystemTime::now()).unwrap();
    let task = client(&server, &job_tok);

    let card = task
        .artifacts()
        .create(&note(mine, "n", "hi"))
        .await
        .unwrap();
    let e = task
        .artifacts()
        .create(&note(other, "n", "hi"))
        .await
        .unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");
    let theirs = admin
        .artifacts()
        .create(&note(other, "n", "x"))
        .await
        .unwrap();
    let mut edit = theirs.clone();
    if let ArtifactKind::Annotation { body, .. } = &mut edit.spec.kind {
        *body = "y".into();
    }
    let e = task.artifacts().update(&edit).await.unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");
    // Users read artifacts but don't write or delete them.
    let user = client(&server, &server.mint(Role::User, None));
    assert_eq!(user.artifacts().get(card.id).await.unwrap(), card);
    let e = user
        .artifacts()
        .create(&note(mine, "u", "x"))
        .await
        .unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");
    let e = user.artifacts().delete(card.id).await.unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");
    // A task takes back its own job's cards, not another job's.
    let e = task.artifacts().delete(theirs.id).await.unwrap_err();
    assert!(e.is(Code::Forbidden), "{e}");
    task.artifacts().delete(card.id).await.unwrap();
    admin.artifacts().delete(theirs.id).await.unwrap();
}

async fn new_job_http(c: &metor_ci_client::Client) -> JobId {
    c.project("default")
        .jobs()
        .create(&create_job(&[("a", &[])], &[]))
        .await
        .unwrap()
        .id
}

/// Cancels a pending job, so it can be deleted.
async fn finish_job(c: &metor_ci_client::Client, job: JobId) {
    c.jobs().cancel(job).await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn db_watches_filter_by_job_and_kind(pool: PgPool) {
    use futures_util::StreamExt;

    let server = spawn_test_server(pool).await;
    let c = client(&server, &server.admin_token);
    let mine = new_job_http(&c).await;
    let other = new_job_http(&c).await;
    let filter = ArtifactFilter {
        job: Some(vec![mine]),
        kind: Some(vec![ArtifactKindName::Annotation]),
        ..Default::default()
    };
    let as_of = c
        .artifacts()
        .list(&filter, &Default::default())
        .await
        .unwrap()
        .as_of;
    let mut w = c.artifacts().watch(filter, Some(as_of));
    c.artifacts()
        .create(&note(other, "n", "elsewhere"))
        .await
        .unwrap();
    let card = c
        .artifacts()
        .create(&note(mine, "n", "here"))
        .await
        .unwrap();
    let ev = tokio::time::timeout(std::time::Duration::from_secs(30), w.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match ev {
        Event::Create { object, .. } => assert_eq!(object.id, card.id),
        other => panic!("expected the card's create, got {other:?}"),
    }
}

/// One artifact's watch, which the job page uses to follow the action that made its job. A
/// browser can't see a failed upgrade's status, so a missing route kept it reconnecting, and
/// queued every other socket behind it.
#[sqlx::test(migrations = false)]
async fn db_one_artifact_can_be_watched(pool: PgPool) {
    use futures_util::StreamExt;
    use metor_ci_types::api::Ref;

    let server = spawn_test_server(pool).await;
    let c = client(&server, &server.admin_token);
    let job = new_job_http(&c).await;
    let card = c
        .artifacts()
        .create(&note(job, "n", "first"))
        .await
        .unwrap();
    let mut w = c
        .artifacts()
        .watch_one(Ref::Id(card.id), Some(card.version));
    c.artifacts()
        .create(&note(job, "other", "elsewhere"))
        .await
        .unwrap();
    c.artifacts()
        .create(&note(job, "n", "second"))
        .await
        .unwrap();
    let ev = tokio::time::timeout(std::time::Duration::from_secs(30), w.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match ev {
        Event::Update { object, .. } => assert_eq!(object.id, card.id),
        other => panic!("expected the card's update, got {other:?}"),
    }

    let mut missing = c.artifacts().watch_one(Ref::Id(ArtifactId(i64::MAX)), None);
    let e = tokio::time::timeout(std::time::Duration::from_secs(30), missing.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(e.is(Code::NotFound), "{e}");
}

/// Actions (plan 20 §8, D188, D189): a task publishes a checked program, the same label
/// replaces it, and running it creates plain root jobs that see the publishing job. Users
/// run actions; job tokens and runners don't, and bindings can grant `run` by label.
#[sqlx::test(migrations = false)]
async fn db_actions_run_their_program_as_root_jobs(pool: PgPool) {
    use metor_ci_types::api::{JobFilter, RunAction};
    use metor_ci_types::artifact::ArtifactKind;

    let server = spawn_test_server(pool).await;
    let admin = client(&server, &server.admin_token);
    let runner_tok = server.mint(Role::Runner, Some("box"));
    let runner = client(&server, &runner_tok);
    let me = runner
        .runners()
        .register("box", Default::default())
        .await
        .unwrap();
    let mine = new_job_http(&admin).await;
    http_claim_running(&runner, mine, me.id).await;
    let job_tok = attenuate_for_job(&runner_tok, mine.0, std::time::SystemTime::now()).unwrap();
    let task = client(&server, &job_tok);
    let action = |label: &str, program: &str| CreateArtifact {
        job: mine,
        task: None,
        kind: NewArtifact::Action {
            label: label.into(),
            description: Some("Ship it".into()),
            program: program.into(),
        },
    };

    // A program without main fails the upload, as a spec's would.
    let e = task
        .artifacts()
        .create(&action("Deploy", "x = 1"))
        .await
        .unwrap_err();
    assert!(e.is(Code::SpecInvalid), "{e}");
    let first = task
        .artifacts()
        .create(&action("Deploy", "def main():\n    return []"))
        .await
        .unwrap();
    let program = "def main(target = choice(['staging', 'prod'], default = 'staging'), ctx = None):\n    \
        print('deploying', target)\n    \
        return job('deploy-' + target, [task('t', 'echo %d' % ctx.action.job)])";
    let deploy = task
        .artifacts()
        .create(&action("Deploy", program))
        .await
        .unwrap();
    assert_eq!(deploy.id, first.id, "the same label replaces the action");
    let ArtifactKind::Action { inputs, .. } = &deploy.spec.kind else {
        panic!("{deploy:?}");
    };
    assert_eq!(inputs[0].name, "target");

    // Job tokens and runners can't run it; a user can.
    let run = |args: serde_json::Value| RunAction {
        args: args.as_object().unwrap().clone(),
    };
    for c in [&task, &runner] {
        let e = c
            .artifacts()
            .run(deploy.id, &run(serde_json::json!({})))
            .await
            .unwrap_err();
        assert!(e.is(Code::Forbidden), "{e}");
    }
    let user = client(&server, &server.mint(Role::User, None));
    let e = user
        .artifacts()
        .run(deploy.id, &run(serde_json::json!({"target": "moon"})))
        .await
        .unwrap_err();
    assert!(e.is(Code::BadArgs), "{e}");
    let ran = user
        .artifacts()
        .run(deploy.id, &run(serde_json::json!({"target": "prod"})))
        .await
        .unwrap();
    assert_eq!(ran.printed, ["deploying prod"]);
    let made = admin.jobs().get(ran.jobs[0]).await.unwrap();
    assert_eq!(made.name, "deploy-prod");
    assert_eq!(made.spec.parent, None);
    assert_eq!(made.spec.spec_run, None);
    assert_eq!(
        made.spec.trigger,
        Some(Trigger::Action {
            artifact_id: deploy.id
        })
    );
    assert_eq!(made.spec.tasks[0].cmds, [format!("echo {}", mine.0)]);
    assert!(made.spec.created_by.is_some());
    let by_action = admin
        .jobs()
        .list(
            &JobFilter {
                action: Some(deploy.id),
                ..JobFilter::default()
            },
            &Default::default(),
        )
        .await
        .unwrap()
        .items;
    assert_eq!(by_action.iter().map(|j| j.id).collect::<Vec<_>>(), ran.jobs);

    // Files can't be run.
    let note_card = admin
        .artifacts()
        .create(&note(mine, "n", "hi"))
        .await
        .unwrap();
    let e = admin
        .artifacts()
        .run(note_card.id, &run(serde_json::json!({})))
        .await
        .unwrap_err();
    assert!(e.is(Code::BadAction), "{e}");
}
