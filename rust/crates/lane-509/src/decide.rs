//! `LocalTradingViewSignalEvaluator` without its writes: the signal of a closed bar, the
//! intents and the `SIGNAL_EVAL` rows. Only SELECTs are issued.

use agora_core::dec::Dec;
use agora_core::owner509::{self, Intent, Series};
use chrono::{NaiveDateTime, TimeDelta};
use serde_json::Value;
use sqlx::mysql::MySqlRow;
use sqlx::{MySqlPool, Row};

use crate::audit::AuditRecord;
use crate::config::Config;
use crate::messages::{self, Plan};
use crate::text::{dec, float, local, put, Context};
use crate::{contract, Bar, Error};

const PINE_SOURCE_SHA256: &str = "e144024f8972b2b624bfc05888cdb0fac52feb17c9376f647aa9517ef6de0715";
const REPLAY_START: &str = "2017-08-17T00:00";
const SIGNAL_SOURCE: &str = "LOCAL_TRADINGVIEW";
/// Production strategy 485 is `SCORE_BUY_V2`, which Java's `ScoreBuyV2Strategy` hands to
/// the same implementation as `SCORE_BUY`. The stored text is what the audit rows carry.
const STRATEGY_TYPES: [&str; 2] = ["SCORE_BUY", "SCORE_BUY_V2"];
const NO_BUY_REASON: &str = "LOCAL_TRADINGVIEW_NO_CURRENT_BUY_CANDIDATE";

#[derive(Clone, Debug)]
pub struct BarDecision {
    pub bar: Bar,
    /// Empty means HOLD.
    pub intents: Vec<Intent>,
    /// The strategy details in Java's insertion order.
    pub details: Context,
}

/// What Java hands to the live adapter.
#[derive(Clone, Debug)]
pub struct LiveInput {
    pub strategy_id: i64,
    pub bar: Bar,
    pub source: String,
    /// Empty when the replay history is incomplete.
    pub intents: Vec<Intent>,
    pub details: Context,
}

/// A `SIGNAL_EVAL` row and the in-process key Java deduplicates it by for 24 hours.
#[derive(Clone, Debug)]
pub struct SignalAudit {
    pub key: String,
    pub record: AuditRecord,
}

#[derive(Clone, Debug, Default)]
pub struct Decision {
    /// Why the bar is not evaluated at all.
    pub skipped: Option<&'static str>,
    /// The catch-up bars and the event bar, oldest first.
    pub bars: Vec<BarDecision>,
    pub live: Option<LiveInput>,
    /// Written after the live path returns.
    pub audits: Vec<SignalAudit>,
    /// Java stops writing audit rows at this failure.
    pub audit_error: Option<String>,
}

fn skipped(reason: &'static str) -> Decision {
    Decision {
        skipped: Some(reason),
        ..Decision::default()
    }
}

fn has_text(value: &str) -> bool {
    !value.trim().is_empty()
}

fn normalize_symbol(raw: &str) -> String {
    if !has_text(raw) {
        return String::new();
    }
    let mut value = raw.trim().to_uppercase();
    if let Some(colon) = value.rfind(':') {
        if colon + 1 < value.len() {
            value = value[colon + 1..].to_string();
        }
    }
    value.replace(['-', '/', '_'], "")
}

fn normalize_interval(raw: &str) -> String {
    if !has_text(raw) {
        return String::new();
    }
    let value = raw.trim().to_uppercase();
    if value == "D" {
        return "1d".into();
    }
    if value.len() > 1 && (value.ends_with('D') || value.ends_with('H')) {
        return value.to_lowercase();
    }
    if value.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(minutes) = value.parse::<i64>() {
            return if minutes >= 1440 && minutes % 1440 == 0 {
                format!("{}d", minutes / 1440)
            } else if minutes >= 60 && minutes % 60 == 0 {
                format!("{}h", minutes / 60)
            } else {
                format!("{minutes}m")
            };
        }
    }
    value.to_lowercase()
}

fn normalize_source(raw: &str) -> String {
    raw.trim().to_lowercase()
}

fn allowed(value: &str, csv: &str, as_symbol: bool) -> bool {
    if !has_text(csv) {
        return true;
    }
    if !has_text(value) {
        return false;
    }
    let normalize = |token: &str| {
        if as_symbol {
            normalize_symbol(token)
        } else {
            token.trim().to_lowercase()
        }
    };
    let wanted = normalize(value);
    csv.split(',')
        .map(normalize)
        .any(|token| has_text(&token) && token == wanted)
}

