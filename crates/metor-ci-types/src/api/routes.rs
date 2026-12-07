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
/// A job's ID tokens (plan 23): `POST` mints one, `GET` lists what was issued.
pub const ID_TOKENS: &str = "/jobs/{id}/id_tokens";
/// The issuer's discovery document, outside [`PREFIX`] and unauthenticated (D238).
pub const OPENID_CONFIGURATION: &str = "/.well-known/openid-configuration";
/// The issuer's signing keys, outside [`PREFIX`] and unauthenticated (D238).
pub const JWKS: &str = "/.well-known/jwks";

/// `/{collection}`: list and create.
pub fn collection<R: Resource>() -> String {
    format!("/{}", R::TYPE.url_segment())
}

/// `/{collection}/watch`: the collection WebSocket.
pub fn collection_watch<R: Resource>() -> String {
    format!("/{}/watch", R::TYPE.url_segment())
}

/// `/{collection}/{id}`: get, put and delete.
pub fn item<R: Resource>() -> String {
    format!("/{}/{{id}}", R::TYPE.url_segment())
}

pub fn item_path<R: Resource>(r: &Ref<R>) -> String {
    format!("/{}/{r}", R::TYPE.url_segment())
}

pub fn item_watch_path<R: Resource>(r: &Ref<R>) -> String {
    format!("/{}/{r}/watch", R::TYPE.url_segment())
}

/// `/projects/{p}`: the prefix of one project's collections (D165). Jobs, specs, webhooks and
/// queues are created and named under it.
pub fn project_prefix(project: &str) -> String {
    format!(
        "/projects/{}",
        Ref::<crate::project::Project>::Name(project.to_owned())
    )
}

/// `/hooks/{p}/{name}`, relative to the server root: where a webhook takes deliveries.
pub fn hook_path(project: &str, name: &str) -> String {
    let seg = |s: &str| Ref::<crate::project::Project>::Name(s.to_owned()).to_string();
    format!("/hooks/{}/{}", seg(project), seg(name))
}

pub fn logs_path(job: JobId, key: &TaskKey) -> String {
    format!("/jobs/{job}/tasks/{key}/logs")
}

pub fn id_tokens_path(job: JobId) -> String {
    format!("/jobs/{job}/id_tokens")
}

pub fn logs_watch_path(job: JobId, key: &TaskKey) -> String {
    format!("/jobs/{job}/tasks/{key}/logs/watch")
}
