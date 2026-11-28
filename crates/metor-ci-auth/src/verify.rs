//! Signature verification and the authorization policy (D30, D31).

use std::time::{Duration, SystemTime};

use biscuit_auth::builder::{date, fact, int, string};
use biscuit_auth::error::{FailedCheck, Logic, Token};
use biscuit_auth::{AuthorizerBuilder, AuthorizerLimits, Biscuit, PublicKey};

use crate::inspect::earliest_expiry;
use crate::{AuthError, JOB_CONTEXT_PREFIX, Operation, ResourceKind, Role};

/// The server's authorization policy. Policies only see authority and authorizer facts, so an
/// appended block can restrict a token but never widen it.
pub const POLICY: &str = r#"
// the only rule granting "delete" (runner delete is admin-only, D57)
allow if role("admin");
// humans (D30): read everything, create jobs, update jobs (validator restricts to cancel)
allow if role("user"), operation($op), ["read", "watch", "logs_read"].contains($op);
allow if role("user"), resource("job"), operation($op), ["create", "update"].contains($op);
// validator: users may only remove queue entries (D86)
allow if role("user"), resource("queue"), operation("update");
// runners: read, claim/advance/abandon jobs, append logs (ownership enforced elsewhere)
allow if role("runner"), operation($op), ["read", "watch", "logs_read"].contains($op);
allow if role("runner"), resource("job"), operation($op), ["update", "logs_append"].contains($op);
allow if role("runner"), runner($n), resource("runner"), object_name($n), operation($op), ["create", "update"].contains($op);
// job-scoped tokens
allow if role("runner"), job_scope($j), resource("job"), operation("create"), request_parent($j);
allow if role("runner"), job_scope($j), resource("job"), operation("update"), object_id($j);
allow if role("runner"), job_scope($j), resource("job"), operation("update"), object_parent($j);
// validator: only entries whose parent is the token's job (D86)
allow if role("runner"), job_scope($j), resource("queue"), operation("update");
deny if true;
"#;

/// Datalog limits for every authorizer run. The default 1 ms time budget is too tight for loaded
/// CI machines; the policy is tiny, so a larger budget costs nothing in practice.
fn limits() -> AuthorizerLimits {
    AuthorizerLimits {
        max_time: Duration::from_millis(50),
        ..AuthorizerLimits::default()
    }
}

/// A token whose signature chain checked out against the root key.
#[derive(Clone, Debug)]
pub struct VerifiedToken {
    biscuit: Biscuit,
    pub role: Role,
    pub runner_name: Option<String>,
    /// The job id named by job-token block contexts. Only a hint: the server checks that the
    /// runner owns that job and, if so, passes it back as [`RequestFacts::job_scope`].
    pub job_scope_hint: Option<i64>,
    /// The earliest expiry over all time checks, or `None` if the token never expires.
    pub expires_at: Option<SystemTime>,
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
    /// Verifies the signature chain against `root` and reads the authority facts (`role`,
    /// `runner`) and the job-scope hint from block contexts.
    ///
    /// Any parse or signature failure is `unauthenticated`; contexts naming two different jobs
    /// are `token_scope_invalid`.
    pub fn verify(token_b64: &str, root: &PublicKey) -> Result<Self, AuthError> {
        let biscuit = Biscuit::from_base64(token_b64, root).map_err(unauth)?;
        let mut authorizer = AuthorizerBuilder::new()
            .set_limits(limits())
            .build(&biscuit)
            .map_err(unauth)?;
        // Queries see only authority and authorizer facts, never appended blocks.
        let roles: Vec<(String,)> = authorizer.query("data($r) <- role($r)").map_err(unauth)?;
        let runners: Vec<(String,)> = authorizer.query("data($n) <- runner($n)").map_err(unauth)?;
        let role = match roles.as_slice() {
            [(r,)] => r.parse::<Role>().map_err(unauth)?,
            _ => return Err(unauth("the token must carry exactly one role")),
        };
        let runner_name = match (role, runners.as_slice()) {
            (Role::Runner, [(n,)]) => Some(n.clone()),
            (Role::Runner, _) => return Err(unauth("runner tokens must name exactly one runner")),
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
        let expires_at = earliest_expiry(
            (0..biscuit.block_count()).filter_map(|i| biscuit.print_block_source(i).ok()),
        );
        Ok(Self {
            biscuit,
            role,
            runner_name,
            job_scope_hint,
            expires_at,
        })
    }

    /// Runs [`POLICY`] and the token's own checks against `facts`.
    ///
    /// A failed time check is `token_expired`, a failed `job_scope` check `token_scope_invalid`,
    /// anything else `forbidden` with the failing checks in [`AuthError::forbidden_detail`].
    pub fn authorize(&self, facts: &RequestFacts) -> Result<(), AuthError> {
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
}

fn failed(checks: &[FailedCheck], prefix: &str) -> bool {
    checks.iter().any(|c| match c {
        FailedCheck::Block(b) => b.rule.starts_with(prefix),
        FailedCheck::Authorizer(a) => a.rule.starts_with(prefix),
    })
}
