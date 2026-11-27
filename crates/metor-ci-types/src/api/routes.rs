//! API paths, relative to [`PREFIX`].
//!
//! The constants and the `fn item<R>()`-style functions are route templates in axum 0.8 syntax
//! (`{id}`); the `*_path` functions build concrete paths for a client.

use super::resource::{Ref, Resource};
use crate::ids::{JobId, TaskKey};

pub const PREFIX: &str = "/api/v1";
pub const INFO: &str = "/info";
pub const LOGS: &str = "/jobs/{id}/tasks/{key}/logs";
pub const LOGS_WATCH: &str = "/jobs/{id}/tasks/{key}/logs/watch";

/// `/{collection}`: list and create.
pub fn collection<R: Resource>() -> String {
    format!("/{}", R::PATH)
}

/// `/{collection}/watch`: the collection WebSocket.
pub fn collection_watch<R: Resource>() -> String {
    format!("/{}/watch", R::PATH)
}

/// `/{collection}/{id}`: get, put and delete.
pub fn item<R: Resource>() -> String {
    format!("/{}/{{id}}", R::PATH)
}

/// `/{collection}/{id}/watch`: the single-object WebSocket.
pub fn item_watch<R: Resource>() -> String {
    format!("/{}/{{id}}/watch", R::PATH)
}

pub fn item_path<R: Resource>(r: &Ref<R>) -> String {
    format!("/{}/{r}", R::PATH)
}

pub fn item_watch_path<R: Resource>(r: &Ref<R>) -> String {
    format!("/{}/{r}/watch", R::PATH)
}

pub fn logs_path(job: JobId, key: &TaskKey) -> String {
    format!("/jobs/{job}/tasks/{key}/logs")
}

pub fn logs_watch_path(job: JobId, key: &TaskKey) -> String {
    format!("/jobs/{job}/tasks/{key}/logs/watch")
}
