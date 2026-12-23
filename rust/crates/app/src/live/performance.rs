//! `SpotPerformanceObservationService`: after a fresh OKX hour, one recorded-basis
//! observation per owner in `bt_decision_audit`, which the performance report reads.

use agora_adapters::db::Kline;
use agora_core::dec::{Dec, Rounding};
use agora_core::position::Position;
use agora_core::time::java_local;
use agora_trade::{stamp, Store};
use chrono::{NaiveDateTime, TimeDelta, Timelike};
use serde_json::{json, Value};
use sqlx::Row;

use super::Settings;
use crate::text::{compact, num};

const EVENT: &str = "SPOT_PERFORMANCE_V1";
const BASIS: &str = "RECORDED_COST_UNVERIFIED_FEES_EXCLUDES_EXIT_COST";

fn fresh(bar: &Kline, now: NaiveDateTime) -> bool {
    let (Some(open), Some(close)) = (bar.open_time, bar.close_time) else {
        return false;
    };
    bar.symbol == "BTCUSDT"
        && bar.source == "okx"
        && bar.interval_code == "1h"
        && open.minute() == 0
        && open.second() == 0
        && open.nanosecond() == 0
        && open + TimeDelta::hours(1) == close
        && close <= now
        && close >= now - TimeDelta::minutes(2)
        && bar.close.is_positive()
}

struct Lot {
    side: Option<String>,
    filter_reason: Option<String>,
    auto_traded: Option<bool>,
    exited: bool,
    realized: Option<Dec>,
    entry: Option<Dec>,
    quantity: Option<Dec>,
    created: Option<NaiveDateTime>,
}

async fn lots(store: &Store, strategy: i64) -> Result<Vec<Lot>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT CAST(side AS BINARY), CAST(filter_reason AS BINARY), \
         CAST(CAST(auto_traded+0 AS CHAR) AS BINARY), CAST(CAST(exit_time AS CHAR) AS BINARY), \
         CAST(CAST(realized_pnl AS CHAR) AS BINARY), \
         CAST(CAST(entry_price AS CHAR) AS BINARY), CAST(CAST(traded_qty AS CHAR) AS BINARY), \
         CAST(CAST(created_at AS CHAR) AS BINARY) \
         FROM bt_live_signal WHERE strategy_id = ? AND symbol = 'BTCUSDT' ORDER BY id",
    )
    .bind(strategy)
    .fetch_all(store.pool())
    .await?;
    rows.iter()
        .map(|row| {
            let text = |index: usize| -> Result<Option<String>, sqlx::Error> {
                let bytes: Option<Vec<u8>> = row.try_get_unchecked(index)?;
                Ok(bytes.map(|b| String::from_utf8_lossy(&b).into_owned()))
            };
            let dec = |index| Ok::<_, sqlx::Error>(text(index)?.and_then(|t| Dec::parse(&t)));
            Ok(Lot {
                side: text(0)?,
                filter_reason: text(1)?,
                auto_traded: text(2)?.map(|value| value != "0"),
                exited: text(3)?.is_some(),
                realized: dec(4)?,
                entry: dec(5)?,
                quantity: dec(6)?,
                created: text(7)?
                    .and_then(|t| NaiveDateTime::parse_from_str(&t, "%Y-%m-%d %H:%M:%S%.f").ok()),
            })
        })
        .collect()
}

