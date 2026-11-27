use super::Violation;
use crate::codes::Code;

/// Names that collide with API path segments (D60).
pub const RESERVED_NAMES: &[&str] = &["watch"];

/// Job names are display labels: 1–256 characters, none of them control characters (D19).
pub fn validate_job_name(name: &str) -> Option<Violation> {
    let len = name.chars().count();
    if len == 0 || len > 256 || name.chars().any(char::is_control) {
        return Some(Violation::new(
            "/name",
            Code::BadName,
            "job names are 1-256 printable characters",
        ));
    }
    None
}

/// Names of objects addressed by name in paths (runners; later webhooks and queues): they match
/// `[a-z0-9][a-z0-9_.-]{0,62}`, are not all digits (D34) and are not reserved (D60).
pub fn validate_addressable_name(name: &str) -> Option<Violation> {
    let b = name.as_bytes();
    let first_ok = b
        .first()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest_ok = b
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-'));
    if !first_ok || !rest_ok || b.len() > 63 {
        return Some(Violation::new(
            "/name",
            Code::BadName,
            format!("{name:?} must match [a-z0-9][a-z0-9_.-]{{0,62}}"),
        ));
    }
    if b.iter().all(u8::is_ascii_digit) {
        return Some(Violation::new(
            "/name",
            Code::NumericName,
            format!("{name:?} is all digits"),
        ));
    }
    if RESERVED_NAMES.contains(&name) {
        return Some(Violation::new(
            "/name",
            Code::BadName,
            format!("{name:?} is reserved"),
        ));
    }
    None
}
