//! Signature verification and the authorization policy.

use std::time::{Duration, SystemTime};

use biscuit_auth::builder::{date, fact, int, string};
use biscuit_auth::error::{FailedCheck, Logic, Token};
use biscuit_auth::{AuthorizerBuilder, AuthorizerLimits, Biscuit};

use metor_ci_types::{GrantRole, ResourceKind as Kind};

use crate::inspect::earliest_expiry;
use crate::{
    AuthError, JOB_CONTEXT_PREFIX, Operation, ResourceKind, Role, SESSION_KEY_ID, TrustedKeys,
};

/// The server's authorization policy. Policies only see authority and authorizer facts, so an
/// appended block can restrict a token but never widen it.
pub const POLICY: &str = r#"
// the only rule granting "delete" (runner delete is admin-only)
allow if role("admin");
// humans: read everything, create jobs, update jobs (validator restricts to cancel)
allow if role("user"), operation($op), ["read", "watch", "logs_read"].contains($op);
allow if role("user"), resource("job"), operation($op), ["create", "update"].contains($op);
// validator: users may only remove queue entries
allow if role("user"), resource("queue"), operation("update");
allow if role("user"), resource("job_spec"), operation("run");
// gates are jobs submitted by name (D287); job tokens can't submit them
allow if role("user"), resource("job"), operation("submit");
// runners: read, claim/advance/abandon jobs, append logs (ownership enforced elsewhere)
allow if role("runner"), operation($op), ["read", "watch", "logs_read"].contains($op);
allow if role("runner"), resource("job"), operation($op), ["update", "logs_append"].contains($op);
allow if role("runner"), runner($n), resource("runner"), object_name($n), operation($op), ["create", "update"].contains($op);
// job-scoped tokens
allow if role("runner"), job_scope($j), resource("job"), operation("create"), request_parent($j);
allow if role("runner"), job_scope($j), resource("job"), operation("update"), object_id($j);
allow if role("runner"), job_scope($j), resource("job"), operation("update"), object_parent($j);
// validator: only entries whose parent is the token's job
allow if role("runner"), job_scope($j), resource("queue"), operation("update");
allow if role("runner"), job_scope($j), resource("job_spec"), operation("run");
// the server names the token's job as request_parent only for a run that job belongs to
allow if role("runner"), job_scope($j), resource("job_spec"), operation("update"), request_parent($j);
// artifacts on the token's own job; the server names that job as object_parent (plan 20)
allow if role("runner"), job_scope($j), resource("artifact"), operation($op), ["create", "update"].contains($op), object_parent($j);
// session rights: a name pattern matches named targets; ".*" also covers unnamed ones
allow if right($r, $op, $re), resource($r), operation($op), object_name($n), $n.matches($re);
allow if right($r, $op, ".*"), resource($r), operation($op);
deny if true;
"#;

/// Datalog limits for every authorizer run. The time budget is wall-clock, so a stalled machine
/// exceeds it however small the work, and a valid token gets a 401: 50 ms failed under heavy disk
/// load. The default fact and iteration limits already bound the work, so the budget only
/// catches runaway evaluation.
pub(crate) fn limits() -> AuthorizerLimits {
    AuthorizerLimits {
        max_time: Duration::from_secs(1),
        ..AuthorizerLimits::default()
    }
}

/// A token whose signature chain checked out against a trusted key.
#[derive(Clone, Debug)]
pub struct VerifiedToken {
    biscuit: Biscuit,
    /// Exactly one for root-signed tokens. A session token may carry rights and no role.
    pub role: Option<Role>,
    pub runner_name: Option<String>,
    /// The job id named by job-token block contexts. Only a hint: the server checks that the
    /// runner owns that job and, if so, passes it back as [`RequestFacts::job_scope`].
    pub job_scope_hint: Option<i64>,
    /// The earliest expiry over all time checks (and the delegation certificate, for session
    /// tokens), or `None` if the token never expires.
    pub expires_at: Option<SystemTime>,
    /// Set for session tokens, which the delegated session key signed.
    pub session: Option<SessionClaims>,
    /// Upper bound from the delegation certificate for session tokens, enforced on every
    /// [`authorize`](Self::authorize) call even if a token omits or widens its own time check.
    delegation_expires_at: Option<SystemTime>,
}

/// The identity facts of a session token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionClaims {
    /// The `sessions` row that must still be live.
    pub id: i64,
    pub provider: String,
    pub subject: String,
}

/// Facts describing one request, added to the authorizer next to [`POLICY`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestFacts {
    pub op: Operation,
    pub resource: ResourceKind,
    pub object_id: Option<i64>,
    pub object_name: Option<String>,
    pub object_parent: Option<i64>,
    /// The `parent` of a job being created.
    pub request_parent: Option<i64>,
    /// Set only after the server has checked ownership of [`VerifiedToken::job_scope_hint`].
    pub job_scope: Option<i64>,
    pub now: SystemTime,
}

