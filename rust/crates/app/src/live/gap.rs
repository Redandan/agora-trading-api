//! `KlineGapDetector`, run at minute 1 of each hour as `HourlyOrchestrator` does: the
//! OKX series of the last 25 hours are compared with `md_kline` and holes are filled from
//! the public candle endpoints.

use std::collections::{BTreeMap, HashSet};

use agora_adapters::market::{self, ClosedBar};
use agora_core::dra::MAX_CATCH_UP_BARS;
use agora_notify::Kind;
use agora_trade::stamp;
use chrono::{NaiveDateTime, TimeDelta, Timelike};

use super::{insert_bar, Core, Series, HOURLY};

pub(super) fn next_run(now: NaiveDateTime) -> NaiveDateTime {
    let this_hour = align(now, TimeDelta::hours(1)) + TimeDelta::minutes(1);
    if this_hour > now {
        this_hour
    } else {
        this_hour + TimeDelta::hours(1)
    }
}

/// `alignToInterval` for intervals shorter than a day.
fn align(at: NaiveDateTime, step: TimeDelta) -> NaiveDateTime {
    let midnight = at.date().and_time(chrono::NaiveTime::MIN);
    let seconds = i64::from(at.num_seconds_from_midnight());
    midnight + TimeDelta::seconds(seconds - seconds % step.num_seconds().max(1))
}

/// The catalog only asks OKX for hours.
fn expected(start: NaiveDateTime, end: NaiveDateTime, now: NaiveDateTime) -> Vec<NaiveDateTime> {
    let step = TimeDelta::hours(1);
    let mut cursor = align(start, step);
    if cursor < start {
        cursor += step;
    }
    let mut bars = Vec::new();
    while cursor <= end && cursor + step <= now {
        bars.push(cursor);
        cursor += step;
    }
    bars
}

/// Every failure to fetch is only logged and reads as "nothing returned".
async fn fetch(
    core: &Core,
    series: Series,
    start: NaiveDateTime,
    end: NaiveDateTime,
) -> Vec<ClosedBar> {
    for endpoint in ["candles", "history-candles"] {
        let answer = market::okx_candles(
            &core.http,
            &core.settings.okx_public_url,
            endpoint,
            series.symbol,
            series.interval,
            start,
            end,
        )
        .await;
        match answer {
            Ok(bars) if !bars.is_empty() => return bars,
            Ok(_) => {}
            Err(error) => tracing::warn!("[KlineGap] OKX {endpoint} failed: {error}"),
        }
    }
    Vec::new()
}

/// The bars inserted into one series. A database failure ends the run; rows already
/// committed have been queued for the lanes.
async fn fill(
    core: &Core,
    series: Series,
    start: NaiveDateTime,
    end: NaiveDateTime,
    now: NaiveDateTime,
) -> Result<usize, sqlx::Error> {
    let existing: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT /*+ SET_VAR(use_secondary_engine=OFF) */ CAST(CAST(open_time AS CHAR) AS BINARY) \
         FROM md_kline WHERE symbol = ? AND interval_code = ? AND source = ? \
         AND open_time BETWEEN ? AND ?",
    )
    .bind(series.symbol)
    .bind(series.interval)
    .bind(series.source)
    .bind(stamp(start))
    .bind(stamp(end))
    .fetch_all(core.store.pool())
    .await?;
    let existing: HashSet<NaiveDateTime> = existing
        .iter()
        .filter_map(|text| {
            let text = String::from_utf8_lossy(text);
            NaiveDateTime::parse_from_str(&text, "%Y-%m-%d %H:%M:%S%.f").ok()
        })
        .collect();
    let missing: HashSet<NaiveDateTime> = expected(start, end, now)
        .into_iter()
        .filter(|open| !existing.contains(open))
        .collect();
    if missing.is_empty() {
        return Ok(0);
    }
    tracing::warn!("[KlineGap] {series:?} missing {} bars", missing.len());
    let found: BTreeMap<NaiveDateTime, ClosedBar> = fetch(core, series, start, end)
        .await
        .into_iter()
        .filter(|bar| missing.contains(&bar.open_time))
        .map(|bar| (bar.open_time, bar))
        .collect();
    let mut inserted = 0;
    for bar in found.into_values() {
        if insert_bar(&core.store, &bar).await? {
            inserted += 1;
            core.queue(series, bar);
        }
    }
    tracing::info!("[KlineGap] {series:?} backfilled {inserted} bars");
    Ok(inserted)
}

/// `now` is UTC.
pub(super) async fn detect_and_backfill(
    core: &Core,
    now: NaiveDateTime,
) -> Result<usize, sqlx::Error> {
    // Only the OKX requirements of the catalog, whatever the provider allowlist says.
    if !core.queues.contains_key(&HOURLY) || !core.lock.held().await {
        return Ok(0);
    }
    let end = align(now, TimeDelta::hours(1)) - TimeDelta::hours(1);
    let mut start = end - TimeDelta::hours(25);
    // Java looks back 25 hours only, so a longer outage leaves a hole the DRA lane can
    // never cross. Bars this old are stale and can order nothing.
    match core.dra.last_processed_bar().await {
        Ok(Some(last)) => {
            let next = last + TimeDelta::hours(1);
            if next < start && end - next < TimeDelta::hours(MAX_CATCH_UP_BARS as i64) {
                start = next;
            }
        }
        Ok(None) => {}
        Err(error) => tracing::warn!("[KlineGap] DRA state unavailable: {error}"),
    }
    let total = fill(core, HOURLY, start, end, now).await?;
    // One or two bars are the usual stream delay.
    if total >= 3 {
        let series = format!("{}@{}: +{total} bars", HOURLY.symbol, HOURLY.interval);
        core.alert(
            Kind::GapBackfill,
            format!("gap:{}", stamp(now)),
            agora_notify::render::gap_backfill(total, &[series]),
        );
    }
    Ok(total)
}

#[cfg(test)]
mod unit {
    use super::*;

    fn at(hour: u32, minute: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 3, 10)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    #[test]
    fn the_scan_runs_at_minute_one() {
        assert_eq!(next_run(at(5, 0)), at(5, 1));
        assert_eq!(next_run(at(5, 1)), at(6, 1));
        assert_eq!(next_run(at(5, 59)), at(6, 1));
    }

    #[test]
    fn only_closed_hours_are_expected() {
        let bars = expected(at(2, 0), at(4, 0), at(4, 30));
        assert_eq!(bars, [at(2, 0), at(3, 0)]);
        assert_eq!(align(at(7, 45), TimeDelta::hours(4)), at(4, 0));
    }
}