const KLINE: &str = "SELECT /*+ SET_VAR(use_secondary_engine=OFF) */ \
    CAST(symbol AS CHAR) AS symbol, CAST(interval_code AS CHAR) AS interval_code, \
    CAST(source AS CHAR) AS source, CAST(open_time AS CHAR) AS open_time, \
    CAST(close_time AS CHAR) AS close_time, CAST(high_price AS CHAR) AS high_price, \
    CAST(low_price AS CHAR) AS low_price, CAST(close_price AS CHAR) AS close_price, \
    CAST(volume AS CHAR) AS volume FROM md_kline WHERE symbol = ? AND interval_code = ?";

pub(crate) fn column(row: &MySqlRow, name: &'static str) -> Result<Option<String>, Error> {
    // Casts may arrive flagged as binary, depending on the collation.
    let bytes: Option<Vec<u8>> = row.try_get_unchecked(name)?;
    bytes
        .map(|value| {
            String::from_utf8(value).map_err(|_| Error::rule(format!("unreadable column {name}")))
        })
        .transpose()
}

fn required(row: &MySqlRow, name: &'static str) -> Result<String, Error> {
    column(row, name)?.ok_or_else(|| Error::rule(format!("unreadable column {name}")))
}

fn decimal(row: &MySqlRow, name: &'static str) -> Result<Dec, Error> {
    Dec::parse(&required(row, name)?)
        .ok_or_else(|| Error::rule(format!("unreadable column {name}")))
}

fn moment(row: &MySqlRow, name: &'static str) -> Result<NaiveDateTime, Error> {
    NaiveDateTime::parse_from_str(&required(row, name)?, "%Y-%m-%d %H:%M:%S%.f")
        .map_err(|_| Error::rule(format!("unreadable column {name}")))
}

fn bar_row(row: &MySqlRow) -> Result<Bar, Error> {
    Ok(Bar {
        symbol: required(row, "symbol")?,
        interval_code: required(row, "interval_code")?,
        source: required(row, "source")?,
        open_time: moment(row, "open_time")?,
        close_time: moment(row, "close_time")?,
        high: decimal(row, "high_price")?,
        low: decimal(row, "low_price")?,
        close: decimal(row, "close_price")?,
        volume: decimal(row, "volume")?,
    })
}

async fn load_bars(
    pool: &MySqlPool,
    config: &Config,
    event: &Bar,
    symbol: &str,
    interval: &str,
    source: &str,
) -> Result<Vec<Bar>, Error> {
    let anchored =
        symbol == contract::SYMBOL && interval == contract::INTERVAL && source == contract::SOURCE;
    let sql = if anchored {
        format!("{KLINE} AND source = ? AND open_time BETWEEN ? AND ? ORDER BY md_kline.open_time")
    } else if has_text(source) {
        format!("{KLINE} AND source = ? ORDER BY md_kline.open_time DESC LIMIT ?")
    } else {
        format!("{KLINE} ORDER BY md_kline.open_time DESC LIMIT ?")
    };
    let mut query = sqlx::query(&sql).bind(symbol).bind(interval);
    if anchored {
        query = query
            .bind(source)
            .bind("2017-08-17 00:00:00")
            .bind(agora_trade::stamp(event.open_time));
    } else {
        if has_text(source) {
            query = query.bind(source);
        }
        query = query.bind(config.history_bars.max(10));
    }
    let mut bars = query
        .fetch_all(pool)
        .await?
        .iter()
        .map(bar_row)
        .collect::<Result<Vec<_>, _>>()?;
    bars.sort_by_key(|bar| bar.open_time);
    if !bars.iter().any(|bar| bar.open_time == event.open_time) {
        bars.push(event.clone());
        bars.sort_by_key(|bar| bar.open_time);
    }
    Ok(bars)
}

struct StrategyRow {
    name: String,
    strategy_type: String,
    require_full_history: bool,
    replay_start: Option<NaiveDateTime>,
}

