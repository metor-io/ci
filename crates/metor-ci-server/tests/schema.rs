use std::time::Duration;

use chrono::{DateTime, Utc};
use metor_ci_server::db::convert::{
    ConvertError, event_from_row, object_to_event_payload, prev_state_of, spec_to_payload,
    to_object,
};
use metor_ci_server::db::entities::{DbObjectType, event_watermark, events, log_chunks, objects};
use metor_ci_server::db::{DEPENDS_ON_INDEX_PREDICATE, EVENTS_CHANNEL, Migrator};
use metor_ci_types::{Code, Coded, Event, Job, JobId, JobState, Object, Runner, RunnerId};
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait,
    FromQueryResult, NotSet, PaginatorTrait, RuntimeErr, Set, SqlxPostgresConnector, Statement,
    TransactionTrait,
};
use sea_orm_migration::MigratorTrait;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgListener;

type R = Result<(), Box<dyn std::error::Error + Send + Sync>>;

async fn setup(pool: &PgPool) -> Result<DatabaseConnection, DbErr> {
    let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone());
    Migrator::up(&db, None).await?;
    Ok(db)
}

fn db_state(e: &DbErr) -> Option<String> {
    match e {
        DbErr::Exec(RuntimeErr::SqlxError(e)) | DbErr::Query(RuntimeErr::SqlxError(e)) => {
            Some(e.as_database_error()?.code()?.into_owned())
        }
        _ => None,
    }
}

fn sqlx_state(e: &sqlx::Error) -> Option<String> {
    Some(e.as_database_error()?.code()?.into_owned())
}

fn ts(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn job_payload(state: Value, deps: &[i64]) -> Value {
    json!({"tasks": [{"id": "build", "cmds": ["make"]}], "state": state, "depends_on": deps})
}

fn stmt(sql: &str, vals: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, vals)
}

async fn nextval(c: &impl ConnectionTrait) -> Result<i64, DbErr> {
    let row = c
        .query_one_raw(stmt("SELECT nextval('metor_version_seq') AS v", vec![]))
        .await?
        .ok_or(DbErr::RecordNotFound("nextval".into()))?;
    row.try_get("", "v")
}

/// Inserts an object outside the commit() path, with a fresh version.
async fn insert_object(
    db: &DatabaseConnection,
    ty: DbObjectType,
    name: &str,
    payload: Value,
) -> Result<objects::Model, DbErr> {
    let version = nextval(db).await?;
    objects::ActiveModel {
        id: NotSet,
        r#type: Set(ty),
        name: Set(name.into()),
        version: Set(version),
        payload: Set(payload),
        ..Default::default()
    }
    .insert(db)
    .await
}

