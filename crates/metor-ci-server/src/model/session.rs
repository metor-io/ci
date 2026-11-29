//! Sign-in sessions (plan 10 §5, D109): the `sessions` table behind every session token, and the
//! delegated key that signs them (D104).

use std::time::{Duration, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use metor_ci_auth::{Delegation, KeyPair, SessionSpec};
use metor_ci_types::api::{PageParams, Session, SessionFilter, SessionList};
use metor_ci_types::codes::Code;
use metor_ci_types::{Grant, Identity, IdentityProvider, IdentityProviderId, Object, SessionId};
use serde_json::Value;
use sqlx::PgPool;

use crate::db::sql;
use crate::error::{Result, ServerError};

/// How often a session's `last_seen_at` is written at most.
const TOUCH_EVERY: TimeDelta = TimeDelta::seconds(60);

/// The server's session key and the root's certificate for it.
pub struct SessionSigner {
    pub key: KeyPair,
    pub delegation: Delegation,
}

impl std::fmt::Debug for SessionSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionSigner")
            .field("delegation", &self.delegation)
            .finish_non_exhaustive()
    }
}

impl SessionSigner {
    /// Checks that `delegation` names `key`.
    pub fn new(key: KeyPair, delegation: Delegation) -> Result<Self> {
        delegation.check_key(&key)?;
        Ok(Self { key, delegation })
    }

    /// Whether the certificate expires within `within`, for `/healthz`.
    pub fn expiring(&self, now: SystemTime, within: Duration) -> bool {
        now.checked_add(within)
            .is_none_or(|t| t >= self.delegation.expires_at)
    }

    /// Creates a session for `identity` with `grant` and mints its token. The row is written
    /// first, so the token never names a session that doesn't exist.
    pub async fn start(
        &self,
        pool: &PgPool,
        provider: &Object<IdentityProvider>,
        identity: &Identity,
        grant: &Grant,
        ttl: Duration,
    ) -> Result<(Session, String)> {
        let now = SystemTime::now();
        let (id,): (i64,) = sqlx::query_as(sql::SESSION_NEXT_ID).fetch_one(pool).await?;
        let spec = SessionSpec {
            session_id: id,
            provider: provider.name.clone(),
            subject: identity.subject.clone(),
            grant: grant.clone(),
            ttl,
        };
        let token = spec.mint(&self.key, &self.delegation, now)?;
        let created_at = DateTime::<Utc>::from(now);
        let expires_at = DateTime::<Utc>::from(
            now.checked_add(ttl)
                .map_or(self.delegation.expires_at, |t| {
                    t.min(self.delegation.expires_at)
                }),
        );
        sqlx::query(sql::SESSION_INSERT)
            .bind(id)
            .bind(provider.id.0)
            .bind(&identity.subject)
            .bind(&identity.name)
            .bind(&identity.email)
            .bind(serde_json::to_value(grant).unwrap_or(Value::Null))
            .bind(created_at)
            .bind(expires_at)
            .execute(pool)
            .await?;
        let session = Session {
            id: SessionId(id),
            provider_id: provider.id,
            provider: provider.name.clone(),
            subject: identity.subject.clone(),
            name: identity.name.clone(),
            email: identity.email.clone(),
            grant: grant.clone(),
            created_at,
            expires_at,
            last_seen_at: None,
            revoked_at: None,
        };
        Ok((session, token))
    }
}

/// Session `id`, if it is live: present, not revoked and not expired. Touches `last_seen_at`
/// at most once a minute, off the request path.
pub async fn live(pool: &PgPool, id: SessionId) -> Result<Session> {
    let ended = || ServerError::api(Code::SessionRevoked, format!("session {id} has ended"));
    let row: Option<SessionRow> = sqlx::query_as(sql::SESSION_GET)
        .bind(id.0)
        .fetch_optional(pool)
        .await?;
    let session = row.ok_or_else(ended)?.into_session()?;
    let now = Utc::now();
    if session.revoked_at.is_some() || session.expires_at <= now {
        return Err(ended());
    }
    if session.last_seen_at.is_none_or(|t| now - t >= TOUCH_EVERY) {
        let pool = pool.clone();
        tokio::spawn(async move {
            if let Err(e) = sqlx::query(sql::SESSION_TOUCH)
                .bind(id.0)
                .execute(&pool)
                .await
            {
                tracing::debug!(session = %id, error = %e, "cannot touch session");
            }
        });
    }
    Ok(session)
}

