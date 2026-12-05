//! Plan 21: contexts, migration from the old settings, and trust on first use, through the real
//! binary with a temporary home.

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use assert_cmd::cargo::cargo_bin;
use metor_ci_client::tls;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use serde_json::Value;
use tempfile::TempDir;

struct Out(Output);

impl Out {
    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.0.stdout).into_owned()
    }
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.0.stderr).into_owned()
    }
    #[track_caller]
    fn ok(&self) -> String {
        assert!(self.0.status.success(), "stderr: {}", self.stderr());
        self.stdout()
    }
    #[track_caller]
    fn json(&self) -> Value {
        serde_json::from_str(&self.ok()).unwrap()
    }
    #[track_caller]
    fn fails(&self, code: i32, mci: &str) {
        assert_eq!(
            self.0.status.code(),
            Some(code),
            "stdout: {} stderr: {}",
            self.stdout(),
            self.stderr()
        );
        assert!(self.stderr().contains(mci), "stderr: {}", self.stderr());
    }
}

/// Runs the binary with `home` as its config and state directories, no terminal and none of
/// the environment a task would set.
fn run(home: &Path, args: &[&str]) -> Out {
    let out = Command::new(cargo_bin!("metor-ci"))
        .args(args)
        .env("XDG_CONFIG_HOME", home)
        .env("XDG_STATE_HOME", home)
        .env("NO_COLOR", "1")
        .env("RUST_LOG", "off")
        .env_remove("METOR_CI_API_URL")
        .env_remove("METOR_CI_TOKEN")
        .env_remove("METOR_CI_CONFIG")
        .env_remove("METOR_CI_CONTEXT")
        .env_remove("METOR_CI_CA_CERT")
        .env_remove("METOR_CI_PROJECT")
        .env_remove("METOR_CI_OUTPUT")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Out(out)
}

/// An admin token minted under `home`.
fn mint(home: &Path) -> String {
    run(home, &["auth", "keygen"]).ok();
    run(home, &["auth", "mint", "--role", "admin"])
        .ok()
        .trim()
        .to_owned()
}

#[test]
fn old_settings_migrate_and_contexts_switch() {
    let home = TempDir::new().unwrap();
    let dir = home.path().join("metor-ci");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.toml"),
        "# mine\n[cli]\napi_url = \"http://old:1\"\nproject = \"web\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("session.token"), "session-token-abc\n").unwrap();

    // The first run moves the old keys and the session token into `default` (D198).
    let out = run(home.path(), &["config", "show"]);
    let show = out.ok();
    assert!(
        out.stderr().contains("context `default`"),
        "{}",
        out.stderr()
    );
    for line in [
        "context\tdefault\tconfig file",
        "api_url\thttp://old:1/\tcontext",
        "token\t…en-abc\tcontext",
        "project\tweb\tcontext",
        "ca\tsystem\tcontext",
    ] {
        assert!(show.contains(line), "{line:?} in {show}");
    }
    assert!(!dir.join("session.token").exists());
    let text = std::fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(text.contains("# mine"), "{text}");
    let cli = &text[text.find("[cli]").unwrap()..text.find("[cli.contexts.default]").unwrap()];
    assert!(
        !cli.contains("api_url") && !cli.contains("project"),
        "{text}"
    );

    // An unknown context, and a context with another server's URL, fail when used.
    run(home.path(), &["--context", "nope", "config", "show"]).fails(2, "MCI-5206");
    run(
        home.path(),
        &[
            "--context",
            "default",
            "--api-url",
            "http://other:2",
            "config",
            "show",
        ],
    )
    .fails(2, "MCI-5207");
    // A URL alone picks the context for it.
    let show = run(
        home.path(),
        &["--api-url", "http://old:1", "config", "show"],
    )
    .ok();
    assert!(show.contains("token\t…en-abc\tcontext"), "{show}");

    // save-token for another server adds a context named after it and makes it current.
    let token = mint(home.path());
    run(
        home.path(),
        &["auth", "save-token", &token, "--api-url", "http://second:3"],
    )
    .ok();
    let list = run(home.path(), &["-o", "json", "context", "list"]).json();
    let names: Vec<(&str, bool)> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["name"].as_str().unwrap(), c["current"].as_bool().unwrap()))
        .collect();
    assert_eq!(names, [("default", false), ("second:3", true)]);
    assert_eq!(list[1]["token"], "admin token");

    run(home.path(), &["context", "use", "default"]).ok();
    let shown = run(home.path(), &["-o", "json", "context", "show"]).json();
    assert_eq!(shown["name"], "default");
    assert_eq!(shown["project"], "web");
    run(home.path(), &["context", "use", "nope"]).fails(2, "MCI-5206");
    run(home.path(), &["context", "remove", "second:3"]).ok();
    let list = run(home.path(), &["-o", "json", "context", "list"]).json();
    assert_eq!(list.as_array().unwrap().len(), 1);
}

/// A CA and a `localhost` certificate it signed.
struct Pki {
    ca: CertificateDer<'static>,
    config: Arc<rustls::ServerConfig>,
}

fn pki() -> Pki {
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.distinguished_name
        .push(DnType::CommonName, "metor-ci test CA");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf.distinguished_name
        .push(DnType::CommonName, "localhost");
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    let key = KeyPair::generate().unwrap();
    let leaf = leaf.signed_by(&key, &ca).unwrap();
    let ca = ca.as_ref().der().clone();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone(), ca.clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    Pki {
        ca,
        config: Arc::new(config),
    }
}

/// Accepts TLS handshakes on a local port and nothing more. Returns its URL.
async fn tls_listener(config: Arc<rustls::ServerConfig>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = tokio_rustls::TlsAcceptor::from(config);
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let _ = acceptor.accept(tcp).await;
            });
        }
    });
    format!("https://localhost:{port}")
}

#[tokio::test]
async fn save_token_trusts_a_private_ca_on_first_use() {
    let pki = pki();
    let url = tls_listener(pki.config.clone()).await;
    let fingerprint = tls::fingerprint(&pki.ca);
    let home = TempDir::new().unwrap();
    let home = home.path().to_owned();
    tokio::task::spawn_blocking(move || {
        let token = mint(&home);
        let save = |extra: &[&str]| {
            let mut args = vec!["auth", "save-token", &token, "--api-url", &url];
            args.extend_from_slice(extra);
            run(&home, &args)
        };
        // Without a terminal, an untrusted CA fails and names the fingerprint to pass.
        let out = save(&[]);
        out.fails(5, "MCI-5111");
        assert!(out.stderr().contains(&fingerprint), "{}", out.stderr());
        assert!(
            out.stderr().contains("metor-ci test CA"),
            "{}",
            out.stderr()
        );
        save(&["--trust-ca", "sha256:00"]).fails(5, "MCI-5111");

        // The right fingerprint trusts it into the context (D200).
        save(&["--trust-ca", &fingerprint]).ok();
        let shown = run(&home, &["-o", "json", "context", "show"]).json();
        assert_eq!(shown["ca"], fingerprint.as_str());
        let show = run(&home, &["config", "show"]).ok();
        assert!(
            show.contains(&format!("ca\t{fingerprint}\tcontext")),
            "{show}"
        );
        // Saving again needs no trust: the context's CA verifies the server.
        save(&[]).ok();
    })
    .await
    .unwrap();
}
