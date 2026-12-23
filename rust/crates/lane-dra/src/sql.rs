//! Row access. Every column is read as text so decimals keep their column scale.

use agora_core::dec::Dec;
use agora_core::time::NaiveDateTime;
use serde_json::{Map, Value};
use sqlx::mysql::MySqlRow;
use sqlx::Row;

use crate::error::LaneError;

pub fn text(row: &MySqlRow, column: &str) -> Result<Option<String>, LaneError> {
    let bytes: Option<Vec<u8>> = row.try_get_unchecked(column)?;
    bytes
        .map(|value| String::from_utf8(value).map_err(|_| decode(column)))
        .transpose()
}

fn decode(column: &str) -> LaneError {
    LaneError {
        class: "DataAccessException",
        message: format!("cannot decode column {column}"),
    }
}

pub fn required(row: &MySqlRow, column: &str) -> Result<String, LaneError> {
    text(row, column)?.ok_or_else(|| decode(column))
}

pub fn dec(row: &MySqlRow, column: &str) -> Result<Option<Dec>, LaneError> {
    text(row, column)?
        .map(|value| Dec::parse(&value).ok_or_else(|| decode(column)))
        .transpose()
}

pub fn integer(row: &MySqlRow, column: &str) -> Result<Option<i64>, LaneError> {
    text(row, column)?
        .map(|value| value.parse().map_err(|_| decode(column)))
        .transpose()
}

pub fn id(row: &MySqlRow, column: &str) -> Result<i64, LaneError> {
    integer(row, column)?.ok_or_else(|| decode(column))
}

pub fn moment(row: &MySqlRow, column: &str) -> Result<Option<NaiveDateTime>, LaneError> {
    text(row, column)?
        .map(|value| {
            NaiveDateTime::parse_from_str(&value, "%Y-%m-%d %H:%M:%S%.f")
                .map_err(|_| decode(column))
        })
        .transpose()
}

/// `SELECT` list reading each column as text under its own name.
pub fn columns(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("CAST({name} AS CHAR) AS {name}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// A decimal as the JSON number Jackson writes (`BigDecimal#toString`).
pub fn number(value: &Dec) -> Value {
    serde_json::from_str(&value.to_string()).expect("a decimal is a JSON number")
}

pub fn optional_number(value: Option<&Dec>) -> Value {
    value.map_or(Value::Null, number)
}

/// A JSON object that keeps insertion order, like Java's `LinkedHashMap`.
pub fn object<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

pub fn render(map: &Map<String, Value>) -> String {
    Value::Object(map.clone()).to_string()
}

/// Java `substring(0, max)`, counted in UTF-16 units.
pub fn cut(value: &str, max: usize) -> String {
    let mut units = 0;
    value
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= max
        })
        .collect()
}

/// `truncate` of the audit writer and evidence service: the last three become dots.
pub fn ellipsis(value: &str, max: usize) -> String {
    if value.encode_utf16().count() <= max {
        value.to_string()
    } else {
        format!("{}...", cut(value, max - 3))
    }
}
