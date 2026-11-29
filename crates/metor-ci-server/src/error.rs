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

pub type Result<T, E = ServerError> = std::result::Result<T, E>;

/// Every error the server produces. Its code comes from the registry (D47).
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
    /// A SeaORM error; classified by SQLSTATE.
    #[error("database error: {0}")]
    Db(#[from] DbErr),
    /// A raw sqlx error; classified by SQLSTATE.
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
    /// A wire error with `code` and `message` and no details.
    pub fn api(code: Code, message: impl Into<String>) -> Self {
        Self::Api(ApiError::new(code, message))
    }

    /// 404 `not_found` for `what`, e.g. `job 7`.
    pub fn not_found(what: impl std::fmt::Display) -> Self {
        Self::api(Code::NotFound, format!("{what} not found"))
    }

    pub fn code(&self) -> Code {
        match self {
            Self::Api(e) => e.code,
            Self::Validation(e) => e.code(),
            Self::Convert(e) => e.code(),
            Self::Auth(e) => Coded::code(e),
            Self::Db(_) | Self::Sqlx(_) => match self.sqlstate().as_deref() {
                Some("23505") => Code::AlreadyExists,
                Some("40P01" | "40001" | "55P03" | "57P01" | "08006" | "08001") => {
                    Code::Unavailable
                }
                _ => Code::Internal,
            },
            Self::Config(_) => Code::ConfigInvalid,
            Self::Migration(_) => Code::MigrationFailed,
            Self::Bind { .. } => Code::BindFailed,
        }
    }

    /// Serialization failures, deadlocks and lock timeouts: the whole transaction can be retried.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.sqlstate().as_deref(),
            Some("40P01" | "40001" | "55P03")
        )
    }

    /// A unique-constraint violation (`23505`), whether it came through SeaORM or raw sqlx.
    pub fn is_unique_violation(&self) -> bool {
        self.sqlstate().as_deref() == Some("23505")
    }

    /// The SQLSTATE of a database error, if any.
    fn sqlstate(&self) -> Option<Cow<'_, str>> {
        use sea_orm::RuntimeErr;
        let sqlx: &sqlx::Error = match self {
            Self::Db(
                DbErr::Exec(RuntimeErr::SqlxError(e))
                | DbErr::Query(RuntimeErr::SqlxError(e))
                | DbErr::Conn(RuntimeErr::SqlxError(e)),
            ) => e,
            Self::Sqlx(e) => e,
            _ => return None,
        };
        match sqlx {
            sqlx::Error::Database(d) => d.code(),
            _ => None,
        }
    }

    /// Fills `derived` on the `current` object of a `version_conflict` (D36), which is raised
    /// where the derive inputs aren't available.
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

    /// The wire form. Errors with a 5xx code are reported as a bare `internal error`.
    pub(crate) fn to_api(&self) -> ApiError {
        match self {
            Self::Api(e) => e.clone(),
            Self::Validation(e) => ApiError::from(e),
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

    use sea_orm::RuntimeErr;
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
    fn unique_violation_from_sea_orm_and_sqlx() {
        let via_sea_orm =
            ServerError::Db(DbErr::Exec(RuntimeErr::SqlxError(sqlx_err("23505").into())));
        let via_sqlx = ServerError::Sqlx(sqlx_err("23505"));
        for e in [&via_sea_orm, &via_sqlx] {
            assert!(e.is_unique_violation(), "{e:?}");
            assert_eq!(e.code(), Code::AlreadyExists);
        }
        let deadlock = ServerError::Sqlx(sqlx_err("40P01"));
        assert!(!deadlock.is_unique_violation());
        assert!(deadlock.is_retryable());
        assert!(!ServerError::Config("x".into()).is_unique_violation());
    }
}
