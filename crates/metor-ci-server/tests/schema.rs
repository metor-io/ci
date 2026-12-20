use std::time::Duration;

use chrono::{DateTime, Utc};
use metor_ci_server::db::convert::{ConvertError, event_payload, prev_state_of};
use metor_ci_server::db::{
    DEPENDS_ON_INDEX_PREDICATE, EVENTS_CHANNEL, EventRow, Migrator, ObjectRow, migrate, sql,
};
use metor_ci_types::{
    Code, Coded, Event, Job, JobId, JobState, Object, ObjectType, Runner, RunnerId,
};
use sea_orm::SqlxPostgresConnector;
use sea_orm_migration::MigratorTrait;
use serde_json::{Value, json};
use sqlx::postgres::PgListener;
use sqlx::{PgExecutor, PgPool};

type R = Result<(), Box<dyn std::error::Error + Send + Sync>>;

fn sqlx_state(e: &sqlx::Error) -> Option<String> {
    Some(e.as_database_error()?.code()?.into_owned())
}

fn ts(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn job_payload(state: Value, deps: &[i64]) -> Value {
    json!({"tasks": [{"id": "build", "cmds": ["make"]}], "state": state, "depends_on": deps})
}

async fn nextval<'e>(exec: impl PgExecutor<'e>) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT nextval('metor_version_seq')")
        .fetch_one(exec)
        .await
}

/// Inserts an object outside the `Tx` path, with a fresh version.
async fn insert_object(
    pool: &PgPool,
    ty: ObjectType,
    name: &str,
    payload: Value,
) -> Result<ObjectRow, sqlx::Error> {
    let version = nextval(pool).await?;
    sqlx::query_as(sql::INSERT_OBJECT)
        .bind(ty.as_str())
        .bind(name)
        .bind(payload)
        .bind(version)
        .bind(None::<i64>)
        .fetch_one(pool)
        .await
}

