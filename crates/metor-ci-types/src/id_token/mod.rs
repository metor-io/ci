//! Job identity tokens (plan 23): the claims of the OIDC ID token a running job can ask the
//! server for, its subject, and the issuer's discovery documents.
//!
//! Claims come only from provenance the server sets (D240). Metadata never becomes a claim
//! (D241), because a job writes its own, and a claim it could set would let it widen its own
//! trust.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ids::{JobId, JobSpecId, ProjectId, RunnerId};

/// The lifetime of a token whose request names none, in seconds (D239).
pub const DEFAULT_LIFETIME_SECS: u32 = 300;
/// The shortest lifetime a request may ask for, in seconds.
pub const MIN_LIFETIME_SECS: u32 = 60;
/// The default for the server's `max_lifetime_secs`.
pub const DEFAULT_MAX_LIFETIME_SECS: u32 = 3600;
/// The longest audience a request may name, in characters.
pub const MAX_AUDIENCE: usize = 256;
/// The most keys a project's subject template may list.
pub const MAX_SUB_KEYS: usize = 16;
/// The JWS algorithm of every token and key (D237).
pub const SIGNING_ALG: &str = "RS256";
/// The prefix of a subject template key that names one of the run's args.
pub const RUN_ARGS_PREFIX: &str = "run_args.";

/// The claims a subject template may name, besides `run_args.<name>`: every scalar claim except
/// `iss`, `aud`, the times and `jti`, which are the same for every token of a project or never
/// the same twice.
pub const SUB_CLAIM_KEYS: &[&str] = &[
    "project",
    "project_id",
    "job_id",
    "job_name",
    "parent_job_id",
    "root_job_id",
    "trigger",
    "trigger_name",
    "trigger_id",
    "created_by",
    "spec",
    "spec_id",
    "spec_revision",
    "run_number",
    "run_trigger",
    "runner_name",
    "runner_id",
    "runner_scope",
];

/// Every claim a token may carry, for the discovery document's `claims_supported`.
pub const CLAIMS_SUPPORTED: &[&str] = &[
    "iss",
    "sub",
    "aud",
    "iat",
    "nbf",
    "exp",
    "jti",
    "project",
    "project_id",
    "job_id",
    "job_name",
    "parent_job_id",
    "root_job_id",
    "trigger",
    "trigger_name",
    "trigger_id",
    "created_by",
    "spec",
    "spec_id",
    "spec_revision",
    "run_number",
    "run_trigger",
    "run_args",
    "runner_name",
    "runner_id",
    "runner_scope",
];

/// How the root of a job's tree started. A child's code comes from its root's, so it has the
/// trust its root had.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RootTrigger {
    /// Through the API, the CLI or the GUI, including manual spec runs.
    Manual,
    /// A verified webhook delivery.
    Webhook,
    /// Someone submitted an optional gate (D299).
    Gate,
}

impl RootTrigger {
    /// The wire name, as it appears in claims and subjects.
    pub const fn as_str(self) -> &'static str {
        match self {
            RootTrigger::Manual => "manual",
            RootTrigger::Webhook => "webhook",
            RootTrigger::Gate => "gate",
        }
    }
}

/// What started a spec run, without its ids: who chose the run's args.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RunTriggerKind {
    /// A user typed the args.
    Manual,
    /// A webhook's `args` program computed them from a verified delivery.
    Webhook,
    /// A job's task chose them with its job token.
    Job,
}

impl From<crate::spec::RunTrigger> for RunTriggerKind {
    fn from(t: crate::spec::RunTrigger) -> Self {
        match t {
            crate::spec::RunTrigger::Manual => RunTriggerKind::Manual,
            crate::spec::RunTrigger::Webhook { .. } => RunTriggerKind::Webhook,
            crate::spec::RunTrigger::Job { .. } => RunTriggerKind::Job,
        }
    }
}

/// Whether the runner that owns the job may claim jobs from every project or only its own
/// (D246). Every runner is global until plan 18.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RunnerScope {
    Global,
    Project,
}

/// The claims of a spec run's jobs (D169 membership).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RunClaims {
    pub spec: String,
    pub spec_id: JobSpecId,
    pub spec_revision: u32,
    pub run_number: u64,
    /// Who chose `run_args`: they are only as trusted as this (D242).
    pub run_trigger: RunTriggerKind,
    pub run_args: Map<String, Value>,
}

