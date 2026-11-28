//! Read queries shared by every object type.

use std::future::Future;

use metor_ci_types::api::{Ref, Resource};
use metor_ci_types::{Object, Spec};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Value as DbValue};

use super::entities::{DbObjectType, objects};
use super::stmt;
use crate::error::{Result, ServerError};

/// Object reads on any connection: the pool, or a [`Tx`](super::tx::Tx)'s transaction, where
/// they see the transaction's own writes.
pub trait ObjectQueries: ConnectionTrait + Sync + Sized {
    /// The `T` with `id`, or `None` if there is none.
    fn find<T: Spec>(&self, id: T::Id) -> impl Future<Output = Result<Option<Object<T>>>> + Send {
        async move {
            let row = objects::Entity::find_by_id(id.into())
                .filter(objects::Column::Type.eq(DbObjectType::from(T::TYPE)))
                .one(self)
                .await?;
            Ok(row.map(Object::try_from).transpose()?)
        }
    }

    /// The `T` with `id`; 404 if there is none.
    fn get<T: Spec>(&self, id: T::Id) -> impl Future<Output = Result<Object<T>>> + Send {
        async move {
            self.find(id)
                .await?
                .ok_or_else(|| ServerError::not_found(format!("{} {id}", T::TYPE.as_str())))
        }
    }

    /// The `T` that `r` names, by id or by name (D19), or `None` if there is none.
    fn find_ref<T: Resource>(
        &self,
        r: &Ref<T>,
    ) -> impl Future<Output = Result<Option<Object<T>>>> + Send {
        async move {
            let name = match r {
                Ref::Id(id) => return self.find::<T>(*id).await,
                Ref::Name(n) => n.as_str(),
            };
            let row = objects::Entity::find()
                .filter(objects::Column::Type.eq(DbObjectType::from(T::TYPE)))
                .filter(objects::Column::Name.eq(name))
                .one(self)
                .await?;
            Ok(row.map(Object::try_from).transpose()?)
        }
    }

    /// The `T` that `r` names; 404 if there is none.
    fn get_ref<T: Resource>(&self, r: &Ref<T>) -> impl Future<Output = Result<Object<T>>> + Send {
        async move {
            self.find_ref(r)
                .await?
                .ok_or_else(|| ServerError::not_found(format!("{} {r}", T::TYPE.as_str())))
        }
    }

    /// Runs a query returning one `bigint` column.
    fn ids(
        &self,
        sql: &'static str,
        values: Vec<DbValue>,
    ) -> impl Future<Output = Result<Vec<i64>>> + Send {
        async move {
            let rows = self.query_all_raw(stmt(sql, values)).await?;
            rows.iter()
                .map(|r| r.try_get_by_index::<i64>(0).map_err(Into::into))
                .collect()
        }
    }
}

impl<C: ConnectionTrait + Sync> ObjectQueries for C {}
