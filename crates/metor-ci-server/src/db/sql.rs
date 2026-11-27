//! Raw SQL. Every statement is a `&'static str` constant, as sqlx 0.9's `SqlSafeStr` requires.

pub const ASSIGN_XID: &str = "SELECT pg_current_xact_id()::text::bigint";
pub const NEXTVAL: &str = "SELECT nextval('metor_version_seq')";
pub const NOTIFY_EVENTS: &str = "SELECT pg_notify('metor_events', $1)";

pub const INSERT_OBJECT: &str = "INSERT INTO objects (type, name, payload, version) VALUES ($1::object_type, $2, $3, $4) \
     RETURNING id, type, name, version, payload, created_at, updated_at";
pub const UPDATE_OBJECT: &str = "UPDATE objects SET name = $2, payload = $3, version = $4, updated_at = now() WHERE id = $1 \
     RETURNING id, type, name, version, payload, created_at, updated_at";
pub const TOUCH_OBJECT: &str = "UPDATE objects SET payload = jsonb_set(payload, '{last_seen}', to_jsonb($2::timestamptz)), \
     updated_at = $2 WHERE id = $1 RETURNING id, type, name, version, payload, created_at, updated_at";
pub const DELETE_OBJECT: &str = "DELETE FROM objects WHERE id = $1";
pub const INSERT_EVENT: &str = "INSERT INTO events (seq, object_type, object_id, op, payload, prev_state) \
     VALUES ($1, $2::object_type, $3, $4, $5, $6)";

/// Non-terminal jobs depending on `$1` (delete guard, D44.2). Repeats the GIN index predicate.
pub const NONTERMINAL_DEPENDENTS: &str = concat!(
    "SELECT id FROM objects WHERE ",
    depends_on_index_predicate!(),
    " AND payload->'depends_on' @> jsonb_build_array($1::bigint) ORDER BY id LIMIT 20"
);

/// Blocked jobs depending directly on `$1`.
pub const BLOCKED_DIRECT_DEPENDENTS: &str = concat!(
    "SELECT id FROM objects WHERE ",
    depends_on_index_predicate!(),
    " AND payload->'depends_on' @> jsonb_build_array($1::bigint) AND payload->'state'->>'state' = 'blocked' ORDER BY id LIMIT $2"
);

/// Blocked jobs depending on `$1`, transitively.
pub const BLOCKED_DEPENDENT_CLOSURE: &str = concat!(
    "WITH RECURSIVE c(id) AS (SELECT o.id FROM objects o WHERE ",
    depends_on_index_predicate!(o),
    " AND o.payload->'depends_on' @> jsonb_build_array($1::bigint) AND o.payload->'state'->>'state' = 'blocked' \
     UNION SELECT o.id FROM objects o JOIN c ON o.payload->'depends_on' @> jsonb_build_array(c.id) WHERE ",
    depends_on_index_predicate!(o),
    " AND o.payload->'state'->>'state' = 'blocked') SELECT id FROM c ORDER BY id LIMIT $2"
);

/// List filter: jobs depending directly on `$1`, in any state (D79). The GIN index covers only
/// non-terminal jobs (D54), so the first branch repeats its predicate and the second covers
/// finished jobs without an index. Both placeholders take the same id.
pub const FILTER_DEPENDS_ON: &str = concat!(
    "((",
    depends_on_index_predicate!(),
    ") AND payload->'depends_on' @> jsonb_build_array($1::bigint)) \
     OR (payload->'state'->>'state' IN ('succeeded','failed','cancelled','skipped') \
     AND payload->'depends_on' @> jsonb_build_array($2::bigint))"
);

/// List filter: jobs whose current owner is `$1`. Finished jobs keep their `runner_id` (D78), so
/// the state is checked too.
pub const FILTER_OWNER: &str = "(payload->'state'->>'runner_id')::bigint = $1 \
     AND payload->'state'->>'state' IN ('claimed', 'running', 'cancelling')";

/// List filter: jobs whose current or last owner is `$1` (D78).
pub const FILTER_RAN_BY: &str = "(payload->'state'->>'runner_id')::bigint = $1";

/// List filter: jobs with parent `$1`.
pub const FILTER_PARENT: &str = "(payload->>'parent')::bigint = $1";

