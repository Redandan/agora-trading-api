//! Forward tests on paper of three rules: holding BTC or nothing while USDT supply is above
//! where it was 30 days ago, or while BTC closes above its 150 day average; and long above
//! the 50 day average, short below it. They place no order. Each day's decision and price
//! are appended as they were seen, so later revisions of the source cannot change them.

use std::io::Write;
use std::path::Path;

use chrono::{Datelike, NaiveDate};

pub const DAYS: i64 = 30;
pub const USDT_RULE: &str = "USDT 30 日規則";
pub const AVERAGE_DAYS: usize = 150;
pub const AVERAGE_RULE: &str = "150 日均線規則";
pub const SHORT_AVERAGE_DAYS: usize = 50;
pub const LONG_SHORT_RULE: &str = "50 日均線多空規則";
/// Assumed yearly cost of holding a short, as in the backtest.
const SHORT_CARRY: f64 = 0.10;
/// Fee and slippage for each change of position, as in the backtest.
const COST: f64 = 0.0015;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Entry {
    pub date: NaiveDate,
    pub invested: bool,
    pub price: f64,
}

/// A signal of zero, such as an unchanged supply, keeps the position.
fn decide(previous: bool, change: f64) -> bool {
    if change == 0.0 {
        previous
    } else {
        change > 0.0
    }
}

/// Percent gained by the rule and by holding since the first entry.
fn result(entries: &[Entry]) -> (f64, f64) {
    let mut rule = 1.0;
    for pair in entries.windows(2) {
        if pair[0].invested {
            rule *= pair[1].price / pair[0].price;
        }
        if pair[0].invested != pair[1].invested {
            rule *= 1.0 - COST;
        }
    }
    let hold = match (entries.first(), entries.last()) {
        (Some(first), Some(last)) => last.price / first.price,
        _ => 1.0,
    };
    ((rule - 1.0) * 100.0, (hold - 1.0) * 100.0)
}

/// Percent gained at 1x by being long while invested and short otherwise. A position is
/// sized when opened; changing sides pays to close and to open.
fn long_short(entries: &[Entry]) -> f64 {
    let Some(&first) = entries.first() else {
        return 0.0;
    };
    let (mut opened, mut base, mut value) = (first, 1.0_f64, 1.0_f64);
    for entry in &entries[1..] {
        let moved = entry.price / opened.price - 1.0;
        value = if opened.invested {
            base * (1.0 + moved)
        } else {
            let years = (entry.date - opened.date).num_days() as f64 / 365.0;
            (base * (1.0 - moved - SHORT_CARRY * years)).max(0.0)
        };
        if entry.invested != opened.invested {
            value *= (1.0 - COST) * (1.0 - COST);
            (opened, base) = (*entry, value);
        }
    }
    (value - 1.0) * 100.0
}

fn read(path: &Path) -> std::io::Result<Vec<Entry>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    text.lines()
        .map(|line| {
            let mut fields = line.split('\t');
            let entry = (|| {
                Some(Entry {
                    date: fields.next()?.parse().ok()?,
                    invested: fields.next()? == "1",
                    price: fields.next()?.parse().ok()?,
                })
            })();
            entry.ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "unreadable line")
            })
        })
        .collect()
}

fn append(path: &Path, entry: Entry, change: f64) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(
        file,
        "{}\t{}\t{}\t{change:.4}",
        entry.date,
        u8::from(entry.invested),
        entry.price
    )
}

/// Percent the newest close is above the average of the last `days`, itself included, as
/// in the backtest. `None` until there are that many.
pub fn above_average(closes: &[f64], days: usize) -> Option<f64> {
    let start = closes.len().checked_sub(days)?;
    let average = closes[start..].iter().sum::<f64>() / days as f64;
    Some((closes.last()? / average - 1.0) * 100.0)
}