fn java_date_time(text: &str) -> Option<NaiveDateTime> {
    ["%Y-%m-%dT%H:%M", "%Y-%m-%dT%H:%M:%S%.f"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
}

async fn load_strategy(pool: &MySqlPool, id: i64) -> Result<StrategyRow, Error> {
    let row = sqlx::query(
        "SELECT CAST(name AS CHAR) AS name, CAST(strategy_type AS CHAR) AS strategy_type, \
         CAST(config_json AS CHAR) AS config_json FROM bt_strategy WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| Error::rule(format!("策略不存在: {id}")))?;
    let strategy_type = required(&row, "strategy_type")?;
    if !STRATEGY_TYPES.contains(&strategy_type.to_uppercase().as_str()) {
        return Err(Error::rule(format!(
            "unsupported strategy type for owner 509: {strategy_type}"
        )));
    }
    let config: Context = serde_json::from_str(&required(&row, "config_json")?)
        .map_err(|_| Error::rule("策略設定 JSON 格式錯誤"))?;
    // A missing or null key takes the strategy default.
    let setting = |key: &str| config.get(key).filter(|value| !value.is_null());
    let as_text = |value: &Value| {
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string)
    };
    Ok(StrategyRow {
        name: required(&row, "name")?,
        strategy_type,
        require_full_history: setting("tradingViewRequireFullHistory")
            .is_none_or(|value| as_text(value).eq_ignore_ascii_case("true")),
        replay_start: match setting("tradingViewReplayStartTime") {
            Some(value) => java_date_time(&as_text(value)),
            None => java_date_time(REPLAY_START),
        },
    })
}

fn interval_length(code: &str) -> Option<TimeDelta> {
    let code = code.trim().to_lowercase();
    let number = |suffix| code.strip_suffix(suffix)?.parse::<i64>().ok();
    number('m')
        .and_then(TimeDelta::try_minutes)
        .or_else(|| number('h').and_then(TimeDelta::try_hours))
        .or_else(|| number('d').and_then(TimeDelta::try_days))
}

fn history_complete(strategy: &StrategyRow, bars: &[Bar], interval: &str) -> bool {
    if !strategy.require_full_history {
        return true;
    }
    let times: Vec<_> = bars.iter().map(|bar| bar.open_time).collect();
    match (strategy.replay_start, interval_length(interval)) {
        (Some(anchor), Some(length)) => owner509::has_complete_history(&times, anchor, length),
        _ => false,
    }
}

fn details(
    bars: &[owner509::Bar],
    series: &Series,
    index: usize,
    intents: &[Intent],
    complete: bool,
) -> Context {
    let bar = &bars[index];
    let lowest = |from: usize, to: usize| {
        bars[from..=to]
            .iter()
            .fold(f64::INFINITY, |low, bar| low.min(bar.low))
    };
    let previous_short = lowest(index.saturating_sub(20), index - 1);
    let current_potential = lowest((index + 1).saturating_sub(63), index);
    let previous_potential = lowest(index.saturating_sub(63), index - 1);
    let relative = bar.low <= previous_short && bar.close > previous_short;
    let potential = bar.low <= current_potential && bar.close > previous_potential;
    let rsi = series.rsi[index];
    let middle = series.boll_middle[index];
    let lower = series.boll_lower[index];
    let average = series.volume_average[index];
    let output = series.nn_output[index];
    let near_lower =
        middle.is_finite() && lower.is_finite() && bar.close < lower + (middle - lower) * 0.3;
    let breakout = average.is_finite() && bar.volume > average * 1.5;
    let score_ok = output.is_finite() && output > 0.8;
    let low_ok = relative || potential;
    let rsi_ok = rsi.is_finite() && rsi < 40.0;
    let buy = score_ok && low_ok && near_lower && rsi_ok && breakout;

    let mut out = Context::new();
    for (key, value) in [
        ("is_relative_low", relative),
        ("is_potential_low", potential),
        ("near_lower_bb", near_lower),
        ("volume_breakout", breakout),
        ("score_ok", score_ok),
        ("low_ok", low_ok),
        ("bb_ok", near_lower),
        ("rsi_ok", rsi_ok),
        ("buy_signal", buy),
    ] {
        put(&mut out, &format!("tradingview_{key}"), value);
    }
    put(&mut out, "tradingview_rsi", float(rsi));
    put(&mut out, "tradingview_rsi_oversold", float(40.0));
    put(&mut out, "tradingview_nn_output", float(output));
    put(
        &mut out,
        "tradingview_nn_input_sum",
        float(series.nn_input_sum[index]),
    );
    put(
        &mut out,
        "tradingview_nn_weight",
        float(series.nn_weight[index]),
    );
    put(
        &mut out,
        "tradingview_nn_bias",
        float(series.nn_bias[index]),
    );
    put(&mut out, "tradingview_buy_threshold", float(0.8));
    put(&mut out, "tradingview_volume", float(bar.volume));
    put(&mut out, "tradingview_average_volume_20", float(average));
    put(&mut out, "tradingview_volume_threshold", float(1.5));
    put(&mut out, "tradingview_history_complete", complete);
    put(&mut out, "tradingview_replay_start_utc", REPLAY_START);
    put(
        &mut out,
        "tradingview_pine_source_sha256",
        PINE_SOURCE_SHA256,
    );
    put(
        &mut out,
        "tradingview_nn_evidence_status",
        if !complete {
            "INCOMPLETE_REPLAY_HISTORY"
        } else if output.is_finite() {
            "EXACT_ONLINE_REPLAY"
        } else {
            "INDICATOR_NA"
        },
    );
    if let Some(primary) = intents.first() {
        put(&mut out, "tradingview_order_reason", primary.reason());
        put(&mut out, "tradingview_order_label", primary.label());
        put(
            &mut out,
            "tradingview_order_qty",
            float(f64::from(primary.pine_quantity())),
        );
        put(&mut out, "tradingview_order_count", intents.len());
        let reasons: Vec<_> = intents.iter().map(|intent| intent.reason()).collect();
        put(&mut out, "tradingview_order_reasons", reasons.join(","));
        let quantities: Vec<_> = intents
            .iter()
            .map(|intent| format!("{}.0", intent.pine_quantity()))
            .collect();
        put(&mut out, "tradingview_order_qtys", quantities.join(","));
    }
    out
}

struct Trigger<'a> {
    config: &'a Config,
    strategy: &'a StrategyRow,
    interval: &'a str,
    source: &'a str,
    open_time: NaiveDateTime,
}

