//! Picks the GUI bundle that the `web` feature embeds: `$METOR_CI_WEB_DIST`, else the
//! workspace's `dist/`. Without either, an empty bundle is embedded and the server shows its
//! "GUI not built" page.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=METOR_CI_WEB_DIST");
    if std::env::var_os("CARGO_FEATURE_WEB").is_none() {
        return;
    }
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let dist = std::env::var_os("METOR_CI_WEB_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("../../dist"));
    println!("cargo:rerun-if-changed={}", dist.display());
    let dist = if dist.is_dir() {
        dist
    } else {
        println!(
            "cargo:warning=no GUI bundle at {}; run `just web` first. Embedding an empty one.",
            dist.display()
        );
        let empty = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("empty-dist");
        std::fs::create_dir_all(&empty).unwrap();
        empty
    };
    let dist = dist.canonicalize().unwrap();
    println!("cargo:rustc-env=METOR_CI_WEB_DIST={}", dist.display());
}
