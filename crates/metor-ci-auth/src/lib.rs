//! Biscuit tokens for metor-ci (D29): the shared vocabulary, key files, minting, job-token
//! attenuation, verification and the authorization policy. Used by the server, the CLI and the
//! runner; nothing else in the workspace depends on `biscuit-auth` directly.

mod error;
mod inspect;
mod keys;
mod mint;
mod verify;
mod vocab;

pub use biscuit_auth::{KeyPair, PrivateKey, PublicKey};
pub use error::AuthError;
pub use inspect::{TokenInfo, inspect, inspect_verified};
pub use keys::{generate_root, load_private_key, load_public_key, write_root};
pub use mint::{MintSpec, attenuate_for_job, mint};
pub use verify::{POLICY, RequestFacts, VerifiedToken, authorize, verify};
pub use vocab::{JOB_CONTEXT_PREFIX, JOB_TOKEN_TTL, Operation, ResourceKind, Role};

#[cfg(test)]
mod tests;