impl Trigger<'_> {
    fn key(&self, bar: &Bar, tail: &[&str]) -> String {
        let mut parts = vec![
            self.config.strategy_id.to_string(),
            normalize_symbol(&bar.symbol),
            self.interval.to_string(),
            local(bar.open_time),
            self.source.to_string(),
        ];
        parts.extend(tail.iter().map(|part| part.to_string()));
        parts.join("|")
    }

    fn head(&self, bar: &Bar) -> Context {
        let mut context = Context::new();
        put(&mut context, "source", "LOCAL_TRADINGVIEW_PARITY");
        put(&mut context, "signalSource", SIGNAL_SOURCE);
        put(&mut context, "strategyContractKey", contract::KEY);
        put(
            &mut context,
            "entryContractKey",
            contract::ENTRY_CONTRACT_KEY,
        );
        put(&mut context, "strategyOwnerAlias", contract::OWNER_ALIAS);
        put(&mut context, "strategyId", self.config.strategy_id);
        put(&mut context, "strategy", self.strategy.name.as_str());
        put(
            &mut context,
            "strategyType",
            self.strategy.strategy_type.as_str(),
        );
        put(&mut context, "klineSource", self.source);
        put(&mut context, "symbol", normalize_symbol(&bar.symbol));
        context
    }

    fn bar_fields(&self, context: &mut Context, bar: &Bar) {
        put(context, "timeframe", self.interval);
        put(context, "barTime", local(bar.open_time));
        put(context, "price", dec(&bar.close));
    }

    fn settings(&self, context: &mut Context) {
        put(
            context,
            "executionModeSetting",
            self.config.execution_mode.name(),
        );
        put(context, "executionEnabled", true);
        put(context, "executionDryRun", false);
        put(context, "executionLiveOrderEnabled", true);
    }

    fn record(&self, bar: &Bar, side: &str, context: Context) -> AuditRecord {
        AuditRecord {
            event_type: "SIGNAL_EVAL",
            outcome: "INFO",
            strategy_id: Some(self.config.strategy_id),
            symbol: normalize_symbol(&bar.symbol),
            interval_code: Some(self.interval.to_string()),
            bar_open_time: Some(bar.open_time),
            blocker: None,
            reason: Some(side.to_string()),
            context,
            live_signal_id: None,
        }
    }

    fn catch_up(&self, context: &mut Context, bar: &Bar) {
        put(context, "triggerBarTime", local(self.open_time));
        put(context, "catchUpBars", self.config.catch_up_bars.max(1));
        put(
            context,
            "catchUpEvaluation",
            bar.open_time != self.open_time,
        );
    }

    fn with_details(context: &mut Context, details: &Context) {
        for (name, value) in details {
            context.insert(format!("strategyDecision.{name}"), value.clone());
        }
    }

    fn no_buy(&self, evaluation: &BarDecision) -> SignalAudit {
        let bar = &evaluation.bar;
        let key = self.key(bar, &["NO_BUY", "HOLD"]);
        let mut context = self.head(bar);
        // Java writes action and decision before the symbol.
        let symbol = context.shift_remove("symbol").unwrap_or_default();
        put(&mut context, "action", "WAIT");
        put(&mut context, "selectedAction", "WAIT");
        put(&mut context, "decision", "LOCAL_TRADINGVIEW_NO_BUY");
        put(&mut context, "side", "HOLD");
        put(&mut context, "symbol", symbol);
        self.bar_fields(&mut context, bar);
        put(&mut context, "idempotencyKey", key.as_str());
        self.catch_up(&mut context, bar);
        put(&mut context, "currentSignalDecision", "HOLD");
        put(&mut context, "currentSignalSource", SIGNAL_SOURCE);
        put(&mut context, "noBuyReason", NO_BUY_REASON);
        put(&mut context, "noCurrentBuyCandidateReason", NO_BUY_REASON);
        put(&mut context, "intentCreated", false);
        put(&mut context, "orderSent", false);
        put(&mut context, "blockers", NO_BUY_REASON);
        put(
            &mut context,
            "executionMode",
            "LOCAL_TRADINGVIEW_PARITY_EVALUATION",
        );
        self.settings(&mut context);
        put(
            &mut context,
            "suppressionReason",
            "LOCAL_TRADINGVIEW_NO_BUY",
        );
        Self::with_details(&mut context, &evaluation.details);
        SignalAudit {
            key,
            record: self.record(bar, "HOLD", context),
        }
    }

    fn intent(
        &self,
        evaluation: &BarDecision,
        position: usize,
        plan: &Plan,
        complete: bool,
    ) -> SignalAudit {
        let bar = &evaluation.bar;
        let intent = evaluation.intents[position];
        let (weight, requested) = &plan.intents[position];
        let number = (position + 1).to_string();
        let key = self.key(bar, &[&number, intent.reason()]);
        let current = bar.open_time == self.open_time;
        let selection = if !complete {
            "SHADOW_ONLY_INCOMPLETE_REPLAY_HISTORY"
        } else if current {
            "LIVE_CURRENT_BAR_INTENT"
        } else {
            "CATCH_UP_AUDIT_ONLY"
        };
        let live = current && complete;
        let mut context = self.head(bar);
        let symbol = context.shift_remove("symbol").unwrap_or_default();
        put(&mut context, "action", "BUY");
        put(&mut context, "symbol", symbol);
        self.bar_fields(&mut context, bar);
        put(&mut context, "orderReason", intent.reason());
        put(&mut context, "orderLabel", intent.label());
        put(
            &mut context,
            "tradingViewQuantity",
            float(f64::from(intent.pine_quantity())),
        );
        put(&mut context, "orderIntentIndex", position + 1);
        put(&mut context, "idempotencyKey", key.as_str());
        self.catch_up(&mut context, bar);
        put(&mut context, "requestedNotionalUsdt", dec(requested));
        put(&mut context, "intentWeight", dec(weight));
        put(
            &mut context,
            "aggregateIntentWeight",
            dec(&plan.total.aggregate_weight),
        );
        put(
            &mut context,
            "aggregateIntentReasons",
            plan.total.aggregate_reasons.as_str(),
        );
        put(
            &mut context,
            "aggregateRequestedNotionalUsdt",
            dec(&plan.total.requested_notional_usdt),
        );
        put(
            &mut context,
            "aggregateMaxOrderNotionalUsdt",
            dec(&self.config.max_notional_usdt),
        );
        put(
            &mut context,
            "aggregateNotionalWithinCap",
            plan.total.within_order_cap,
        );
        put(
            &mut context,
            "effectiveNotionalUsdt",
            dec(&plan.total.requested_notional_usdt),
        );
        put(&mut context, "dryRun", !live);
        put(
            &mut context,
            "selectedAction",
            if live {
                "LIVE_EXECUTION_INTENT"
            } else {
                "SHADOW_EXECUTION_INTENT"
            },
        );
        put(&mut context, "intentCreated", true);
        put(&mut context, "orderSent", false);
        put(&mut context, "duplicate", false);
        put(
            &mut context,
            "blockers",
            if live {
                ""
            } else {
                "LOCAL_TRADINGVIEW_DRY_RUN"
            },
        );
        self.settings(&mut context);
        put(&mut context, "liveExecutionSelected", live);
        put(&mut context, "executionSelection", selection);
        put(
            &mut context,
            "suppressionReason",
            if live { "" } else { "NON_CURRENT_OR_NON_LIVE" },
        );
        Self::with_details(&mut context, &evaluation.details);
        SignalAudit {
            key,
            record: self.record(bar, "BUY", context),
        }
    }
}

