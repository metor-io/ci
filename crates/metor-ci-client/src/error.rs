//! [`Error`]: everything a client call can fail with.

use core::fmt::Display;

use metor_ci_types::api::ApiError;
use metor_ci_types::{Code, Coded};
use reqwest::StatusCode;

/// Everything a client call can fail with.
///
/// Implements [`miette::Diagnostic`] with registry codes, so the CLI renders remote and local
/// errors the same way.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A non-2xx response with an [`ApiError`] body. The code and help are the server's; unknown
    /// codes keep their wire id.
    #[error("{}", error.message)]
    Api { status: u16, error: ApiError },
    /// A watch cursor fell behind event retention; re-list and watch from the new `as_of`.
    #[error("watch cursor {since:?} older than retention (oldest {oldest_seq})")]
    ResyncRequired { since: Option<i64>, oldest_seq: i64 },
    /// DNS, connection refused or TLS failure.
    #[error("cannot reach server: {0}")]
    Connect(#[source] reqwest::Error),
    /// The request exceeded the client timeout.
    #[error("request timed out")]
    Timeout(#[source] reqwest::Error),
    /// Any other HTTP-level failure.
    #[error("http: {0}")]
    Http(#[source] reqwest::Error),
    /// A WebSocket connect or transport failure. The source is the transport's own error, which
    /// differs between native and wasm builds.
    #[error("websocket closed: {0}")]
    WebSocket(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A non-2xx response without an `ApiError` body, such as a proxy error page.
    #[error("unexpected response ({status}): {body}")]
    Unexpected { status: u16, body: String },
    /// A 2xx body or a frame that is not the JSON the API promises.
    #[error("cannot decode server response: {0}")]
    Decode(#[from] serde_json::Error),
    /// The base URL does not parse.
    #[error("invalid url: {0}")]
    Url(#[from] url::ParseError),
    /// [`Client::from_env`](crate::Client::from_env) found no such variable.
    #[error("missing environment variable {0}")]
    MissingEnv(&'static str),
    /// Returned by a [`retry_on_conflict`](crate::Api::retry_on_conflict) closure to stop.
    #[error("aborted: {0}")]
    Aborted(String),
    /// A connection outside reqwest, such as a TLS probe, failed.
    #[error("cannot reach server: {0}")]
    Unreachable(#[source] std::io::Error),
    /// The server's certificate failed verification (D193).
    #[error("the server's certificate isn't trusted: {0}")]
    UntrustedCert(String),
    /// A CA given to trust isn't a PEM certificate.
    #[error("invalid CA certificate: {0}")]
    BadCa(String),
    /// The artifact store refused an upload or download through a presigned URL.
    #[error("the artifact store answered {status}: {body}")]
    Store { status: u16, body: String },
    /// A local file to upload couldn't be read.
    #[error("{path}: {source}")]
    File {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// `Result` with [`Error`] as the default error.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        #[cfg(not(target_family = "wasm"))]
        if let Some(reason) = crate::tls::cert_error(&e) {
            return Self::UntrustedCert(reason);
        }
        if e.is_timeout() {
            Self::Timeout(e)
        } else if is_connect(&e) {
            Self::Connect(e)
        } else {
            Self::Http(e)
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn is_connect(e: &reqwest::Error) -> bool {
    e.is_connect()
}

/// fetch reports a failed connection as a plain request error.
#[cfg(target_family = "wasm")]
fn is_connect(e: &reqwest::Error) -> bool {
    e.is_request()
}

impl Error {
    /// [`Error::File`] for `path`.
    pub fn file(path: &std::path::Path, source: std::io::Error) -> Self {
        Self::File {
            path: path.display().to_string(),
            source,
        }
    }

    /// The error for a non-2xx response: the server's [`ApiError`] if the body is one, else
    /// [`Error::Unexpected`].
    pub(crate) fn from_response(status: StatusCode, body: &[u8]) -> Self {
        match serde_json::from_slice::<ApiError>(body) {
            Ok(error) => Self::Api {
                status: status.as_u16(),
                error,
            },
            Err(_) => Self::Unexpected {
                status: status.as_u16(),
                body: String::from_utf8_lossy(body).into_owned(),
            },
        }
    }

    /// Whether this error carries `code` (for `Api`, the server's code).
    pub fn is(&self, code: Code) -> bool {
        Coded::code(self) == code
    }

    /// A 409 `version_conflict`: the object changed since it was read.
    pub fn is_conflict(&self) -> bool {
        self.is(Code::VersionConflict)
    }

    /// A 404 `not_found`.
    pub fn is_not_found(&self) -> bool {
        self.is(Code::NotFound)
    }

    /// Whether a retry may succeed: network failures, timeouts, `unavailable` and
    /// 408/429/502/503/504.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Connect(_)
            | Self::Timeout(_)
            | Self::Http(_)
            | Self::WebSocket(_)
            | Self::Unreachable(_) => true,
            Self::Api { status, error } => {
                error.code == Code::Unavailable || matches!(status, 408 | 429 | 502..=504)
            }
            Self::Unexpected { status, .. } => matches!(status, 408 | 429 | 502..=504),
            _ => false,
        }
    }

    /// The `details.current` object of a `version_conflict`, if it decodes.
    pub fn conflict_current<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        match self {
            Self::Api { error, .. } if error.code == Code::VersionConflict => {
                serde_json::from_value(error.details.get("current")?.clone()).ok()
            }
            _ => None,
        }
    }
}

impl Coded for Error {
    fn code(&self) -> Code {
        match self {
            Self::Api { error, .. } => error.code,
            Self::ResyncRequired { .. } => Code::ResyncRequired,
            Self::Connect(_) => Code::ClientConnect,
            Self::Timeout(_) => Code::ClientTimeout,
            Self::Http(_) => Code::ClientHttp,
            Self::WebSocket(_) => Code::ClientWsClosed,
            Self::Unexpected { .. } => Code::ClientUnexpectedResponse,
            Self::Decode(_) => Code::ClientDecode,
            Self::Url(_) => Code::ClientInvalidUrl,
            Self::MissingEnv(_) => Code::ClientMissingEnv,
            Self::Aborted(_) => Code::ClientAborted,
            Self::Unreachable(_) => Code::ClientConnect,
            Self::UntrustedCert(_) => Code::ClientUntrustedCert,
            Self::BadCa(_) => Code::ClientBadCa,
            Self::Store { .. } => Code::ClientStoreFailed,
            Self::File { .. } => Code::ClientFileFailed,
        }
    }

    fn http_status(&self) -> u16 {
        match self {
            Self::Api { status, .. } => *status,
            _ => Coded::code(self).http_status(),
        }
    }
}

impl miette::Diagnostic for Error {
    fn code<'a>(&'a self) -> Option<Box<dyn Display + 'a>> {
        match self {
            Self::Api { error, .. } => miette::Diagnostic::code(error),
            _ => Some(Box::new(Coded::code(self).as_str())),
        }
    }

    fn help<'a>(&'a self) -> Option<Box<dyn Display + 'a>> {
        match self {
            Self::Api { error, .. } => miette::Diagnostic::help(error),
            _ => Some(Box::new(Coded::code(self).help())),
        }
    }
}
