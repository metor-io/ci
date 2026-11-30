//! The delegated session key: a root-signed certificate that lets the server sign
//! session tokens without holding the root key.

use std::time::{Duration, SystemTime};

use biscuit_auth::builder::{date, fact, string};
use biscuit_auth::{AuthorizerBuilder, Biscuit, KeyPair, PublicKey};
use metor_ci_types::GrantRole;

use crate::AuthError;
use crate::inspect::earliest_expiry;
use crate::mint::with_expiry;
use crate::verify::limits;

/// The root key id a session token is signed under. Root-signed tokens carry none.
pub const SESSION_KEY_ID: u32 = 1;

/// A root key's statement that `session_key` may sign session tokens up to `max_role`, until
/// `expires_at`.
///
/// The certificate is itself a biscuit, signed by the root key:
/// ```text
/// delegation("ed25519/<hex>");
/// max_role("user");
/// check if time($t), $t <= <expires_at>;
/// ```
/// It carries no `role` fact, so it is never accepted as a bearer token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delegation {
    pub session_key: PublicKey,
    pub max_role: GrantRole,
    pub expires_at: SystemTime,
}

impl Delegation {
    /// A delegation of `session_key` for `ttl` from `now`.
    pub fn new(
        session_key: PublicKey,
        max_role: GrantRole,
        now: SystemTime,
        ttl: Duration,
    ) -> Result<Self, AuthError> {
        let expires_at = now
            .checked_add(ttl)
            .ok_or_else(|| AuthError::MintInvalid("ttl overflows".into()))?;
        Ok(Self {
            session_key,
            max_role,
            expires_at,
        })
    }

    /// Signs the certificate with the root key and returns it as URL-safe base64.
    pub fn issue(&self, root: &KeyPair) -> Result<String, AuthError> {
        let invalid = |e: biscuit_auth::error::Token| AuthError::MintInvalid(e.to_string());
        Biscuit::builder()
            .fact(fact("delegation", &[string(&self.session_key.to_string())]))
            .and_then(|b| b.fact(fact("max_role", &[string(self.max_role.as_str())])))
            .and_then(|b| with_expiry(b, self.expires_at))
            .and_then(|b| b.build(root))
            .and_then(|t| t.to_base64())
            .map_err(invalid)
    }

    /// Checks the certificate's signature against `root` and its expiry against `now`, and reads
    /// it back. Any failure is `delegation_invalid`.
    pub fn verify(cert_b64: &str, root: &PublicKey, now: SystemTime) -> Result<Self, AuthError> {
        let invalid = |e: &dyn std::fmt::Display| AuthError::DelegationInvalid(e.to_string());
        let cert = Biscuit::from_base64(cert_b64.trim(), root).map_err(|e| invalid(&e))?;
        let mut authorizer = AuthorizerBuilder::new()
            .set_limits(limits())
            .fact(fact("time", &[date(&now)]))
            .and_then(|b| b.code("allow if delegation($k);"))
            .and_then(|b| b.build(&cert))
            .map_err(|e| invalid(&e))?;
        authorizer.authorize().map_err(|e| match e {
            biscuit_auth::error::Token::FailedLogic(
                biscuit_auth::error::Logic::Unauthorized { ref checks, .. }
                | biscuit_auth::error::Logic::NoMatchingPolicy { ref checks },
            ) if crate::verify::failed(checks, "check if time(") => {
                AuthError::DelegationInvalid("the certificate has expired".into())
            }
            e => invalid(&e),
        })?;
        let keys: Vec<(String,)> = authorizer
            .query("data($k) <- delegation($k)")
            .map_err(|e| invalid(&e))?;
        let roles: Vec<(String,)> = authorizer
            .query("data($r) <- max_role($r)")
            .map_err(|e| invalid(&e))?;
        let ([(key,)], [(role,)]) = (keys.as_slice(), roles.as_slice()) else {
            return Err(invalid(
                &"the certificate must name one key and one max_role",
            ));
        };
        let session_key: PublicKey = key.parse().map_err(|e| invalid(&e))?;
        let max_role = match role.as_str() {
            "user" => GrantRole::User,
            "admin" => GrantRole::Admin,
            r => return Err(invalid(&format!("unknown max_role {r:?}"))),
        };
        let expires_at = earliest_expiry(
            (0..cert.block_count()).filter_map(|i| cert.print_block_source(i).ok()),
        )
        .ok_or_else(|| invalid(&"the certificate has no expiry"))?;
        Ok(Self {
            session_key,
            max_role,
            expires_at,
        })
    }

    /// Checks that `key` is the delegated key, as the server does at startup.
    pub fn check_key(&self, key: &KeyPair) -> Result<(), AuthError> {
        if key.public() == self.session_key {
            return Ok(());
        }
        Err(AuthError::DelegationInvalid(format!(
            "the certificate delegates {}, not this session key ({})",
            self.session_key,
            key.public()
        )))
    }
}

/// The keys a server trusts: the root key, and the delegated session key once sign-in is
/// configured.
#[derive(Clone, Debug)]
pub struct TrustedKeys {
    pub root: PublicKey,
    pub session: Option<Delegation>,
}

impl TrustedKeys {
    /// Trusts only the root key.
    pub fn root(root: PublicKey) -> Self {
        Self {
            root,
            session: None,
        }
    }

    /// The public key a token claims to be signed under, by biscuit root key id.
    pub(crate) fn key_for(
        &self,
        id: Option<u32>,
    ) -> Result<PublicKey, biscuit_auth::error::Format> {
        match (id, &self.session) {
            (None | Some(0), _) => Ok(self.root),
            (Some(SESSION_KEY_ID), Some(d)) => Ok(d.session_key),
            _ => Err(biscuit_auth::error::Format::UnknownPublicKey),
        }
    }
}
