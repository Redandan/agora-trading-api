//! How Java turns the values of this lane into text and JSON.

use agora_adapters::db::java_local;
use agora_core::dec::{Dec, Rounding};
use chrono::{NaiveDateTime, Timelike};
use serde_json::{Map, Number, Value};

pub type Context = Map<String, Value>;

/// Jackson writes a `BigDecimal` as its `toString`.
pub fn dec(value: &Dec) -> Value {
    serde_json::from_str(&value.to_string()).unwrap_or(Value::Null)
}

pub fn opt_dec(value: Option<&Dec>) -> Value {
    value.map_or(Value::Null, dec)
}

/// A Java `double`; keeps the fraction, so MySQL stores a double as it does for Java.
pub fn float(value: f64) -> Value {
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// The service's `LocalDateTime` serializer: the UTC value labelled `+08:00`.
pub fn json_time(value: NaiveDateTime) -> Value {
    let mut text = value.format("%Y-%m-%dT%H:%M:%S").to_string();
    if value.nanosecond() != 0 {
        let fraction = format!("{:09}", value.nanosecond());
        text.push('.');
        text.push_str(fraction.trim_end_matches('0'));
    }
    text.push_str("+08:00");
    Value::String(text)
}

/// `LocalDateTime.toString()`.
pub fn local(value: NaiveDateTime) -> String {
    java_local(value)
}

pub fn put(context: &mut Context, key: &str, value: impl Into<Value>) {
    context.insert(key.to_string(), value.into());
}

/// `substring(0, max)` in UTF-16 units, without splitting a surrogate pair.
pub fn truncate(value: &str, max: usize) -> String {
    let mut units = 0;
    value
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= max
        })
        .collect()
}

/// `stripTrailingZeros().toPlainString()`.
pub fn plain(value: &Dec) -> String {
    value.strip_trailing_zeros().to_plain_string()
}

/// `String.format(Locale.ROOT, "%,.Nf", BigDecimal)`.
pub fn money(value: &Dec, scale: i64) -> String {
    let rounded = value
        .abs()
        .set_scale(scale, Rounding::HalfUp)
        .to_plain_string();
    let (integer, fraction) = rounded.split_once('.').unwrap_or((&rounded, ""));
    let mut grouped = String::new();
    for (i, digit) in integer.chars().enumerate() {
        if i > 0 && (integer.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let sign = if value.is_negative() { "-" } else { "" };
    format!("{sign}{grouped}.{fraction}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_follow_java() {
        assert_eq!(money(&Dec::lit("1234567.005"), 2), "1,234,567.01");
        assert_eq!(money(&Dec::lit("-0.00001"), 4), "-0.0000");
        assert_eq!(money(&Dec::lit("100"), 2), "100.00");
        assert_eq!(float(40.0).to_string(), "40.0");
        let at = NaiveDateTime::parse_from_str("2026-01-02 23:59:59.999", "%F %T%.f").unwrap();
        assert_eq!(json_time(at), "2026-01-02T23:59:59.999+08:00");
        assert_eq!(dec(&Dec::lit("10.00")).to_string(), "10.00");
    }
}
