//! Raw SQL. Every statement is a `&'static str` constant, as sqlx 0.9's `SqlSafeStr` requires.

pub const ASSIGN_XID: &str = "SELECT pg_current_xact_id()::text::bigint";
pub const NEXTVAL: &str = "SELECT nextval('metor_version_seq')";
pub const NOTIFY_EVENTS: &str = "SELECT pg_notify('metor_events', $1)";

pub const INSERT_OBJECT: &str = "INSERT INTO objects (type, name, payload, version, project_id) \
     VALUES ($1::object_type, $2, $3, $4, $5) \
     RETURNING id, type::text AS type, name, project_id, version, payload, created_at, updated_at";
pub const UPDATE_OBJECT: &str = "UPDATE objects SET name = $2, payload = $3, version = $4, updated_at = now() WHERE id = $1 \
     RETURNING id, type::text AS type, name, project_id, version, payload, created_at, updated_at";
pub const TOUCH_OBJECT: &str = "UPDATE objects SET payload = jsonb_set(payload, '{last_seen}', to_jsonb($2::timestamptz)), \
     updated_at = $2 WHERE id = $1 RETURNING id, type::text AS type, name, project_id, version, payload, created_at, updated_at";
pub const DELETE_OBJECT: &str = "DELETE FROM objects WHERE id = $1";
pub const INSERT_EVENT: &str = "INSERT INTO events (seq, object_type, object_id, op, payload, prev_state) \
     VALUES ($1, $2::object_type, $3, $4, $5, $6)";

pub const OBJECT_COLUMNS: &str =
    "id, type::text AS type, name, project_id, version, payload, created_at, updated_at";
pub const FIND_OBJECT_BY_ID: &str = "SELECT id, type::text AS type, name, project_id, version, payload, created_at, updated_at \
     FROM objects WHERE id = $1 AND type = $2::object_type";
pub const FIND_OBJECT_BY_NAME: &str = "SELECT id, type::text AS type, name, project_id, version, payload, created_at, updated_at \
     FROM objects WHERE type = $1::object_type AND name = $2 AND project_id IS NOT DISTINCT FROM $3";
pub const LOCK_OBJECT_KEY_SHARE: &str = "SELECT id, type::text AS type, name, project_id, version, payload, created_at, updated_at \
     FROM objects WHERE id = $1 AND type = $2::object_type FOR KEY SHARE";
pub const LOCK_OBJECT_SHARE: &str = "SELECT id, type::text AS type, name, project_id, version, payload, created_at, updated_at \
     FROM objects WHERE id = $1 AND type = $2::object_type FOR SHARE";
pub const LOCK_OBJECT_NO_KEY_UPDATE: &str = "SELECT id, type::text AS type, name, project_id, version, payload, created_at, updated_at \
     FROM objects WHERE id = $1 AND type = $2::object_type FOR NO KEY UPDATE";
pub const LOCK_OBJECT_UPDATE: &str = "SELECT id, type::text AS type, name, project_id, version, payload, created_at, updated_at \
     FROM objects WHERE id = $1 AND type = $2::object_type FOR UPDATE";
pub const LOCK_MANY_KEY_SHARE: &str = "SELECT id, type::text AS type, name, project_id, version, payload, created_at, updated_at \
     FROM objects WHERE id = ANY($1) AND type = $2::object_type ORDER BY id ASC FOR KEY SHARE";
pub const LOCK_MANY_SHARE: &str = "SELECT id, type::text AS type, name, project_id, version, payload, created_at, updated_at \
     FROM objects WHERE id = ANY($1) AND type = $2::object_type ORDER BY id ASC FOR SHARE";
pub const LOCK_MANY_NO_KEY_UPDATE: &str = "SELECT id, type::text AS type, name, project_id, version, payload, created_at, updated_at \
     FROM objects WHERE id = ANY($1) AND type = $2::object_type ORDER BY id ASC FOR NO KEY UPDATE";
pub const LOCK_MANY_UPDATE: &str = "SELECT id, type::text AS type, name, project_id, version, payload, created_at, updated_at \
     FROM objects WHERE id = ANY($1) AND type = $2::object_type ORDER BY id ASC FOR UPDATE";

