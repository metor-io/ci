//! The "schema module" (DESIGN.md): each object type's operations, with their side effects, built
//! on the generic [`Tx`] writes and [`ObjectQueries`] reads.
//!
//! [`Tx`]: crate::db::Tx
//! [`ObjectQueries`]: crate::db::ObjectQueries

pub mod children;
pub mod deps;
pub mod family;
pub mod identity;
pub mod job;
pub mod list;
pub mod queue;
pub mod runner;
pub mod session;
pub mod signin;
pub mod spec;
pub mod webhook;
