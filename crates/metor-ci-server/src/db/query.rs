//! Read queries shared by every object type.

use std::future::Future;

use metor_ci_types::api::{Ref, Resource};
use metor_ci_types::{Object, ProjectId, Spec};
use sqlx::PgExecutor;

use super::convert::ObjectRow;
use super::sql;
use crate::error::{Result, ServerError};

/// Object reads on any Postgres executor: `&PgPool` or a [`Tx`](super::tx::Tx)'s connection,
/// where reads see the transaction's own writes.
pub trait ObjectQueries<'e>: PgExecutor<'e> + Sized {
    /// Returns the `T` with `id`, or `None` if it does not exist.
    fn find<T: Spec>(self, id: T::Id) -> impl Future<Output = Result<Option<Object<T>>>> + Send {
        async move {
            let row = sqlx::query_as::<_, ObjectRow>(sql::FIND_OBJECT_BY_ID)
                .bind(id.into())
                .bind(T::TYPE.as_str())
                .fetch_optional(self)
                .await?;
            Ok(row.map(Object::try_from).transpose()?)
        }
    }

    /// Returns the `T` with `id`, or 404 if it does not exist.
    fn get<T: Spec>(self, id: T::Id) -> impl Future<Output = Result<Object<T>>> + Send {
        async move {
            self.find(id)
                .await?
                .ok_or_else(|| ServerError::not_found(format!("{} {id}", T::TYPE.as_str())))
        }
    }

    /// Returns the `T` that `r` names (by id or by name), or `None` if it does not exist. For
    /// types outside projects; [`find_ref_in`](Self::find_ref_in) takes the project.
    fn find_ref<T: Resource>(
        self,
        r: &Ref<T>,
    ) -> impl Future<Output = Result<Option<Object<T>>>> + Send + use<'e, Self, T> {
        self.find_ref_in(None, r)
    }

    /// Returns the `T` that `r` names in `project` (D160): a name is looked up there, and an id
    /// must belong to it. With `None`, a name is looked up outside projects and any id is found.
    fn find_ref_in<T: Resource>(
        self,
        project: Option<ProjectId>,
        r: &Ref<T>,
    ) -> impl Future<Output = Result<Option<Object<T>>>> + Send + use<'e, Self, T> {
        let r = r.clone();
        async move {
            let name = match r {
                Ref::Id(id) => {
                    let found = self.find::<T>(id).await?;
                    return Ok(found.filter(|o| project.is_none() || o.project == project));
                }
                Ref::Name(n) => n,
            };
            let row = sqlx::query_as::<_, ObjectRow>(sql::FIND_OBJECT_BY_NAME)
                .bind(T::TYPE.as_str())
                .bind(name)
                .bind(project.map(|p| p.0))
                .fetch_optional(self)
                .await?;
            Ok(row.map(Object::try_from).transpose()?)
        }
    }

    /// Returns the `T` that `r` names, or 404 if it does not exist.
    fn get_ref<T: Resource>(
        self,
        r: &Ref<T>,
    ) -> impl Future<Output = Result<Object<T>>> + Send + use<'e, Self, T> {
        self.get_ref_in(None, r)
    }

    /// Returns the `T` that `r` names in `project`, or 404 if it does not exist there.
    fn get_ref_in<T: Resource>(
        self,
        project: Option<ProjectId>,
        r: &Ref<T>,
    ) -> impl Future<Output = Result<Object<T>>> + Send + use<'e, Self, T> {
        let label = format!("{} {r}", T::TYPE.as_str());
        let fut = self.find_ref_in(project, r);
        async move { fut.await?.ok_or_else(|| ServerError::not_found(label)) }
    }
}

impl<'e, E: PgExecutor<'e>> ObjectQueries<'e> for E {}
