//! Conversions between Postgres rows and the typed objects and events of `metor-ci-types`.

use chrono::{DateTime, Utc};
use metor_ci_types::codes::Code;
use metor_ci_types::{Event, Object, ObjectType, Spec, coded_diagnostic};
use serde_json::{Value, json};

/// A row from the `objects` table.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ObjectRow {
    pub id: i64,
    #[sqlx(rename = "type")]
    pub ty: String,
    pub name: String,
    /// The project of a job, spec, webhook or queue (D159); `None` for every other type.
    pub project_id: Option<i64>,
    pub version: i64,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A row from the `events` table.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct EventRow {
    pub seq: i64,
    pub object_type: String,
    pub object_id: i64,
    pub op: String,
    pub payload: Option<Value>,
    pub prev_state: Option<Value>,
    pub created_at: DateTime<Utc>,
}

impl EventRow {
    /// Parses `object_type` into an [`ObjectType`].
    pub fn parsed_type(&self) -> Result<ObjectType, ConvertError> {
        parse_object_type(&self.object_type)
    }
}

/// A row that cannot be read as the requested type.
#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    #[error("expected {expected:?}, row is {actual:?}")]
    WrongType {
        expected: ObjectType,
        actual: ObjectType,
    },
    #[error("unknown object type {0:?}")]
    UnknownType(String),
    #[error(transparent)]
    Payload(#[from] serde_json::Error),
    #[error("bad event op {0}")]
    BadOp(String),
}

coded_diagnostic!(ConvertError, |e| match e {
    ConvertError::WrongType { .. } | ConvertError::UnknownType(_) => Code::DbWrongObjectType,
    ConvertError::Payload(_) => Code::DbCorruptPayload,
    ConvertError::BadOp(_) => Code::DbBadEventOp,
});

/// Parses the wire/database representation of `object_type`.
pub fn parse_object_type(s: &str) -> Result<ObjectType, ConvertError> {
    match s {
        "job" => Ok(ObjectType::Job),
        "runner" => Ok(ObjectType::Runner),
        "webhook" => Ok(ObjectType::Webhook),
        "queue" => Ok(ObjectType::Queue),
        "identity_provider" => Ok(ObjectType::IdentityProvider),
        "role_binding" => Ok(ObjectType::RoleBinding),
        "job_spec" => Ok(ObjectType::JobSpec),
        "project" => Ok(ObjectType::Project),
        "artifact" => Ok(ObjectType::Artifact),
        other => Err(ConvertError::UnknownType(other.to_owned())),
    }
}

fn check_type<T: Spec>(actual: &str) -> Result<(), ConvertError> {
    let actual = parse_object_type(actual)?;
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
impl<T: Spec> TryFrom<ObjectRow> for Object<T> {
    type Error = ConvertError;

    fn try_from(m: ObjectRow) -> Result<Self, ConvertError> {
        check_type::<T>(&m.ty)?;
        Ok(Object {
            id: m.id.into(),
            name: m.name,
            project: m.project_id.map(Into::into),
            version: m.version,
            created_at: m.created_at,
            updated_at: m.updated_at,
            derived: Default::default(),
            spec: serde_json::from_value(m.payload)?,
        })
    }
}

impl<T: Spec> TryFrom<EventRow> for Event<T> {
    type Error = ConvertError;

    fn try_from(r: EventRow) -> Result<Self, ConvertError> {
        check_type::<T>(&r.object_type)?;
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

/// Builds `events.payload` for a row: the object envelope plus spec, without `derived`.
pub fn event_payload(row: &ObjectRow) -> Value {
    let mut m = match &row.payload {
        Value::Object(m) => m.clone(),
        _ => serde_json::Map::new(),
    };
    m.insert("id".into(), row.id.into());
    m.insert("name".into(), row.name.clone().into());
    if let Some(p) = row.project_id {
        m.insert("project".into(), p.into());
    }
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

/// Builds `events.prev_state`: `{"state": <old JobState>}` for jobs, `{}` otherwise.
pub fn prev_state_of<T: Spec>(old: &T) -> Result<Value, ConvertError> {
    Ok(match T::TYPE {
        ObjectType::Job => {
            let mut v = serde_json::to_value(old)?;
            json!({ "state": v.get_mut("state").map(Value::take).unwrap_or(Value::Null) })
        }
        _ => json!({}),
    })
}
