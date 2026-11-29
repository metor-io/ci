//! Token summaries for display (`metor-ci auth inspect`, runner startup logs).

use std::time::SystemTime;

use biscuit_auth::{PublicKey, UnverifiedBiscuit};

use crate::{AuthError, Role, SessionClaims};

/// A summary of a token's contents. Also reads delegation certificates, which carry no role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenInfo {
    /// `None` for certificates and for session tokens that carry only rights.
    pub role: Option<Role>,
    pub runner_name: Option<String>,
    /// The identity of a session token.
    pub session: Option<SessionClaims>,
    /// A session token's rights as printed datalog: `resource op pattern`.
    pub rights: Vec<String>,
    /// A delegation certificate's session key and max role.
    pub delegation: Option<(String, String)>,
    /// The job id of a `check if job_scope(N)` in an appended block, if any.
    pub job_scope: Option<i64>,
    /// The earliest expiry over all time checks in all blocks.
    pub expires_at: Option<SystemTime>,
    pub blocks: usize,
}

impl TokenInfo {
    /// Summarizes a token without checking its signature. For display only; never authorize on
    /// the result.
    pub fn inspect(token_b64: &str) -> Result<Self, AuthError> {
        let token = UnverifiedBiscuit::from_base64(token_b64).map_err(malformed)?;
        Self::summarize(&token)
    }

    /// Like [`TokenInfo::inspect`], but also checks the signature chain against `root`
    /// (`unauthenticated` on mismatch).
    pub fn inspect_verified(token_b64: &str, root: &PublicKey) -> Result<Self, AuthError> {
        let token = UnverifiedBiscuit::from_base64(token_b64).map_err(malformed)?;
        let info = Self::summarize(&token)?;
        token
            .verify(root)
            .map_err(|e| AuthError::Unauthenticated(e.to_string()))?;
        Ok(info)
    }

    /// biscuit 6.0 exposes neither the facts nor the block contexts of an unverified token, so
    /// this reads the printed datalog of each block instead.
    fn summarize(token: &UnverifiedBiscuit) -> Result<Self, AuthError> {
        let (mut role, mut runner_name, mut job_scope, mut expires_at) = (None, None, None, None);
        let (mut session_id, mut identity, mut rights) = (None, None, Vec::new());
        let (mut delegated, mut max_role) = (None, None);
        for i in 0..token.block_count() {
            let src = token.print_block_source(i).map_err(malformed)?;
            for stmt in src.split(";\n").map(str::trim) {
                if i == 0 {
                    if let Some(r) = quoted_arg(stmt, "role") {
                        role = Some(r.parse::<Role>().map_err(malformed)?);
                    } else if let Some(n) = quoted_arg(stmt, "runner") {
                        runner_name = Some(n.to_owned());
                    } else if let Some(k) = quoted_arg(stmt, "delegation") {
                        delegated = Some(k.to_owned());
                    } else if let Some(r) = quoted_arg(stmt, "max_role") {
                        max_role = Some(r.to_owned());
                    } else if let Some(id) = args(stmt, "session") {
                        session_id = id.parse::<i64>().ok();
                    } else if let Some(a) = args(stmt, "identity") {
                        identity = a.split_once(", ").map(|(p, s)| (unquote(p), unquote(s)));
                    } else if let Some(a) = args(stmt, "right") {
                        rights.push(a.split(", ").map(unquote).collect::<Vec<_>>().join(" "));
                    }
                } else if let Some(n) = stmt
                    .strip_prefix("check if job_scope(")
                    .and_then(|s| s.strip_suffix(')'))
                {
                    job_scope = n.parse().ok();
                }
                if let Some(t) = time_check_expiry(stmt) {
                    expires_at = Some(expires_at.map_or(t, |e: SystemTime| e.min(t)));
                }
            }
        }
        let session = match (session_id, identity) {
            (Some(id), Some((provider, subject))) => Some(SessionClaims {
                id,
                provider,
                subject,
            }),
            _ => None,
        };
        let delegation = delegated.zip(max_role);
        if role.is_none() && session.is_none() && delegation.is_none() {
            return Err(malformed("the token has no role"));
        }
        Ok(Self {
            role,
            runner_name,
            session,
            rights,
            delegation,
            job_scope,
            expires_at,
            blocks: token.block_count(),
        })
    }
}

/// The earliest expiry over the time checks in printed block sources.
pub(crate) fn earliest_expiry(sources: impl IntoIterator<Item = String>) -> Option<SystemTime> {
    sources
        .into_iter()
        .flat_map(|src| {
            src.split(";\n")
                .filter_map(|s| time_check_expiry(s.trim()))
                .collect::<Vec<_>>()
        })
        .min()
}

/// The expiry of a printed `check if time($t), $t <= <date>` statement.
fn time_check_expiry(stmt: &str) -> Option<SystemTime> {
    if !stmt.starts_with("check if time($") {
        return None;
    }
    stmt.rsplit("<= ").next().and_then(parse_printed_date)
}

fn malformed(e: impl std::fmt::Display) -> AuthError {
    AuthError::TokenMalformed(e.to_string())
}

/// The arguments of `pred(...)`, unparsed.
fn args<'a>(stmt: &'a str, pred: &str) -> Option<&'a str> {
    stmt.strip_prefix(pred)?
        .strip_prefix('(')?
        .strip_suffix(')')
}

/// A printed string term without its quotes.
fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').to_owned()
}

/// The argument of `pred("...")`.
fn quoted_arg<'a>(stmt: &'a str, pred: &str) -> Option<&'a str> {
    stmt.strip_prefix(pred)?
        .strip_prefix("(\"")?
        .strip_suffix("\")")
}

/// Parses biscuit's printed dates, which are RFC 3339 in UTC (`2026-11-27T10:00:00Z`).
fn parse_printed_date(s: &str) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(SystemTime::from)
}
