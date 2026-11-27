//! Shared domain types and pure logic for metor-ci. Wasm-safe: no I/O, no clock, no async.
#![forbid(unsafe_code)]

#[doc(hidden)]
pub use miette as __miette;

pub mod codes;

pub use codes::{Code, Coded};
