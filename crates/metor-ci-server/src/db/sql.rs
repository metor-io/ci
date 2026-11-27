//! Raw SQL used by the server. Only `&'static str` constants (sqlx 0.9 `SqlSafeStr`).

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

/// Jobs a runner owns (runner delete guard, D44.1).
pub const RUNNER_ACTIVE_JOBS: &str = "SELECT id FROM objects WHERE type = 'job' \
     AND payload->'state'->>'state' IN ('claimed', 'running', 'cancelling') \
     AND (payload->'state'->>'runner_id')::bigint = $1 ORDER BY id LIMIT 20";
