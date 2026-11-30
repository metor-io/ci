//! The server's error type and its mapping to coded HTTP responses.

use std::borrow::Cow;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use metor_ci_types::api::ApiError;
use metor_ci_types::codes::{Code, Coded};
use metor_ci_types::{DeriveCtx, Object, Spec, ValidationError, coded_diagnostic};
use sea_orm::DbErr;

use crate::db::convert::ConvertError;

/// Convenience result alias defaulting to [`ServerError`].
pub type Result<T, E = ServerError> = std::result::Result<T, E>;

/// Every error the server produces.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// A wire error with a code, message and details.
    #[error("{}", .0.message)]
    Api(ApiError),
    #[error(transparent)]
    Validation(#[from] ValidationError),
    #[error(transparent)]
    Convert(#[from] ConvertError),
    #[error(transparent)]
    Auth(#[from] metor_ci_auth::AuthError),
    /// A database error from sqlx; classified by SQLSTATE.
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("invalid config: {0}")]
    Config(String),
    #[error("migration failed: {0}")]
    Migration(DbErr),
    #[error("cannot listen on {addr}: {source}")]
    Bind {
        addr: std::net::SocketAddr,
        source: std::io::Error,
    },
}

coded_diagnostic!(ServerError, |e| e.code());

impl ServerError {
    /// Creates a wire error with `code` and `message` and no details.
    pub fn api(code: Code, message: impl Into<String>) -> Self {
        Self::Api(ApiError::new(code, message))
    }

    /// Creates a 404 `not_found` error for `what`, such as `job 7`.
    pub fn not_found(what: impl std::fmt::Display) -> Self {
        Self::api(Code::NotFound, format!("{what} not found"))
    }

    /// Returns the registered error code for this error.
    pub fn code(&self) -> Code {
        match self {
            Self::Api(e) => e.code,
            Self::Validation(e) => e.code(),
            Self::Convert(e) => e.code(),
            Self::Auth(e) => Coded::code(e),
            Self::Sqlx(err) => match self.sqlstate().as_deref() {
                Some("23505") => Code::AlreadyExists,
                Some("40P01" | "40001" | "55P03" | "57P01" | "08006" | "08001") => {
                    Code::Unavailable
                }
                _ if matches!(
                    err,
                    sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_)
                ) =>
                {
                    Code::Unavailable
                }
                _ => Code::Internal,
            },
            Self::Config(_) => Code::ConfigInvalid,
            Self::Migration(_) => Code::MigrationFailed,
            Self::Bind { .. } => Code::BindFailed,
        }
    }

    /// Returns `true` for serialization failures, deadlocks, and lock timeouts where the whole
    /// transaction can be retried.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.sqlstate().as_deref(),
            Some("40P01" | "40001" | "55P03")
        )
    }

    /// Returns `true` if this error is a Postgres unique-constraint violation (`23505`).
    pub fn is_unique_violation(&self) -> bool {
        self.sqlstate().as_deref() == Some("23505")
    }

    /// Returns the SQLSTATE of a database error, if present.
    fn sqlstate(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Sqlx(sqlx::Error::Database(d)) => d.code(),
            _ => None,
        }
    }

    /// Populates `derived` on the `current` object of a `version_conflict` error, which is raised
    /// where the derive inputs are not available.
    pub fn with_derived_current<T: Spec>(self, ctx: &DeriveCtx) -> Self {
        match self {
            Self::Api(mut e) if e.code == Code::VersionConflict => {
                if let Some(cur) = e.details.get("current").cloned()
                    && let Ok(obj) = serde_json::from_value::<Object<T>>(cur)
                    && let Ok(v) = serde_json::to_value(obj.with_derived(ctx))
                {
                    e.details["current"] = v;
                }
                Self::Api(e)
            }
            other => other,
        }
    }

    /// Converts this error into its wire form. Errors with a 5xx code are reported as a bare
    /// `internal error`, and raw database details are never exposed.
    pub(crate) fn to_api(&self) -> ApiError {
        match self {
            Self::Api(e) => e.clone(),
            Self::Validation(e) => ApiError::from(e),
            Self::Sqlx(_) => {
                let code = self.code();
                let msg = match code {
                    Code::AlreadyExists => "already exists",
                    Code::Unavailable => "database unavailable; retry",
                    _ => "internal error",
                };
                ApiError::new(code, msg)
            }
            other => {
                let code = other.code();
                if code.http_status() >= 500 {
                    ApiError::new(code, "internal error")
                } else {
                    ApiError::new(code, other.to_string())
                }
            }
        }
    }
}

impl From<ApiError> for ServerError {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        let body = self.to_api();
        let status =
            StatusCode::from_u16(body.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        if status.is_server_error() {
            tracing::error!(error = ?self, "request failed");
        }
        (status, Json(body)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::error::Error as StdError;

    use sqlx::error::{DatabaseError, ErrorKind};

    use super::*;

    /// A database error with a chosen SQLSTATE.
    #[derive(Debug)]
    struct FakeDbError(&'static str);

    impl std::fmt::Display for FakeDbError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "sqlstate {}", self.0)
        }
    }

    impl StdError for FakeDbError {}

    impl DatabaseError for FakeDbError {
        fn message(&self) -> &str {
            "fake"
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(self.0.into())
        }
        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    fn sqlx_err(state: &'static str) -> sqlx::Error {
        sqlx::Error::Database(Box::new(FakeDbError(state)))
    }

    #[test]
    fn unique_violation_and_retryable_sqlstates() {
        let unique = ServerError::Sqlx(sqlx_err("23505"));
        assert!(unique.is_unique_violation(), "{unique:?}");
        assert_eq!(unique.code(), Code::AlreadyExists);
        assert_eq!(unique.to_api().message, "already exists");

        let deadlock = ServerError::Sqlx(sqlx_err("40P01"));
        assert!(!deadlock.is_unique_violation());
        assert!(deadlock.is_retryable());
        assert_eq!(deadlock.code(), Code::Unavailable);

        assert_eq!(
            ServerError::Sqlx(sqlx::Error::PoolTimedOut).code(),
            Code::Unavailable
        );
        assert!(!ServerError::Config("x".into()).is_unique_violation());
    }
}
