//! Request authentication: the [`Authed`] extractor, policy checks and the
//! mapping from token to [`Actor`].

use std::time::SystemTime;

use axum::extract::FromRequestParts;
use axum::http::HeaderMap;
use axum::http::header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL, UPGRADE};
use axum::http::request::Parts;
use chrono::{DateTime, Utc};
use metor_ci_auth::{AuthError, Operation, RequestFacts, ResourceKind, Role, VerifiedToken};
use metor_ci_types::api::headers::{WS_PROTOCOL, token_from_protocol};
use metor_ci_types::api::{ApiError, CallerInfo, Ref, Session};
use metor_ci_types::codes::Code;
use metor_ci_types::{Actor, Job, JobId, Object, Principal, RunnerCreator, RunnerId, SessionId};
use serde_json::json;

use crate::AppState;
use crate::db::ObjectQueries;
use crate::error::ServerError;
use crate::model;

/// A verified caller.
#[derive(Debug)]
pub struct Authed {
    token: VerifiedToken,
    /// The runner's id, once it has registered.
    pub runner_id: Option<RunnerId>,
    /// Set only when a job token's scope was checked against job ownership.
    pub job_scope: Option<JobId>,
    /// The live session behind a session token.
    pub session: Option<Session>,
}

/// Facts about the target object, for the policy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    pub object_id: Option<i64>,
    pub object_name: Option<String>,
    pub object_parent: Option<i64>,
    pub request_parent: Option<i64>,
}

impl Target {
    /// A target known only by id.
    pub fn object(id: i64) -> Self {
        Self {
            object_id: Some(id),
            ..Self::default()
        }
    }

    /// A target known by id and name.
    pub fn named<T: metor_ci_types::Spec>(o: &Object<T>) -> Self {
        Self {
            object_id: Some(o.id.into()),
            object_name: Some(o.name.clone()),
            ..Self::default()
        }
    }
}

impl FromRequestParts<AppState> for Authed {
    type Rejection = ServerError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ServerError> {
        let b64 = bearer_token(&parts.headers)?;
        let token = VerifiedToken::verify(&b64, &state.keys).map_err(|e| match e {
            AuthError::TokenMalformed(m) => AuthError::Unauthenticated(m),
            e => e,
        })?;
        let runner_id = match (&token.role, &token.runner_name) {
            (Some(Role::Runner), Some(name)) => {
                model::runner::find(&state.pool, &Ref::Name(name.clone()))
                    .await?
                    .map(|r| r.id)
            }
            _ => None,
        };
        let job_scope = match token.job_scope_hint {
            None => None,
            Some(n) => {
                let job = state.pool.find::<Job>(JobId(n)).await?;
                let owned =
                    job.is_some_and(|j| runner_id.is_some() && j.spec.state.owner() == runner_id);
                if !owned {
                    return Err(AuthError::TokenScopeInvalid(format!(
                        "job {n} is not active on this runner"
                    ))
                    .into());
                }
                Some(JobId(n))
            }
        };
        // Check expiry and token scope before touching `sessions.last_seen_at` in the DB.
        check_token_live(&token, job_scope)?;
        let session = match &token.session {
            None => None,
            Some(claims) => {
                let session = model::session::live(&state.pool, SessionId(claims.id)).await?;
                if session.provider != claims.provider || session.subject != claims.subject {
                    return Err(AuthError::Unauthenticated(
                        "the token's identity doesn't match its session".into(),
                    )
                    .into());
                }
                Some(session)
            }
        };
        Ok(Self {
            token,
            runner_id,
            job_scope,
            session,
        })
    }
}

/// The caller's token.
///
/// It comes from `Authorization: Bearer <token>`, or, on WebSocket upgrades only, from a
/// `Sec-WebSocket-Protocol` entry `bearer.<token>` offered next to [`WS_PROTOCOL`]. The
/// header wins when both are present. The upgrade response echoes only [`WS_PROTOCOL`], never the
/// bearer entry.
fn bearer_token(headers: &HeaderMap) -> Result<String, AuthError> {
    let unauth = |m: &str| AuthError::Unauthenticated(m.into());
    if let Some(header) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        let b64 = header
            .strip_prefix("Bearer ")
            .ok_or_else(|| unauth("expected Authorization: Bearer <token>"))?;
        return Ok(b64.trim().to_owned());
    }
    let upgrade = headers
        .get(UPGRADE)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"));
    if upgrade {
        let offered: Vec<&str> = headers
            .get_all(SEC_WEBSOCKET_PROTOCOL)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .map(str::trim)
            .collect();
        let mut tokens = offered.iter().filter_map(|e| token_from_protocol(e));
        match (tokens.next(), tokens.next()) {
            (None, _) => {}
            (Some(_), Some(_)) => {
                return Err(unauth(
                    "Sec-WebSocket-Protocol offers more than one bearer token",
                ));
            }
            (Some(_), None) if !offered.contains(&WS_PROTOCOL) => {
                return Err(unauth(&format!(
                    "Sec-WebSocket-Protocol must offer {WS_PROTOCOL} next to the bearer token"
                )));
            }
            (Some(t), None) => return Ok(t),
        }
    }
    Err(unauth("missing Authorization header"))
}

