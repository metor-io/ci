use std::path::PathBuf;

use metor_ci_types::{Code, coded_diagnostic};

/// Errors from minting, loading, inspecting, verifying and authorizing tokens (codes 2001–2008).
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// Missing, unparseable or wrongly signed token, or one with invalid authority facts.
    #[error("unauthenticated: {0}")]
    Unauthenticated(String),
    /// A time check (mint `--ttl` or the 24h job-token backstop) failed.
    #[error("token expired")]
    TokenExpired,
    /// The job scope of a job token is not valid for this request.
    #[error("job token scope invalid: {0}")]
    TokenScopeInvalid(String),
    /// The policy or a token check denied the request. `detail` holds the failing checks and is
    /// meant for admins only.
    #[error("your token does not grant this operation")]
    Forbidden { detail: String },
    /// The token could not be parsed (local use: CLI, runner).
    #[error("malformed token: {0}")]
    TokenMalformed(String),
    /// A key file could not be read, written or parsed.
    #[error("invalid key file {}: {reason}", path.display())]
    KeyFileInvalid { path: PathBuf, reason: String },
    /// `mint` was given an invalid role / runner name combination.
    #[error("invalid mint request: {0}")]
    MintInvalid(String),
    /// `write_root` would overwrite an existing key.
    #[error("key file already exists: {}", .0.display())]
    KeyExists(PathBuf),
}

impl AuthError {
    /// The failing-check detail of a `Forbidden` error, for admins.
    pub fn forbidden_detail(&self) -> Option<&str> {
        match self {
            AuthError::Forbidden { detail } => Some(detail),
            _ => None,
        }
    }
}

coded_diagnostic!(AuthError, |e| match e {
    AuthError::Unauthenticated(_) => Code::Unauthenticated,
    AuthError::TokenExpired => Code::TokenExpired,
    AuthError::TokenScopeInvalid(_) => Code::TokenScopeInvalid,
    AuthError::Forbidden { .. } => Code::Forbidden,
    AuthError::TokenMalformed(_) => Code::TokenMalformed,
    AuthError::KeyFileInvalid { .. } => Code::KeyFileInvalid,
    AuthError::MintInvalid(_) => Code::MintInvalid,
    AuthError::KeyExists(_) => Code::KeyExists,
});
