//! Projects (plan 17 §1, D159, D161): CRUD, and the lookups that turn a project name in a path
//! into its id.

use metor_ci_types::api::{ApiError, CreateProject, Put, Ref};
use metor_ci_types::codes::Code;
use metor_ci_types::validate::{validate_addressable_name, validate_sub_template};
use metor_ci_types::{DEFAULT_PROJECT, Object, Project, ProjectId, ValidationError, Violation};
use serde_json::json;

use super::{insert_named, precondition};
use crate::db::{LockMode, ObjectQueries, Tx, sql};
use crate::error::{Result, ServerError};

/// Returns the project named `name`, if there is one.
pub fn find_named<'e, E: ObjectQueries<'e>>(
    db: E,
    name: &str,
) -> impl Future<Output = Result<Option<Object<Project>>>> + Send + use<'e, E> {
    db.find_ref(&Ref::<Project>::Name(name.to_owned()))
}

/// Returns the id of the `default` project, which the migration creates and nothing deletes.
pub fn default_id<'e, E: ObjectQueries<'e>>(
    db: E,
) -> impl Future<Output = Result<ProjectId>> + Send + use<'e, E> {
    let found = find_named(db, DEFAULT_PROJECT);
    async move {
        found
            .await?
            .map(|p| p.id)
            .ok_or_else(|| ServerError::api(Code::Internal, "the default project is missing"))
    }
}

fn check(name: &str, project: &Project) -> Result<()> {
    let mut v = Vec::new();
    v.extend(validate_addressable_name(name));
    if let Some(problem) = project.metadata.problem() {
        v.push(Violation::new("/metadata", Code::BadMetadata, problem));
    }
    if let Some(keys) = &project.id_token_sub {
        v.extend(validate_sub_template(keys));
    }
    ValidationError::check(v).map_err(Into::into)
}

/// `POST /projects`: 409 `already_exists` if the name is taken.
pub async fn create(tx: Tx, req: CreateProject) -> Result<Object<Project>> {
    let (name, project) = req.into_parts();
    check(&name, &project)?;
    insert_named(tx, None, "project", name, &project).await
}

/// `PUT /projects/{ref}`: the description and metadata may change; the name may not.
pub async fn update(mut tx: Tx, id: ProjectId, put: Put<Project>) -> Result<Object<Project>> {
    let expected = precondition(&put)?;
    let old = tx
        .lock::<Project>(id, LockMode::NoKeyUpdate, Some(expected))
        .await?;
    if put.name.as_ref().is_some_and(|n| *n != old.name) {
        let v = Violation::new("/name", Code::ImmutableField, "projects can't be renamed");
        return Err(ValidationError::from(v).into());
    }
    check(&old.name, &put.spec)?;
    if put.spec == old.spec {
        return Ok(old);
    }
    let new = tx.update(&old, old.name.clone(), &put.spec).await?;
    tx.commit().await?;
    Ok(new)
}

/// `DELETE /projects/{ref}`: only an empty project, and never `default`.
pub async fn delete(mut tx: Tx, id: ProjectId, expected: Option<i64>) -> Result<()> {
    let old = tx.lock::<Project>(id, LockMode::Update, expected).await?;
    if old.name == DEFAULT_PROJECT {
        return Err(ServerError::api(
            Code::DefaultProject,
            "the default project can't be deleted",
        ));
    }
    // Inserts into the project take a key-share lock on its row through the foreign key, so
    // nothing can be added between this check and the delete.
    let member: Option<i64> = sqlx::query_scalar(sql::PROJECT_MEMBER)
        .bind(id.0)
        .fetch_optional(tx.conn())
        .await?;
    if let Some(member) = member {
        return Err(ApiError::new(
            Code::ProjectNotEmpty,
            format!("project {} still holds objects", old.name),
        )
        .with_details(json!({ "example": member }))
        .into());
    }
    tx.delete(&old).await?;
    tx.commit().await
}