pub const EVENTS_RANGE: &str = "SELECT seq, object_type::text AS object_type, object_id, op, payload, prev_state, created_at \
     FROM events WHERE seq > $1 AND seq <= $2 ORDER BY seq ASC LIMIT $3";
pub const EVENTS_BACKFILL: &str = "SELECT seq, object_type::text AS object_type, object_id, op, payload, prev_state, created_at \
     FROM events WHERE seq > $1 AND seq <= $2 AND object_type = $3::object_type ORDER BY seq ASC LIMIT $4";
pub const EVENTS_BACKFILL_ONE: &str = "SELECT seq, object_type::text AS object_type, object_id, op, payload, prev_state, created_at \
     FROM events WHERE seq > $1 AND seq <= $2 AND object_type = $3::object_type AND object_id = $4 ORDER BY seq ASC LIMIT $5";
pub const EVENT_LAST_PAYLOAD: &str = "SELECT payload FROM events \
     WHERE object_type = $1::object_type AND object_id = $2 AND seq < $3 AND payload IS NOT NULL \
     ORDER BY seq DESC LIMIT 1";

/// Non-terminal jobs depending on `$1` (delete guard). Repeats the GIN index predicate.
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

/// One non-terminal child of job `$1`, if any. Uses the `objects_job_parent` index.
pub const NONTERMINAL_CHILD: &str = "SELECT id FROM objects WHERE type = 'job' \
     AND (payload->>'parent')::bigint = $1 \
     AND payload->'state'->>'state' NOT IN ('succeeded', 'failed', 'cancelled', 'skipped') LIMIT 1";

/// Children of job `$1` that ended failed or cancelled; [`Job::fails_parent`] decides.
///
/// [`Job::fails_parent`]: metor_ci_types::Job::fails_parent
pub const UNSUCCESSFUL_CHILDREN: &str = "SELECT id FROM objects WHERE type = 'job' \
     AND (payload->>'parent')::bigint = $1 \
     AND payload->'state'->>'state' IN ('failed', 'cancelled') ORDER BY id";

/// Queues holding an entry whose job's parent is `$1`: a child that doesn't exist yet.
pub const QUEUES_WITH_CHILD_ENTRY: &str = "SELECT id FROM objects WHERE type = 'queue' \
     AND payload->'entries' @> jsonb_build_array(jsonb_build_object('job', \
     jsonb_build_object('parent', $1::bigint))) ORDER BY id";

/// The jobs of run `$2` of spec `$1` that a cancel changes: neither finished nor already
/// cancelling. Uses `objects_job_spec_run`.
pub const CANCELLABLE_RUN_JOBS: &str = "SELECT id FROM objects WHERE type = 'job' \
     AND (payload->'spec_run'->>'spec')::bigint = $1 \
     AND (payload->'spec_run'->>'number')::bigint = $2 \
     AND payload->'state'->>'state' IN ('blocked', 'pending', 'awaiting_input', 'claimed', 'running', 'waiting') \
     ORDER BY id";

/// The queues holding an entry of run `$2` of spec `$1`.
pub const QUEUES_WITH_RUN_ENTRY: &str = "SELECT id FROM objects WHERE type = 'queue' \
     AND payload->'entries' @> jsonb_build_array(jsonb_build_object('spec_run', \
     jsonb_build_object('spec', $1::bigint, 'number', $2::bigint))) ORDER BY id";

/// The top of job `$1`'s parent chain, as `(id, parent)`: a root job when `parent` is null,
/// otherwise a job whose parent was deleted. Uses `objects_job_parent` only on the way down, so
/// walking up is by primary key.
pub const TOP_OF_JOB: &str = "WITH RECURSIVE up(id, parent, depth) AS (\
     SELECT id, (payload->>'parent')::bigint, 0 FROM objects WHERE type = 'job' AND id = $1 \
     UNION ALL SELECT o.id, (o.payload->>'parent')::bigint, up.depth + 1 FROM objects o \
     JOIN up ON o.id = up.parent WHERE o.type = 'job' AND up.depth < 10000) \
     SELECT id, parent FROM up ORDER BY depth DESC LIMIT 1";