fn unauth(e: impl std::fmt::Display) -> AuthError {
    AuthError::Unauthenticated(e.to_string())
}

impl VerifiedToken {
    /// Verifies the signature chain against the trusted key the token names, then reads
    /// the authority facts (`role`, `runner`, and for session tokens `session` and `identity`)
    /// and the job-scope hint from block contexts.
    ///
    /// Any parse or signature failure is `unauthenticated`; contexts naming two different jobs
    /// are `token_scope_invalid`; a session token above its delegation's cap is
    /// `grant_exceeds_delegation`.
    pub fn verify(token_b64: &str, keys: &TrustedKeys) -> Result<Self, AuthError> {
        let biscuit = Biscuit::from_base64(token_b64, |id| keys.key_for(id)).map_err(unauth)?;
        let mut authorizer = AuthorizerBuilder::new()
            .set_limits(limits())
            .build(&biscuit)
            .map_err(unauth)?;
        // Queries see only authority and authorizer facts, never appended blocks.
        let roles: Vec<(String,)> = authorizer.query("data($r) <- role($r)").map_err(unauth)?;
        let runners: Vec<(String,)> = authorizer.query("data($n) <- runner($n)").map_err(unauth)?;
        let (role, session, delegation_expires_at) = match (biscuit.root_key_id(), &keys.session) {
            (Some(SESSION_KEY_ID), Some(delegation)) => {
                let claims = session_claims(&mut authorizer)?;
                let role = match roles.as_slice() {
                    [] => None,
                    [(r,)] => Some(r.parse::<Role>().map_err(unauth)?),
                    _ => return Err(unauth("the token must carry at most one role")),
                };
                if role == Some(Role::Runner) || !runners.is_empty() {
                    return Err(unauth("session tokens can't act as runners"));
                }
                if role == Some(Role::Admin) && delegation.max_role < GrantRole::Admin {
                    return Err(AuthError::GrantExceedsDelegation(
                        "role admin is above the certificate's max_role user".into(),
                    ));
                }
                (role, Some(claims), Some(delegation.expires_at))
            }
            _ => match roles.as_slice() {
                [(r,)] => (Some(r.parse::<Role>().map_err(unauth)?), None, None),
                _ => return Err(unauth("the token must carry exactly one role")),
            },
        };
        let runner_name = match (role, runners.as_slice()) {
            (Some(Role::Runner), [(n,)]) => Some(n.clone()),
            (Some(Role::Runner), _) => {
                return Err(unauth("runner tokens must name exactly one runner"));
            }
            (_, []) => None,
            (_, _) => return Err(unauth("only runner tokens may name a runner")),
        };
        let mut job_scope_hint = None;
        for ctx in biscuit.context().into_iter().skip(1).flatten() {
            let Some(id) = ctx.strip_prefix(JOB_CONTEXT_PREFIX) else {
                continue;
            };
            let id: i64 = id
                .parse()
                .map_err(|_| unauth(format!("bad job context {ctx:?}")))?;
            if job_scope_hint.is_some_and(|h| h != id) {
                return Err(AuthError::TokenScopeInvalid(
                    "the token names more than one job".into(),
                ));
            }
            job_scope_hint = Some(id);
        }
        let token_expiry = earliest_expiry(
            (0..biscuit.block_count()).filter_map(|i| biscuit.print_block_source(i).ok()),
        );
        let expires_at = match (token_expiry, delegation_expires_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        Ok(Self {
            biscuit,
            role,
            runner_name,
            job_scope_hint,
            expires_at,
            session,
            delegation_expires_at,
        })
    }

    /// Runs [`POLICY`] and the token's own checks against `facts`.
    ///
    /// A failed time check is `token_expired`, a failed `job_scope` check `token_scope_invalid`,
    /// anything else `forbidden` with the failing checks in [`AuthError::forbidden_detail`].
    pub fn authorize(&self, facts: &RequestFacts) -> Result<(), AuthError> {
        if self
            .delegation_expires_at
            .is_some_and(|exp| facts.now > exp)
        {
            return Err(AuthError::TokenExpired);
        }
        let forbidden = |e: Token| AuthError::Forbidden {
            detail: e.to_string(),
        };
        let mut b = AuthorizerBuilder::new().code(POLICY).map_err(forbidden)?;
        let mut add = |name: &str, term| -> Result<(), AuthError> {
            b = std::mem::take(&mut b)
                .fact(fact(name, &[term]))
                .map_err(forbidden)?;
            Ok(())
        };
        add("operation", string(facts.op.as_str()))?;
        add("resource", string(facts.resource.as_str()))?;
        add("time", date(&facts.now))?;
        if let Some(n) = &facts.object_name {
            add("object_name", string(n))?;
        }
        for (name, v) in [
            ("object_id", facts.object_id),
            ("object_parent", facts.object_parent),
            ("request_parent", facts.request_parent),
            ("job_scope", facts.job_scope),
        ] {
            if let Some(v) = v {
                add(name, int(v))?;
            }
        }
        let mut authorizer = b
            .set_limits(limits())
            .build(&self.biscuit)
            .map_err(forbidden)?;
        match authorizer.authorize() {
            Ok(_) => Ok(()),
            Err(Token::FailedLogic(
                Logic::Unauthorized { ref checks, .. } | Logic::NoMatchingPolicy { ref checks },
            )) if failed(checks, "check if time(") => Err(AuthError::TokenExpired),
            Err(Token::FailedLogic(
                Logic::Unauthorized { ref checks, .. } | Logic::NoMatchingPolicy { ref checks },
            )) if failed(checks, "check if job_scope(") => Err(AuthError::TokenScopeInvalid(
                "job scope not established for this request".into(),
            )),
            Err(e) => Err(forbidden(e)),
        }
    }

    /// Runs the token's own checks (such as attenuation blocks and time checks) for a session
    /// operation, without requiring a resource-level policy rule.
    pub fn check_session_op(&self, op: Operation, now: SystemTime) -> Result<(), AuthError> {
        if self.delegation_expires_at.is_some_and(|exp| now > exp) {
            return Err(AuthError::TokenExpired);
        }
        let forbidden = |e: Token| AuthError::Forbidden {
            detail: e.to_string(),
        };
        let mut authorizer = AuthorizerBuilder::new()
            .code("allow if true;")
            .and_then(|b| b.fact(fact("operation", &[string(op.as_str())])))
            .and_then(|b| b.fact(fact("resource", &[string("session")])))
            .and_then(|b| b.fact(fact("time", &[date(&now)])))
            .map_err(forbidden)?
            .set_limits(limits())
            .build(&self.biscuit)
            .map_err(forbidden)?;
        match authorizer.authorize() {
            Ok(_) => Ok(()),
            Err(Token::FailedLogic(
                Logic::Unauthorized { ref checks, .. } | Logic::NoMatchingPolicy { ref checks },
            )) if failed(checks, "check if time(") => Err(AuthError::TokenExpired),
            Err(e) => Err(forbidden(e)),
        }
    }
}

/// Reads `session` and `identity` from a session token's authority block, and refuses rights that
/// no session grant may hold (access objects, `logs_append`, or `run` on anything but
/// specs). `run` on an artifact once ran an action (D291). It is let through, where it allows
/// nothing, because refusing it would lock out everyone whose binding still has it.
fn session_claims(authorizer: &mut biscuit_auth::Authorizer) -> Result<SessionClaims, AuthError> {
    let ids: Vec<(i64,)> = authorizer
        .query("data($i) <- session($i)")
        .map_err(unauth)?;
    let identities: Vec<(String, String)> = authorizer
        .query("data($p, $s) <- identity($p, $s)")
        .map_err(unauth)?;
    let ([(id,)], [(provider, subject)]) = (ids.as_slice(), identities.as_slice()) else {
        return Err(unauth("session tokens carry one session and one identity"));
    };
    let rights: Vec<(String, String)> = authorizer
        .query("data($r, $o) <- right($r, $o, $p)")
        .map_err(unauth)?;
    for (r, o) in &rights {
        let kind = r
            .parse::<Kind>()
            .map_err(|_| AuthError::GrantExceedsDelegation(format!("unknown resource {r:?}")))?;
        if kind.is_access() {
            return Err(AuthError::GrantExceedsDelegation(format!(
                "no session may hold rights on {r}"
            )));
        }
        let op = o
            .parse::<Operation>()
            .map_err(|_| AuthError::GrantExceedsDelegation(format!("unknown operation {o:?}")))?;
        if op == Operation::LogsAppend {
            return Err(AuthError::GrantExceedsDelegation(
                "no session may hold logs_append rights".into(),
            ));
        }
        if op == Operation::Submit && kind != Kind::Job {
            return Err(AuthError::GrantExceedsDelegation(format!(
                "submit rights apply only to job, not {r}"
            )));
        }
        if op == Operation::Run && !matches!(kind, Kind::JobSpec | Kind::Artifact) {
            return Err(AuthError::GrantExceedsDelegation(format!(
                "run rights apply only to job_spec, not {r}"
            )));
        }
    }
    Ok(SessionClaims {
        id: *id,
        provider: provider.clone(),
        subject: subject.clone(),
    })
}

pub(crate) fn failed(checks: &[FailedCheck], prefix: &str) -> bool {
    checks.iter().any(|c| match c {
        FailedCheck::Block(b) => b.rule.starts_with(prefix),
        FailedCheck::Authorizer(a) => a.rule.starts_with(prefix),
    })
}
