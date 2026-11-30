//! Who is making a change. The server resolves this from the caller's token.

use crate::ids::{JobId, RunnerId, WebhookId};

/// The principal behind a write, as the validators see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actor {
    Admin,
    User,
    /// A registered runner acting as itself.
    Runner(RunnerId),
    /// A job-scoped token: a runner token attenuated to one job. Never also treated as the
    /// runner, so it can't claim or advance jobs.
    Job(JobId),
    /// A webhook delivery creating its job: root jobs only, otherwise like a user.
    Webhook(WebhookId),
    /// The server's own side effects: derivations, the reaper.
    Server,
}

/// Who is registering a runner. The runner has no id yet, so [`Actor`] can't name it.
#[derive(Clone, Copy, Debug)]
pub enum RunnerCreator<'a> {
    Admin,
    /// A runner token, which may only register the name it was minted for.
    Runner {
        bound_name: &'a str,
    },
}