/// The task states in job `$1` and every job below it, as `(state, count)`, with allowed
/// failures as `allowed` (D217). Uses
/// `objects_job_parent`.
pub const SUBTREE_TASK_STATES: &str = "WITH RECURSIVE tree(id) AS (\
     SELECT $1::bigint \
     UNION SELECT o.id FROM objects o JOIN tree ON o.type = 'job' \
     AND (o.payload->>'parent')::bigint = tree.id) \
     SELECT CASE WHEN t->'state'->>'state' IN ('failed', 'cancelled') \
     AND coalesce((t->>'allow_failure')::boolean, false) THEN 'allowed' \
     ELSE t->'state'->>'state' END, count(*) FROM objects o JOIN tree ON o.id = tree.id \
     CROSS JOIN LATERAL jsonb_array_elements(o.payload->'tasks') t GROUP BY 1";

/// The task states of every job below job `$1`, as `(state, count)` like
/// [`SUBTREE_TASK_STATES`], for a root's own write.
/// Uses `objects_job_parent`.
pub const DESCENDANT_TASK_STATES: &str = "WITH RECURSIVE tree(id) AS (\
     SELECT id FROM objects WHERE type = 'job' AND (payload->>'parent')::bigint = $1 \
     UNION SELECT o.id FROM objects o JOIN tree ON o.type = 'job' \
     AND (o.payload->>'parent')::bigint = tree.id) \
     SELECT CASE WHEN t->'state'->>'state' IN ('failed', 'cancelled') \
     AND coalesce((t->>'allow_failure')::boolean, false) THEN 'allowed' \
     ELSE t->'state'->>'state' END, count(*) FROM objects o JOIN tree ON o.id = tree.id \
     CROSS JOIN LATERAL jsonb_array_elements(o.payload->'tasks') t GROUP BY 1";

/// The non-terminal descendants of job `$1`, for the cancel cascade.
pub const NONTERMINAL_DESCENDANTS: &str = "WITH RECURSIVE d(id) AS (\
     SELECT id FROM objects WHERE type = 'job' AND (payload->>'parent')::bigint = $1 \
     UNION SELECT o.id FROM objects o JOIN d ON o.type = 'job' \
     AND (o.payload->>'parent')::bigint = d.id) \
     SELECT o.id FROM objects o JOIN d ON o.id = d.id \
     WHERE o.payload->'state'->>'state' NOT IN ('succeeded', 'failed', 'cancelled', 'skipped') \
     ORDER BY o.id LIMIT $2";

/// The family of job `$1`, at most `$2` rows of `(id, down, root)`.
///
/// `anc` walks `parent` up to the root: the ancestor whose parent is gone or absent. `down`
/// walks children and dependents from the root, and `up` walks parents and dependencies from
/// every Down member without walking down again. `LIMIT` stops each recursion early.
pub const JOB_FAMILY: &str = "WITH RECURSIVE \
     anc(id, parent) AS (\
       SELECT id, (payload->>'parent')::bigint FROM objects WHERE type = 'job' AND id = $1 \
       UNION SELECT o.id, (o.payload->>'parent')::bigint FROM objects o \
       JOIN anc a ON o.id = a.parent WHERE o.type = 'job'), \
     root AS (SELECT a.id FROM anc a \
       WHERE NOT EXISTS (SELECT 1 FROM anc b WHERE b.id = a.parent) LIMIT 1), \
     down(id) AS (\
       SELECT id FROM root \
       UNION SELECT n.id FROM down d CROSS JOIN LATERAL (\
         SELECT o.id FROM objects o WHERE o.type = 'job' \
           AND (o.payload->>'parent')::bigint = d.id \
         UNION ALL SELECT o.id FROM objects o WHERE o.type = 'job' \
           AND o.payload->'depends_on' @> jsonb_build_array(d.id)) n), \
     down_capped AS (SELECT id FROM down LIMIT $2), \
     up(id) AS (\
       SELECT id FROM down_capped \
       UNION SELECT n.id FROM up u CROSS JOIN LATERAL (\
         SELECT (o.payload->>'parent')::bigint AS id FROM objects o \
           WHERE o.id = u.id AND o.payload->>'parent' IS NOT NULL \
         UNION ALL SELECT d::bigint FROM objects o, \
           jsonb_array_elements_text(o.payload->'depends_on') d WHERE o.id = u.id) n) \
     SELECT f.id, EXISTS (SELECT 1 FROM down_capped c WHERE c.id = f.id), \
       f.id = (SELECT id FROM root) \
     FROM (SELECT id FROM up LIMIT $2) f";

