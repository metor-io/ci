//! The `[runner]` config block and `runner start` flags.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

use crate::error::RunnerError;

/// `metor-ci runner start` flags; they override the `[runner]` block.
#[derive(clap::Args, Clone, Debug, Default, PartialEq, Eq)]
pub struct StartArgs {
    /// Runner name (defaults to the config value, then the hostname).
    #[arg(long)]
    pub name: Option<String>,
    /// Skip the duplicate-instance guard.
    #[arg(long)]
    pub takeover: bool,
}

/// The `executor` config key; the fat binary picks the concrete [`Executor`](crate::Executor).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutorKind {
    #[default]
    Local,
}

/// The `[runner]` block. Unknown keys are rejected; every key but `api_url` has a default.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunnerConfig {
    pub api_url: String,
    /// Required unless `METOR_CI_TOKEN` is set.
    #[serde(default)]
    pub token_path: Option<PathBuf>,
    /// Defaults to the hostname. Must not be all digits.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub executor: ExecutorKind,
    /// Defaults to `$XDG_STATE_HOME/metor-ci/work`.
    #[serde(default)]
    pub work_dir: Option<PathBuf>,
    #[serde(default = "d::one")]
    pub max_concurrent_jobs: usize,
    /// Per job; 0 = unlimited.
    #[serde(default)]
    pub max_concurrent_tasks: usize,
    #[serde(default = "d::heartbeat")]
    pub heartbeat_secs: u64,
    #[serde(default = "d::jitter")]
    pub claim_jitter_ms: u64,
    #[serde(default = "d::grace")]
    pub kill_grace_secs: u64,
    #[serde(default = "d::kept")]
    pub max_kept_work_dirs: usize,
    /// 0 = drain forever.
    #[serde(default)]
    pub shutdown_timeout_secs: u64,
    #[serde(default = "d::bash")]
    pub bash_path: String,
    /// The API URL tasks use, if they reach the API differently from the runner.
    #[serde(default)]
    pub task_api_url: Option<String>,
    /// A PEM file of CAs to trust besides the system's, for a server behind a private CA
    /// (D201). Tasks get its path as `METOR_CI_CA_CERT`.
    #[serde(default)]
    pub ca_cert: Option<PathBuf>,
    /// The same as inline PEM. The runner writes it to `ca.pem` in its work directory for
    /// tasks.
    #[serde(default)]
    pub ca_cert_pem: Option<String>,
    /// Host env names withheld from tasks; `METOR_CI_*` is always withheld.
    #[serde(default)]
    pub env_strip: Vec<String>,
    #[serde(default)]
    pub metadata_omit: Vec<String>,
    #[serde(default = "d::chunk")]
    pub log_chunk_max_bytes: usize,
    #[serde(default = "d::flush")]
    pub log_flush_ms: u64,
    #[serde(default = "d::buffer")]
    pub log_buffer_max_bytes: usize,
    /// Static env for every task.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Overrides detected metadata, per top-level key.
    #[serde(default)]
    pub metadata: BTreeMap<String, serde_json::Value>,
}

mod d {
    pub fn one() -> usize {
        1
    }
    pub fn heartbeat() -> u64 {
        10
    }
    pub fn jitter() -> u64 {
        200
    }
    pub fn grace() -> u64 {
        10
    }
    pub fn kept() -> usize {
        10
    }
    pub fn bash() -> String {
        "bash".into()
    }
    pub fn chunk() -> usize {
        metor_ci_types::api::logs::MAX_CHUNK_BYTES
    }
    pub fn flush() -> u64 {
        250
    }
    pub fn buffer() -> usize {
        16 * 1024 * 1024
    }
}

