use miette::Diagnostic;
use serde::{Deserialize, Serialize};

use crate::coded_diagnostic;
use crate::codes::{Code, Coded};

/// One problem with a request body, located by a JSON pointer into it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{path}: {message}")]
pub struct Violation {
    /// A JSON pointer such as `/tasks/0/id`; empty for the body as a whole.
    pub path: String,
    pub code: Code,
    pub message: String,
}
coded_diagnostic!(Violation, |v| v.code);

impl Violation {
    pub fn new(path: impl Into<String>, code: Code, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            code,
            message: message.into(),
        }
    }
}

/// One or more violations. The first decides the top-level code and HTTP status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidationError {
    /// Non-empty for errors produced by the crate's validators.
    pub violations: Vec<Violation>,
}

impl core::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.violations.as_slice() {
            [] => f.write_str("validation failed"),
            [only] => write!(f, "{only}"),
            [first, rest @ ..] => write!(f, "{first} (and {} more)", rest.len()),
        }
    }
}

impl std::error::Error for ValidationError {}

impl ValidationError {
    /// `Ok` when there are no violations. Otherwise sorts them so that 403s come first, then
    /// 409s, then everything else (stable), and returns them as one error.
    pub fn check(mut violations: Vec<Violation>) -> Result<(), Self> {
        if violations.is_empty() {
            return Ok(());
        }
        violations.sort_by_key(|v| match v.code.http_status() {
            403 => 0,
            409 => 1,
            _ => 2,
        });
        Err(Self { violations })
    }

    /// The first violation's code, or [`Code::BadRequest`] if empty.
    pub fn code(&self) -> Code {
        self.violations.first().map_or(Code::BadRequest, |v| v.code)
    }
}

impl Coded for ValidationError {
    fn code(&self) -> Code {
        self.code()
    }
}

impl Diagnostic for ValidationError {
    fn code<'a>(&'a self) -> Option<Box<dyn core::fmt::Display + 'a>> {
        Some(Box::new(self.code().as_str()))
    }

    fn help<'a>(&'a self) -> Option<Box<dyn core::fmt::Display + 'a>> {
        Some(Box::new(self.code().help()))
    }

    /// A lone violation is the error itself; several are listed as related diagnostics.
    fn related<'a>(&'a self) -> Option<Box<dyn Iterator<Item = &'a dyn Diagnostic> + 'a>> {
        if self.violations.len() < 2 {
            return None;
        }
        Some(Box::new(
            self.violations.iter().map(|v| v as &dyn Diagnostic),
        ))
    }
}

impl From<Violation> for ValidationError {
    fn from(v: Violation) -> Self {
        Self {
            violations: vec![v],
        }
    }
}
