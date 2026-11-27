//! Extractors that turn axum rejections into coded API errors.

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Query, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use metor_ci_types::codes::Code;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::error::ServerError;

/// `Json<T>` whose rejections are `bad_request` (3001) or `payload_too_large` (3014).
pub struct ApiJson<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for ApiJson<T> {
    type Rejection = ServerError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ServerError> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(Self(v)),
            Err(e) => Err(json_rejection(e)),
        }
    }
}

fn json_rejection(e: JsonRejection) -> ServerError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return metor_ci_types::api::ApiError::new(Code::PayloadTooLarge, "request body too large")
            .into();
    }
    metor_ci_types::api::ApiError::new(Code::BadRequest, e.body_text())
        .with_details(json!({"reason": e.body_text()}))
        .into()
}

/// `Query<T>` whose rejections are `bad_request` (3001).
pub struct ApiQuery<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ServerError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ServerError> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(v)) => Ok(Self(v)),
            Err(e) => Err(query_rejection(e)),
        }
    }
}

fn query_rejection(e: QueryRejection) -> ServerError {
    metor_ci_types::api::ApiError::new(Code::BadRequest, e.body_text())
        .with_details(json!({"reason": e.body_text()}))
        .into()
}