/// Rejects an expired token on every route, including ones such as `/info` that
/// authorize no specific operation, and before handlers load their target or touch
/// `sessions.last_seen_at`.
fn check_token_live(token: &VerifiedToken, job_scope: Option<JobId>) -> Result<(), ServerError> {
    let facts = RequestFacts {
        op: Operation::Read,
        resource: ResourceKind::Job,
        object_id: None,
        object_name: None,
        object_parent: None,
        request_parent: None,
        job_scope: job_scope.map(|j| j.0),
        now: SystemTime::now(),
    };
    match token.authorize(&facts) {
        Err(e @ (AuthError::TokenExpired | AuthError::TokenScopeInvalid(_))) => Err(e.into()),
        _ => Ok(()),
    }
}

impl Authed {
    /// The token's role. A session token with rights only counts as a user here; the policy
    /// decides what its rights allow.
    pub fn role(&self) -> Role {
        self.token.role.unwrap_or(Role::User)
    }

    /// The actor for a validator judging `op` on a `resource` named `name`. A session whose
    /// rights cover the operation acts as an admin for that one object, so a right like
    /// `update queue bench-*` can change those queues' config, not just remove entries.
    /// Rights never reach identity providers or role bindings.
    pub fn actor_for(
        &self,
        op: Operation,
        resource: ResourceKind,
        name: Option<&str>,
    ) -> Result<Actor, ServerError> {
        if let Some(s) = &self.session
            && s.grant.rights_cover(op, resource, name)
        {
            return Ok(Actor::Admin);
        }
        self.actor()
    }

    /// Who is creating something, for `created_by`.
    pub fn principal(&self) -> Principal {
        if let Some(s) = &self.session {
            return Principal::Session {
                provider: s.provider.clone(),
                subject: s.subject.clone(),
                name: s.name.clone(),
            };
        }
        match (self.role(), self.job_scope, self.runner_id) {
            (Role::Runner, Some(j), _) => Principal::Job { id: j },
            (Role::Runner, None, Some(r)) => Principal::Runner { id: r },
            (role, ..) => Principal::Token {
                role: role.as_str().to_string(),
            },
        }
    }

    /// Checks the policy for this request. Admins see the failing check in `details`.
    pub fn authorize(
        &self,
        op: Operation,
        resource: ResourceKind,
        t: Target,
    ) -> Result<(), ServerError> {
        let request_parent = t.request_parent.or(match (op, resource) {
            (Operation::Create, ResourceKind::Job) => self.job_scope.map(|j| j.0),
            _ => None,
        });
        let facts = RequestFacts {
            op,
            resource,
            object_id: t.object_id,
            object_name: t.object_name,
            object_parent: t.object_parent,
            request_parent,
            job_scope: self.job_scope.map(|j| j.0),
            now: SystemTime::now(),
        };
        self.token
            .authorize(&facts)
            .map_err(|e| match (&e, self.role()) {
                (AuthError::Forbidden { detail }, Role::Admin) => {
                    ApiError::new(Code::Forbidden, e.to_string())
                        .with_details(json!({ "check": detail }))
                        .into()
                }
                _ => e.into(),
            })
    }

    /// Runs the token's attenuation and expiry checks for a self-service session operation.
    pub fn check_session_op(&self, op: Operation) -> Result<(), ServerError> {
        self.token
            .check_session_op(op, SystemTime::now())
            .map_err(Into::into)
    }

    /// Returns the actor passed to domain validators.
    pub fn actor(&self) -> Result<Actor, ServerError> {
        Ok(match (self.role(), self.job_scope, self.runner_id) {
            (Role::Admin, ..) => Actor::Admin,
            (Role::User, ..) => Actor::User,
            (Role::Runner, Some(j), _) => Actor::Job(j),
            (Role::Runner, None, Some(r)) => Actor::Runner(r),
            (Role::Runner, None, None) => {
                return Err(ServerError::api(
                    Code::Forbidden,
                    "register this runner (POST /runners) first",
                ));
            }
        })
    }

    /// Who is registering a runner: a runner token may only register its bound name.
    pub fn runner_creator(&self) -> RunnerCreator<'_> {
        match &self.token.runner_name {
            Some(name) if self.role() == Role::Runner => RunnerCreator::Runner { bound_name: name },
            _ => RunnerCreator::Admin,
        }
    }

    /// When the token expires, if it has a time check.
    pub fn token_expires_at(&self) -> Option<DateTime<Utc>> {
        self.token.expires_at.map(DateTime::from)
    }

    /// The caller as `/info` reports it.
    pub fn caller(&self) -> CallerInfo {
        if let Some(s) = &self.session {
            return CallerInfo::Session {
                session_id: s.id,
                provider: s.provider.clone(),
                subject: s.subject.clone(),
                name: s.name.clone(),
                grant: s.grant.clone(),
            };
        }
        match self.role() {
            Role::Admin => CallerInfo::Admin,
            Role::User => CallerInfo::User,
            Role::Runner => CallerInfo::Runner {
                name: self.token.runner_name.clone().unwrap_or_default(),
                runner_id: self.runner_id,
                job_scope: self.job_scope,
            },
        }
    }
}