/// The daily summary's line for one rule. Today's entry is added once, when both its signal
/// (percent; above zero holds) and a current price are known.
pub fn line(
    path: &Path,
    rule: &str,
    today: NaiveDate,
    change: Option<f64>,
    price: Option<f64>,
) -> String {
    let mut entries = match read(path) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!("[Paper] record unavailable: {error}");
            return format!("{rule}（紙上）：紀錄讀不到");
        }
    };
    let previous = entries.last().copied();
    let recorded = previous.is_some_and(|entry| entry.date >= today);
    if let (false, Some(change), Some(price)) = (recorded, change, price) {
        let entry = Entry {
            date: today,
            invested: decide(previous.is_some_and(|entry| entry.invested), change),
            price,
        };
        match append(path, entry, change) {
            Ok(()) => entries.push(entry),
            Err(error) => tracing::warn!("[Paper] record not written: {error}"),
        }
    }
    let (Some(first), Some(last)) = (entries.first().copied(), entries.last().copied()) else {
        return format!("{rule}（紙上）：資料不足，尚未開始");
    };
    let shorts = rule == LONG_SHORT_RULE;
    let before = entries.iter().rev().nth(1).map(|entry| entry.invested);
    let position = match (before, last.invested) {
        (Some(false), true) if shorts => "今天轉為做多",
        (Some(true), false) if shorts => "今天轉為做空",
        (_, true) if shorts => "做多",
        (_, false) if shorts => "做空",
        (Some(false), true) => "今天轉為持有",
        (Some(true), false) => "今天轉為空手",
        (_, true) => "持有",
        (_, false) => "空手",
    };
    // A day that could not be recorded must not read as today's state.
    let position = if last.date == today {
        position.to_string()
    } else {
        format!("{}/{} 之後無資料", last.date.month(), last.date.day())
    };
    let (mut gained, hold) = result(&entries);
    if shorts {
        gained = long_short(&entries);
    }
    format!(
        "{rule}（紙上）：{position}｜{}/{} 起 {gained:+.1}%，持有 {hold:+.1}%",
        first.date.month(),
        first.date.day()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2027, 1, day).unwrap()
    }

    #[test]
    fn the_record_grows_once_a_day_and_compares_with_holding() {
        let path = std::env::temp_dir().join(format!("usdt30-paper-{}.tsv", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(line(&path, USDT_RULE, day(1), None, Some(100.0)).contains("尚未開始"));
        assert_eq!(
            line(&path, USDT_RULE, day(1), Some(-1.0), Some(100.0)),
            "USDT 30 日規則（紙上）：空手｜1/1 起 +0.0%，持有 +0.0%"
        );
        // Out of BTC: the fall is missed.
        assert_eq!(
            line(&path, USDT_RULE, day(2), Some(1.0), Some(80.0)),
            "USDT 30 日規則（紙上）：今天轉為持有｜1/1 起 -0.1%，持有 -20.0%"
        );
        // A second call the same day changes nothing.
        assert_eq!(
            line(&path, USDT_RULE, day(2), Some(-1.0), Some(50.0)),
            "USDT 30 日規則（紙上）：今天轉為持有｜1/1 起 -0.1%，持有 -20.0%"
        );
        assert_eq!(
            line(&path, USDT_RULE, day(3), Some(0.0), Some(88.0)),
            "USDT 30 日規則（紙上）：持有｜1/1 起 +9.8%，持有 -12.0%"
        );
        assert!(line(&path, USDT_RULE, day(4), None, None).contains("1/3 之後無資料"));
        std::fs::write(&path, "broken\n").unwrap();
        assert!(line(&path, USDT_RULE, day(5), Some(1.0), Some(90.0)).contains("紀錄讀不到"));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_long_short_rule_gains_when_the_price_falls_while_short() {
        let path = std::env::temp_dir().join(format!("ma50ls-paper-{}.tsv", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let show =
            |d, signal, price| line(&path, LONG_SHORT_RULE, day(d), Some(signal), Some(price));
        assert!(show(1, -1.0, 100.0).contains("：做空｜"));
        // Down 20% while short, less one day of carry.
        assert!(show(2, -1.0, 80.0).contains("+20.0%，持有 -20.0%"));
        // Turning long pays both sides of the change.
        let turned = show(3, 1.0, 80.0);
        assert!(
            turned.contains("今天轉為做多") && turned.contains("+19.6%"),
            "{turned}"
        );
        assert!(show(4, 1.0, 88.0).contains("+31.5%，持有 -12.0%"));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_average_needs_all_its_days() {
        assert_eq!(above_average(&[1.0; 149], AVERAGE_DAYS), None);
        assert_eq!(above_average(&[1.0; 150], AVERAGE_DAYS), Some(0.0));
        // Older closes do not count.
        let mut closes = vec![100.0; 10];
        closes.extend([1.0; 149]);
        closes.push(2.0);
        assert!(above_average(&closes, AVERAGE_DAYS).unwrap() > 0.0);
    }
}