/// Fails when the configuration makes every bar fail or be skipped, exits included. Java
/// only logs that bar by bar; the process refuses to start on it instead.
pub async fn check_strategy(pool: &MySqlPool, config: &Config) -> Result<(), Error> {
    if !config.live() {
        return Ok(());
    }
    if config.strategy_id != contract::STRATEGY_ID {
        return Err(Error::rule(format!(
            "owner 509 is strategy {}, not {}",
            contract::STRATEGY_ID,
            config.strategy_id
        )));
    }
    load_strategy(pool, config.strategy_id).await.map(|_| ())
}

/// Java catches every failure after the scope filters, logs it and does nothing more;
/// here it is returned.
pub async fn decide(pool: &MySqlPool, config: &Config, event: &Bar) -> Result<Decision, Error> {
    if event.interval_code.eq_ignore_ascii_case("1m") {
        return Ok(skipped("ONE_MINUTE_BAR"));
    }
    if !config.live() {
        return Ok(skipped("LANE_DISABLED"));
    }
    let symbol = normalize_symbol(&event.symbol);
    let interval = normalize_interval(&event.interval_code);
    let source = normalize_source(&event.source);
    if !allowed(&symbol, &config.allowed_symbols, true)
        || !allowed(&interval, &config.allowed_intervals, false)
        || !allowed(&source, &config.allowed_sources, false)
    {
        return Ok(skipped("BAR_NOT_ALLOWED"));
    }
    if config.strategy_id != contract::STRATEGY_ID {
        return Ok(skipped("DATABASE_STRATEGY_MAPPING_MISMATCH"));
    }
    let strategy = load_strategy(pool, config.strategy_id).await?;
    let bars = load_bars(pool, config, event, &symbol, &interval, &source).await?;
    let Some(index) = bars.iter().position(|bar| bar.open_time == event.open_time) else {
        return Ok(skipped("EVENT_BAR_NOT_IN_HISTORY"));
    };
    let complete = history_complete(&strategy, &bars, &interval);
    let numbers: Vec<owner509::Bar> = bars
        .iter()
        .map(|bar| owner509::Bar {
            open_time: bar.open_time,
            high: bar.high.to_f64(),
            low: bar.low.to_f64(),
            close: bar.close.to_f64(),
            volume: bar.volume.to_f64(),
        })
        .collect();
    let series = owner509::series(&numbers, config.java_exp);

    let catch_up = usize::try_from(config.catch_up_bars.max(1)).unwrap_or(1);
    let mut decision = Decision::default();
    #[allow(clippy::needless_range_loop)] // the index is also the strategy's argument
    // Java fails to evaluate the very first bar of a series and leaves it out.
    for at in (index + 1).saturating_sub(catch_up).max(1)..=index {
        let intents = owner509::intents(&numbers, &series, at);
        decision.bars.push(BarDecision {
            bar: bars[at].clone(),
            details: details(&numbers, &series, at, &intents, complete),
            intents,
        });
    }
    decision.live = decision
        .bars
        .iter()
        .find(|evaluation| evaluation.bar.open_time == event.open_time)
        .map(|evaluation| LiveInput {
            strategy_id: config.strategy_id,
            bar: evaluation.bar.clone(),
            source: source.clone(),
            intents: if complete {
                evaluation.intents.clone()
            } else {
                Vec::new()
            },
            details: evaluation.details.clone(),
        });

    let trigger = Trigger {
        config,
        strategy: &strategy,
        interval: &interval,
        source: &source,
        open_time: event.open_time,
    };
    for evaluation in &decision.bars {
        if evaluation.intents.is_empty() {
            decision.audits.push(trigger.no_buy(evaluation));
            continue;
        }
        let plan = match messages::plan(&evaluation.intents, config) {
            Ok(plan) => plan,
            Err(error) => {
                decision.audit_error = Some(error.to_string());
                break;
            }
        };
        for position in 0..evaluation.intents.len() {
            decision
                .audits
                .push(trigger.intent(evaluation, position, &plan, complete));
        }
    }
    Ok(decision)
}
