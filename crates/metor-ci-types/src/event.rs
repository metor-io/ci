//! Change events, as stored in the `events` table and delivered to watchers (D4).

use serde::{Deserialize, Serialize};

use crate::object::{Object, Spec};

/// One change to one object. `seq` equals the object's new `version`, because both come from the
/// same Postgres sequence.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case", bound = "")]
pub enum Event<T: Spec> {
    Create { seq: i64, object: Object<T> },
    Update { seq: i64, object: Object<T> },
    Delete { seq: i64, id: T::Id },
}

impl<T: Spec> Event<T> {
    pub fn seq(&self) -> i64 {
        match self {
            Self::Create { seq, .. } | Self::Update { seq, .. } | Self::Delete { seq, .. } => *seq,
        }
    }

    pub fn id(&self) -> T::Id {
        match self {
            Self::Create { object, .. } | Self::Update { object, .. } => object.id,
            Self::Delete { id, .. } => *id,
        }
    }

    /// The object after the change; `None` for a delete.
    pub fn object(&self) -> Option<&Object<T>> {
        match self {
            Self::Create { object, .. } | Self::Update { object, .. } => Some(object),
            Self::Delete { .. } => None,
        }
    }
}
