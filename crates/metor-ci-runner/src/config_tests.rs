//! Config and error-code tests (plan 05 §10).

use std::collections::HashSet;

use metor_ci_types::{Code, Coded};

use crate::config::{RunnerConfig, StartArgs};
use crate::error::{ExecError, RunnerError};

#[test]
fn defaults_roundtrip() {
    let cfg: RunnerConfig = toml::from_str(r#"api_url = "http://ci:8420""#).unwrap();
    assert_eq!(cfg.max_concurrent_jobs, 1);
    assert_eq!(cfg.max_concurrent_tasks, 0);
    assert_eq!(cfg.heartbeat_secs, 10);
    assert_eq!(cfg.claim_jitter_ms, 200);
    assert_eq!(cfg.kill_grace_secs, 10);
    assert_eq!(cfg.max_kept_work_dirs, 10);
    assert_eq!(cfg.shutdown_timeout_secs, 0);
    assert_eq!(cfg.bash_path, "bash");
    assert_eq!(cfg.log_chunk_max_bytes, 65536);
    assert_eq!(cfg.log_flush_ms, 250);
    assert_eq!(cfg.log_buffer_max_bytes, 16 * 1024 * 1024);
    let full = r#"
        api_url = "http://ci:8420"
        name = "gpu-box-1"
        work_dir = "/w"
        env_strip = ["AWS_SECRET"]
        [env]
        A = "1"
        [metadata]
        tags = ["gpu"]
    "#;
    let cfg: RunnerConfig = toml::from_str(full).unwrap();
    let cfg = cfg.finalize(&StartArgs::default()).unwrap();
    assert_eq!(cfg.name(), "gpu-box-1");
    assert_eq!(cfg.work_dir().to_str(), Some("/w"));
    assert_eq!(cfg.env["A"], "1");
    assert_eq!(cfg.metadata["tags"], serde_json::json!(["gpu"]));
}

#[test]
fn rejects_unknown_fields() {
    let err = toml::from_str::<RunnerConfig>("api_url = \"http://x\"\nmax_jobs = 3").unwrap_err();
    assert!(err.to_string().contains("max_jobs"), "{err}");
}

#[test]
fn name_defaults_to_hostname() {
    let cfg: RunnerConfig = toml::from_str(r#"api_url = "http://x""#).unwrap();
    let host = gethostname::gethostname().to_string_lossy().to_lowercase();
    match cfg.clone().finalize(&StartArgs::default()) {
        Ok(cfg) => assert_eq!(cfg.name(), host),
        // A hostname that isn't a valid runner name is rejected rather than used.
        Err(e) => assert!(matches!(e, RunnerError::Config(_))),
    }
    let args = StartArgs {
        name: Some("flag-name".into()),
        takeover: false,
    };
    assert_eq!(cfg.finalize(&args).unwrap().name(), "flag-name");
}

#[test]
fn rejects_all_digit_name() {
    let cfg = RunnerConfig::new("http://x", "12345", "/w");
    let err = cfg.finalize(&StartArgs::default()).unwrap_err();
    assert!(matches!(err, RunnerError::Config(_)));
    assert_eq!(err.code(), Code::ConfigInvalid);
}

#[test]
fn codes_registered_and_unique() {
    let codes = [
        ExecError::Prepare(String::new()).code(),
        ExecError::Spawn(String::new()).code(),
        ExecError::Wait(String::new()).code(),
        RunnerError::NameLiveElsewhere(String::new()).code(),
        RunnerError::ObjectDeleted.code(),
        RunnerError::UnexpectedTransition(String::new()).code(),
        ExecError::WorkDir(String::new()).code(),
        RunnerError::Recovery(String::new()).code(),
        RunnerError::JobToken(String::new()).code(),
    ];
    let ids: Vec<&str> = codes.iter().map(|c| c.as_str()).collect();
    let expected: Vec<String> = (4001..=4009).map(|n| format!("MCI-{n}")).collect();
    assert_eq!(ids, expected);
    assert_eq!(codes.iter().collect::<HashSet<_>>().len(), 9);
    assert!(codes.iter().all(|c| *c != Code::Unknown));
}

#[test]
fn runner_error_carries_code() {
    let e = RunnerError::Exec(ExecError::Spawn("x".into()));
    assert_eq!(e.code().as_str(), "MCI-4002");
    let d: &dyn miette::Diagnostic = &e;
    assert_eq!(d.code().map(|c| c.to_string()).as_deref(), Some("MCI-4002"));
}

#[test]
fn relative_work_dir_made_absolute() {
    let cfg = RunnerConfig::new("http://x", "box", "example/work")
        .finalize(&StartArgs::default())
        .unwrap();
    assert!(cfg.work_dir().is_absolute());
    assert_eq!(
        cfg.work_dir(),
        std::env::current_dir().unwrap().join("example/work")
    );
}
