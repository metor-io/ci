use metor_ci_types::codes::Code;
use metor_ci_types::{Event, Object, ObjectType, Spec, coded_diagnostic};
use serde_json::{Value, json};

use super::entities::{events, objects};

#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    #[error("expected {expected:?}, row is {actual:?}")]
    WrongType {
        expected: ObjectType,
        actual: ObjectType,
    },
    #[error(transparent)]
    Payload(#[from] serde_json::Error),
    #[error("bad event op {0}")]
    BadOp(String),
}

coded_diagnostic!(ConvertError, |e| match e {
    ConvertError::WrongType { .. } => Code::DbWrongObjectType,
    ConvertError::Payload(_) => Code::DbCorruptPayload,
    ConvertError::BadOp(_) => Code::DbBadEventOp,
});

fn check_type<T: Spec>(actual: ObjectType) -> Result<(), ConvertError> {
    if actual == T::TYPE {
        Ok(())
    } else {
        Err(ConvertError::WrongType {
            expected: T::TYPE,
            actual,
        })
    }
}

/// `derived` is left at its default; the caller runs `with_derived`.
pub fn to_object<T: Spec>(m: objects::Model) -> Result<Object<T>, ConvertError> {
    check_type::<T>(m.r#type.into())?;
    Ok(Object {
        id: m.id.into(),
        name: m.name,
        version: m.version,
        created_at: m.created_at,
        updated_at: m.updated_at,
        derived: Default::default(),
        spec: serde_json::from_value(m.payload)?,
    })
}

pub fn spec_to_payload<T: Spec>(spec: &T) -> Result<Value, ConvertError> {
    Ok(serde_json::to_value(spec)?)
}

/// The object as stored in `events.payload`: without the `derived` key.
pub fn object_to_event_payload<T: Spec>(o: &Object<T>) -> Result<Value, ConvertError> {
    let mut v = serde_json::to_value(o)?;
    if let Value::Object(m) = &mut v {
        m.remove("derived");
    }
    Ok(v)
}

/// `events.prev_state` (D26): `{"state": <old JobState>}` for jobs, `{}` otherwise.
pub fn prev_state_of<T: Spec>(old: &T) -> Result<Value, ConvertError> {
    Ok(match T::TYPE {
        ObjectType::Job => {
            let mut v = serde_json::to_value(old)?;
            json!({ "state": v.get_mut("state").map(Value::take).unwrap_or(Value::Null) })
        }
        _ => json!({}),
    })
}

pub fn event_from_row<T: Spec>(r: events::Model) -> Result<Event<T>, ConvertError> {
    check_type::<T>(r.object_type.into())?;
    let seq = r.seq;
    let object = |p: Option<Value>| serde_json::from_value(p.unwrap_or(Value::Null));
    Ok(match r.op.as_str() {
        "create" => Event::Create {
            seq,
            object: object(r.payload)?,
        },
        "update" => Event::Update {
            seq,
            object: object(r.payload)?,
        },
        "delete" => Event::Delete {
            seq,
            id: r.object_id.into(),
        },
        _ => return Err(ConvertError::BadOp(r.op)),
    })
}
