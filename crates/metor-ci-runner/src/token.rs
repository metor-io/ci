//! Job tokens (plan 05 §5.3, D30/D31).

use std::time::SystemTime;

use metor_ci_types::JobId;

use crate::error::RunnerError;

/// The runner token attenuated to one job (`check if job_scope(N)` plus a 24h TTL).
pub fn job_token(runner_token: &str, job: JobId) -> Result<String, RunnerError> {
    metor_ci_auth::attenuate_for_job(runner_token, job.0, SystemTime::now())
        .map_err(|e| RunnerError::JobToken(e.to_string()))
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use metor_ci_auth::{KeyPair, MintSpec, Role, TokenInfo};

    use super::*;

    #[test]
    fn job_token_is_runner_token_plus_one_block() {
        let root = KeyPair::new();
        let spec = MintSpec {
            role: Role::Runner,
            runner_name: Some("r1".into()),
            ttl: None,
        };
        let runner = spec.mint(&root, SystemTime::now()).unwrap();
        let base = TokenInfo::inspect_verified(&runner, &root.public()).unwrap();
        let job = job_token(&runner, JobId(42)).unwrap();
        let info = TokenInfo::inspect_verified(&job, &root.public()).unwrap();
        assert_eq!(info.blocks, base.blocks + 1);
        assert_eq!(
            (info.role, info.runner_name.as_deref(), info.job_scope),
            (Role::Runner, Some("r1"), Some(42))
        );
        assert!(info.expires_at.is_some());
        assert!(job_token("not a token", JobId(1)).is_err());
    }
}
