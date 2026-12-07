//! Job identity tokens (plan 23): the server's RS256 signing key, its JWKS, and signing and
//! checking ID tokens.
//!
//! The key is the server's own, not delegated by the root key (D237): relying parties trust the
//! issuer's JWKS, fetched over HTTPS, so the root key has no part in it. Key files are PKCS#8
//! PEM (`BEGIN PRIVATE KEY`), as `auth keygen --oidc` and `openssl genpkey` write them; PKCS#1
//! (`BEGIN RSA PRIVATE KEY`) is read too.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{
    KeyPair as _, RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_SHA256, RsaPublicKeyComponents,
};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use metor_ci_types::id_token::{IdTokenClaims, Jwk, Jwks, SIGNING_ALG};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::AuthError;

/// The smallest modulus accepted, in bytes (2048 bits).
const MIN_MODULUS_BYTES: usize = 256;
/// Seconds of clock skew [`verify_id_token`] allows on `exp` and `nbf`.
const LEEWAY_SECS: i64 = 60;

/// An RSA signing key for ID tokens, with its public half as a JWK.
pub struct OidcKey {
    pair: KeyPair,
    jwk: Jwk,
}

impl std::fmt::Debug for OidcKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcKey")
            .field("kid", &self.jwk.kid)
            .finish()
    }
}

impl OidcKey {
    /// A fresh RSA-2048 key.
    pub fn generate() -> Result<Self, AuthError> {
        let pair = KeyPair::generate(KeySize::Rsa2048)
            .map_err(|_| AuthError::OidcKeyInvalid("RSA key generation failed".into()))?;
        Self::new(pair)
    }

    /// Parses a PKCS#8 or PKCS#1 PEM private key.
    pub fn from_pem(pem: &str) -> Result<Self, AuthError> {
        let invalid = |why: &str| AuthError::OidcKeyInvalid(why.to_owned());
        let pem = pem.trim();
        let (label, body) = pem
            .strip_prefix("-----BEGIN ")
            .and_then(|rest| rest.split_once("-----"))
            .ok_or_else(|| invalid("not a PEM file"))?;
        let end = format!("-----END {label}-----");
        let body = body
            .trim()
            .strip_suffix(end.as_str())
            .ok_or_else(|| invalid("the PEM block isn't closed"))?;
        let der = STANDARD
            .decode(body.split_whitespace().collect::<String>())
            .map_err(|_| invalid("the PEM body isn't base64"))?;
        let pair = match label {
            "PRIVATE KEY" => KeyPair::from_pkcs8(&der),
            "RSA PRIVATE KEY" => KeyPair::from_der(&der),
            _ => return Err(invalid("expected an RSA private key (BEGIN PRIVATE KEY)")),
        }
        .map_err(|e| AuthError::OidcKeyInvalid(format!("not an RSA private key: {e}")))?;
        Self::new(pair)
    }

    /// Loads a key file written by [`OidcKey::write`] or `openssl genpkey -algorithm RSA`.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, AuthError> {
        let path = path.as_ref();
        let pem = fs::read_to_string(path).map_err(|e| AuthError::KeyFileInvalid {
            path: path.to_path_buf(),
            reason: e.to_string(),
        })?;
        Self::from_pem(&pem).map_err(|e| match e {
            AuthError::OidcKeyInvalid(why) => {
                AuthError::OidcKeyInvalid(format!("{}: {why}", path.display()))
            }
            other => other,
        })
    }

    fn new(pair: KeyPair) -> Result<Self, AuthError> {
        if pair.public_modulus_len() < MIN_MODULUS_BYTES {
            return Err(AuthError::OidcKeyInvalid(
                "the key is shorter than 2048 bits".into(),
            ));
        }
        let public = pair.public_key();
        let jwk = rsa_jwk(
            public.modulus().big_endian_without_leading_zero(),
            public.exponent().big_endian_without_leading_zero(),
        );
        Ok(Self { pair, jwk })
    }

    /// The key as PKCS#8 PEM, for the key file.
    pub fn to_pem(&self) -> Result<String, AuthError> {
        let der = self
            .pair
            .as_der()
            .map_err(|_| AuthError::OidcKeyInvalid("the key can't be encoded".into()))?;
        let b64 = STANDARD.encode(der.as_ref());
        let mut pem = String::from("-----BEGIN PRIVATE KEY-----\n");
        for line in b64.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(line).unwrap_or_default());
            pem.push('\n');
        }
        pem.push_str("-----END PRIVATE KEY-----\n");
        Ok(pem)
    }

    /// The public key as a JWK.
    pub fn jwk(&self) -> &Jwk {
        &self.jwk
    }

    /// The key's id: its RFC 7638 thumbprint.
    pub fn kid(&self) -> &str {
        &self.jwk.kid
    }

    /// Signs the claims as a compact JWS: `{"alg":"RS256","kid":…,"typ":"JWT"}`.
    pub fn sign(&self, claims: &IdTokenClaims) -> Result<String, AuthError> {
        let header = Header {
            alg: SIGNING_ALG.to_owned(),
            kid: self.jwk.kid.clone(),
            typ: Some("JWT".to_owned()),
        };
        let mut token = format!("{}.{}", b64_json(&header)?, b64_json(claims)?);
        let mut sig = vec![0; self.pair.public_modulus_len()];
        self.pair
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                token.as_bytes(),
                &mut sig,
            )
            .map_err(|_| AuthError::OidcKeyInvalid("signing failed".into()))?;
        token.push('.');
        token.push_str(&URL_SAFE_NO_PAD.encode(sig));
        Ok(token)
    }
}

