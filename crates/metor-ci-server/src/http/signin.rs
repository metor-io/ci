//! `/auth/{provider}/login` and `/auth/{provider}/callback`: browser redirects,
//! outside `/api/v1`, with no bearer token.

use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use metor_ci_types::codes::Code;
use serde::Deserialize;

use crate::AppState;
use crate::error::ServerError;
use crate::model::signin::{
    self, CallbackParams, DEFAULT_RETURN_TO, Refused, check_return_to, error_pairs, with_fragment,
};

const STATE_COOKIE: &str = "metor_ci_login";

fn is_https(s: &AppState) -> bool {
    s.cfg
        .public_url
        .as_deref()
        .is_some_and(|u| u.starts_with("https://"))
}

fn state_cookie_header(value: &str, max_age: u32, secure: bool) -> String {
    let sec = if secure { "; Secure" } else { "" };
    format!("{STATE_COOKIE}={value}; HttpOnly; SameSite=Lax; Path=/auth; Max-Age={max_age}{sec}")
}

fn cookie_state(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .map(str::trim)
        .find_map(|pair| pair.strip_prefix(&format!("{STATE_COOKIE}=")))
}

fn no_store(mut resp: Response) -> Response {
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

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
        Ok((url, state)) => {
            let mut resp = no_store(Redirect::to(&url).into_response());
            if let Ok(val) = HeaderValue::from_str(&state_cookie_header(&state, 600, is_https(&s)))
            {
                resp.headers_mut().append(SET_COOKIE, val);
            }
            resp
        }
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
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let secure = is_https(&s);
    let mut resp = if cookie_state(&headers) != Some(q.state.as_str()) {
        failure_page(&ServerError::api(
            Code::LoginFailed,
            "missing or mismatched sign-in cookie; start sign-in again",
        ))
    } else {
        let params = CallbackParams {
            state: q.state,
            code: q.code,
            error: q.error,
            error_description: q.error_description,
        };
        match signin::finish(&s, &provider, params).await {
            Ok(Ok(url)) => no_store(Redirect::to(&url).into_response()),
            Ok(Err(r)) => refused(r),
            Err(e) => failure_page(&e),
        }
    };
    if let Ok(val) = HeaderValue::from_str(&state_cookie_header("", 0, secure)) {
        resp.headers_mut().append(SET_COOKIE, val);
    }
    resp
}

fn refused(r: Refused) -> Response {
    let (code, message) = error_pairs(&r.error);
    let url = with_fragment(&r.return_to, &[("error", &code), ("message", &message)]);
    no_store(Redirect::to(&url).into_response())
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
