//! [`CliError`]: every error the CLI raises, with registry codes and exit codes.

use std::fmt::Display;

use metor_ci_auth::AuthError;
use metor_ci_types::api::ApiError;
use metor_ci_types::{Code, Coded, JobId, ObjectType, ValidationError};
use miette::{Diagnostic, LabeledSpan, NamedSource, SourceSpan};

use crate::config::ConfigError;

/// Every error the CLI raises. Local errors carry their own registry code; wrapped errors from
/// the config, client, auth and validation layers keep theirs.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// Arguments that clap accepts but the command cannot act on.
    #[error("{0}")]
    Usage(String),
    /// A job file that is not valid JSON or TOML, with a span into the source.
    #[error("cannot parse {name}: {message}")]
    JobFileParse {
        name: String,
        message: String,
        src: Box<NamedSource<String>>,
        span: Option<SourceSpan>,
    },
    /// A job file whose format cannot be told.
    #[error("{0}")]
    JobFileFormat(String),
    #[error("bad selector {0:?}")]
    BadSelector(String),
    #[error("expected KEY=VALUE, got {0:?}")]
    BadKv(String),
    /// `job update --edit` ended without a usable edit.
    #[error("{0}")]
    EditAborted(String),
    #[error("timed out waiting for {0}")]
    WaitTimeout(String),
    /// `auth login` heard nothing back from the browser in time.
    #[error("timed out waiting for the browser to finish signing in")]
    LoginTimeout,
    /// The server's CA was declined, or didn't match `--trust-ca` (D193, D200).
    #[error("{0}")]
    CertNotTrusted(String),
    /// Ctrl-C while following or watching (exit 130).
    #[error("{0}")]
    Interrupted(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("job #{id} is {state}; only finished jobs can be deleted")]
    JobNotTerminal { id: JobId, state: String },
    /// A followed or watched object disappeared.
    #[error("{} #{id} was deleted", kind.as_str())]
    Deleted { kind: ObjectType, id: i64 },
    /// `job update` lost a version race.
    #[error("job changed since you opened it (v{from} → v{to})")]
    Conflict { from: i64, to: i64 },
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Client(#[from] metor_ci_client::Error),
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error(transparent)]
    Validation(#[from] ValidationError),
    /// A Starlark program or expression failed: a webhook's `when` or `args` in `webhook
    /// test`, or a spec in `spec check`.
    #[error(transparent)]
    Starlark(#[from] metor_ci_starlark::Error),
    /// `webhook test`'s payload doesn't parse as the webhook's body format.
    #[error(transparent)]
    Body(#[from] metor_ci_types::template::BodyError),
    /// `artifact upload --junit` was given a file that isn't JUnit XML.
    #[error(transparent)]
    Junit(#[from] metor_ci_types::test_report::JunitError),
}

pub type Result<T, E = CliError> = std::result::Result<T, E>;

impl Coded for CliError {
    fn code(&self) -> Code {
        match self {
            Self::Usage(_) => Code::Usage,
            Self::CertNotTrusted(_) => Code::CertNotTrusted,
            Self::JobFileParse { .. } => Code::JobFileParse,
            Self::JobFileFormat(_) => Code::JobFileFormat,
            Self::BadSelector(_) => Code::BadSelector,
            Self::BadKv(_) => Code::BadKv,
            Self::EditAborted(_) => Code::EditAborted,
            Self::WaitTimeout(_) => Code::WaitTimeout,
            Self::LoginTimeout => Code::LoginTimeout,
            Self::Interrupted(_) => Code::Interrupted,
            Self::Io(_) => Code::Io,
            Self::JobNotTerminal { .. } => Code::JobNotTerminal,
            Self::Deleted { .. } => Code::NotFound,
            Self::Conflict { .. } => Code::VersionConflict,
            Self::Config(e) => Coded::code(e),
            Self::Client(e) => Coded::code(e),
            Self::Auth(e) => Coded::code(e),
            Self::Validation(e) => e.code(),
            Self::Starlark(e) => match e {
                metor_ci_starlark::Error::Syntax(_) | metor_ci_starlark::Error::Invalid(_) => {
                    Code::SpecInvalid
                }
                metor_ci_starlark::Error::Failed(_) => Code::SpecFailed,
                metor_ci_starlark::Error::Limit(_) => Code::SpecLimit,
                metor_ci_starlark::Error::Output(_) => Code::BadSpecOutput,
                metor_ci_starlark::Error::Args(_) => Code::BadArgs,
            },
            Self::Body(_) => Code::BadRequest,
            Self::Junit(e) => Coded::code(e),
        }
    }
}

impl CliError {
    /// The process exit code.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_)
            | Self::JobFileParse { .. }
            | Self::JobFileFormat(_)
            | Self::BadSelector(_)
            | Self::BadKv(_)
            | Self::Validation(_)
            | Self::Body(_)
            | Self::Junit(_) => 2,
            Self::Starlark(_) => 7,
            Self::EditAborted(_) | Self::Io(_) => 1,
            Self::WaitTimeout(_) => 24,
            Self::LoginTimeout | Self::CertNotTrusted(_) => 5,
            Self::Interrupted(_) => 130,
            Self::JobNotTerminal { .. } | Self::Conflict { .. } => 4,
            Self::Deleted { .. } => 3,
            Self::Config(ConfigError::TokenUnreadable { .. }) => 5,
            Self::Config(_) => 2,
            Self::Auth(e) => match Coded::code(e).http_status_opt() {
                Some(401 | 403) => 5,
                _ => 2,
            },
            Self::Client(e) => client_exit(e),
        }
    }

    /// The wire-shaped error for `-o json`: remote errors verbatim, local ones in the same shape.
    pub fn to_api_error(&self) -> ApiError {
        match self {
            Self::Client(metor_ci_client::Error::Api { error, .. }) => error.clone(),
            Self::Validation(v) => ApiError::from(v),
            e => ApiError::new(Coded::code(e), e.to_string()),
        }
    }
}

/// Exit codes for client errors: by HTTP status for server errors, 6 for anything that never got
/// a response.
fn client_exit(e: &metor_ci_client::Error) -> u8 {
    use metor_ci_client::Error as E;
    match e {
        E::Api { status, .. } => match status {
            404 => 3,
            409 => 4,
            401 | 403 => 5,
            400 | 413 | 422 | 428 => 7,
            _ => 1,
        },
        E::ResyncRequired { .. } | E::Aborted(_) => 1,
        E::BadCa(_) => 2,
        _ => 6,
    }
}

impl Diagnostic for CliError {
    fn code<'a>(&'a self) -> Option<Box<dyn Display + 'a>> {
        match self {
            Self::Config(e) => Diagnostic::code(e),
            Self::Client(e) => Diagnostic::code(e),
            Self::Auth(e) => Diagnostic::code(e),
            Self::Validation(e) => Diagnostic::code(e),
            _ => Some(Box::new(Coded::code(self).as_str())),
        }
    }

    fn help<'a>(&'a self) -> Option<Box<dyn Display + 'a>> {
        match self {
            Self::Config(e) => e.help(),
            Self::Client(e) => e.help(),
            Self::Auth(e) => e.help(),
            Self::Validation(e) => e.help(),
            Self::JobNotTerminal { .. } => Some(Box::new("cancel it first")),
            Self::Conflict { .. } => Some(Box::new("re-run the command to edit the new version")),
            _ => Some(Box::new(Coded::code(self).help())),
        }
    }

    fn source_code(&self) -> Option<&dyn miette::SourceCode> {
        match self {
            Self::JobFileParse {
                src, span: Some(_), ..
            } => Some(src.as_ref()),
            Self::Config(e) => e.source_code(),
            _ => None,
        }
    }

    fn labels(&self) -> Option<Box<dyn Iterator<Item = LabeledSpan> + '_>> {
        match self {
            Self::JobFileParse {
                span: Some(s),
                message,
                ..
            } => Some(Box::new(std::iter::once(LabeledSpan::new_with_span(
                Some(message.clone()),
                *s,
            )))),
            Self::Config(e) => e.labels(),
            _ => None,
        }
    }

    fn related<'a>(&'a self) -> Option<Box<dyn Iterator<Item = &'a dyn Diagnostic> + 'a>> {
        match self {
            Self::Validation(e) if e.violations.len() > 1 => e.related(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(status: u16, code: Code) -> CliError {
        CliError::Client(metor_ci_client::Error::Api {
            status,
            error: ApiError::new(code, "x"),
        })
    }

    #[test]
    fn exit_codes() {
        let cases: Vec<(CliError, u8)> = vec![
            (CliError::Usage("x".into()), 2),
            (CliError::BadSelector("x".into()), 2),
            (CliError::WaitTimeout("x".into()), 24),
            (CliError::Interrupted(String::new()), 130),
            (CliError::EditAborted("x".into()), 1),
            (
                CliError::JobNotTerminal {
                    id: JobId(1),
                    state: "running".into(),
                },
                4,
            ),
            (
                CliError::Deleted {
                    kind: ObjectType::Runner,
                    id: 3,
                },
                3,
            ),
            (api(404, Code::NotFound), 3),
            (api(409, Code::JobHasDependents), 4),
            (api(401, Code::Unauthenticated), 5),
            (api(403, Code::Forbidden), 5),
            (api(422, Code::TaskCycle), 7),
            (api(400, Code::BadRequest), 7),
            (api(500, Code::Internal), 1),
            (CliError::Client(metor_ci_client::Error::MissingEnv("X")), 6),
            (
                CliError::Auth(AuthError::KeyFileInvalid {
                    path: "k".into(),
                    reason: "r".into(),
                }),
                2,
            ),
            (
                CliError::Config(ConfigError::TokenUnreadable {
                    path: "t".into(),
                    source: std::io::Error::other("x"),
                }),
                5,
            ),
            (CliError::Config(ConfigError::NotFound("c".into())), 2),
        ];
        for (e, code) in cases {
            assert_eq!(e.exit_code(), code, "{e:?}");
        }
    }

    #[test]
    fn every_local_code_is_registered() {
        for e in [
            CliError::Usage(String::new()),
            CliError::BadKv(String::new()),
            CliError::Io(std::io::Error::other("x")),
            CliError::Interrupted(String::new()),
        ] {
            assert_ne!(Coded::code(&e), Code::Unknown);
        }
    }

    #[test]
    fn json_error_shape() {
        let e = CliError::BadKv("nope".into()).to_api_error();
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["code"], "MCI-5105");
        assert_eq!(v["name"], "bad_kv");
        let remote = api(422, Code::TaskCycle).to_api_error();
        assert_eq!(remote.raw_code, "MCI-1004");
    }
}