/// List filter: jobs depending directly on `$1`, in any state. Uses the full
/// `objects_job_depends_on_all` index rather than the partial index covering only non-terminal jobs.
pub const FILTER_DEPENDS_ON: &str = "payload->'depends_on' @> jsonb_build_array($1::bigint)";

/// List filter: jobs whose current owner is `$1`. Finished jobs keep their `runner_id`, so
/// the state is checked too.
pub const FILTER_OWNER: &str = "(payload->'state'->>'runner_id')::bigint = $1 \
     AND payload->'state'->>'state' IN ('claimed', 'running', 'cancelling')";

/// List filter: jobs whose current or last owner is `$1`.
pub const FILTER_RAN_BY: &str = "(payload->'state'->>'runner_id')::bigint = $1";

/// List filter: jobs with parent `$1`.
pub const FILTER_PARENT: &str = "(payload->>'parent')::bigint = $1";

/// List filter: jobs created by runs of spec `$1`. Uses `objects_job_spec_run`.
pub const FILTER_SPEC: &str = "(payload->'spec_run'->>'spec')::bigint = $1";

/// List filter: jobs created by run `$1` of the spec in `FILTER_SPEC`.
pub const FILTER_SPEC_RUN: &str = "(payload->'spec_run'->>'number')::bigint = $1";
/// Jobs whose metadata holds a filter's entries, as strings or as typed values (D156).
pub const FILTER_JOB_METADATA: &str =
    "(payload->'metadata' @> $1::jsonb OR payload->'metadata' @> $2::jsonb)";

/// List filter: jobs in queue `$1`. Uses the `objects_job_queue` index.
pub const FILTER_QUEUE: &str = "(payload->>'queue')::bigint = $1";

/// One object in project `$1`, if any (project delete guard).
pub const PROJECT_MEMBER: &str = "SELECT id FROM objects WHERE project_id = $1 LIMIT 1";

/// Jobs a runner owns (runner delete guard).
pub const RUNNER_ACTIVE_JOBS: &str = "SELECT id FROM objects WHERE type = 'job' \
     AND payload->'state'->>'state' IN ('claimed', 'running', 'cancelling') \
     AND (payload->'state'->>'runner_id')::bigint = $1 ORDER BY id LIMIT 20";

/// Advisory lock keys for the single-sweeper background tasks (one sweeper across replicas).
pub const REAPER_KEY: i64 = 0x6d63_695f_7265_6170; // "mci_reap"
pub const PRUNE_KEY: i64 = 0x6d63_695f_7072_756e; // "mci_prun"
pub const ARTIFACT_SWEEP_KEY: i64 = 0x6d63_695f_6172_7466; // "mci_artf"

/// The id of a job's artifact of kind `$3` named `$2`: an annotation's context or an action's
/// label, which are unique per job.
pub const FIND_NAMED_ARTIFACT: &str = "SELECT id FROM objects WHERE type = 'artifact' \
     AND (payload->>'job')::bigint = $1 AND name = $2 AND payload->>'kind' = $3";
/// The ids of a job's artifacts, ascending.
pub const ARTIFACTS_OF_JOB: &str = "SELECT id FROM objects WHERE type = 'artifact' \
     AND (payload->>'job')::bigint = $1 ORDER BY id";
/// Artifacts whose blob is in state `$1` and that were created before `$2`, oldest first.
pub const ARTIFACTS_IN_STATE_BEFORE: &str = "SELECT id FROM objects WHERE type = 'artifact' \
     AND payload->'blob'->>'state' = $1 AND created_at < $2 ORDER BY created_at LIMIT $3";
pub const QUEUE_BLOB_DELETION: &str =
    "INSERT INTO blob_deletions (key) VALUES ($1) ON CONFLICT (key) DO NOTHING";
pub const QUEUED_BLOB_DELETIONS: &str =
    "SELECT key FROM blob_deletions ORDER BY queued_at LIMIT $1";
