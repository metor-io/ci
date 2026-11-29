//! `/auth/{provider}/login` and `/auth/{provider}/callback` (plan 10 §4.1): browser redirects,
//! outside `/api/v1`, with no bearer token.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::Deserialize;

use crate::AppState;
use crate::error::ServerError;
use crate::model::signin::{
    self, CallbackParams, DEFAULT_RETURN_TO, Refused, check_return_to, error_pairs, with_fragment,
};

#[derive(Deserialize)]
pub struct LoginQuery {
    #[serde(default)]
    return_to: Option<String>,
}

/// Starts a sign-in and redirects to the provider. Failures go back to `return_to` with the
/// error in the fragment, like a refused callback, so the GUI and CLI handle both the same way.
pub async fn login(
    State(s): State<AppState>,
    Path(provider): Path<String>,
    Query(q): Query<LoginQuery>,
) -> Response {
    let return_to = q.return_to.unwrap_or_else(|| DEFAULT_RETURN_TO.into());
    if let Err(e) = check_return_to(&return_to) {
        return e.into_response();
    }
    match signin::begin(&s, &provider, &return_to).await {
        Ok(url) => Redirect::to(&url).into_response(),
        Err(error) => refused(Refused { return_to, error }),
    }
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    state: String,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

/// Finishes a sign-in and redirects to `return_to` with `#token=…` or `#error=…&message=…`.
pub async fn callback(
    State(s): State<AppState>,
    Path(provider): Path<String>,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let params = CallbackParams {
        state: q.state,
        code: q.code,
        error: q.error,
        error_description: q.error_description,
    };
    match signin::finish(&s, &provider, params).await {
        Ok(Ok(url)) => Redirect::to(&url).into_response(),
        Ok(Err(r)) => refused(r),
        Err(e) => failure_page(&e),
    }
}

fn refused(r: Refused) -> Response {
    let (code, message) = error_pairs(&r.error);
    let url = with_fragment(&r.return_to, &[("error", &code), ("message", &message)]);
    Redirect::to(&url).into_response()
}

/// A callback with nowhere safe to return to, such as a replayed or unknown `state`.
fn failure_page(e: &ServerError) -> Response {
    let (code, message) = error_pairs(e);
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let page = format!(
        "<!doctype html><meta charset=utf-8><title>Sign-in failed</title>\
         <body style=\"font-family:sans-serif;margin:3em\"><h1>Sign-in failed</h1>\
         <p>{}</p><p><code>{}</code></p><p><a href=\"/login\">Back to sign-in</a></p>",
        escape(&message),
        escape(&code)
    );
    (StatusCode::BAD_REQUEST, Html(page)).into_response()
}