impl RunnerConfig {
    /// A config with the defaults for everything else (tests, embedding).
    pub fn new(
        api_url: impl Into<String>,
        name: impl Into<String>,
        work_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            api_url: api_url.into(),
            token_path: None,
            name: Some(name.into()),
            executor: ExecutorKind::default(),
            work_dir: Some(work_dir.into()),
            max_concurrent_jobs: d::one(),
            max_concurrent_tasks: 0,
            heartbeat_secs: d::heartbeat(),
            claim_jitter_ms: d::jitter(),
            kill_grace_secs: d::grace(),
            max_kept_work_dirs: d::kept(),
            shutdown_timeout_secs: 0,
            bash_path: d::bash(),
            task_api_url: None,
            ca_cert: None,
            ca_cert_pem: None,
            env_strip: Vec::new(),
            metadata_omit: Vec::new(),
            log_chunk_max_bytes: d::chunk(),
            log_flush_ms: d::flush(),
            log_buffer_max_bytes: d::buffer(),
            env: BTreeMap::new(),
            metadata: BTreeMap::new(),
        }
    }

    /// Applies the flags, fills the defaults that need the environment (name, work dir) and
    /// validates. [`Runner::new`](crate::Runner::new) expects a finalized config.
    pub fn finalize(mut self, args: &StartArgs) -> Result<Self, RunnerError> {
        if let Some(n) = &args.name {
            self.name = Some(n.clone());
        }
        let name = match self.name.take() {
            Some(n) => n,
            None => gethostname::gethostname().to_string_lossy().to_lowercase(),
        };
        if let Some(v) = metor_ci_types::validate::validate_addressable_name(&name) {
            return Err(RunnerError::Config(format!("name {name:?}: {}", v.message)));
        }
        self.name = Some(name);
        if self.work_dir.is_none() {
            let base = std::env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
                .ok_or_else(|| {
                    RunnerError::Config("set work_dir (no XDG_STATE_HOME or HOME)".into())
                })?;
            self.work_dir = Some(base.join("metor-ci/work"));
        }
        // Tasks run with their workspace as cwd, so a relative work dir would resolve against the
        // wrong directory (e.g. the script path handed to bash). Anchor it to the current dir once.
        if let Some(dir) = &self.work_dir {
            let abs = std::path::absolute(dir)
                .map_err(|e| RunnerError::Config(format!("work_dir {}: {e}", dir.display())))?;
            self.work_dir = Some(abs);
        }
        // Tasks get the CA file's path, and they run elsewhere.
        if let Some(path) = &self.ca_cert {
            let abs = std::path::absolute(path)
                .map_err(|e| RunnerError::Config(format!("ca_cert {}: {e}", path.display())))?;
            self.ca_cert = Some(abs);
        }
        if self.max_concurrent_jobs == 0 || self.heartbeat_secs == 0 {
            return Err(RunnerError::Config(
                "max_concurrent_jobs and heartbeat_secs must be positive".into(),
            ));
        }
        if self.log_chunk_max_bytes == 0
            || self.log_chunk_max_bytes > metor_ci_types::api::logs::MAX_CHUNK_BYTES
        {
            return Err(RunnerError::Config(
                "log_chunk_max_bytes must be 1..=65536".into(),
            ));
        }
        if self.log_buffer_max_bytes == 0 {
            return Err(RunnerError::Config(
                "log_buffer_max_bytes must be positive".into(),
            ));
        }
        Ok(self)
    }

    /// The CAs to trust besides the system's, writing an inline `ca_cert_pem` to `ca.pem` in
    /// the work directory and pointing `ca_cert` at it, so tasks get a file. Call after
    /// [`Self::finalize`], once the work directory exists.
    pub fn load_ca(&mut self) -> Result<Vec<metor_ci_client::tls::Certificate>, RunnerError> {
        let bad = |what: String| RunnerError::Config(what);
        if let Some(pem) = &self.ca_cert_pem {
            let certs = metor_ci_client::tls::parse_pem(pem)
                .map_err(|e| bad(format!("ca_cert_pem: {e}")))?;
            let path = self.work_dir().join("ca.pem");
            std::fs::write(&path, pem).map_err(|e| bad(format!("{}: {e}", path.display())))?;
            self.ca_cert = Some(path);
            return Ok(certs);
        }
        match &self.ca_cert {
            Some(path) => {
                let pem = std::fs::read_to_string(path)
                    .map_err(|e| bad(format!("ca_cert {}: {e}", path.display())))?;
                metor_ci_client::tls::parse_pem(&pem)
                    .map_err(|e| bad(format!("ca_cert {}: {e}", path.display())))
            }
            None => Ok(Vec::new()),
        }
    }

    /// The validated name. Call after [`Self::finalize`].
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }

    /// The work dir. Call after [`Self::finalize`].
    pub fn work_dir(&self) -> PathBuf {
        self.work_dir.clone().unwrap_or_default()
    }

    pub fn heartbeat(&self) -> Duration {
        Duration::from_secs(self.heartbeat_secs)
    }

    pub fn kill_grace(&self) -> Duration {
        Duration::from_secs(self.kill_grace_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let err =
            toml::from_str::<RunnerConfig>("api_url = \"http://x\"\nmax_jobs = 3").unwrap_err();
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
        use metor_ci_types::{Code, Coded};

        let cfg = RunnerConfig::new("http://x", "12345", "/w");
        let err = cfg.finalize(&StartArgs::default()).unwrap_err();
        assert!(matches!(err, RunnerError::Config(_)));
        assert_eq!(err.code(), Code::ConfigInvalid);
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
}