pub const DELETE_BLOB_DELETION: &str = "DELETE FROM blob_deletions WHERE key = $1";
pub const TRY_ADVISORY_LOCK: &str = "SELECT pg_try_advisory_lock($1)";
pub const ADVISORY_UNLOCK: &str = "SELECT pg_advisory_unlock($1)";

/// Active jobs whose runner is missing or not seen for `$1` seconds. The reaper
/// re-checks each one after locking it.
pub const REAPER_VICTIMS: &str = "SELECT j.id FROM objects j LEFT JOIN objects r \
     ON r.type = 'runner' AND r.id = (j.payload->'state'->>'runner_id')::bigint \
     WHERE j.type = 'job' AND j.payload->'state'->>'state' IN ('claimed', 'running', 'cancelling') \
     AND (r.id IS NULL OR coalesce((r.payload->>'last_seen')::timestamptz, '-infinity') \
     <= now() - make_interval(secs => $1::double precision)) ORDER BY j.id";

/// Open gates whose timeout has passed. Uses `objects_job_state`.
pub const EXPIRED_GATES: &str = "SELECT id FROM objects WHERE type = 'job' \
     AND payload->'state'->>'state' = 'awaiting_input' \
     AND extract(epoch FROM now() - (payload->'state'->>'since')::timestamptz) \
     >= (payload->'gate'->>'timeout_secs')::double precision ORDER BY id";

/// Every runner, for previews.
pub const ALL_RUNNERS: &str = "SELECT id, payload FROM objects WHERE type = 'runner'";
/// How many jobs each runner owns, as `(runner, count)`.
pub const JOBS_PER_RUNNER: &str = "SELECT (payload->'state'->>'runner_id')::bigint, count(*) \
     FROM objects WHERE type = 'job' \
     AND payload->'state'->>'state' IN ('claimed', 'running', 'cancelling') GROUP BY 1";
/// How many pending jobs have each runner selector, as `(selector, count)`.
pub const PENDING_BY_SELECTOR: &str = "SELECT payload->'runner_selector', count(*) FROM objects \
     WHERE type = 'job' AND payload->'state'->>'state' = 'pending' GROUP BY 1";

/// One prune batch: deletes up to 10000 events older than `$1` seconds and advances the
/// watermark in the same statement. Returns the number of events deleted. Writes nothing (and takes
/// no xid) when there is nothing to prune.
pub const PRUNE_BATCH: &str = "WITH d AS (DELETE FROM events WHERE seq IN (SELECT seq FROM events \
     WHERE created_at < now() - make_interval(secs => $1::double precision) ORDER BY seq LIMIT 10000) RETURNING seq), \
     w AS (UPDATE event_watermark SET pruned_through = GREATEST(pruned_through, (SELECT max(seq) FROM d)) \
     WHERE EXISTS (SELECT 1 FROM d) RETURNING 1) \
     SELECT count(*) FROM d";

/// Horizon statement A.
pub const HORIZON_SEQ: &str = "SELECT coalesce(pg_sequence_last_value('metor_version_seq'), 0)";
/// Horizon statement B: a freshly assigned xid and the snapshot's xmin (used only when seq grew).
pub const HORIZON_PROBE: &str = "SELECT pg_current_xact_id()::text::bigint, \
     pg_snapshot_xmin(pg_current_snapshot())::text::bigint";
/// Read-only snapshot xmin, allocating no xid (used while draining pending horizon pairs).
pub const HORIZON_XMIN: &str = "SELECT pg_snapshot_xmin(pg_current_snapshot())::text::bigint";
/// Highest committed event seq, used as a startup fallback if the initial horizon is stalled.
pub const EVENTS_MAX_SEQ: &str = "SELECT coalesce(max(seq), 0) FROM events";
/// Backends holding an xid older than `$1` (an xid8 as bigint): the ones stalling the horizon.
pub const HORIZON_BLOCKERS: &str = "SELECT pid, coalesce(state, ''), backend_xid::text, \
     coalesce(extract(epoch FROM now() - xact_start)::float8, 0), left(coalesce(query, ''), 200) \
     FROM pg_stat_activity WHERE backend_xid IS NOT NULL \
     AND age(backend_xid) > age(($1::bigint % 4294967296)::text::xid) ORDER BY xact_start LIMIT 10";
