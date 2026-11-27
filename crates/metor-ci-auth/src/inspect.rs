use std::time::{Duration, SystemTime, UNIX_EPOCH};

use biscuit_auth::{PublicKey, UnverifiedBiscuit};

use crate::{AuthError, Role};

/// A summary of a token, for display (`metor-ci auth inspect`, runner startup logs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenInfo {
    pub role: Role,
    pub runner_name: Option<String>,
    /// The job id of a `check if job_scope(N)` in an appended block, if any.
    pub job_scope: Option<i64>,
    /// The earliest expiry over all time checks in all blocks.
    pub expires_at: Option<SystemTime>,
    pub blocks: usize,
}

/// Summarizes a token without checking its signature. For display only; never authorize on it.
pub fn inspect(token_b64: &str) -> Result<TokenInfo, AuthError> {
    let token = UnverifiedBiscuit::from_base64(token_b64).map_err(malformed)?;
    summarize(&token)
}

/// Like [`inspect`], but also checks the signature chain against `root` (`unauthenticated` on
/// mismatch).
pub fn inspect_verified(token_b64: &str, root: &PublicKey) -> Result<TokenInfo, AuthError> {
    let token = UnverifiedBiscuit::from_base64(token_b64).map_err(malformed)?;
    let info = summarize(&token)?;
    token
        .verify(root)
        .map_err(|e| AuthError::Unauthenticated(e.to_string()))?;
    Ok(info)
}

fn malformed(e: impl std::fmt::Display) -> AuthError {
    AuthError::TokenMalformed(e.to_string())
}

/// biscuit 6.0 exposes neither facts nor block contexts of an unverified token, so this reads
/// the printed datalog of each block instead.
fn summarize(token: &UnverifiedBiscuit) -> Result<TokenInfo, AuthError> {
    let (mut role, mut runner_name, mut job_scope, mut expires_at) = (None, None, None, None);
    for i in 0..token.block_count() {
        let src = token.print_block_source(i).map_err(malformed)?;
        for stmt in src.split(";\n").map(str::trim) {
            if i == 0 {
                if let Some(r) = quoted_arg(stmt, "role") {
                    role = Some(
                        Role::parse(r).ok_or_else(|| malformed(format!("unknown role {r:?}")))?,
                    );
                } else if let Some(n) = quoted_arg(stmt, "runner") {
                    runner_name = Some(n.to_owned());
                }
            } else if let Some(n) = stmt
                .strip_prefix("check if job_scope(")
                .and_then(|s| s.strip_suffix(')'))
            {
                job_scope = n.parse().ok();
            }
            if stmt.starts_with("check if time($")
                && let Some(t) = stmt.rsplit("<= ").next().and_then(parse_rfc3339_utc)
            {
                expires_at = Some(expires_at.map_or(t, |e: SystemTime| e.min(t)));
            }
        }
    }
    let role = role.ok_or_else(|| malformed("the token has no role"))?;
    Ok(TokenInfo {
        role,
        runner_name,
        job_scope,
        expires_at,
        blocks: token.block_count(),
    })
}

fn quoted_arg<'a>(stmt: &'a str, pred: &str) -> Option<&'a str> {
    stmt.strip_prefix(pred)?
        .strip_prefix("(\"")?
        .strip_suffix("\")")
}

/// Parses biscuit's printed dates, `YYYY-MM-DDTHH:MM:SSZ`.
fn parse_rfc3339_utc(s: &str) -> Option<SystemTime> {
    let b = s.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[19] != b'Z' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}
