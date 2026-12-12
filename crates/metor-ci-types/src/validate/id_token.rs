//! ID token checks: requests (D239, D244) and project subject templates (D243).

use super::{ValidationError, Violation};
use crate::api::CreateIdToken;
use crate::codes::Code;
use crate::id_token::{
    MAX_AUDIENCE, MAX_SUB_KEYS, MIN_LIFETIME_SECS, RUN_ARGS_PREFIX, SUB_CLAIM_KEYS,
};

/// Checks a token request against the server's `max_lifetime_secs`. The server checks the
/// caller and the job's state itself.
pub fn validate_id_token_request(
    req: &CreateIdToken,
    max_lifetime_secs: u32,
) -> Result<(), ValidationError> {
    let mut v = Vec::new();
    if let Some(aud) = &req.audience {
        let chars = aud.chars().count();
        if chars == 0 || chars > MAX_AUDIENCE {
            v.push(Violation::new(
                "/audience",
                Code::BadAudience,
                format!("audiences are 1-{MAX_AUDIENCE} characters"),
            ));
        } else if aud.chars().any(|c| c.is_control() || c.is_whitespace()) {
            v.push(Violation::new(
                "/audience",
                Code::BadAudience,
                "audiences have no spaces or control characters",
            ));
        }
    }
    if let Some(secs) = req.lifetime_secs
        && !(MIN_LIFETIME_SECS..=max_lifetime_secs).contains(&secs)
    {
        v.push(Violation::new(
            "/lifetime_secs",
            Code::BadLifetime,
            format!("lifetimes are {MIN_LIFETIME_SECS}-{max_lifetime_secs} seconds"),
        ));
    }
    ValidationError::check(v)
}

/// Checks a project's `id_token_sub`: 1-[`MAX_SUB_KEYS`] distinct keys, each a claim from
/// [`SUB_CLAIM_KEYS`] or `run_args.<name>` with a Starlark parameter name.
pub fn validate_sub_template(keys: &[String]) -> Vec<Violation> {
    let bad = |at: String, why: String| Violation::new(at, Code::BadSubTemplate, why);
    let mut v = Vec::new();
    if keys.is_empty() || keys.len() > MAX_SUB_KEYS {
        v.push(bad(
            "/id_token_sub".into(),
            format!("list 1-{MAX_SUB_KEYS} claim keys, or omit it for the default subject"),
        ));
    }
    for (i, key) in keys.iter().enumerate() {
        let at = format!("/id_token_sub/{i}");
        let known = match key.strip_prefix(RUN_ARGS_PREFIX) {
            Some(arg) => is_identifier(arg),
            None => SUB_CLAIM_KEYS.contains(&key.as_str()),
        };
        if !known {
            v.push(bad(at, format!("`{key}` isn't a subject claim")));
        } else if keys[..i].contains(key) {
            v.push(bad(at, format!("`{key}` is listed twice")));
        }
    }
    v
}

fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