/// The payload of a job identity token (D240). Flat and snake_case; every named thing has an
/// `_id` twin because names can be reused. Claims that don't apply are omitted.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct IdTokenClaims {
    pub iss: String,
    pub sub: String,
    pub aud: String,
    pub iat: i64,
    pub nbf: i64,
    pub exp: i64,
    pub jti: String,
    pub project: String,
    pub project_id: ProjectId,
    pub job_id: JobId,
    /// A display label (D19); never unique.
    pub job_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_job_id: Option<JobId>,
    pub root_job_id: JobId,
    pub trigger: RootTrigger,
    /// The webhook's or the gate's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_name: Option<String>,
    /// The webhook's or the gate's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_id: Option<i64>,
    /// The root's creator, or whoever submitted it when it is a gate, as
    /// [`Principal::claim`](crate::Principal::claim) renders it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunClaims>,
    pub runner_name: String,
    pub runner_id: RunnerId,
    pub runner_scope: RunnerScope,
}

impl IdTokenClaims {
    /// The audience of a token whose request names none (D244): one per project, so a relying
    /// party configured for one project's default rejects another's.
    pub fn default_audience(issuer: &str, project: &str) -> String {
        format!("{}/projects/{project}", issuer.trim_end_matches('/'))
    }

    /// The default subject (D243): `project:<p>:spec:<s>:trigger:<kind>[:<name>]`, with
    /// `spec:none` outside a spec run.
    pub fn default_subject(&self) -> String {
        let spec = self.run.as_ref().map_or("none", |r| r.spec.as_str());
        let mut sub = format!(
            "project:{}:spec:{}:trigger:{}",
            escape(&self.project),
            escape(spec),
            self.trigger.as_str()
        );
        if let Some(name) = &self.trigger_name {
            sub.push(':');
            sub.push_str(&escape(name));
        }
        sub
    }

    /// The subject from a project's template: each key as `key:value`, in order. A key whose
    /// claim is absent renders as `key:none`. Without a template, the default subject.
    pub fn subject(&self, template: Option<&[String]>) -> String {
        let Some(keys) = template else {
            return self.default_subject();
        };
        let claims = serde_json::to_value(self).unwrap_or_default();
        let parts: Vec<String> = keys
            .iter()
            .map(|key| {
                let value = match key.strip_prefix(RUN_ARGS_PREFIX) {
                    Some(arg) => claims.get("run_args").and_then(|a| a.get(arg)),
                    None => claims.get(key.as_str()),
                };
                let text = value.map_or_else(|| "none".to_owned(), scalar_text);
                format!("{key}:{}", escape(&text))
            })
            .collect();
        parts.join(":")
    }
}

fn scalar_text(v: &Value) -> String {
    match v {
        Value::Null => "none".to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Escapes a subject part so `:` only ever separates parts, as GitHub does.
fn escape(s: &str) -> String {
    s.replace('%', "%25").replace(':', "%3A")
}

/// The issuer's `/.well-known/openid-configuration` (D238).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct OidcDiscovery {
    pub issuer: String,
    pub jwks_uri: String,
    pub response_types_supported: Vec<String>,
    pub subject_types_supported: Vec<String>,
    pub id_token_signing_alg_values_supported: Vec<String>,
    pub scopes_supported: Vec<String>,
    pub claims_supported: Vec<String>,
}

impl OidcDiscovery {
    /// The document for an issuer URL, with the JWKS beside it.
    pub fn new(issuer: &str) -> Self {
        let issuer = issuer.trim_end_matches('/');
        let strings = |s: &[&str]| s.iter().map(|s| (*s).to_owned()).collect();
        Self {
            issuer: issuer.to_owned(),
            jwks_uri: format!("{issuer}{}", crate::api::routes::JWKS),
            response_types_supported: strings(&["id_token"]),
            subject_types_supported: strings(&["public"]),
            id_token_signing_alg_values_supported: strings(&[SIGNING_ALG]),
            scopes_supported: strings(&["openid"]),
            claims_supported: strings(CLAIMS_SUPPORTED),
        }
    }
}

/// A JSON Web Key Set, as `/.well-known/jwks` serves it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Jwks {
    pub keys: Vec<Jwk>,
}

impl Jwks {
    /// The key with this `kid`.
    pub fn find(&self, kid: &str) -> Option<&Jwk> {
        self.keys.iter().find(|k| k.kid == kid)
    }
}

/// An RSA public key as a JWK (RFC 7517).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Jwk {
    /// Always `RSA`.
    pub kty: String,
    /// Always `sig`.
    #[serde(rename = "use")]
    pub use_: String,
    /// Always [`SIGNING_ALG`].
    pub alg: String,
    /// The key's RFC 7638 thumbprint.
    pub kid: String,
    /// The modulus, base64url without padding.
    pub n: String,
    /// The public exponent, base64url without padding.
    pub e: String,
}

#[cfg(test)]
mod tests;