pub const WATERMARK: &str = "SELECT pruned_through FROM event_watermark";

/// Serializes appends per (job, task).
pub const LOG_LOCK: &str =
    "SELECT pg_advisory_xact_lock(hashtextextended($1::bigint::text || ':' || $2, 0))";
pub const LOG_JOB_PAYLOAD: &str =
    "SELECT payload FROM objects WHERE id = $1 AND type = 'job' FOR SHARE";
pub const LOG_MAX_SEQ: &str = "SELECT max(seq) FROM log_chunks WHERE job_id = $1 AND task_key = $2";
pub const LOG_EXISTING: &str = "SELECT seq, stream, data FROM log_chunks \
     WHERE job_id = $1 AND task_key = $2 AND seq = ANY($3) ORDER BY seq";
pub const LOG_INSERT: &str = "INSERT INTO log_chunks (job_id, task_key, seq, stream, data) \
     SELECT $1, $2, s, st, d FROM unnest($3::int[], $4::text[], $5::text[]) AS t(s, st, d)";
pub const NOTIFY_LOGS: &str = "SELECT pg_notify('metor_logs', $1)";
pub const LOG_READ: &str = "SELECT seq, stream, data, created_at FROM log_chunks \
     WHERE job_id = $1 AND task_key = $2 AND seq > $3 ORDER BY seq LIMIT $4";

/// List filter: jobs created by webhook `$1`'s deliveries. Uses `objects_job_webhook`.
pub const FILTER_WEBHOOK: &str = "(payload->'trigger'->>'webhook_id')::bigint = $1";

// ---------- webhooks ----------

pub const SECRET_GET: &str = "SELECT secret FROM webhook_secrets WHERE webhook_id = $1";
pub const SECRET_SET: &str = "INSERT INTO webhook_secrets (webhook_id, secret, set_at) VALUES ($1, $2, $3) \
     ON CONFLICT (webhook_id) DO UPDATE SET secret = EXCLUDED.secret, set_at = EXCLUDED.set_at";
pub const SECRET_DELETE: &str = "DELETE FROM webhook_secrets WHERE webhook_id = $1";
pub const DELIVERY_NEXT_ID: &str = "SELECT nextval('webhook_delivery_seq')";
pub const DELIVERY_INSERT: &str = "INSERT INTO webhook_deliveries \
     (id, webhook_id, received_at, headers, body, outcome, job_id, entry_id, run_number) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";
/// One page of a webhook's deliveries, newest first, without bodies: `$2` is the exclusive id
/// cursor (or NULL), `$3` the limit.
pub const DELIVERY_LIST: &str = "SELECT id, webhook_id, received_at, headers, NULL::bytea AS body, \
     outcome, job_id, entry_id, run_number FROM webhook_deliveries \
     WHERE webhook_id = $1 AND ($2::bigint IS NULL OR id < $2) ORDER BY id DESC LIMIT $3";
pub const DELIVERY_GET: &str = "SELECT id, webhook_id, received_at, headers, body, outcome, job_id, \
     entry_id, run_number FROM webhook_deliveries WHERE webhook_id = $1 AND id = $2";
/// Webhooks that run spec `$1`, which keep it from being deleted.
pub const SPEC_WEBHOOKS: &str = "SELECT id FROM objects WHERE type = 'webhook' \
     AND (payload->>'spec')::bigint = $1 ORDER BY id LIMIT 20";
/// One prune batch: deletes up to 10000 deliveries older than `$1` seconds and returns how many.
pub const DELIVERY_PRUNE: &str = "WITH d AS (DELETE FROM webhook_deliveries WHERE id IN \
     (SELECT id FROM webhook_deliveries WHERE received_at < now() - make_interval(secs => $1::double precision) \
     ORDER BY id LIMIT 10000) RETURNING 1) SELECT count(*) FROM d";

// ---------- sign-in ----------

/// List filter: role bindings of provider `$1`. Uses `objects_binding_provider`.
pub const FILTER_PROVIDER: &str = "(payload->>'provider')::bigint = $1";
/// Whether any role binding references provider `$1`.
pub const PROVIDER_IN_USE: &str = "SELECT EXISTS (SELECT 1 FROM objects WHERE type = 'role_binding' \
     AND (payload->>'provider')::bigint = $1)";

