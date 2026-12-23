//! Formatting that has to match the Java output character for character.

use agora_core::dec::{Dec, Rounding};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use serde_json::Value;

pub use agora_adapters::db::java_local;

/// `Instant#toString`.
pub fn instant(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

pub fn now() -> NaiveDateTime {
    Utc::now().naive_utc()
}

/// `value == null ? "N/A" : value.stripTrailingZeros().toPlainString()`.
pub fn plain(value: Option<&Dec>) -> String {
    value.map_or_else(
        || "N/A".to_string(),
        |v| v.strip_trailing_zeros().to_plain_string(),
    )
}

/// Jackson writes a `BigDecimal` with `toString`, keeping its scale.
pub fn num(value: &Dec) -> Value {
    let text = value.to_string();
    serde_json::from_str(&text).unwrap_or(Value::String(text))
}

/// `serde_json` lowercases exponents; Java always writes `E`.
fn scalar(value: &Value) -> String {
    let text = value.to_string();
    if value.is_number() {
        text.replace('e', "E")
    } else {
        text
    }
}

/// Jackson `writeValueAsString`.
pub fn compact(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let fields: Vec<String> = map
                .iter()
                .map(|(key, item)| format!("{}:{}", Value::from(key.as_str()), compact(item)))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(compact).collect();
            format!("[{}]", items.join(","))
        }
        other => scalar(other),
    }
}

pub fn opt_num(value: Option<&Dec>) -> Value {
    value.map_or(Value::Null, num)
}

pub fn divide(numerator: &Dec, denominator: &Dec, scale: i64) -> Option<Dec> {
    numerator.div(denominator, scale, Rounding::HalfUp)
}

/// Jackson `toPrettyString`, with Unix line ends as on the production server.
pub fn pretty(value: &Value) -> String {
    let mut out = String::new();
    write_pretty(value, 0, &mut out);
    out
}

fn write_pretty(value: &Value, depth: usize, out: &mut String) {
    match value {
        Value::Object(map) if map.is_empty() => out.push_str("{ }"),
        Value::Object(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('\n');
                out.push_str(&"  ".repeat(depth + 1));
                out.push_str(&Value::from(key.as_str()).to_string());
                out.push_str(" : ");
                write_pretty(item, depth + 1, out);
            }
            out.push('\n');
            out.push_str(&"  ".repeat(depth));
            out.push('}');
        }
        Value::Array(items) if items.is_empty() => out.push_str("[ ]"),
        Value::Array(items) => {
            // Jackson keeps arrays on one line and does not deepen the indent inside them.
            out.push_str("[ ");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_pretty(item, depth, out);
            }
            out.push_str(" ]");
        }
        other => out.push_str(&scalar(other)),
    }
}

/// `Double#toString`.
pub fn java_double(value: f64) -> String {
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0"
        } else {
            "0.0"
        }
        .into();
    }
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-3..7).contains(&exponent) {
        let plain = format!("{value}");
        if plain.contains('.') {
            plain
        } else {
            format!("{plain}.0")
        }
    } else if mantissa.contains('.') {
        format!("{mantissa}E{exponent}")
    } else {
        format!("{mantissa}.0E{exponent}")
    }
}

fn fractional(number: &serde_json::Number) -> Option<String> {
    let text = number.to_string();
    text.contains(['.', 'e', 'E']).then_some(text)
}

fn map_fractions(value: Value, convert: &dyn Fn(&str) -> Option<Value>) -> Value {
    match value {
        Value::Number(number) => fractional(&number)
            .and_then(|text| convert(&text))
            .unwrap_or(Value::Number(number)),
        Value::Array(items) => items
            .into_iter()
            .map(|item| map_fractions(item, convert))
            .collect(),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| (key, map_fractions(item, convert)))
                .collect(),
        ),
        other => other,
    }
}

/// A stored document as Java's default `readTree` holds it: fractions become doubles.
pub fn as_doubles(value: Value) -> Value {
    map_fractions(value, &|text| {
        serde_json::from_str(&java_double(text.parse().ok()?)).ok()
    })
}

/// A stored document read with `USE_BIG_DECIMAL_FOR_FLOATS`: exact, trailing zeros removed.
pub fn as_big_decimals(value: Value) -> Value {
    map_fractions(value, &|text| {
        Some(num(&Dec::parse(text)?.strip_trailing_zeros()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_follows_java() {
        let value = Value::Array(vec![num(&Dec::lit("1E-8")), num(&Dec::lit("30.00"))]);
        assert_eq!(compact(&value), "[1E-8,30.00]");
        assert_eq!(pretty(&value), "[ 1E-8, 30.00 ]");
        assert_eq!(java_double(30.0), "30.0");
        assert_eq!(java_double(1.0e7), "1.0E7");
        assert_eq!(java_double(0.0001), "1.0E-4");
    }
}