#[sqlx::test(migrations = false)]
async fn db_migrate_up_down_up(pool: PgPool) -> R {
    migrate(&pool).await?;
    let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone());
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
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM event_watermark")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 1);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_insert_without_version_fails(pool: PgPool) -> R {
    migrate(&pool).await?;
    let err = sqlx::query("INSERT INTO objects (type, name, payload) VALUES ('runner', 'r', '{}')")
        .execute(&pool)
        .await
        .unwrap_err();
    assert_eq!(sqlx_state(&err).as_deref(), Some("23502"));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_commit_sql_bumps_version(pool: PgPool) -> R {
    migrate(&pool).await?;
    let mut listener = PgListener::connect_with(&pool).await?;
    listener.listen(EVENTS_CHANNEL).await?;

    let job: Job = serde_json::from_value(job_payload(json!({"state": "pending"}), &[]))?;

    // Create.
    let mut txn = pool.begin().await?;
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&mut *txn)
        .await?;
    let v1 = nextval(&mut *txn).await?;
    let row: ObjectRow = sqlx::query_as(sql::INSERT_OBJECT)
        .bind("job")
        .bind("j")
        .bind(serde_json::to_value(&job)?)
        .bind(v1)
        .bind(None::<i64>)
        .fetch_one(&mut *txn)
        .await?;
    let payload = event_payload(&row);
    let created = Object::<Job>::try_from(row)?;
    let id: i64 = created.id.into();
    sqlx::query(sql::INSERT_EVENT)
        .bind(v1)
        .bind("job")
        .bind(id)
        .bind("create")
        .bind(Some(payload))
        .bind(Option::<Value>::None)
        .execute(&mut *txn)
        .await?;
    sqlx::query(sql::NOTIFY_EVENTS)
        .bind(v1.to_string())
        .execute(&mut *txn)
        .await?;
    txn.commit().await?;
    assert_eq!(created.version, v1);

    // Update.
    let mut running = job.clone();
    running.state = JobState::Running {
        runner_id: RunnerId::from(7),
        started_at: ts("2026-11-27T10:00:00Z"),
    };
    let mut txn = pool.begin().await?;
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&mut *txn)
        .await?;
    let v2 = nextval(&mut *txn).await?;
    let row: ObjectRow = sqlx::query_as(sql::UPDATE_OBJECT)
        .bind(id)
        .bind("j")
        .bind(serde_json::to_value(&running)?)
        .bind(v2)
        .fetch_one(&mut *txn)
        .await?;
    let payload = event_payload(&row);
    let updated = Object::<Job>::try_from(row)?;
    let prev = prev_state_of(&job)?;
    assert_eq!(prev, json!({"state": {"state": "pending"}}));
    sqlx::query(sql::INSERT_EVENT)
        .bind(v2)
        .bind("job")
        .bind(id)
        .bind("update")
        .bind(Some(payload))
        .bind(Some(prev))
        .execute(&mut *txn)
        .await?;
    txn.commit().await?;
    assert!(v2 > v1);
    assert_eq!(updated.version, v2);
    assert_eq!(updated.spec, running);

    // Delete.
    let mut txn = pool.begin().await?;
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&mut *txn)
        .await?;
    let v3 = nextval(&mut *txn).await?;
    sqlx::query(sql::DELETE_OBJECT)
        .bind(id)
        .execute(&mut *txn)
        .await?;
    sqlx::query(sql::INSERT_EVENT)
        .bind(v3)
        .bind("job")
        .bind(id)
        .bind("delete")
        .bind(Option::<Value>::None)
        .bind(Some(prev_state_of(&running)?))
        .execute(&mut *txn)
        .await?;
    txn.commit().await?;

    let n = tokio::time::timeout(Duration::from_secs(5), listener.recv()).await??;
    assert_eq!(n.payload(), v1.to_string());

    let evs: Vec<EventRow> = sqlx::query_as(
        "SELECT seq, object_type::text AS object_type, object_id, op, payload, prev_state, created_at \
         FROM events ORDER BY seq ASC",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        evs.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![v1, v2, v3]
    );
    let decoded = evs
        .into_iter()
        .map(Event::<Job>::try_from)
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
    let remaining: Option<i64> = sqlx::query_scalar("SELECT id FROM objects WHERE id = $1")
        .bind(id)
        .fetch_optional(&pool)
        .await?;
    assert!(remaining.is_none());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_touch_preserves_version(pool: PgPool) -> R {
    migrate(&pool).await?;
    let runner: Runner = serde_json::from_value(json!({"metadata": {"os": "linux"}}))?;
    let row = insert_object(
        &pool,
        ObjectType::Runner,
        "r1",
        serde_json::to_value(&runner)?,
    )
    .await?;
    let now = ts("2026-11-27T12:34:56.123456Z");
    sqlx::query(
        "UPDATE objects SET payload = jsonb_set(payload, '{last_seen}', to_jsonb($1::timestamptz)), \
         updated_at = $1 WHERE id = $2",
    )
    .bind(now)
    .bind(row.id)
    .execute(&pool)
    .await?;
    let after: ObjectRow = sqlx::query_as(sql::FIND_OBJECT_BY_ID)
        .bind(row.id)
        .bind("runner")
        .fetch_one(&pool)
        .await?;
    let o = Object::<Runner>::try_from(after)?;
    assert_eq!(o.version, row.version);
    assert_eq!(o.updated_at, now);
    assert_eq!(o.spec.last_seen, now);
    assert_eq!(o.spec.metadata, runner.metadata);
    let events_count: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(&pool)
        .await?;
    assert_eq!(events_count, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_unique_name_non_job(pool: PgPool) -> R {
    migrate(&pool).await?;
    insert_object(&pool, ObjectType::Runner, "dup", json!({})).await?;
    let err = insert_object(&pool, ObjectType::Runner, "dup", json!({}))
        .await
        .unwrap_err();
    assert_eq!(sqlx_state(&err).as_deref(), Some("23505"));
    insert_object(&pool, ObjectType::Queue, "dup", json!({})).await?;
    let p = job_payload(json!({"state": "pending"}), &[]);
    insert_object(&pool, ObjectType::Job, "dup", p.clone()).await?;
    insert_object(&pool, ObjectType::Job, "dup", p).await?;
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_job_object_roundtrip(pool: PgPool) -> R {
    migrate(&pool).await?;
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
    let row = insert_object(&pool, ObjectType::Job, "build", serde_json::to_value(&job)?).await?;
    let read: ObjectRow = sqlx::query_as(sql::FIND_OBJECT_BY_ID)
        .bind(row.id)
        .bind("job")
        .fetch_one(&pool)
        .await?;
    assert_eq!(read, row);
    let o = Object::<Job>::try_from(read.clone())?;
    assert_eq!(o.spec, job);
    assert_eq!(o.id, JobId::from(row.id));
    assert_eq!(o.version, row.version);
    assert_eq!(o.name, "build");
    assert_eq!(o.derived, Default::default());

    let err = Object::<Runner>::try_from(read.clone()).unwrap_err();
    assert!(matches!(err, ConvertError::WrongType { .. }));
    assert_eq!(err.code(), Code::DbWrongObjectType);
    let corrupt = ObjectRow {
        payload: json!({"tasks": 5}),
        ..read
    };
    let err = Object::<Job>::try_from(corrupt).unwrap_err();
    assert_eq!(err.code(), Code::DbCorruptPayload);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_event_roundtrip(pool: PgPool) -> R {
    migrate(&pool).await?;
    let runner: Runner = serde_json::from_value(json!({"last_seen": "2026-11-27T00:00:00Z"}))?;
    let row = insert_object(
        &pool,
        ObjectType::Runner,
        "r",
        serde_json::to_value(&runner)?,
    )
    .await?;
    let obj = Object::<Runner>::try_from(row.clone())?;
    let payload = event_payload(&row);
    assert!(payload.get("derived").is_none());
    assert_eq!(prev_state_of(&runner)?, json!({}));

    let insert_ev = |seq: i64, op: &'static str, payload: Option<Value>| {
        let pool = pool.clone();
        let object_id = row.id;
        async move {
            sqlx::query_as::<_, EventRow>(
                "INSERT INTO events (seq, object_type, object_id, op, payload, prev_state) \
                 VALUES ($1, 'runner'::object_type, $2, $3, $4, NULL) \
                 RETURNING seq, object_type::text AS object_type, object_id, op, payload, prev_state, created_at",
            )
            .bind(seq)
            .bind(object_id)
            .bind(op)
            .bind(payload)
            .fetch_one(&pool)
            .await
        }
    };
    let created = insert_ev(row.version, "create", Some(payload.clone())).await?;
    assert_eq!(
        Event::<Runner>::try_from(created)?,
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
        let err = insert_ev(nextval(&pool).await?, op, p).await.unwrap_err();
        assert_eq!(sqlx_state(&err).as_deref(), Some("23514"), "{op}");
    }
    let err = insert_ev(nextval(&pool).await?, "bogus", Some(payload))
        .await
        .unwrap_err();
    assert_eq!(sqlx_state(&err).as_deref(), Some("23514"));

    let seq = nextval(&pool).await?;
    let deleted = insert_ev(seq, "delete", None).await?;
    assert_eq!(
        Event::<Runner>::try_from(deleted.clone())?,
        Event::Delete {
            seq,
            id: RunnerId::from(row.id)
        }
    );
    let err = Event::<Job>::try_from(deleted.clone()).unwrap_err();
    assert_eq!(err.code(), Code::DbWrongObjectType);
    let err = Event::<Runner>::try_from(EventRow {
        op: "bogus".into(),
        ..deleted
    })
    .unwrap_err();
    assert_eq!(err.code(), Code::DbBadEventOp);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_horizon_pair(pool: PgPool) -> R {
    migrate(&pool).await?;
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
    migrate(&pool).await?;
    let rows: Vec<(bool, i64)> = sqlx::query_as("SELECT id, pruned_through FROM event_watermark")
        .fetch_all(&pool)
        .await?;
    assert_eq!(rows, vec![(true, 0)]);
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
    sqlx::query("UPDATE event_watermark SET pruned_through = $1 WHERE id = true")
        .bind(42i64)
        .execute(&pool)
        .await?;
    let pruned: i64 = sqlx::query_scalar("SELECT pruned_through FROM event_watermark WHERE id")
        .fetch_one(&pool)
        .await?;
    assert_eq!(pruned, 42);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_depends_on_gin_lookup(pool: PgPool) -> R {
    migrate(&pool).await?;
    let pending = json!({"state": "pending"});
    let a = insert_object(
        &pool,
        ObjectType::Job,
        "a",
        job_payload(pending.clone(), &[]),
    )
    .await?;
    let other = insert_object(&pool, ObjectType::Job, "o", job_payload(pending, &[])).await?;
    let blocked = insert_object(
        &pool,
        ObjectType::Job,
        "b",
        job_payload(json!({"state": "blocked"}), &[other.id, a.id]),
    )
    .await?;
    insert_object(
        &pool,
        ObjectType::Job,
        "c",
        job_payload(
            json!({"state": "succeeded", "finished_at": "2026-11-27T00:00:00Z"}),
            &[a.id],
        ),
    )
    .await?;
    insert_object(
        &pool,
        ObjectType::Job,
        "d",
        job_payload(json!({"state": "blocked"}), &[other.id]),
    )
    .await?;

    let query_sql = format!(
        "SELECT id FROM objects WHERE payload->'depends_on' @> $1::jsonb AND {DEPENDS_ON_INDEX_PREDICATE}"
    );
    sqlx::query(
        "INSERT INTO objects (type, name, payload, version) \
         SELECT 'job', 'f' || g, jsonb_build_object('tasks', '[]'::jsonb, \
           'state', jsonb_build_object('state', 'blocked'), 'depends_on', jsonb_build_array(g + 100000)), \
           nextval('metor_version_seq') \
         FROM generate_series(1, 5000) g",
    )
    .execute(&pool)
    .await?;
    sqlx::query("ANALYZE objects").execute(&pool).await?;
    let mut txn = pool.begin().await?;
    let ids: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(query_sql.clone()))
        .bind(json!([a.id]))
        .fetch_all(&mut *txn)
        .await?;
    assert_eq!(ids, vec![blocked.id]);
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN {query_sql}")))
        .bind(json!([a.id]))
        .fetch_all(&mut *txn)
        .await?;
    let plan = plan.join("\n");
    assert!(plan.contains("objects_job_depends_on"), "{plan}");
    txn.rollback().await?;
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_log_chunks_pk_and_cascade(pool: PgPool) -> R {
    migrate(&pool).await?;
    let job = insert_object(
        &pool,
        ObjectType::Job,
        "j",
        job_payload(json!({"state": "pending"}), &[]),
    )
    .await?;
    let insert_chunk = |job_id: i64, seq: i32, stream: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO log_chunks (job_id, task_key, seq, stream, data) \
                 VALUES ($1, 'build', $2, $3, 'hello\n')",
            )
            .bind(job_id)
            .bind(seq)
            .bind(stream)
            .execute(&pool)
            .await
        }
    };
    insert_chunk(job.id, 0, "stdout").await?;
    insert_chunk(job.id, 1, "stderr").await?;
    insert_chunk(job.id, 2, "system").await?;
    let err = insert_chunk(job.id, 0, "stdout").await.unwrap_err();
    assert_eq!(sqlx_state(&err).as_deref(), Some("23505"));
    let err = insert_chunk(job.id, -1, "stdout").await.unwrap_err();
    assert_eq!(sqlx_state(&err).as_deref(), Some("23514"));
    let err = insert_chunk(job.id, 3, "stdin").await.unwrap_err();
    assert_eq!(sqlx_state(&err).as_deref(), Some("23514"));
    let err = insert_chunk(job.id + 1000, 0, "stdout").await.unwrap_err();
    assert_eq!(sqlx_state(&err).as_deref(), Some("23503"));

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM log_chunks")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 3);
    sqlx::query(sql::DELETE_OBJECT)
        .bind(job.id)
        .execute(&pool)
        .await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM log_chunks")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn db_notify_delivered_on_commit(pool: PgPool) -> R {
    migrate(&pool).await?;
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

/// Dropping actions (D291) removes them and leaves their jobs readable, along with the queue
/// entries and the events watchers replay.
#[sqlx::test(migrations = false)]
async fn db_dropping_actions_keeps_their_jobs(pool: PgPool) -> R {
    let db = SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone());
    Migrator::up(&db, Some(16)).await?;
    let trigger = json!({"kind": "action", "artifact_id": 5});
    let mut job = job_payload(json!({"state": "pending"}), &[]);
    job["trigger"] = trigger.clone();
    // A command that spells out the trigger isn't one.
    let cmd = r#"echo '{"trigger": {"kind": "action", "artifact_id": 5}}'"#;
    job["tasks"][0]["cmds"] = json!([cmd]);
    let queue = json!({"entries": [{"id": 1, "job": {"tasks": []}, "trigger": trigger}]});
    let action = json!({"job": 1, "kind": "action", "label": "Deploy", "program": ""});
    let note = json!({"job": 1, "kind": "annotation", "context": "c", "body": "b"});
    let mut ids = Vec::new();
    for (ty, name, payload) in [
        (ObjectType::Job, "deploy", job),
        (ObjectType::Queue, "q", queue),
        (ObjectType::Artifact, "Deploy", action),
        (ObjectType::Artifact, "c", note),
    ] {
        let row = insert_object(&pool, ty, name, payload).await?;
        sqlx::query(sql::INSERT_EVENT)
            .bind(row.version)
            .bind(ty.as_str())
            .bind(row.id)
            .bind("create")
            .bind(Some(event_payload(&row)))
            .bind(None::<Value>)
            .execute(&pool)
            .await?;
        ids.push(row.id);
    }
    migrate(&pool).await?;

    let payload = |id: i64| {
        sqlx::query_scalar::<_, Value>("SELECT payload FROM objects WHERE id = $1")
            .bind(id)
            .fetch_optional(&pool)
    };
    let job: Job = serde_json::from_value(payload(ids[0]).await?.unwrap())?;
    assert_eq!(job.trigger, None);
    assert_eq!(job.tasks[0].cmds, [cmd]);
    let queue = payload(ids[1]).await?.unwrap();
    assert_eq!(queue["entries"][0]["trigger"], Value::Null);
    assert!(payload(ids[2]).await?.is_none());
    assert!(payload(ids[3]).await?.is_some());

    let events: Vec<(i64, String, Option<Value>)> =
        sqlx::query_as("SELECT object_id, op, payload FROM events ORDER BY seq")
            .fetch_all(&pool)
            .await?;
    let ops: Vec<(i64, &str)> = events
        .iter()
        .map(|(id, op, _)| (*id, op.as_str()))
        .collect();
    assert_eq!(
        ops,
        [
            (ids[0], "create"),
            (ids[1], "create"),
            (ids[3], "create"),
            (ids[2], "delete"),
        ]
    );
    assert_eq!(events[0].2.as_ref().unwrap()["trigger"], Value::Null);
    Ok(())
}