pub const PROVIDER_SECRET_GET: &str =
    "SELECT secret FROM identity_provider_secrets WHERE provider_id = $1";
pub const PROVIDER_SECRET_SET: &str = "INSERT INTO identity_provider_secrets (provider_id, secret, set_at) \
     VALUES ($1, $2, $3) \
     ON CONFLICT (provider_id) DO UPDATE SET secret = EXCLUDED.secret, set_at = EXCLUDED.set_at";
pub const PROVIDER_SECRET_DELETE: &str =
    "DELETE FROM identity_provider_secrets WHERE provider_id = $1";

pub const SESSION_NEXT_ID: &str = "SELECT nextval('session_seq')";
pub const SESSION_INSERT: &str = "INSERT INTO sessions \
     (id, provider_id, subject, name, email, granted, created_at, expires_at) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";
/// One session with its provider's name.
pub const SESSION_GET: &str = "SELECT s.id, s.provider_id, o.name AS provider, s.subject, s.name, s.email, \
     s.granted, s.created_at, s.expires_at, s.last_seen_at, s.revoked_at \
     FROM sessions s JOIN objects o ON o.id = s.provider_id WHERE s.id = $1";
/// One page of sessions, newest first: `$1` provider or NULL, `$2` subject or NULL, `$3` whether
/// to include ended ones, `$4` the exclusive id cursor or NULL, `$5` the limit.
pub const SESSION_LIST: &str = "SELECT s.id, s.provider_id, o.name AS provider, s.subject, s.name, s.email, \
     s.granted, s.created_at, s.expires_at, s.last_seen_at, s.revoked_at \
     FROM sessions s JOIN objects o ON o.id = s.provider_id \
     WHERE ($1::bigint IS NULL OR s.provider_id = $1) AND ($2::text IS NULL OR s.subject = $2) \
     AND ($3 OR (s.revoked_at IS NULL AND s.expires_at > now())) \
     AND ($4::bigint IS NULL OR s.id < $4) ORDER BY s.id DESC LIMIT $5";
/// Revokes session `$1` if it is live; returns its id when it was.
pub const SESSION_REVOKE: &str = "UPDATE sessions SET revoked_at = now() \
     WHERE id = $1 AND revoked_at IS NULL RETURNING id";
pub const SESSION_TOUCH: &str = "UPDATE sessions SET last_seen_at = now() WHERE id = $1";
/// One prune batch: sessions that ended over a week ago, and attempts older than `$1` seconds.
pub const SESSION_PRUNE: &str = "WITH d AS (DELETE FROM sessions WHERE id IN \
     (SELECT id FROM sessions WHERE coalesce(revoked_at, expires_at) < now() - interval '7 days' \
     ORDER BY id LIMIT 10000) RETURNING 1) SELECT count(*) FROM d";
pub const ATTEMPT_PRUNE: &str = "WITH d AS (DELETE FROM login_attempts WHERE id IN \
     (SELECT id FROM login_attempts WHERE at < now() - make_interval(secs => $1::double precision) \
     ORDER BY id LIMIT 10000) RETURNING 1) SELECT count(*) FROM d";
/// One page of a provider's sign-in attempts, newest first: `$2` the exclusive id cursor or
/// NULL, `$3` the limit.
pub const ATTEMPT_LIST: &str = "SELECT id, provider_id, at, outcome, subject, name, email, groups, \
     session_id FROM login_attempts \
     WHERE provider_id = $1 AND ($2::bigint IS NULL OR id < $2) ORDER BY id DESC LIMIT $3";
/// Starts a sign-in attempt; returns its id.
pub const ATTEMPT_BEGIN: &str = "INSERT INTO login_attempts \
     (provider_id, state, nonce, pkce_verifier, return_to, outcome) \
     VALUES ($1, $2, $3, $4, $5, '{\"kind\":\"pending\"}') RETURNING id";
