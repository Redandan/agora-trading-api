//! Bar times are UTC wall clock values without a zone, as stored by the Java service.

pub use chrono::{NaiveDateTime, TimeDelta};

use chrono::{NaiveDate, Timelike};

pub fn at(year: i32, month: u32, day: u32, hour: u32) -> Option<NaiveDateTime> {
    NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour, 0, 0)
}

/// Accepts `yyyy-MM-dd HH:mm:ss`, `yyyy-MM-ddTHH:mm[:ss]` and an optional offset, which is
/// dropped without conversion (the Java deserializer does the same).
pub fn parse(text: &str) -> Option<NaiveDateTime> {
    let text = match text.get(text.len().saturating_sub(6)..) {
        Some(tail) if tail.starts_with('+') || tail.starts_with('-') && tail.contains(':') => {
            &text[..text.len() - 6]
        }
        _ => text,
    };
    for format in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(value) = NaiveDateTime::parse_from_str(text, format) {
            return Some(value);
        }
    }
    None
}

/// Java `LocalDateTime#toString` for whole seconds: seconds are omitted when zero.
pub fn java_local(value: NaiveDateTime) -> String {
    let format = if value.second() == 0 {
        "%Y-%m-%dT%H:%M"
    } else {
        "%Y-%m-%dT%H:%M:%S"
    };
    value.format(format).to_string()
}

/// How the Java `ObjectMapper` writes a `LocalDateTime`: the UTC value labelled `+08:00`.
/// The label is wrong, but it is part of the hashed DRA state and must be kept.
pub fn java_json(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%dT%H:%M:%S+08:00").to_string()
}
