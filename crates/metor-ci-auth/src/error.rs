//! The auth error type (codes 2001–2008, 2011–2012, 2017).

use std::path::PathBuf;

use metor_ci_types::{Code, coded_diagnostic};

/// Errors from minting, loading, inspecting, verifying and authorizing tokens.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// The token is missing, unparseable or wrongly signed, or its authority facts are invalid.
    #[error("unauthenticated: {0}")]
    Unauthenticated(String),
    /// A time check (mint `--ttl` or the job-token backstop) failed.
    #[error("token expired")]
    TokenExpired,
    /// A job token's scope is not valid for this request.
    #[error("job token scope invalid: {0}")]
    TokenScopeInvalid(String),
    /// The policy or a token check denied the request. `detail` holds the failing checks and is
    /// meant for admins only.
    #[error("your token does not grant this operation")]
    Forbidden { detail: String },
    /// The token could not be parsed, in local use (CLI, runner).
    #[error("malformed token: {0}")]
    TokenMalformed(String),
    /// A key file could not be read, written or parsed.
    #[error("invalid key file {}: {reason}", path.display())]
    KeyFileInvalid { path: PathBuf, reason: String },
    /// [`MintSpec::mint`](crate::MintSpec::mint) was given an invalid role and runner name
    /// combination.
    #[error("invalid mint request: {0}")]
    MintInvalid(String),
    /// [`write_root`](crate::write_root) would overwrite an existing key.
    #[error("key file already exists: {}", .0.display())]
    KeyExists(PathBuf),
    /// A delegation certificate failed to verify, expired, or names another key.
    #[error("invalid session certificate: {0}")]
    DelegationInvalid(String),
    /// A session token, or a grant about to be minted, exceeds the delegation's cap.
    #[error("the session exceeds its delegation: {0}")]
    GrantExceedsDelegation(String),
    /// The ID token signing key isn't a usable RSA private key.
    #[error("invalid ID token signing key: {0}")]
    OidcKeyInvalid(String),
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
    AuthError::DelegationInvalid(_) => Code::DelegationInvalid,
    AuthError::GrantExceedsDelegation(_) => Code::GrantExceedsDelegation,
    AuthError::OidcKeyInvalid(_) => Code::OidcKeyInvalid,
});
