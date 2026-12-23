//! The subset of `java.math.BigDecimal` the service uses, with identical scale,
//! rounding and string behaviour. Scale is significant: it reaches the DRA state hash
//! and the order sizes sent to OKX.

use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use num_traits::{Signed, Zero};
use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Debug)]
pub struct Dec {
    unscaled: BigInt,
    scale: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    HalfUp,
    Down,
    Ceiling,
    Floor,
}

fn pow10(exponent: i64) -> BigInt {
    num_traits::pow(BigInt::from(10), exponent as usize)
}

/// `numerator / denominator` rounded to an integer.
fn divide_rounded(numerator: BigInt, denominator: BigInt, rounding: Rounding) -> BigInt {
    let (quotient, remainder) = numerator.div_rem(&denominator);
    if remainder.is_zero() {
        return quotient;
    }
    let positive = (numerator.sign() == Sign::Minus) == (denominator.sign() == Sign::Minus);
    let away = match rounding {
        Rounding::Down => false,
        Rounding::Ceiling => positive,
        Rounding::Floor => !positive,
        Rounding::HalfUp => remainder.abs() * 2 >= denominator.abs(),
    };
    match (away, positive) {
        (false, _) => quotient,
        (true, true) => quotient + 1,
        (true, false) => quotient - 1,
    }
}

impl Dec {
    pub fn zero() -> Self {
        Self::int(0)
    }

    pub fn int(value: i64) -> Self {
        Self {
            unscaled: BigInt::from(value),
            scale: 0,
        }
    }

    /// `new BigDecimal(String)`.
    pub fn parse(text: &str) -> Option<Self> {
        let (mantissa, exponent) = match text.find(['e', 'E']) {
            Some(i) => (&text[..i], text[i + 1..].parse::<i64>().ok()?),
            None => (text, 0),
        };
        let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let unsigned = integer.strip_prefix(['-', '+']).unwrap_or(integer);
        if unsigned.is_empty() && fraction.is_empty()
            || !unsigned
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let unscaled = format!("{integer}{fraction}").parse::<BigInt>().ok()?;
        Some(Self {
            unscaled,
            scale: fraction.len() as i64 - exponent,
        })
    }

    /// Parses a literal that is known to be valid.
    pub fn lit(text: &str) -> Self {
        Self::parse(text).unwrap_or_else(|| panic!("invalid decimal literal {text}"))
    }

    pub fn scale(&self) -> i64 {
        self.scale
    }

    pub fn signum(&self) -> i32 {
        match self.unscaled.sign() {
            Sign::Minus => -1,
            Sign::NoSign => 0,
            Sign::Plus => 1,
        }
    }

    pub fn is_positive(&self) -> bool {
        self.signum() > 0
    }

    pub fn is_negative(&self) -> bool {
        self.signum() < 0
    }

    fn at_scale(&self, scale: i64) -> BigInt {
        &self.unscaled * pow10(scale - self.scale)
    }

    pub fn add(&self, other: &Self) -> Self {
        let scale = self.scale.max(other.scale);
        Self {
            unscaled: self.at_scale(scale) + other.at_scale(scale),
            scale,
        }
    }

    pub fn sub(&self, other: &Self) -> Self {
        let scale = self.scale.max(other.scale);
        Self {
            unscaled: self.at_scale(scale) - other.at_scale(scale),
            scale,
        }
    }

    pub fn mul(&self, other: &Self) -> Self {
        Self {
            unscaled: &self.unscaled * &other.unscaled,
            scale: self.scale + other.scale,
        }
    }

    /// `divide(divisor, scale, roundingMode)`. Returns `None` on division by zero.
    pub fn div(&self, divisor: &Self, scale: i64, rounding: Rounding) -> Option<Self> {
        if divisor.unscaled.is_zero() {
            return None;
        }
        let shift = scale - self.scale + divisor.scale;
        let (numerator, denominator) = if shift >= 0 {
            (&self.unscaled * pow10(shift), divisor.unscaled.clone())
        } else {
            (self.unscaled.clone(), &divisor.unscaled * pow10(-shift))
        };
        Some(Self {
            unscaled: divide_rounded(numerator, denominator, rounding),
            scale,
        })
    }

    pub fn set_scale(&self, scale: i64, rounding: Rounding) -> Self {
        let unscaled = if scale >= self.scale {
            self.at_scale(scale)
        } else {
            divide_rounded(self.unscaled.clone(), pow10(self.scale - scale), rounding)
        };
        Self { unscaled, scale }
    }

