//! Minting root-signed tokens and attenuating runner tokens to one job.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use biscuit_auth::builder::{BiscuitBuilder, date, fact, int, string};
use biscuit_auth::{Biscuit, BlockBuilder, KeyPair, UnverifiedBiscuit};
use metor_ci_types::validate::validate_addressable_name;

use crate::{AuthError, JOB_CONTEXT_PREFIX, JOB_TOKEN_TTL, Role};

/// Appends `check if time($t), $t <= {exp};` to an authority block builder.
pub(crate) fn with_expiry(
    b: BiscuitBuilder,
    exp: SystemTime,
) -> Result<BiscuitBuilder, biscuit_auth::error::Token> {
    let params = HashMap::from([("exp".to_owned(), date(&exp))]);
    b.code_with_params("check if time($t), $t <= {exp};", params, HashMap::new())
}

/// What goes into a new token's authority block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MintSpec {
    pub role: Role,
    /// Required for `Runner`, forbidden otherwise.
    pub runner_name: Option<String>,
    /// Adds `check if time($t), $t <= now + ttl`; `None` never expires.
    pub ttl: Option<Duration>,
}

/// The datalog of a job-token block; `{job}` and `{exp}` are parameters.
const JOB_BLOCK: &str = r#"
check if job_scope({job});
check if time($t), $t <= {exp};
check if operation("read") or operation("watch") or operation("logs_read")
      or operation("create"), resource("job"), request_parent({job})
      or operation("update"), resource("job"), object_id({job})
      or operation("update"), resource("job"), object_parent({job})
      or operation("update"), resource("queue")
      or operation("run"), resource("job_spec")
      or operation("update"), resource("job_spec"), request_parent({job})
      or operation("create"), resource("artifact"), object_parent({job})
      or operation("update"), resource("artifact"), object_parent({job});
"#;

impl MintSpec {
    /// Mints a token signed by `root` and returns it as URL-safe base64.
    pub fn mint(&self, root: &KeyPair, now: SystemTime) -> Result<String, AuthError> {
        let invalid = |e: biscuit_auth::error::Token| AuthError::MintInvalid(e.to_string());
        let mut b = Biscuit::builder()
            .fact(fact("role", &[string(self.role.as_str())]))
            .map_err(invalid)?;
        match (self.role, &self.runner_name) {
            (Role::Runner, None) => {
                return Err(AuthError::MintInvalid(
                    "runner tokens need a runner name".into(),
                ));
            }
            (Role::Runner, Some(n)) => {
                if let Some(v) = validate_addressable_name(n) {
                    return Err(AuthError::MintInvalid(format!("runner name: {v}")));
                }
                b = b.fact(fact("runner", &[string(n)])).map_err(invalid)?;
            }
            (role, Some(_)) => {
                return Err(AuthError::MintInvalid(format!(
                    "{} tokens take no runner name",
                    role.as_str()
                )));
            }
            (_, None) => {}
        }
        if let Some(ttl) = self.ttl {
            let exp = now
                .checked_add(ttl)
                .ok_or_else(|| AuthError::MintInvalid("ttl overflows".into()))?;
            b = with_expiry(b, exp).map_err(invalid)?;
        }
        b.build(root).and_then(|t| t.to_base64()).map_err(invalid)
    }
}

/// Attenuates a runner token into a job token for `job_id` by appending a block with context
/// `metor-ci:job:<id>`, `check if job_scope(<id>)`, a [`JOB_TOKEN_TTL`] time check and the
/// operations a job may perform. Needs no root key, so runners can do it themselves.
pub fn attenuate_for_job(
    token_b64: &str,
    job_id: i64,
    now: SystemTime,
) -> Result<String, AuthError> {
    let malformed = |e: biscuit_auth::error::Token| AuthError::TokenMalformed(e.to_string());
    let token = UnverifiedBiscuit::from_base64(token_b64).map_err(malformed)?;
    let exp = now
        .checked_add(JOB_TOKEN_TTL)
        .ok_or_else(|| AuthError::MintInvalid("time overflows".into()))?;
    let params = HashMap::from([
        ("job".to_owned(), int(job_id)),
        ("exp".to_owned(), date(&exp)),
    ]);
    let block = BlockBuilder::new()
        .code_with_params(JOB_BLOCK, params, HashMap::new())
        .map_err(|e| AuthError::MintInvalid(e.to_string()))?
        .context(format!("{JOB_CONTEXT_PREFIX}{job_id}"));
    token
        .append(block)
        .and_then(|t| t.to_base64())
        .map_err(malformed)
}
