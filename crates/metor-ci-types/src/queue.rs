//! The queue object: a FIFO of job specs that admits a bounded number of jobs at a time (D83).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::api::CreateJob;
use crate::ids::{JobId, QueueEntryId, QueueId};
use crate::object::{DeriveCtx, ObjectType, Spec};
use crate::principal::Principal;
use crate::trigger::Trigger;

/// The default and smallest `concurrency`.
pub const DEFAULT_CONCURRENCY: u32 = 1;
/// The largest `concurrency`.
pub const MAX_CONCURRENCY: u32 = 1024;

/// Jobs that share a resource, such as a hardware bench.
///
/// Waiting jobs are not objects: they are [`QueueEntry`]s holding the spec. The server creates
/// the job when it pops the entry into a free slot (D83, D89).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Queue {
    /// How many popped jobs may be active at once.
    #[serde(default = "default_concurrency")]
    pub concurrency: u32,
    /// While true nothing is popped. Active jobs finish and enqueues are still accepted.
    #[serde(default)]
    pub paused: bool,
    /// Waiting jobs, in pop order. Users may remove entries and admins may also reorder them
    /// (D86).
    #[serde(default)]
    pub entries: Vec<QueueEntry>,
    /// Non-terminal jobs holding a slot. Server-owned.
    #[serde(default)]
    pub active: Vec<JobId>,
}

/// A job waiting in a queue.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct QueueEntry {
    pub id: QueueEntryId,
    /// The create request, validated at enqueue. Its `queue` names this queue by id.
    pub job: CreateJob,
    /// Carried to the job when it is popped.
    #[serde(default)]
    pub trigger: Option<Trigger>,
    /// Who enqueued it; carried to the job when it is popped (D110).
    #[serde(default)]
    pub created_by: Option<Principal>,
    /// The spec run it belongs to; carried to the job when it is popped (D136).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_run: Option<crate::spec::SpecRunRef>,
    /// Server-stamped (D28).
    #[serde(default)]
    pub enqueued_at: DateTime<Utc>,
}

fn default_concurrency() -> u32 {
    DEFAULT_CONCURRENCY
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            concurrency: DEFAULT_CONCURRENCY,
            paused: false,
            entries: Vec::new(),
            active: Vec::new(),
        }
    }
}

impl Queue {
    /// How many entries may be popped now: none while paused, otherwise as many as there are
    /// entries and free slots.
    pub fn pops_available(&self) -> usize {
        if self.paused {
            return 0;
        }
        let free = (self.concurrency as usize).saturating_sub(self.active.len());
        free.min(self.entries.len())
    }

    /// A job created now would take a slot directly: nothing is waiting, the queue isn't paused
    /// and a slot is free. Otherwise it enqueues, so jobs never overtake waiting entries.
    pub fn admits_directly(&self) -> bool {
        !self.paused && self.entries.is_empty() && self.active.len() < self.concurrency as usize
    }

    /// No entries and no active jobs, so the queue may be deleted (D90).
    pub fn is_idle(&self) -> bool {
        self.entries.is_empty() && self.active.is_empty()
    }

    /// The 1-based position of an entry, if it is still waiting.
    pub fn position(&self, entry: QueueEntryId) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.id == entry)
            .map(|i| i + 1)
    }
}

impl Spec for Queue {
    const TYPE: ObjectType = ObjectType::Queue;
    type Id = QueueId;
    type Derived = QueueDerived;

    fn derive(&self, _ctx: &DeriveCtx) -> QueueDerived {
        QueueDerived {
            waiting: self.entries.len() as u32,
        }
    }
}

/// Server-computed queue fields (D36).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct QueueDerived {
    /// The number of entries, so lists can show it without the entries themselves.
    pub waiting: u32,
}