/// `SpotPerformancePolicy#snapshot`.
fn snapshot(
    owner: &str,
    lots: &[Lot],
    capital: &Dec,
    bar: &Kline,
    close_time: NaiveDateTime,
    now: NaiveDateTime,
) -> Value {
    let zero = Dec::zero();
    let (mut cost, mut quantity, mut realized) = (zero.clone(), zero.clone(), zero);
    let (mut open, mut closed, mut unresolved) = (0, 0, 0);
    let mut complete = capital.is_positive();
    let mut oldest: Option<NaiveDateTime> = None;
    let mut age_complete = true;
    for lot in lots {
        let position = Position {
            filter_reason: lot.filter_reason.as_deref(),
            auto_traded: lot.auto_traded,
            exited: lot.exited,
        };
        if lot.side.as_deref() == Some("SHORT") || position.economic_owner() != owner {
            continue;
        }
        if position.execution_unresolved() || lot.auto_traded != Some(true) {
            if !lot.exited {
                unresolved += 1;
            }
            continue;
        }
        if let Some(pnl) = &lot.realized {
            realized = realized.add(pnl);
        }
        if lot.exited {
            closed += 1;
            complete &= lot.realized.is_some();
            continue;
        }
        open += 1;
        match (&lot.entry, &lot.quantity) {
            (Some(entry), Some(held)) if entry.is_positive() && held.is_positive() => {
                cost = cost.add(&entry.mul(held));
                quantity = quantity.add(held);
            }
            _ => complete = false,
        }
        match lot.created.filter(|created| *created <= now) {
            None => age_complete = false,
            Some(created) => oldest = Some(oldest.map_or(created, |o| o.min(created))),
        }
    }
    let observed = complete && unresolved == 0;
    let age = oldest
        .filter(|_| age_complete)
        .map(|oldest| (now - oldest).num_hours());
    let mut out = json!({
        "schema": EVENT,
        "owner": owner,
        "basis": BASIS,
        "markSource": "okx:BTCUSDT:1h:CLOSE",
        "markTimeUtc": java_local(close_time),
        "observedAtUtc": now.format("%Y-%m-%dT%H:%M:%S%.f").to_string(),
        "referenceCapitalUsdt": num(capital),
        "markPrice": num(&bar.close),
        "openLots": open,
        "closedLots": closed,
        "unresolvedReservations": unresolved,
        "status": if observed { "OBSERVED" } else { "MISSING_PROOF" },
        "holdingAgeBasis": "DATABASE_RECORD_CREATION_NOT_PROVIDER_FILL_TIME",
        "oldestOpenAgeHours": age,
    });
    if observed {
        let unrealized = quantity.mul(&bar.close).sub(&cost);
        let total = realized.add(&unrealized);
        out["recordedOpenCostUsdt"] = num(&cost);
        out["recordedRealizedPnlUsdt"] = num(&realized);
        out["unrealizedBeforeExitCostsUsdt"] = num(&unrealized);
        out["totalBeforeExitCostsUsdt"] = num(&total);
        out["referenceEquityUsdt"] = num(&capital.add(&total));
        if let Some(utilization) = cost.div(capital, 12, Rounding::HalfUp) {
            out["capitalUtilization"] = num(&utilization);
        }
    }
    out
}

async fn observe(
    store: &Store,
    owner: &str,
    strategy: i64,
    capital: &Dec,
    mode: &str,
    bar: &Kline,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    let (Some(open), Some(close)) = (bar.open_time, bar.close_time) else {
        return Ok(());
    };
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT CAST(1 AS SIGNED) FROM bt_decision_audit WHERE strategy_id = ? \
         AND symbol = 'BTCUSDT' AND interval_code = '1h' AND bar_open_time = ? \
         AND event_type = ? LIMIT 1",
    )
    .bind(strategy)
    .bind(stamp(open))
    .bind(EVENT)
    .fetch_optional(store.pool())
    .await?;
    if exists.is_some() {
        return Ok(());
    }
    let rows = lots(store, strategy).await?;
    let mut context = snapshot(owner, &rows, capital, bar, close, now);
    context["configuredMode"] = json!(mode);
    sqlx::query(
        "INSERT INTO bt_decision_audit (event_time, strategy_id, symbol, interval_code, \
         bar_open_time, event_type, outcome, reason, context_json) \
         VALUES (?, ?, 'BTCUSDT', '1h', ?, ?, 'INFO', ?, ?)",
    )
    .bind(stamp(now))
    .bind(strategy)
    .bind(stamp(open))
    .bind(EVENT)
    .bind(BASIS)
    .bind(compact(&context))
    .execute(store.pool())
    .await?;
    Ok(())
}

pub(super) async fn after_closed_bar(
    store: &Store,
    settings: &Settings,
    bar: &Kline,
    now: NaiveDateTime,
) {
    if !fresh(bar, now) {
        return;
    }
    let dra_mode = match settings.dra.mode {
        agora_lane_dra::Mode::Off => "OFF",
        agora_lane_dra::Mode::Shadow => "SHADOW",
        agora_lane_dra::Mode::Live => "LIVE",
    };
    let tv_mode = if settings.tv.live() {
        "LIVE"
    } else {
        "NOT_LIVE"
    };
    let result = async {
        observe(
            store,
            "DRA_V1",
            -10001,
            &settings.dra.max_live_exposure_usdt,
            dra_mode,
            bar,
            now,
        )
        .await?;
        observe(
            store,
            "TV509",
            485,
            &settings.tv.btc_base_max_exposure_usdt,
            tv_mode,
            bar,
            now,
        )
        .await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!("[SpotPerformance] observation unavailable: {error}");
    }
}
