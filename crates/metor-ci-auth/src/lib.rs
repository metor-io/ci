//! Biscuit tokens for metor-ci (D29): the datalog vocabulary, root key files, minting, job-token
//! attenuation, verification and the authorization policy.
//!
//! The server, the CLI and the runner all use this crate; nothing else in the workspace depends on
//! `biscuit-auth` directly. A token's life:
//!
//! 1. The CLI mints it from a root key: [`MintSpec::mint`].
//! 2. A runner attenuates its own token to one job: [`attenuate_for_job`].
//! 3. The server verifies the signature chain against the root public key
//!    ([`VerifiedToken::verify`]) and runs [`POLICY`] against each request
//!    ([`VerifiedToken::authorize`]).
//!
//! Session tokens (D104) take another path: the root key signs a [`Delegation`] certificate for
//! the server's session key, the server mints [`SessionSpec`] tokens with it after a sign-in, and
//! [`TrustedKeys`] lets verification accept both.
//!
//! [`TokenInfo`] summarizes a token for display without any key.

mod delegation;
mod error;
mod inspect;
mod keys;
mod mint;
mod session;
mod verify;
mod vocab;

pub use biscuit_auth::{KeyPair, PrivateKey, PublicKey};
pub use delegation::{Delegation, SESSION_KEY_ID, TrustedKeys};
pub use error::AuthError;
pub use inspect::TokenInfo;
pub use keys::{load_private_key, load_public_key, write_root, write_session};
pub use mint::{MintSpec, attenuate_for_job};
pub use session::SessionSpec;
pub use verify::{POLICY, RequestFacts, SessionClaims, VerifiedToken};
pub use vocab::{JOB_CONTEXT_PREFIX, JOB_TOKEN_TTL, Operation, ResourceKind, Role, UnknownRole};

#[cfg(test)]
mod tests;