/// Jobs a runner owns (runner delete guard, D44.1).
pub const RUNNER_ACTIVE_JOBS: &str = "SELECT id FROM objects WHERE type = 'job' \
     AND payload->'state'->>'state' IN ('claimed', 'running', 'cancelling') \
     AND (payload->'state'->>'runner_id')::bigint = $1 ORDER BY id LIMIT 20";

/// Advisory lock keys for the single-sweeper background tasks (one sweeper across replicas).
pub const REAPER_KEY: i64 = 0x6d63_695f_7265_6170; // "mci_reap"
pub const PRUNE_KEY: i64 = 0x6d63_695f_7072_756e; // "mci_prun"
pub const TRY_ADVISORY_LOCK: &str = "SELECT pg_try_advisory_lock($1)";
pub const ADVISORY_UNLOCK: &str = "SELECT pg_advisory_unlock($1)";

/// Active jobs whose runner is missing or not seen for `$1` seconds (plan 03 §10). The reaper
/// re-checks each one after locking it.
pub const REAPER_VICTIMS: &str = "SELECT j.id FROM objects j LEFT JOIN objects r \
     ON r.type = 'runner' AND r.id = (j.payload->'state'->>'runner_id')::bigint \
     WHERE j.type = 'job' AND j.payload->'state'->>'state' IN ('claimed', 'running', 'cancelling') \
     AND (r.id IS NULL OR coalesce((r.payload->>'last_seen')::timestamptz, '-infinity') \
     <= now() - make_interval(secs => $1::double precision)) ORDER BY j.id";

/// One prune batch: deletes up to 10000 events older than `$1` seconds and advances the
/// watermark in the same statement. Returns the number of events deleted. Writes nothing (and takes
/// no xid) when there is nothing to prune.
pub const PRUNE_BATCH: &str = "WITH d AS (DELETE FROM events WHERE seq IN (SELECT seq FROM events \
     WHERE created_at < now() - make_interval(secs => $1::double precision) ORDER BY seq LIMIT 10000) RETURNING seq), \
     w AS (UPDATE event_watermark SET pruned_through = GREATEST(pruned_through, (SELECT max(seq) FROM d)) \
     WHERE EXISTS (SELECT 1 FROM d) RETURNING 1) \
     SELECT count(*) FROM d";

/// Horizon statement A (plan 03 §7.1).
pub const HORIZON_SEQ: &str = "SELECT coalesce(pg_sequence_last_value('metor_version_seq'), 0)";
/// Horizon statement B: a freshly assigned xid and the snapshot's xmin (D61).
pub const HORIZON_PROBE: &str = "SELECT pg_current_xact_id()::text::bigint, \
     pg_snapshot_xmin(pg_current_snapshot())::text::bigint";
/// Backends holding an xid older than `$1` (an xid8 as bigint): the ones stalling the horizon.
pub const HORIZON_BLOCKERS: &str = "SELECT pid, coalesce(state, ''), backend_xid::text, \
     coalesce(extract(epoch FROM now() - xact_start)::float8, 0), left(coalesce(query, ''), 200) \
     FROM pg_stat_activity WHERE backend_xid IS NOT NULL \
     AND age(backend_xid) > age(($1::bigint % 4294967296)::text::xid) ORDER BY xact_start LIMIT 10";
pub const WATERMARK: &str = "SELECT pruned_through FROM event_watermark";

/// Serializes appends per (job, task).
pub const LOG_LOCK: &str =
    "SELECT pg_advisory_xact_lock(hashtextextended($1::bigint::text || ':' || $2, 0))";
pub const LOG_JOB_PAYLOAD: &str = "SELECT payload FROM objects WHERE id = $1 AND type = 'job'";
pub const LOG_MAX_SEQ: &str = "SELECT max(seq) FROM log_chunks WHERE job_id = $1 AND task_key = $2";
pub const LOG_EXISTING: &str = "SELECT seq, stream, data FROM log_chunks \
     WHERE job_id = $1 AND task_key = $2 AND seq = ANY($3) ORDER BY seq";
pub const LOG_INSERT: &str = "INSERT INTO log_chunks (job_id, task_key, seq, stream, data) \
     SELECT $1, $2, s, st, d FROM unnest($3::int[], $4::text[], $5::text[]) AS t(s, st, d)";
pub const NOTIFY_LOGS: &str = "SELECT pg_notify('metor_logs', $1)";
pub const LOG_READ: &str = "SELECT seq, stream, data, created_at FROM log_chunks \
     WHERE job_id = $1 AND task_key = $2 AND seq > $3 ORDER BY seq LIMIT $4";
