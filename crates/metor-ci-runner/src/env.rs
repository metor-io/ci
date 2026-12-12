//! Task execution context: environment variables and attenuated job tokens.

use std::collections::BTreeMap;
use std::time::SystemTime;

use metor_ci_types::{JobId, Metadata, Trigger};

use crate::error::RunnerError;

/// Prefix of the variables withheld from the host env and injected by the runner.
pub(crate) const METOR_CI_PREFIX: &str = "METOR_CI_";

/// The values of the injected `METOR_CI_*` layer.
#[derive(Clone, Debug)]
pub(crate) struct Injected {
    pub api_url: String,
    pub job_id: i64,
    pub task_key: String,
    pub runner_name: String,
    pub workdir: String,
    pub job_token: String,
    /// What created the job, for `METOR_CI_WEBHOOK_*`.
    pub trigger: Option<Trigger>,
    /// The run's, the job's and the task's metadata merged in that order, exported as
    /// `METOR_CI_META_*` (D157).
    pub metadata: Metadata,
    /// The job's project, as `METOR_CI_PROJECT`, so the CLI in a task stays in it (D167).
    pub project: Option<String>,
    /// The runner's CA file, as `METOR_CI_CA_CERT`, so the CLI in a task trusts the server
    /// too (D201).
    pub ca_cert: Option<String>,
}

/// The variable a metadata key is exported as: `git.commit` is `METOR_CI_META_GIT_COMMIT`.
pub(crate) fn meta_var(key: &str) -> String {
    let name: String = key
        .chars()
        .map(|c| match c {
            '.' | '-' => '_',
            c => c.to_ascii_uppercase(),
        })
        .collect();
    format!("{METOR_CI_PREFIX}META_{name}")
}

