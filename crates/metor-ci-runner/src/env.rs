//! Task environment assembly (plan 05 §5.3, D38). **Body owned by the env implementation.**

use std::collections::BTreeMap;

/// Everything the injected `METOR_CI_*` layer needs.
#[derive(Clone, Debug)]
pub struct Injected {
    pub api_url: String,
    pub job_id: i64,
    pub task_key: String,
    pub runner_name: String,
    pub workdir: String,
    pub job_token: String,
}

/// Prefix of the variables withheld from the host env and injected by the runner.
pub const METOR_CI_PREFIX: &str = "METOR_CI_";

/// Layers, later wins: host env minus `METOR_CI_*` and `env_strip`; `[runner.env]`; the task's
/// `env_vars`; then the injected vars (`CI`, `METOR_CI`, `METOR_CI_*`).
pub fn task_env(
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
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn injected() -> Injected {
        Injected {
            api_url: "http://api".into(),
            job_id: 7,
            task_key: "build".into(),
            runner_name: "r1".into(),
            workdir: "/w/jobs/7".into(),
            job_token: "tok".into(),
        }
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
        ]);
        assert_eq!(env, want);
    }
}
