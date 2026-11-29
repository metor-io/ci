//! The `object_type` Postgres enum.

use metor_ci_types::ObjectType;
use sea_orm::entity::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
#[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "object_type")]
pub enum DbObjectType {
    #[sea_orm(string_value = "job")]
    Job,
    #[sea_orm(string_value = "runner")]
    Runner,
    #[sea_orm(string_value = "webhook")]
    Webhook,
    #[sea_orm(string_value = "queue")]
    Queue,
    #[sea_orm(string_value = "identity_provider")]
    IdentityProvider,
    #[sea_orm(string_value = "role_binding")]
    RoleBinding,
    #[sea_orm(string_value = "job_spec")]
    JobSpec,
}

impl From<ObjectType> for DbObjectType {
    fn from(t: ObjectType) -> Self {
        match t {
            ObjectType::Job => Self::Job,
            ObjectType::Runner => Self::Runner,
            ObjectType::Webhook => Self::Webhook,
            ObjectType::Queue => Self::Queue,
            ObjectType::IdentityProvider => Self::IdentityProvider,
            ObjectType::RoleBinding => Self::RoleBinding,
            ObjectType::JobSpec => Self::JobSpec,
        }
    }
}

impl From<DbObjectType> for ObjectType {
    fn from(t: DbObjectType) -> Self {
        match t {
            DbObjectType::Job => Self::Job,
            DbObjectType::Runner => Self::Runner,
            DbObjectType::Webhook => Self::Webhook,
            DbObjectType::Queue => Self::Queue,
            DbObjectType::IdentityProvider => Self::IdentityProvider,
            DbObjectType::RoleBinding => Self::RoleBinding,
            DbObjectType::JobSpec => Self::JobSpec,
        }
    }
}