/// Builds a task's environment from four layers, later ones winning: the host env minus
/// `METOR_CI_*` and `env_strip`; `[runner.env]`; the task's `env_vars`; and the injected
/// variables (`CI`, `METOR_CI`, `METOR_CI_*`). A job a webhook created also gets
/// `METOR_CI_WEBHOOK_ID` and `METOR_CI_WEBHOOK_DELIVERY`, so a task can fetch the full payload.
pub(crate) fn task_env(
    host: impl IntoIterator<Item = (String, String)>,
    env_strip: &[String],
    runner_env: &BTreeMap<String, String>,
    task_env: &BTreeMap<String, String>,
    injected: &Injected,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = host
        .into_iter()
        .filter(|(k, _)| !k.starts_with(METOR_CI_PREFIX) && !env_strip.contains(k))
        .collect();
    env.extend(
        runner_env
            .iter()
            .chain(task_env)
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    let i = injected;
    env.extend(
        [
            ("CI", "true".to_owned()),
            ("METOR_CI", "true".to_owned()),
            ("METOR_CI_API_URL", i.api_url.clone()),
            ("METOR_CI_JOB_ID", i.job_id.to_string()),
            ("METOR_CI_TASK_KEY", i.task_key.clone()),
            ("METOR_CI_RUNNER_NAME", i.runner_name.clone()),
            ("METOR_CI_WORKDIR", i.workdir.clone()),
            ("METOR_CI_TOKEN", i.job_token.clone()),
        ]
        .map(|(k, v)| (k.to_owned(), v)),
    );
    // Strings as they are, anything else as compact JSON.
    env.extend(i.metadata.iter().map(|(k, v)| {
        let value = match v {
            serde_json::Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        (meta_var(k), value)
    }));
    if let Some(p) = &i.project {
        env.insert("METOR_CI_PROJECT".into(), p.clone());
    }
    if let Some(ca) = &i.ca_cert {
        env.insert("METOR_CI_CA_CERT".into(), ca.clone());
    }
    match i.trigger {
        Some(Trigger::Webhook {
            webhook_id,
            delivery_id,
        }) => {
            env.insert("METOR_CI_WEBHOOK_ID".into(), webhook_id.to_string());
            env.insert("METOR_CI_WEBHOOK_DELIVERY".into(), delivery_id.to_string());
        }
        Some(Trigger::Action { artifact_id }) => {
            env.insert("METOR_CI_ACTION_ID".into(), artifact_id.to_string());
        }
        None => {}
    }
    env
}

/// The runner token attenuated to one job: `check if job_scope(N)` plus a 24h TTL.
///
/// Minted once per job and shared by all of its tasks; the server stops accepting it once the job
/// is terminal.
pub(crate) fn job_token(runner_token: &str, job: JobId) -> Result<String, RunnerError> {
    metor_ci_auth::attenuate_for_job(runner_token, job.0, SystemTime::now())
        .map_err(|e| RunnerError::JobToken(e.to_string()))
}

#[cfg(test)]
mod tests {
    use metor_ci_auth::{KeyPair, MintSpec, Role, TokenInfo};

    use super::*;

    fn injected() -> Injected {
        Injected {
            api_url: "http://api".into(),
            job_id: 7,
            task_key: "build".into(),
            runner_name: "r1".into(),
            workdir: "/w/jobs/7".into(),
            job_token: "tok".into(),
            trigger: None,
            metadata: Metadata::default(),
            project: Some("ci".into()),
            ca_cert: Some("/etc/ci/ca.pem".into()),
        }
    }

    #[test]
    fn metadata_is_exported_by_key() {
        let mut i = injected();
        i.metadata = [
            ("git.commit".to_owned(), serde_json::json!("53ccffd")),
            ("github.pr".to_owned(), serde_json::json!(42)),
            ("build-info".to_owned(), serde_json::json!({"a": 1})),
        ]
        .into_iter()
        .collect();
        let env = task_env(Vec::new(), &[], &BTreeMap::new(), &BTreeMap::new(), &i);
        assert_eq!(env["METOR_CI_META_GIT_COMMIT"], "53ccffd");
        assert_eq!(env["METOR_CI_PROJECT"], "ci");
        assert_eq!(env["METOR_CI_META_GITHUB_PR"], "42");
        assert_eq!(env["METOR_CI_META_BUILD_INFO"], r#"{"a":1}"#);
    }

    #[test]
    fn webhook_jobs_name_their_delivery() {
        let mut i = injected();
        let none = task_env(Vec::new(), &[], &BTreeMap::new(), &BTreeMap::new(), &i);
        assert!(!none.contains_key("METOR_CI_WEBHOOK_ID"));
        i.trigger = Some(Trigger::Webhook {
            webhook_id: metor_ci_types::WebhookId(5),
            delivery_id: metor_ci_types::DeliveryId(9),
        });
        let env = task_env(Vec::new(), &[], &BTreeMap::new(), &BTreeMap::new(), &i);
        assert_eq!(env["METOR_CI_WEBHOOK_ID"], "5");
        assert_eq!(env["METOR_CI_WEBHOOK_DELIVERY"], "9");
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn build(
        host: &[(&str, &str)],
        strip: &[&str],
        runner: &[(&str, &str)],
        task: &[(&str, &str)],
    ) -> BTreeMap<String, String> {
        let strip: Vec<String> = strip.iter().map(|s| s.to_string()).collect();
        task_env(map(host), &strip, &map(runner), &map(task), &injected())
    }

    #[test]
    fn inherits_host_env() {
        let env = build(
            &[("PATH", "/bin"), ("HOME", "/home/u"), ("LANG", "C")],
            &[],
            &[],
            &[],
        );
        assert_eq!(env["PATH"], "/bin");
        assert_eq!(env["HOME"], "/home/u");
        assert_eq!(env["LANG"], "C");
    }

    #[test]
    fn strips_metor_ci_vars_and_env_strip() {
        let host = [
            ("METOR_CI_TOKEN", "secret"),
            ("METOR_CI_CONFIG", "/etc/c"),
            ("METOR_CI_OTHER", "x"),
            ("AWS_SECRET", "s"),
            ("KEEP", "k"),
        ];
        let env = build(&host, &["AWS_SECRET"], &[], &[]);
        assert!(!env.contains_key("METOR_CI_CONFIG") && !env.contains_key("METOR_CI_OTHER"));
        assert!(!env.contains_key("AWS_SECRET"));
        assert_eq!(env["METOR_CI_TOKEN"], "tok", "only the injected job token");
        assert_eq!(env["KEEP"], "k");
    }

    #[test]
    fn layer_precedence() {
        let env = build(
            &[("A", "host"), ("B", "host"), ("C", "host")],
            &[],
            &[("B", "runner"), ("C", "runner")],
            &[("C", "task")],
        );
        assert_eq!(
            (env["A"].as_str(), env["B"].as_str(), env["C"].as_str()),
            ("host", "runner", "task")
        );
        // A stripped name can still be set explicitly by a later layer.
        let env = build(&[("S", "host")], &["S"], &[("S", "runner")], &[]);
        assert_eq!(env["S"], "runner");
    }

    #[test]
    fn injected_vars_set_last() {
        let env = build(
            &[("CI", "false"), ("METOR_CI", "0")],
            &[],
            &[("CI", "runner")],
            &[("CI", "task"), ("METOR_CI_JOB_ID", "99")],
        );
        let want = map(&[
            ("CI", "true"),
            ("METOR_CI", "true"),
            ("METOR_CI_API_URL", "http://api"),
            ("METOR_CI_JOB_ID", "7"),
            ("METOR_CI_TASK_KEY", "build"),
            ("METOR_CI_RUNNER_NAME", "r1"),
            ("METOR_CI_WORKDIR", "/w/jobs/7"),
            ("METOR_CI_TOKEN", "tok"),
            ("METOR_CI_PROJECT", "ci"),
            ("METOR_CI_CA_CERT", "/etc/ci/ca.pem"),
        ]);
        assert_eq!(env, want);
    }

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
            (Some(Role::Runner), Some("r1"), Some(42))
        );
        assert!(info.expires_at.is_some());
        assert!(job_token("not a token", JobId(1)).is_err());
    }
}
