//! Server-side derivations: readiness, skip cascade, job results.

/// How a finished (or unfinished) dependency affects its dependents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepOutcome {
    /// Succeeded, or failed with `allow_failure`.
    Satisfied,
    /// Failed, cancelled or skipped.
    Poisoned,
    /// Not finished yet.
    Waiting,
}
