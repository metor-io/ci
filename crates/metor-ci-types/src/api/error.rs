use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::codes::{Code, CodeInfo, Coded};
use crate::validate::ValidationError;

/// The error body of every non-2xx response and of `error` frames.
///
/// `raw_code` keeps the wire string even when this build doesn't know it (a newer server), so
/// the CLI still prints the real `MCI-NNNN`; `code` is then `Code::Unknown`.
#[derive(Debug, Clone, PartialEq, Serialize, thiserror::Error)]
#[error("{message}")]
pub struct ApiError {
    #[serde(rename = "code")]
    pub raw_code: String,
    #[serde(skip)]
    pub code: Code,
    pub name: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub details: Value,
}

impl ApiError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            raw_code: code.as_str().into(),
            code,
            name: code.name().into(),
            message: message.into(),
            details: Value::Null,
        }
    }

    pub fn with_details(mut self, details: impl Serialize) -> Self {
        self.details = serde_json::to_value(details).unwrap_or(Value::Null);
        self
    }

    pub fn info(&self) -> Option<&'static CodeInfo> {
        self.code.info()
    }

    /// The registry status; unknown codes map to 500.
    pub fn http_status(&self) -> u16 {
        self.code.http_status()
    }

    pub fn details_as<D: DeserializeOwned>(&self) -> Option<D> {
        serde_json::from_value(self.details.clone()).ok()
    }

    /// Top-level code is the first violation's; `details.violations` lists all of them.
    pub fn from_validation(e: &ValidationError) -> Self {
        let violations: Vec<Value> = e
            .violations
            .iter()
            .map(|v| json!({"path": v.path, "code": v.code.as_str(), "name": v.code.name(), "message": v.message}))
            .collect();
        Self::new(e.code(), e.to_string()).with_details(json!({ "violations": violations }))
    }
}

impl From<&ValidationError> for ApiError {
    fn from(e: &ValidationError) -> Self {
        Self::from_validation(e)
    }
}

impl<'de> Deserialize<'de> for ApiError {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            code: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            message: String,
            #[serde(default)]
            details: Value,
        }
        let w = Wire::deserialize(d)?;
        Ok(Self {
            code: Code::parse(&w.code).unwrap_or(Code::Unknown),
            raw_code: w.code,
            name: w.name,
            message: w.message,
            details: w.details,
        })
    }
}

impl Coded for ApiError {
    fn code(&self) -> Code {
        self.code
    }
}

impl miette::Diagnostic for ApiError {
    fn code<'a>(&'a self) -> Option<Box<dyn core::fmt::Display + 'a>> {
        Some(Box::new(&self.raw_code))
    }

    fn help<'a>(&'a self) -> Option<Box<dyn core::fmt::Display + 'a>> {
        let help = match self.code {
            Code::Unknown => Code::ClientUnknownCode.help(),
            c => c.help(),
        };
        Some(Box::new(help))
    }
}
