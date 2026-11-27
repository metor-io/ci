//! The wasm entry point. `just web` builds this binary and runs wasm-bindgen on it.
//!
//! Natively there is nothing to run: the crate builds on the host only for its tests.

#![cfg_attr(target_family = "wasm", no_main)]

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    metor_ci_web::run();
}

#[cfg(not(target_family = "wasm"))]
fn main() {
    eprintln!("metor-ci-web runs in the browser; build it with `just web`");
}
