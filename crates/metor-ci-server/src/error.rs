use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use metor_ci_types::api::ApiError;
use metor_ci_types::codes::{Code, Coded};
use metor_ci_types::{ValidationError, coded_diagnostic};
use sea_orm::DbErr;

use crate::db::convert::ConvertError;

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
    /// A database error; classified by SQLSTATE.
    #[error("database error: {0}")]
    Db(#[from] DbErr),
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
    pub fn api(code: Code, message: impl Into<String>) -> Self {
        Self::Api(ApiError::new(code, message))
    }

    pub fn not_found(what: impl std::fmt::Display) -> Self {
        Self::api(Code::NotFound, format!("{what} not found"))
    }

    pub fn code(&self) -> Code {
        match self {
            Self::Api(e) => e.code,
            Self::Validation(e) => e.code(),
            Self::Convert(e) => e.code(),
            Self::Auth(e) => Coded::code(e),
            Self::Db(e) => db_code(sqlstate(e).as_deref()),
            Self::Sqlx(e) => db_code(sqlx_state(e).as_deref()),
            Self::Config(_) => Code::ConfigInvalid,
            Self::Migration(_) => Code::MigrationFailed,
            Self::Bind { .. } => Code::BindFailed,
        }
    }

    /// Serialization failures and deadlocks: the whole transaction can be retried.
    pub fn is_retryable(&self) -> bool {
        let state = match self {
            Self::Db(e) => sqlstate(e),
            Self::Sqlx(e) => sqlx_state(e),
            _ => None,
        };
        matches!(state.as_deref(), Some("40P01" | "40001" | "55P03"))
    }

    /// Unique-constraint violation (`23505`).
    pub fn is_unique_violation(&self) -> bool {
        matches!(self, Self::Db(e) if sqlstate(e).as_deref() == Some("23505"))
    }

    /// Fills `derived` on the `current` object of a `version_conflict` (D36), which is raised where
    /// the derive inputs aren't available.
    pub fn with_derived_current<T: metor_ci_types::Spec>(
        self,
        ctx: &metor_ci_types::DeriveCtx,
    ) -> Self {
        match self {
            Self::Api(mut e) if e.code == Code::VersionConflict => {
                if let Some(cur) = e.details.get("current").cloned()
                    && let Ok(obj) = serde_json::from_value::<metor_ci_types::Object<T>>(cur)
                    && let Ok(v) = serde_json::to_value(obj.with_derived(ctx))
                {
                    e.details["current"] = v;
                }
                Self::Api(e)
            }
            other => other,
        }
    }

    fn to_api(&self) -> ApiError {
        match self {
            Self::Api(e) => e.clone(),
            Self::Validation(e) => ApiError::from_validation(e),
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

fn db_code(state: Option<&str>) -> Code {
    match state {
        Some("23505") => Code::AlreadyExists,
        Some("40P01" | "40001" | "55P03" | "57P01" | "08006" | "08001") => Code::Unavailable,
        _ => Code::Internal,
    }
}

fn sqlx_state(e: &sqlx::Error) -> Option<String> {
    match e {
        sqlx::Error::Database(d) => d.code().map(|c| c.into_owned()),
        _ => None,
    }
}

/// The SQLSTATE of a database error, if any.
pub fn sqlstate(e: &DbErr) -> Option<String> {
    use sea_orm::RuntimeErr;
    match e {
        DbErr::Exec(RuntimeErr::SqlxError(s))
        | DbErr::Query(RuntimeErr::SqlxError(s))
        | DbErr::Conn(RuntimeErr::SqlxError(s)) => sqlx_state(s),
        _ => None,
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
