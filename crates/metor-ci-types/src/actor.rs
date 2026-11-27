use crate::ids::{JobId, RunnerId};

/// Who is making a change, resolved by the server from the caller's biscuit (D30/D31).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actor {
    Admin,
    User,
    Runner(RunnerId),
    /// A job-scoped (attenuated runner) token; never also treated as a `Runner`.
    Job(JobId),
    /// The server itself (derivations, reaper).
    Server,
}

/// Who is registering a runner: the runner has no id yet (D34).
#[derive(Clone, Copy, Debug)]
pub enum RunnerCreator<'a> {
    Admin,
    Runner { bound_name: &'a str },
}