#[sqlx::test(migrations = false)]
async fn db_migrate_up_down_up(pool: PgPool) -> R {
    let db = setup(&pool).await?;
    let exists = "SELECT to_regclass('objects') IS NOT NULL";
    assert!(
        sqlx::query_scalar::<_, bool>(exists)
            .fetch_one(&pool)
            .await?
    );
    Migrator::down(&db, None).await?;
    assert!(
        !sqlx::query_scalar::<_, bool>(exists)
            .fetch_one(&pool)
            .await?
    );
    let seq = "SELECT to_regclass('metor_version_seq') IS NOT NULL";
    assert!(!sqlx::query_scalar::<_, bool>(seq).fetch_one(&pool).await?);
    Migrator::up(&db, None).await?;
    assert!(
        sqlx::query_scalar::<_, bool>(exists)
            .fetch_one(&pool)
            .await?
    );
    assert_eq!(event_watermark::Entity::find().count(&db).await?, 1);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_insert_without_version_fails(pool: PgPool) -> R {
    let db = setup(&pool).await?;
    let err = sqlx::query("INSERT INTO objects (type, name, payload) VALUES ('runner', 'r', '{}')")
        .execute(&pool)
        .await
        .unwrap_err();
    assert_eq!(sqlx_state(&err).as_deref(), Some("23502"));
    let err = objects::ActiveModel {
        r#type: Set(DbObjectType::Runner),
        name: Set("r".into()),
        payload: Set(json!({})),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap_err();
    assert_eq!(db_state(&err).as_deref(), Some("23502"));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_commit_sql_bumps_version(pool: PgPool) -> R {
    let db = setup(&pool).await?;
    let mut listener = PgListener::connect_with(&pool).await?;
    listener.listen(EVENTS_CHANNEL).await?;

    let job: Job = serde_json::from_value(job_payload(json!({"state": "pending"}), &[]))?;
    let fetch = async |txn: &sea_orm::DatabaseTransaction, sql: &str, vals| -> Result<_, DbErr> {
        let row = txn
            .query_one_raw(stmt(sql, vals))
            .await?
            .ok_or(DbErr::RecordNotFound(sql.into()))?;
        objects::Model::from_query_result(&row, "")
    };
    let insert_event = async |txn: &sea_orm::DatabaseTransaction,
                              seq: i64,
                              id: i64,
                              op: &str,
                              payload: Option<Value>,
                              prev: Option<Value>|
           -> Result<(), DbErr> {
        txn.execute_raw(stmt(
            "INSERT INTO events (seq, object_type, object_id, op, payload, prev_state) \
             VALUES ($1, 'job', $2, $3, $4, $5)",
            vec![
                seq.into(),
                id.into(),
                op.into(),
                payload.into(),
                prev.into(),
            ],
        ))
        .await?;
        Ok(())
    };

    // Create.
    let txn = db.begin().await?;
    txn.execute_unprepared("SELECT pg_current_xact_id()")
        .await?;
    let v1 = nextval(&txn).await?;
    let row = fetch(
        &txn,
        "INSERT INTO objects (type, name, payload, version) VALUES ('job', $1, $2, $3) RETURNING *",
        vec!["j".into(), spec_to_payload(&job)?.into(), v1.into()],
    )
    .await?;
    let created = to_object::<Job>(row)?;
    let id: i64 = created.id.into();
    insert_event(
        &txn,
        v1,
        id,
        "create",
        Some(object_to_event_payload(&created)?),
        None,
    )
    .await?;
    txn.execute_unprepared(&format!("SELECT pg_notify('{EVENTS_CHANNEL}', '{v1}')"))
        .await?;
    txn.commit().await?;
    assert_eq!(created.version, v1);

    // Update.
    let mut running = job.clone();
    running.state = JobState::Running {
        runner_id: RunnerId::from(7),
        started_at: ts("2026-11-27T10:00:00Z"),
    };
    let txn = db.begin().await?;
    txn.execute_unprepared("SELECT pg_current_xact_id()")
        .await?;
    let v2 = nextval(&txn).await?;
    let row = fetch(
        &txn,
        "UPDATE objects SET name = $1, payload = $2, version = $3, updated_at = now() \
         WHERE id = $4 RETURNING *",
        vec![
            "j".into(),
            spec_to_payload(&running)?.into(),
            v2.into(),
            id.into(),
        ],
    )
    .await?;
    let updated = to_object::<Job>(row)?;
    let prev = prev_state_of(&job)?;
    assert_eq!(prev, json!({"state": {"state": "pending"}}));
    insert_event(
        &txn,
        v2,
        id,
        "update",
        Some(object_to_event_payload(&updated)?),
        Some(prev),
    )
    .await?;
    txn.commit().await?;
    assert!(v2 > v1);
    assert_eq!(updated.version, v2);
    assert_eq!(updated.spec, running);

    // Delete.
    let txn = db.begin().await?;
    txn.execute_unprepared("SELECT pg_current_xact_id()")
        .await?;
    let v3 = nextval(&txn).await?;
    fetch(
        &txn,
        "DELETE FROM objects WHERE id = $1 RETURNING *",
        vec![id.into()],
    )
    .await?;
    insert_event(&txn, v3, id, "delete", None, Some(prev_state_of(&running)?)).await?;
    txn.commit().await?;

    let n = tokio::time::timeout(Duration::from_secs(5), listener.recv()).await??;
    assert_eq!(n.payload(), v1.to_string());

    let evs = events::Entity::find().all(&db).await?;
    assert_eq!(
        evs.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![v1, v2, v3]
    );
    let decoded = evs
        .into_iter()
        .map(event_from_row::<Job>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        decoded[0],
        Event::Create {
            seq: v1,
            object: created
        }
    );
    assert_eq!(
        decoded[1],
        Event::Update {
            seq: v2,
            object: updated
        }
    );
    assert_eq!(
        decoded[2],
        Event::Delete {
            seq: v3,
            id: JobId::from(id)
        }
    );
    assert!(objects::Entity::find_by_id(id).one(&db).await?.is_none());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_touch_preserves_version(pool: PgPool) -> R {
    let db = setup(&pool).await?;
    let runner: Runner = serde_json::from_value(json!({"metadata": {"os": "linux"}}))?;
    let row = insert_object(&db, DbObjectType::Runner, "r1", spec_to_payload(&runner)?).await?;
    let now = ts("2026-11-27T12:34:56.123456Z");
    sqlx::query(
        "UPDATE objects SET payload = jsonb_set(payload, '{last_seen}', to_jsonb($1::timestamptz)), \
         updated_at = $1 WHERE id = $2",
    )
    .bind(now)
    .bind(row.id)
    .execute(&pool)
    .await?;
    let after = objects::Entity::find_by_id(row.id)
        .one(&db)
        .await?
        .ok_or("missing")?;
    let o = to_object::<Runner>(after)?;
    assert_eq!(o.version, row.version);
    assert_eq!(o.updated_at, now);
    assert_eq!(o.spec.last_seen, now);
    assert_eq!(o.spec.metadata, runner.metadata);
    assert_eq!(events::Entity::find().count(&db).await?, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_unique_name_non_job(pool: PgPool) -> R {
    let db = setup(&pool).await?;
    insert_object(&db, DbObjectType::Runner, "dup", json!({})).await?;
    let err = insert_object(&db, DbObjectType::Runner, "dup", json!({}))
        .await
        .unwrap_err();
    assert_eq!(db_state(&err).as_deref(), Some("23505"));
    insert_object(&db, DbObjectType::Queue, "dup", json!({})).await?;
    let p = job_payload(json!({"state": "pending"}), &[]);
    insert_object(&db, DbObjectType::Job, "dup", p.clone()).await?;
    insert_object(&db, DbObjectType::Job, "dup", p).await?;
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_job_object_roundtrip(pool: PgPool) -> R {
    let db = setup(&pool).await?;
    let job: Job = serde_json::from_value(json!({
        "tasks": [
            {"id": "a", "cmds": ["true"], "env_vars": {"K": "v"}},
            {"id": "b", "cmds": ["false"], "depends_on": ["a"], "allow_failure": true,
             "state": {"state": "failed", "reason": {"kind": "exit_code", "code": 1},
                       "finished_at": "2026-11-27T10:00:00.5Z"}},
        ],
        "state": {"state": "claimed", "runner_id": 3, "claimed_at": "2026-11-27T09:00:00Z"},
        "depends_on": [1, 2],
        "parent": 1,
        "runner_selector": {"kind": "exact", "key": "os", "value": "linux"},
    }))?;
    let row = insert_object(&db, DbObjectType::Job, "build", spec_to_payload(&job)?).await?;
    let read = objects::Entity::find_by_id(row.id)
        .one(&db)
        .await?
        .ok_or("missing")?;
    assert_eq!(read, row);
    let o: Object<Job> = to_object(read.clone())?;
    assert_eq!(o.spec, job);
    assert_eq!(o.id, JobId::from(row.id));
    assert_eq!(o.version, row.version);
    assert_eq!(o.name, "build");
    assert_eq!(o.derived, Default::default());

    let err = to_object::<Runner>(read.clone()).unwrap_err();
    assert!(matches!(err, ConvertError::WrongType { .. }));
    assert_eq!(err.code(), Code::DbWrongObjectType);
    let corrupt = objects::Model {
        payload: json!({"tasks": 5}),
        ..read
    };
    let err = to_object::<Job>(corrupt).unwrap_err();
    assert_eq!(err.code(), Code::DbCorruptPayload);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_event_roundtrip(pool: PgPool) -> R {
    let db = setup(&pool).await?;
    let runner: Runner = serde_json::from_value(json!({"last_seen": "2026-11-27T00:00:00Z"}))?;
    let row = insert_object(&db, DbObjectType::Runner, "r", spec_to_payload(&runner)?).await?;
    let obj = to_object::<Runner>(row.clone())?;
    let payload = object_to_event_payload(&obj)?;
    assert!(payload.get("derived").is_none());
    assert_eq!(prev_state_of(&runner)?, json!({}));

    let ev = |seq, op: &str, payload: Option<Value>| events::ActiveModel {
        seq: Set(seq),
        object_type: Set(DbObjectType::Runner),
        object_id: Set(row.id),
        op: Set(op.into()),
        payload: Set(payload),
        prev_state: Set(None),
        created_at: NotSet,
    };
    let created = ev(row.version, "create", Some(payload.clone()))
        .insert(&db)
        .await?;
    assert_eq!(
        event_from_row::<Runner>(created)?,
        Event::Create {
            seq: row.version,
            object: obj
        }
    );
    let xid: i64 = sqlx::query_scalar("SELECT xid::text::bigint FROM events WHERE seq = $1")
        .bind(row.version)
        .fetch_one(&pool)
        .await?;
    assert!(xid > 0);

    for (op, p) in [
        ("delete", Some(payload.clone())),
        ("update", None),
        ("create", None),
    ] {
        let err = ev(nextval(&db).await?, op, p)
            .insert(&db)
            .await
            .unwrap_err();
        assert_eq!(db_state(&err).as_deref(), Some("23514"), "{op}");
    }
    let err = ev(nextval(&db).await?, "bogus", Some(payload))
        .insert(&db)
        .await
        .unwrap_err();
    assert_eq!(db_state(&err).as_deref(), Some("23514"));

    let seq = nextval(&db).await?;
    let deleted = ev(seq, "delete", None).insert(&db).await?;
    assert_eq!(
        event_from_row::<Runner>(deleted.clone())?,
        Event::Delete {
            seq,
            id: RunnerId::from(row.id)
        }
    );
    let err = event_from_row::<Job>(deleted.clone()).unwrap_err();
    assert_eq!(err.code(), Code::DbWrongObjectType);
    let err = event_from_row::<Runner>(events::Model {
        op: "bogus".into(),
        ..deleted
    })
    .unwrap_err();
    assert_eq!(err.code(), Code::DbBadEventOp);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_horizon_pair(pool: PgPool) -> R {
    setup(&pool).await?;
    let mut writer = pool.begin().await?;
    let xid: i64 = sqlx::query_scalar("SELECT pg_current_xact_id()::text::bigint")
        .fetch_one(&mut *writer)
        .await?;
    let held: i64 = sqlx::query_scalar("SELECT nextval('metor_version_seq')")
        .fetch_one(&mut *writer)
        .await?;

    let mut hub = pool.acquire().await?;
    let m: i64 =
        sqlx::query_scalar("SELECT coalesce(pg_sequence_last_value('metor_version_seq'), 0)")
            .fetch_one(&mut *hub)
            .await?;
    assert!(m >= held);
    // X must exceed every xid assigned before M was sampled. pg_snapshot_xmax is NOT enough: it
    // is latestCompletedXid + 1, so an in-flight writer holding the newest xid can sit at or
    // above it. A freshly assigned xid is always larger.
    let x: i64 = sqlx::query_scalar("SELECT pg_current_xact_id()::text::bigint")
        .fetch_one(&mut *hub)
        .await?;
    assert!(xid < x);
    let xmin = "SELECT pg_snapshot_xmin(pg_current_snapshot())::text::bigint";
    let open: i64 = sqlx::query_scalar(xmin).fetch_one(&mut *hub).await?;
    assert!(
        open <= xid && open < x,
        "xmin {open} must stay below X {x} while seq {m} is open"
    );

    writer.commit().await?;
    // Other tests' transactions on the cluster can hold xmin back briefly, so poll.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let now: i64 = sqlx::query_scalar(xmin).fetch_one(&mut *hub).await?;
        if now >= x {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "xmin {now} never reached X {x}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_event_watermark_single_row(pool: PgPool) -> R {
    let db = setup(&pool).await?;
    let rows = event_watermark::Entity::find().all(&db).await?;
    assert_eq!(
        rows,
        vec![event_watermark::Model {
            id: true,
            pruned_through: 0
        }]
    );
    let err = sqlx::query("INSERT INTO event_watermark DEFAULT VALUES")
        .execute(&pool)
        .await
        .unwrap_err();
    assert_eq!(sqlx_state(&err).as_deref(), Some("23505"));
    let err = sqlx::query("INSERT INTO event_watermark (id) VALUES (false)")
        .execute(&pool)
        .await
        .unwrap_err();
    assert_eq!(sqlx_state(&err).as_deref(), Some("23514"));
    event_watermark::ActiveModel {
        id: Set(true),
        pruned_through: Set(42),
    }
    .update(&db)
    .await?;
    let row = event_watermark::Entity::find_by_id(true)
        .one(&db)
        .await?
        .ok_or("missing")?;
    assert_eq!(row.pruned_through, 42);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_depends_on_gin_lookup(pool: PgPool) -> R {
    let db = setup(&pool).await?;
    let pending = json!({"state": "pending"});
    let a = insert_object(
        &db,
        DbObjectType::Job,
        "a",
        job_payload(pending.clone(), &[]),
    )
    .await?;
    let other = insert_object(&db, DbObjectType::Job, "o", job_payload(pending, &[])).await?;
    let blocked = insert_object(
        &db,
        DbObjectType::Job,
        "b",
        job_payload(json!({"state": "blocked"}), &[other.id, a.id]),
    )
    .await?;
    insert_object(
        &db,
        DbObjectType::Job,
        "c",
        job_payload(
            json!({"state": "succeeded", "finished_at": "2026-11-27T00:00:00Z"}),
            &[a.id],
        ),
    )
    .await?;
    insert_object(
        &db,
        DbObjectType::Job,
        "d",
        job_payload(json!({"state": "blocked"}), &[other.id]),
    )
    .await?;

    let sql = format!(
        "SELECT id FROM objects WHERE payload->'depends_on' @> $1::jsonb AND {DEPENDS_ON_INDEX_PREDICATE}"
    );
    // Enough unrelated rows that the planner prefers the GIN index over other partial indexes.
    db.execute_unprepared(
        "INSERT INTO objects (type, name, payload, version) \
         SELECT 'job', 'f' || g, jsonb_build_object('tasks', '[]'::jsonb, \
           'state', jsonb_build_object('state', 'blocked'), 'depends_on', jsonb_build_array(g + 100000)), \
           nextval('metor_version_seq') \
         FROM generate_series(1, 5000) g",
    )
    .await?;
    db.execute_unprepared("ANALYZE objects").await?;
    let txn = db.begin().await?;
    let ids = txn
        .query_all_raw(stmt(&sql, vec![json!([a.id]).into()]))
        .await?
        .iter()
        .map(|r| r.try_get::<i64>("", "id"))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(ids, vec![blocked.id]);
    let plan = txn
        .query_all_raw(stmt(&format!("EXPLAIN {sql}"), vec![json!([a.id]).into()]))
        .await?
        .iter()
        .map(|r| r.try_get::<String>("", "QUERY PLAN"))
        .collect::<Result<Vec<_>, _>>()?
        .join("\n");
    assert!(plan.contains("objects_job_depends_on"), "{plan}");
    txn.rollback().await?;
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_log_chunks_pk_and_cascade(pool: PgPool) -> R {
    let db = setup(&pool).await?;
    let job = insert_object(
        &db,
        DbObjectType::Job,
        "j",
        job_payload(json!({"state": "pending"}), &[]),
    )
    .await?;
    let chunk = |seq: i32, stream: &str| log_chunks::ActiveModel {
        job_id: Set(job.id),
        task_key: Set("build".into()),
        seq: Set(seq),
        stream: Set(stream.into()),
        data: Set("hello\n".into()),
        created_at: NotSet,
    };
    chunk(0, "stdout").insert(&db).await?;
    chunk(1, "stderr").insert(&db).await?;
    chunk(2, "system").insert(&db).await?;
    let err = chunk(0, "stdout").insert(&db).await.unwrap_err();
    assert_eq!(db_state(&err).as_deref(), Some("23505"));
    let err = chunk(-1, "stdout").insert(&db).await.unwrap_err();
    assert_eq!(db_state(&err).as_deref(), Some("23514"));
    let err = chunk(3, "stdin").insert(&db).await.unwrap_err();
    assert_eq!(db_state(&err).as_deref(), Some("23514"));
    let err = log_chunks::ActiveModel {
        job_id: Set(job.id + 1000),
        ..chunk(0, "stdout")
    }
    .insert(&db)
    .await
    .unwrap_err();
    assert_eq!(db_state(&err).as_deref(), Some("23503"));

    assert_eq!(log_chunks::Entity::find().count(&db).await?, 3);
    objects::Entity::delete_by_id(job.id).exec(&db).await?;
    assert_eq!(log_chunks::Entity::find().count(&db).await?, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_notify_delivered_on_commit(pool: PgPool) -> R {
    setup(&pool).await?;
    let mut listener = PgListener::connect_with(&pool).await?;
    listener.listen(EVENTS_CHANNEL).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_notify($1, $2)")
        .bind(EVENTS_CHANNEL)
        .bind("42")
        .execute(&mut *tx)
        .await?;
    assert!(
        tokio::time::timeout(Duration::from_millis(300), listener.recv())
            .await
            .is_err(),
        "delivered before commit"
    );
    tx.commit().await?;
    let n = tokio::time::timeout(Duration::from_secs(5), listener.recv()).await??;
    assert_eq!(n.channel(), EVENTS_CHANNEL);
    assert_eq!(n.payload(), "42");
    Ok(())
}