/// Takes the pending attempt with state `$1` for provider `$2`, if it is under ten minutes old,
/// and clears its secrets so the state can't be replayed. Returns what the callback needs.
pub const ATTEMPT_TAKE: &str = "WITH a AS (SELECT id, nonce, pkce_verifier, return_to FROM login_attempts \
     WHERE state = $1 AND provider_id = $2 AND outcome->>'kind' = 'pending' \
     AND at > now() - interval '10 minutes' FOR UPDATE) \
     UPDATE login_attempts l SET state = NULL, nonce = NULL, pkce_verifier = NULL FROM a \
     WHERE l.id = a.id RETURNING a.id, a.nonce, a.pkce_verifier, a.return_to";
/// Records how attempt `$1` ended.
pub const ATTEMPT_FINISH: &str = "UPDATE login_attempts SET outcome = $2, subject = $3, name = $4, \
     email = $5, groups = $6, session_id = $7 WHERE id = $1";

/// Serializes the runs of one spec, so each takes the next number. Keyed by the spec's
/// id, which no row lock could do without breaking the ascending lock order.
pub const SPEC_RUN_LOCK: &str = "SELECT pg_advisory_xact_lock($1)";
pub const NEXT_SPEC_RUN: &str =
    "SELECT coalesce(max(number), 0) + 1 FROM job_spec_runs WHERE spec_id = $1";
pub const INSERT_SPEC_RUN: &str = "INSERT INTO job_spec_runs \
     (spec_id, number, revision, args, output, trigger, created_by, jobs, rerun_of, metadata) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING created_at";
pub const SPEC_RUN: &str = "SELECT number, revision, args, output, trigger, created_by, created_at, jobs, \
     rerun_of, metadata FROM job_spec_runs WHERE spec_id = $1 AND number = $2";
/// Newest first, before `$2`, whose metadata holds `$4` or `$5` (`{}` for any, D156).
pub const SPEC_RUNS: &str = "SELECT number, revision, args, output, trigger, created_by, created_at, jobs, \
     rerun_of, metadata FROM job_spec_runs WHERE spec_id = $1 AND number < $2 \
     AND (metadata @> $4 OR metadata @> $5) ORDER BY number DESC LIMIT $3";
/// A run's metadata, locked for a merge (D155).
pub const SPEC_RUN_METADATA_FOR_UPDATE: &str =
    "SELECT metadata FROM job_spec_runs WHERE spec_id = $1 AND number = $2 FOR UPDATE";
pub const SET_SPEC_RUN_METADATA: &str =
    "UPDATE job_spec_runs SET metadata = $3, updated_at = now() WHERE spec_id = $1 AND number = $2";
pub const INSERT_SPEC_REVISION: &str = "INSERT INTO job_spec_revisions (spec_id, revision, program, saved_by) \
     VALUES ($1, $2, $3, $4)";
pub const SPEC_REVISION_PROGRAM: &str =
    "SELECT program FROM job_spec_revisions WHERE spec_id = $1 AND revision = $2";
pub const SPEC_REVISIONS: &str = "SELECT revision, program, saved_at, saved_by FROM job_spec_revisions \
     WHERE spec_id = $1 ORDER BY revision DESC";

/// The newest run of spec `$1`: its number, creation time and jobs.
pub const LAST_SPEC_RUN: &str = "SELECT number, created_at, jobs FROM job_spec_runs \
     WHERE spec_id = $1 ORDER BY number DESC LIMIT 1";

/// The state and `allow_failure` of each job among ids `$1`.
pub const JOB_STATES: &str = "SELECT payload->'state'->>'state', \
     coalesce((payload->>'allow_failure')::boolean, false) FROM objects \
     WHERE type = 'job' AND id = ANY($1) \
     AND NOT coalesce((payload->'gate'->>'optional')::boolean, false)";

/// Records an issued ID token: `$1` jti, `$2` job, `$3` task or NULL, `$4` audience, `$5` sub,
/// `$6` issued at, `$7` expires at.
pub const ID_TOKEN_INSERT: &str = "INSERT INTO id_tokens \
     (jti, job_id, task, audience, sub, issued_at, expires_at) VALUES ($1, $2, $3, $4, $5, $6, $7)";
/// A job's issued ID tokens, oldest first: `$1` job.
pub const ID_TOKEN_LIST: &str = "SELECT jti, job_id, task, audience, sub, issued_at, expires_at \
     FROM id_tokens WHERE job_id = $1 ORDER BY issued_at, jti";
