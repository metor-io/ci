//! `POST /hooks/{project}/{name}`: webhook deliveries. There is no bearer token here; the webhook's
//! verify mode authenticates the sender.

use std::collections::BTreeMap;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use metor_ci_types::api::HookResponse;

use crate::AppState;
use crate::error::Result;
use crate::model::webhook::{self, Incoming};

pub async fn deliver(
    State(s): State<AppState>,
    Path((project, name)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<HookResponse>)> {
    let headers: BTreeMap<String, String> = headers
        .iter()
        .filter_map(|(k, v)| {
            Some((
                k.as_str().to_ascii_lowercase(),
                v.to_str().ok()?.to_string(),
            ))
        })
        .collect();
    let query: BTreeMap<String, String> = query
        .map(|q| form_urlencoded::parse(q.as_bytes()).into_owned().collect())
        .unwrap_or_default();
    let inc = Incoming {
        project,
        name,
        headers,
        query,
        body,
    };
    let resp = webhook::deliver(&s, inc).await?;
    let status = if resp.skipped {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(resp)))
}
