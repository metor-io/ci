//! Session tokens: what the server mints after a sign-in.

use std::time::{Duration, SystemTime};

use biscuit_auth::builder::{fact, int, string};
use biscuit_auth::{Biscuit, KeyPair};
use metor_ci_types::Grant;
use metor_ci_types::validate::validate_grant;

use crate::mint::with_expiry;
use crate::{AuthError, Delegation, SESSION_KEY_ID};

/// What goes into a session token's authority block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSpec {
    /// The `sessions` row that keeps the token alive.
    pub session_id: i64,
    /// The identity provider's name.
    pub provider: String,
    /// The provider's stable id for the user.
    pub subject: String,
    pub grant: Grant,
    /// Capped by the delegation's expiry.
    pub ttl: Duration,
}

impl SessionSpec {
    /// Mints a session token signed by the delegated `key`, under root key id 1:
    /// ```text
    /// session(7);
    /// identity("github", "583231");
    /// role("user");
    /// right("queue", "update", "^bench\-.*$");
    /// check if time($t), $t <= <now + ttl, capped by the delegation>;
    /// ```
    ///
    /// An empty grant is `mint_invalid`, a grant above the delegation's `max_role`
    /// `grant_exceeds_delegation`, and a right that fails `validate_grant` `mint_invalid`.
    pub fn mint(
        &self,
        key: &KeyPair,
        delegation: &Delegation,
        now: SystemTime,
    ) -> Result<String, AuthError> {
        delegation.check_key(key)?;
        if now >= delegation.expires_at {
            return Err(AuthError::DelegationInvalid(
                "the certificate has expired".into(),
            ));
        }
        if self.grant.is_empty() {
            return Err(AuthError::MintInvalid("the grant is empty".into()));
        }
        if let Some(v) = validate_grant("/grant", &self.grant).into_iter().next() {
            return Err(AuthError::MintInvalid(v.to_string()));
        }
        if self.grant.role > Some(delegation.max_role) {
            return Err(AuthError::GrantExceedsDelegation(format!(
                "role {} is above the certificate's max_role {}",
                self.grant.role.map_or("", |r| r.as_str()),
                delegation.max_role.as_str()
            )));
        }
        let exp = now
            .checked_add(self.ttl)
            .ok_or_else(|| AuthError::MintInvalid("ttl overflows".into()))?
            .min(delegation.expires_at);
        let invalid = |e: biscuit_auth::error::Token| AuthError::MintInvalid(e.to_string());
        let mut b = Biscuit::builder()
            .root_key_id(SESSION_KEY_ID)
            .fact(fact("session", &[int(self.session_id)]))
            .and_then(|b| {
                b.fact(fact(
                    "identity",
                    &[string(&self.provider), string(&self.subject)],
                ))
            })
            .map_err(invalid)?;
        if let Some(role) = self.grant.role {
            b = b
                .fact(fact("role", &[string(role.as_str())]))
                .map_err(invalid)?;
        }
        for r in &self.grant.rights {
            let terms = [
                string(r.resource.as_str()),
                string(r.op.as_str()),
                string(&r.pattern()),
            ];
            b = b.fact(fact("right", &terms)).map_err(invalid)?;
        }
        with_expiry(b, exp)
            .and_then(|b| b.build(key))
            .and_then(|t| t.to_base64())
            .map_err(invalid)
    }
}