    pub fn strip_trailing_zeros(&self) -> Self {
        if self.unscaled.is_zero() {
            return Self::zero();
        }
        let mut value = self.clone();
        let ten = BigInt::from(10);
        loop {
            let (quotient, remainder) = value.unscaled.div_rem(&ten);
            if !remainder.is_zero() {
                return value;
            }
            value = Self {
                unscaled: quotient,
                scale: value.scale - 1,
            };
        }
    }

    /// Java `max`: keeps `self` when the two are numerically equal.
    pub fn max<'a>(&'a self, other: &'a Self) -> &'a Self {
        if self.compare(other) == Ordering::Less {
            other
        } else {
            self
        }
    }

    /// Java `min`: keeps `self` when the two are numerically equal.
    pub fn min<'a>(&'a self, other: &'a Self) -> &'a Self {
        if self.compare(other) == Ordering::Greater {
            other
        } else {
            self
        }
    }

    pub fn abs(&self) -> Self {
        Self {
            unscaled: self.unscaled.abs(),
            scale: self.scale,
        }
    }

    /// Numeric comparison (`compareTo`), ignoring scale.
    pub fn compare(&self, other: &Self) -> Ordering {
        let scale = self.scale.max(other.scale);
        self.at_scale(scale).cmp(&other.at_scale(scale))
    }

    pub fn to_f64(&self) -> f64 {
        // Rust parses decimal text with correct rounding, like BigDecimal#doubleValue.
        self.to_string()
            .parse()
            .expect("decimal text is a valid float")
    }

    pub fn to_plain_string(&self) -> String {
        let digits = self.unscaled.magnitude().to_string();
        let sign = if self.signum() < 0 { "-" } else { "" };
        if self.scale <= 0 {
            let zeros = if self.unscaled.is_zero() {
                0
            } else {
                -self.scale
            };
            return format!("{sign}{digits}{}", "0".repeat(zeros as usize));
        }
        let scale = self.scale as usize;
        let padded = format!(
            "{}{digits}",
            "0".repeat((scale + 1).saturating_sub(digits.len()))
        );
        let (integer, fraction) = padded.split_at(padded.len() - scale);
        format!("{sign}{integer}.{fraction}")
    }
}

/// `BigDecimal#toString`, which switches to scientific notation for small or negative scales.
impl fmt::Display for Dec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.unscaled.magnitude().to_string();
        let adjusted = digits.len() as i64 - 1 - self.scale;
        if self.scale >= 0 && adjusted >= -6 {
            return f.write_str(&self.to_plain_string());
        }
        let sign = if self.signum() < 0 { "-" } else { "" };
        let (first, rest) = digits.split_at(1);
        let point = if rest.is_empty() { "" } else { "." };
        let plus = if adjusted >= 0 { "+" } else { "" };
        write!(f, "{sign}{first}{point}{rest}E{plus}{adjusted}")
    }
}

/// Equality is numeric. Compare `to_string()` where scale matters.
impl PartialEq for Dec {
    fn eq(&self, other: &Self) -> bool {
        self.compare(other) == Ordering::Equal
    }
}

impl Eq for Dec {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_follow_java() {
        for (input, text, plain) in [
            ("0E-8", "0E-8", "0.00000000"),
            ("0.000001", "0.000001", "0.000001"),
            ("0.0000001", "1E-7", "0.0000001"),
            ("-12.3400", "-12.3400", "-12.3400"),
            ("1E+1", "1E+1", "10"),
            ("0", "0", "0"),
        ] {
            let value = Dec::lit(input);
            assert_eq!(value.to_string(), text);
            assert_eq!(value.to_plain_string(), plain);
        }
        assert_eq!(Dec::lit("10").strip_trailing_zeros().to_string(), "1E+1");
        assert!(Dec::parse("abc").is_none());
        assert!(Dec::parse("").is_none());
    }

    #[test]
    fn rounding_modes_handle_both_signs() {
        let cases = [
            ("2.5", Rounding::HalfUp, "3"),
            ("-2.5", Rounding::HalfUp, "-3"),
            ("-2.5", Rounding::Down, "-2"),
            ("-2.1", Rounding::Floor, "-3"),
            ("-2.9", Rounding::Ceiling, "-2"),
            ("2.1", Rounding::Ceiling, "3"),
        ];
        for (input, rounding, expected) in cases {
            assert_eq!(
                Dec::lit(input).set_scale(0, rounding).to_string(),
                expected,
                "{input} {rounding:?}"
            );
        }
        assert!(Dec::int(1).div(&Dec::zero(), 2, Rounding::Down).is_none());
    }
}
