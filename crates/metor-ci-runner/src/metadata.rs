//! Runner metadata (plan 05 §3.2): what the runner detects about its host, merged with what the
//! executor detects and what the config overrides. The runner is authoritative (D34): every
//! start replaces the server's copy.

use std::collections::BTreeMap;

use metor_ci_types::runner::well_known;
use serde_json::{Value, json};

/// Runner metadata as a map of top-level keys.
pub(crate) type Metadata = BTreeMap<String, Value>;

/// The well-known keys (`os`, `arch`, `core_count`, `memory`) plus `hostname`, `runner_version`
/// and `executor`.
pub(crate) fn detect(executor_kind: &str) -> Metadata {
    let mut m = Metadata::new();
    m.insert(well_known::OS.into(), json!(std::env::consts::OS));
    m.insert(well_known::ARCH.into(), json!(std::env::consts::ARCH));
    if let Ok(n) = std::thread::available_parallelism() {
        m.insert(well_known::CORE_COUNT.into(), json!(n.get()));
    }
    if let Some(bytes) = memory_bytes() {
        m.insert(well_known::MEMORY.into(), json!(bytes));
    }
    m.insert(
        "hostname".into(),
        json!(gethostname::gethostname().to_string_lossy()),
    );
    m.insert("runner_version".into(), json!(env!("CARGO_PKG_VERSION")));
    m.insert("executor".into(), json!(executor_kind));
    m
}

/// Merges `layers` per top-level key, later layers winning (no deep merge, so a `tags` override
/// replaces the list), then drops the `omit` keys.
pub(crate) fn merge<'a>(
    layers: impl IntoIterator<Item = &'a Metadata>,
    omit: &[String],
) -> Metadata {
    let mut m: Metadata = layers.into_iter().flat_map(|l| l.clone()).collect();
    for k in omit {
        m.remove(k);
    }
    m
}

#[cfg(target_os = "linux")]
fn memory_bytes() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    kib.checked_mul(1024)
}

#[cfg(target_os = "macos")]
fn memory_bytes() -> Option<u64> {
    let out = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()?;
    String::from_utf8(out.stdout).ok()?.trim().parse().ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn memory_bytes() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_populates_well_known_fields() {
        let m = detect("local");
        for k in [
            "os",
            "arch",
            "core_count",
            "memory",
            "hostname",
            "runner_version",
            "executor",
        ] {
            assert!(m.contains_key(k), "{k} missing: {m:?}");
        }
        assert_eq!(m["executor"], "local");
        assert!(m["memory"].as_u64().unwrap() > 1 << 20);
        assert!(m["core_count"].as_u64().unwrap() >= 1);
    }

    #[test]
    fn config_overrides_detected_per_key() {
        let common = Metadata::from([("tags".into(), json!(["a"])), ("os".into(), json!("linux"))]);
        let exec = Metadata::from([("os".into(), json!("vm"))]);
        let cfg = Metadata::from([("tags".into(), json!(["gpu"]))]);
        let m = merge([&common, &exec, &cfg], &[]);
        assert_eq!(m["tags"], json!(["gpu"]));
        assert_eq!(m["os"], "vm");
    }

    #[test]
    fn metadata_omit_removes_key() {
        let m = merge(
            [&detect("local"), &Metadata::new(), &Metadata::new()],
            &["hostname".into()],
        );
        assert!(!m.contains_key("hostname"));
        assert!(m.contains_key("os"));
    }
}