/// One part of a compact JWS: base64url JSON.
fn b64_json(v: &impl Serialize) -> Result<String, AuthError> {
    let json = serde_json::to_vec(v)
        .map_err(|e| AuthError::OidcKeyInvalid(format!("claims don't encode: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(json))
}

/// The server's signing key and the keys it signed with before, which stay in the JWKS so
/// tokens already issued keep verifying through a rotation.
#[derive(Debug)]
pub struct OidcKeys {
    pub current: OidcKey,
    pub previous: Vec<OidcKey>,
}

impl OidcKeys {
    /// The JWKS: the current key first, then the previous ones.
    pub fn jwks(&self) -> Jwks {
        Jwks {
            keys: std::iter::once(&self.current)
                .chain(&self.previous)
                .map(|k| k.jwk.clone())
                .collect(),
        }
    }
}

/// An RSA JWK from its modulus and exponent (big-endian, no leading zeros).
fn rsa_jwk(n: &[u8], e: &[u8]) -> Jwk {
    let (n, e) = (URL_SAFE_NO_PAD.encode(n), URL_SAFE_NO_PAD.encode(e));
    Jwk {
        kid: thumbprint(&n, &e),
        kty: "RSA".into(),
        use_: "sig".into(),
        alg: SIGNING_ALG.into(),
        n,
        e,
    }
}

/// The RFC 7638 thumbprint of an RSA JWK: SHA-256 over its required members in lexical order.
fn thumbprint(n: &str, e: &str) -> String {
    let canonical = format!(r#"{{"e":"{e}","kty":"RSA","n":"{n}"}}"#);
    URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes()))
}

/// A JWS header.
#[derive(Serialize, Deserialize, Debug)]
pub struct Header {
    pub alg: String,
    pub kid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typ: Option<String>,
}

/// Splits a token and decodes its header and claims **without checking the signature**, for
/// display.
pub fn decode_id_token(token: &str) -> Result<(Header, IdTokenClaims), AuthError> {
    let malformed = |why: &str| AuthError::TokenMalformed(format!("ID token: {why}"));
    let mut parts = token.trim().split('.');
    let (Some(h), Some(c), Some(_), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(malformed("expected three dot-separated parts"));
    };
    let json = |part: &str| {
        URL_SAFE_NO_PAD
            .decode(part)
            .map_err(|_| malformed("a part isn't base64url"))
    };
    let header = serde_json::from_slice(&json(h)?).map_err(|e| malformed(&e.to_string()))?;
    let claims = serde_json::from_slice(&json(c)?).map_err(|e| malformed(&e.to_string()))?;
    Ok((header, claims))
}

/// Checks a token's signature against a JWKS, then its `exp` and `nbf` against `now` (with a
/// minute of leeway), and returns its claims. The audience and subject are the relying party's
/// business; tests and `oidc` commands check them separately.
pub fn verify_id_token(
    jwks: &Jwks,
    token: &str,
    now: SystemTime,
) -> Result<IdTokenClaims, AuthError> {
    let (header, claims) = decode_id_token(token)?;
    let reject = |why: String| AuthError::Unauthenticated(format!("ID token: {why}"));
    if header.alg != SIGNING_ALG {
        return Err(reject(format!("alg {} isn't {SIGNING_ALG}", header.alg)));
    }
    let jwk = jwks
        .find(&header.kid)
        .ok_or_else(|| reject(format!("no key {} in the JWKS", header.kid)))?;
    let (signed, sig) = token.trim().rsplit_once('.').unwrap_or_default();
    let b64 = |s: &str| {
        URL_SAFE_NO_PAD
            .decode(s)
            .map_err(|_| reject("bad base64url".into()))
    };
    let key = RsaPublicKeyComponents {
        n: b64(&jwk.n)?,
        e: b64(&jwk.e)?,
    };
    key.verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &b64(sig)?)
        .map_err(|_| reject("bad signature".into()))?;
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    if now > claims.exp + LEEWAY_SECS {
        return Err(AuthError::TokenExpired);
    }
    if now + LEEWAY_SECS < claims.nbf {
        return Err(reject("not valid yet".into()));
    }
    Ok(claims)
}

#[cfg(test)]
mod tests;
