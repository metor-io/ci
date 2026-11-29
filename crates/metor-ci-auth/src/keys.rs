//! Root key files.
//!
//! `root.key` is a PKCS#8 PEM private key (mode 0600) and `root.pub` an SPKI PEM public key. The
//! loaders also accept hex: biscuit's prefixed form (`ed25519-private/<hex>`, `ed25519/<hex>`) or
//! bare Ed25519 hex, which [`load_private_key`] reads as a private key and [`load_public_key`] as
//! a public one. A fresh root key is [`KeyPair::new`].

use std::fmt::Display;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use biscuit_auth::{Algorithm, KeyPair, PrivateKey, PublicKey};

use crate::AuthError;

/// Writes `dir/root.key` (mode 0600) and `dir/root.pub`, creating `dir` if needed, and returns
/// their paths. Fails with `key_exists` if either file exists, unless `force`.
pub fn write_root(kp: &KeyPair, dir: &Path, force: bool) -> Result<(PathBuf, PathBuf), AuthError> {
    write_pair(kp, dir, "root", force)
}

/// Writes the server's session key pair, `dir/session.key` and `dir/session.pub`, like
/// [`write_root`] (D104).
pub fn write_session(
    kp: &KeyPair,
    dir: &Path,
    force: bool,
) -> Result<(PathBuf, PathBuf), AuthError> {
    write_pair(kp, dir, "session", force)
}

fn write_pair(
    kp: &KeyPair,
    dir: &Path,
    stem: &str,
    force: bool,
) -> Result<(PathBuf, PathBuf), AuthError> {
    let (key_path, pub_path) = (
        dir.join(format!("{stem}.key")),
        dir.join(format!("{stem}.pub")),
    );
    if !force && let Some(p) = [&key_path, &pub_path].into_iter().find(|p| p.exists()) {
        return Err(AuthError::KeyExists(p.clone()));
    }
    fs::create_dir_all(dir).map_err(|e| key_err(dir, e))?;
    let private_pem = kp.to_private_key_pem().map_err(|e| key_err(&key_path, e))?;
    write_file(&key_path, private_pem.as_bytes(), true).map_err(|e| key_err(&key_path, e))?;
    let public_pem = kp.public().to_pem().map_err(|e| key_err(&pub_path, e))?;
    write_file(&pub_path, public_pem.as_bytes(), false).map_err(|e| key_err(&pub_path, e))?;
    Ok((key_path, pub_path))
}

fn write_file(path: &Path, data: &[u8], secret: bool) -> std::io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(0o600);
        // `mode` applies only on creation; tighten a pre-existing file before writing to it.
        if path.exists() {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    let _ = secret;
    opts.open(path)?.write_all(data)
}

fn key_err(path: &Path, e: impl Display) -> AuthError {
    AuthError::KeyFileInvalid {
        path: path.to_path_buf(),
        reason: e.to_string(),
    }
}

fn read(path: &Path) -> Result<String, AuthError> {
    fs::read_to_string(path)
        .map(|s| s.trim().to_owned())
        .map_err(|e| key_err(path, e))
}

fn parse_private(s: &str) -> Result<PrivateKey, biscuit_auth::error::Format> {
    if s.starts_with("-----BEGIN") {
        PrivateKey::from_pem(s)
    } else if s.contains('/') {
        s.parse()
    } else {
        PrivateKey::from_bytes_hex(s, Algorithm::Ed25519)
    }
}

/// Loads a private key file (PEM or hex).
pub fn load_private_key(path: &Path) -> Result<PrivateKey, AuthError> {
    parse_private(&read(path)?).map_err(|e| key_err(path, e))
}

/// Loads a public key file (PEM or hex). A private key file is accepted too; its public key is
/// derived.
pub fn load_public_key(path: &Path) -> Result<PublicKey, AuthError> {
    let s = read(path)?;
    let res = if s.contains("PRIVATE KEY") || s.contains("-private/") {
        parse_private(&s).map(|k| k.public())
    } else if s.starts_with("-----BEGIN") {
        PublicKey::from_pem(&s)
    } else if s.contains('/') {
        s.parse()
    } else {
        PublicKey::from_bytes_hex(&s, Algorithm::Ed25519)
    };
    res.map_err(|e| key_err(path, e))
}