/// One session.
pub async fn get(pool: &PgPool, id: SessionId) -> Result<Session> {
    let row: Option<SessionRow> = sqlx::query_as(sql::SESSION_GET)
        .bind(id.0)
        .fetch_optional(pool)
        .await?;
    row.ok_or_else(|| ServerError::not_found(format!("session {id}")))?
        .into_session()
}

/// `GET /sessions`: newest first. `only` restricts to one (provider, subject), for callers
/// other than admins.
pub async fn list(
    pool: &PgPool,
    f: &SessionFilter,
    only: Option<(IdentityProviderId, &str)>,
    page: &PageParams,
) -> Result<SessionList> {
    let (provider, subject) = match only {
        Some((p, s)) => (Some(p), Some(s)),
        None => (f.provider, f.subject.as_deref()),
    };
    let limit = i64::from(page.limit());
    let rows: Vec<SessionRow> = sqlx::query_as(sql::SESSION_LIST)
        .bind(provider.map(|p| p.0))
        .bind(subject)
        .bind(f.all)
        .bind(page.after)
        .bind(limit + 1)
        .fetch_all(pool)
        .await?;
    let more = rows.len() as i64 > limit;
    let items: Vec<Session> = rows
        .into_iter()
        .take(limit as usize)
        .map(SessionRow::into_session)
        .collect::<Result<_>>()?;
    let next_after = more.then(|| items.last().map(|s| s.id.0)).flatten();
    Ok(SessionList { items, next_after })
}

/// Revokes session `id`; returns whether it was live.
pub async fn revoke(pool: &PgPool, id: SessionId) -> Result<bool> {
    let row: Option<(i64,)> = sqlx::query_as(sql::SESSION_REVOKE)
        .bind(id.0)
        .fetch_optional(pool)
        .await?;
    Ok(row.is_some())
}

/// Deletes sessions that ended a week ago and sign-in attempts older than `attempt_age`.
pub async fn prune(pool: &PgPool, attempt_age: Duration) -> Result<u64> {
    let mut total = 0;
    loop {
        let (n,): (i64,) = sqlx::query_as(sql::SESSION_PRUNE).fetch_one(pool).await?;
        total += n as u64;
        if n < 10_000 {
            break;
        }
    }
    loop {
        let (n,): (i64,) = sqlx::query_as(sql::ATTEMPT_PRUNE)
            .bind(attempt_age.as_secs_f64())
            .fetch_one(pool)
            .await?;
        total += n as u64;
        if n < 10_000 {
            break;
        }
    }
    Ok(total)
}

#[derive(sqlx::FromRow)]
struct SessionRow {
    id: i64,
    provider_id: i64,
    provider: Option<String>,
    subject: String,
    name: String,
    email: Option<String>,
    granted: Value,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    last_seen_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
}

impl SessionRow {
    fn into_session(self) -> Result<Session> {
        let grant = serde_json::from_value(self.granted).map_err(|e| {
            ServerError::api(Code::DbCorruptPayload, format!("session {}: {e}", self.id))
        })?;
        Ok(Session {
            id: SessionId(self.id),
            provider_id: IdentityProviderId(self.provider_id),
            provider: self.provider.unwrap_or_default(),
            subject: self.subject,
            name: self.name,
            email: self.email,
            grant,
            created_at: self.created_at,
            expires_at: self.expires_at,
            last_seen_at: self.last_seen_at,
            revoked_at: self.revoked_at,
        })
    }
}
