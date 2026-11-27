//! Log streams (D6).

use core::fmt;
use core::str::FromStr;

use serde::{Deserialize, Serialize};

/// Which stream a log chunk came from. `System` is text the runner itself writes, such as a
/// setup failure or a timeout notice.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum LogStream {
    Stdout,
    Stderr,
    System,
}

impl LogStream {
    /// The wire name, such as `"stdout"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::System => "system",
        }
    }
}

impl fmt::Display for LogStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that names no [`LogStream`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown log stream {0:?}")]
pub struct UnknownLogStream(pub String);

impl FromStr for LogStream {
    type Err = UnknownLogStream;
    fn from_str(s: &str) -> Result<Self, UnknownLogStream> {
        match s {
            "stdout" => Ok(Self::Stdout),
            "stderr" => Ok(Self::Stderr),
            "system" => Ok(Self::System),
            _ => Err(UnknownLogStream(s.to_owned())),
        }
    }
}
