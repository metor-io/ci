//! Conversions between rows and the typed objects and events of `metor-ci-types`.

use metor_ci_types::codes::Code;
use metor_ci_types::{Event, Object, ObjectType, Spec, coded_diagnostic};
use serde_json::{Value, json};

use super::entities::{events, objects};

/// A row that cannot be read as the requested type.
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

/// `derived` is left at its default; the caller runs [`Object::with_derived`].
impl<T: Spec> TryFrom<objects::Model> for Object<T> {
    type Error = ConvertError;

    fn try_from(m: objects::Model) -> Result<Self, ConvertError> {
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
}

impl<T: Spec> TryFrom<events::Model> for Event<T> {
    type Error = ConvertError;

    fn try_from(r: events::Model) -> Result<Self, ConvertError> {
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
}

/// `events.payload` for a row: the object envelope plus spec, without `derived`.
pub fn event_payload(row: &objects::Model) -> Value {
    let mut m = match &row.payload {
        Value::Object(m) => m.clone(),
        _ => serde_json::Map::new(),
    };
    m.insert("id".into(), row.id.into());
    m.insert("name".into(), row.name.clone().into());
    m.insert("version".into(), row.version.into());
    m.insert(
        "created_at".into(),
        serde_json::to_value(row.created_at).unwrap_or(Value::Null),
    );
    m.insert(
        "updated_at".into(),
        serde_json::to_value(row.updated_at).unwrap_or(Value::Null),
    );
    Value::Object(m)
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
