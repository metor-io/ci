use serde::{Deserialize, Serialize};

use crate::coded_diagnostic;
use crate::codes::Code;

/// One problem, located by a JSON pointer into the request body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{path}: {message}")]
pub struct Violation {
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

/// One or more violations; the first decides the top-level code and HTTP status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{}{}", violations[0], if violations.len() > 1 { format!(" (and {} more)", violations.len() - 1) } else { String::new() })]
pub struct ValidationError {
    pub violations: Vec<Violation>,
}
// A lone violation is the error itself; list related diagnostics only when there are several.
coded_diagnostic!(
    ValidationError,
    |e| e.code(),
    related = |e| e.violations.iter().take(if e.violations.len() > 1 {
        usize::MAX
    } else {
        0
    })
);

impl ValidationError {
    pub fn code(&self) -> Code {
        self.violations[0].code
    }

    pub fn http_status(&self) -> u16 {
        self.code().http_status()
    }

    /// `Ok` when empty; otherwise sorted 403 first, then 409, then everything else (stable).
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
}

impl From<Violation> for ValidationError {
    fn from(v: Violation) -> Self {
        Self {
            violations: vec![v],
        }
    }
}
