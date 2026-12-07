//! Root, session and ID token key files.
//!
//! `root.key` / `session.key` are PKCS#8 PEM private keys (mode 0600) and `root.pub` /
//! `session.pub` are SPKI PEM public keys. The loaders also accept hex: biscuit's prefixed form
//! (`ed25519-private/<hex>`, `ed25519/<hex>`) or bare Ed25519 hex, which [`load_private_key`]
//! reads as a private key and [`load_public_key`] as a public one. A fresh key pair is created
//! with [`KeyPair::new`].

use std::fmt::Display;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use biscuit_auth::{Algorithm, KeyPair, PrivateKey, PublicKey};

use crate::AuthError;

/// Writes `dir/root.key` (mode 0600) and `dir/root.pub`, creating `dir` if needed, and returns
/// their paths.
///
/// Fails with `key_exists` if either file exists, unless `force` is `true`.
pub fn write_root(
    kp: &KeyPair,
    dir: impl AsRef<Path>,
    force: bool,
) -> Result<(PathBuf, PathBuf), AuthError> {
    write_pair(kp, dir.as_ref(), "root", force)
}

/// Writes the server's session key pair (`dir/session.key` and `dir/session.pub`), following the
/// same rules as [`write_root`].
pub fn write_session(
    kp: &KeyPair,
    dir: impl AsRef<Path>,
    force: bool,
) -> Result<(PathBuf, PathBuf), AuthError> {
    write_pair(kp, dir.as_ref(), "session", force)
}

/// Writes the server's ID token signing key to `dir/oidc.key` (mode 0600), creating `dir` if
/// needed, and returns its path. Relying parties get the public half from the JWKS, so there is
/// no `.pub` file. Fails with `key_exists` if the file exists, unless `force` is `true`.
pub fn write_oidc(
    key: &crate::OidcKey,
    dir: impl AsRef<Path>,
    force: bool,
) -> Result<PathBuf, AuthError> {
    let dir = dir.as_ref();
    let path = dir.join("oidc.key");
    if !force && path.exists() {
        return Err(AuthError::KeyExists(path));
    }
    fs::create_dir_all(dir).map_err(|e| key_err(dir, e))?;
    write_file(&path, key.to_pem()?.as_bytes(), true, force)?;
    Ok(path)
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
    let public_pem = kp.public().to_pem().map_err(|e| key_err(&pub_path, e))?;
    if !force && pub_path.exists() {
        return Err(AuthError::KeyExists(pub_path));
    }
    write_file(&key_path, private_pem.as_bytes(), true, force)?;
    if let Err(e) = write_file(&pub_path, public_pem.as_bytes(), false, force) {
        if !force {
            let _ = fs::remove_file(&key_path);
        }
        return Err(e);
    }
    Ok((key_path, pub_path))
}

fn write_file(path: &Path, data: &[u8], secret: bool, force: bool) -> Result<(), AuthError> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true);
    if force {
        opts.create(true).truncate(true);
    } else {
        opts.create_new(true);
    }
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = secret;
    let mut file = opts.open(path).map_err(|e| {
        if !force && e.kind() == std::io::ErrorKind::AlreadyExists {
            AuthError::KeyExists(path.to_path_buf())
        } else {
            key_err(path, e)
        }
    })?;
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| key_err(path, e))?;
    }
    file.write_all(data).map_err(|e| key_err(path, e))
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
pub fn load_private_key(path: impl AsRef<Path>) -> Result<PrivateKey, AuthError> {
    let path = path.as_ref();
    parse_private(&read(path)?).map_err(|e| key_err(path, e))
}

/// Loads a public key file (PEM or hex). A private key file is accepted too; its public key is
/// derived.
pub fn load_public_key(path: impl AsRef<Path>) -> Result<PublicKey, AuthError> {
    let path = path.as_ref();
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
