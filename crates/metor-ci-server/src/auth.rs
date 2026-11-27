//! Request authentication (plan 03 §9.3): the [`Authed`] extractor, policy checks and the
//! mapping from token to [`Actor`].

use std::time::SystemTime;

use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use metor_ci_auth::{AuthError, Operation, RequestFacts, ResourceKind, Role, VerifiedToken};
use metor_ci_types::api::{ApiError, CallerInfo, Ref};
use metor_ci_types::codes::Code;
use metor_ci_types::{Actor, Job, JobId, Object, Runner, RunnerCreator, RunnerId};
use serde_json::json;

use crate::AppState;
use crate::db::ObjectQueries;
use crate::error::ServerError;
use crate::model;

/// A verified caller.
pub struct Authed {
    token: VerifiedToken,
    /// The runner's id, once it has registered.
    pub runner_id: Option<RunnerId>,
    /// Set only when a job token's scope was checked against job ownership (D31).
    pub job_scope: Option<JobId>,
}

/// Facts about the target object, for the policy.
#[derive(Default)]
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

    /// A runner, by id and name: runner tokens may only act on their own.
    pub fn runner(r: &Object<Runner>) -> Self {
        Self {
            object_id: Some(r.id.0),
            object_name: Some(r.name.clone()),
            ..Self::default()
        }
    }
}

impl FromRequestParts<AppState> for Authed {
    type Rejection = ServerError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ServerError> {
        let header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| AuthError::Unauthenticated("missing Authorization header".into()))?;
        let b64 = header.strip_prefix("Bearer ").ok_or_else(|| {
            AuthError::Unauthenticated("expected Authorization: Bearer <token>".into())
        })?;
        let token = VerifiedToken::verify(b64.trim(), &state.root).map_err(|e| match e {
            AuthError::TokenMalformed(m) => AuthError::Unauthenticated(m),
            e => e,
        })?;
        let runner_id = match (&token.role, &token.runner_name) {
            (Role::Runner, Some(name)) => model::runner::find(&state.db, &Ref::Name(name.clone()))
                .await?
                .map(|r| r.id),
            _ => None,
        };
        let job_scope = match token.job_scope_hint {
            None => None,
            Some(n) => {
                let job = state.db.find::<Job>(JobId(n)).await?;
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
        let authed = Self {
            token,
            runner_id,
            job_scope,
        };
        authed.check_live()?;
        Ok(authed)
    }
}

impl Authed {
    /// The token's role.
    pub fn role(&self) -> Role {
        self.token.role
    }

    /// Rejects an expired token (D32, D31) on every route, including ones such as `/info` that
    /// authorize no specific operation, and before handlers load their target. Runs the token's
    /// checks against a plain read; a policy denial there is left to the handler's own check.
    fn check_live(&self) -> Result<(), ServerError> {
        let facts = RequestFacts {
            op: Operation::Read,
            resource: ResourceKind::Job,
            object_id: None,
            object_name: None,
            object_parent: None,
            request_parent: None,
            job_scope: self.job_scope.map(|j| j.0),
            now: SystemTime::now(),
        };
        match self.token.authorize(&facts) {
            Err(e @ (AuthError::TokenExpired | AuthError::TokenScopeInvalid(_))) => Err(e.into()),
            _ => Ok(()),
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

    /// The actor for plan 01's validators.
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

    /// The caller as `/info` reports it.
    pub fn caller(&self) -> CallerInfo {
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
