//! `BtcDraRuntimeLaneService`. [`plan_closed_bar`] decides using `SELECT`s only. The live
//! path decides and writes inside one transaction, like the Java `@Transactional` method.

use agora_adapters::db::Kline;
use agora_core::dec::{Dec, Rounding};
use agora_core::dra::{self, Bar, Event, EventType, StepResult};
use agora_core::time::{java_local, parse, NaiveDateTime, TimeDelta};
use agora_trade::{stamp, Store};
use serde_json::{json, Value};
use sqlx::{Connection, MySqlConnection, MySqlPool};
use tokio::sync::Mutex;

use crate::error::LaneError;
use crate::sql::{self, cut, number, object, optional_number, render};
use crate::Config;

const EVENT_TYPE: &str = "BTC_DRA_RUNTIME";
const BLOCK_EVENT_TYPE: &str = "BTC_DRA_BLOCKED";
const POLICY_MODE: &str = "BTC_DAILY_REVERSAL_ACCUMULATION_V1";
const EVIDENCE_SCHEMA: &str = "BTC_DRA_RUNTIME_EVIDENCE_V1";
const SIGNAL_SOURCE: &str = "OKX_CLOSED_1H_DRA";
const POLICY_REASON: &str = "UTC daily close above daily EMA20, rising five-day EMA20, \
                             positive 24h momentum; no MEI or drawdown gate";

/// One audit row and its evidence row, without ids and write times.
///
/// Columns not listed are fixed: the audit has no strategy or lot id; the evidence has
/// `side='LONG'`, `order_sent=0`, `oco_plan_created=0` and no strategy or lot id.
#[derive(Clone, Debug)]
pub struct PlannedRecord {
    pub symbol: &'static str,
    pub interval: &'static str,
    pub bar_open_time: NaiveDateTime,
    pub event_type: &'static str,
    pub outcome: &'static str,
    pub blocker: Option<String>,
    pub audit_reason: String,
    pub context_json: String,
    pub signal_source: &'static str,
    pub policy_mode: &'static str,
    pub policy_reason: &'static str,
    pub execution_mode: &'static str,
    pub suppression_reason: &'static str,
    pub features_snapshot_json: String,
    pub freshness_state: &'static str,
    pub selected_action: String,
    pub reason: String,
    pub final_outcome: &'static str,
    pub score: Option<f64>,
    pub threshold: Option<f64>,
    pub decision: &'static str,
    pub intent_created: bool,
    pub blocker_reason: Option<String>,
    pub terminal_blocker: Option<String>,
    pub policy_inputs_json: String,
    pub exposure_snapshot_json: Option<String>,
    pub execution_preview_json: String,
    pub state_json: Option<String>,
    pub state_sha256: Option<String>,
}

/// What the live adapter is told about a committed bar (`RuntimeObservation`).
#[derive(Clone, Debug)]
pub struct Observation {
    pub bar: Kline,
    pub step: StepResult,
    pub bootstrap: bool,
    pub catch_up: bool,
    pub batch_bars: usize,
    pub invalid_state_rows: u32,
    /// Zero in a plan that has not been committed.
    pub evidence_id: i64,
}

impl Observation {
    pub fn exact_fresh_single_bar(&self) -> bool {
        !self.bootstrap && !self.catch_up && self.batch_bars == 1 && self.invalid_state_rows == 0
    }

    pub(crate) fn entry_event(&self) -> Option<&Event> {
        self.step
            .events
            .iter()
            .find(|e| e.event_type == EventType::VirtualEntryQueued)
    }
}

/// The rows to insert, in order, and the observation of the last one.
#[derive(Clone, Debug, Default)]
pub struct RuntimePlan {
    pub records: Vec<PlannedRecord>,
    /// Present when the bar was evaluated (not blocked, ignored or duplicate).
    pub observation: Option<Observation>,
}

/// Computes what the runtime lane would persist for a closed bar. Only `SELECT`s.
pub async fn plan_closed_bar(
    pool: &MySqlPool,
    config: &Config,
    event: &Kline,
    now: NaiveDateTime,
) -> Result<RuntimePlan, LaneError> {
    plan_as_of(&mut *pool.acquire().await?, config, event, now, None).await
}

/// The same decision for a bar Java may already have recorded: rows for this bar and later
/// ones are not looked at, so the state is restored as it was before the bar. For shadow
/// comparison only.
pub async fn replan_closed_bar(
    pool: &MySqlPool,
    config: &Config,
    event: &Kline,
    now: NaiveDateTime,
) -> Result<RuntimePlan, LaneError> {
    let db = &mut *pool.acquire().await?;
    plan_as_of(db, config, event, now, event.open_time).await
}

/// Plans the bar and inserts the rows in one `REPEATABLE READ` transaction, so every read sees
/// the same rows. With separate reads, a second writer committing the same bar between two of
/// them records `AUDIT_STATE_DIVERGENCE`, and that row blocks every later bar.
pub(crate) async fn evaluate(
    store: &Store,
    config: &Config,
    event: &Kline,
    now: NaiveDateTime,
) -> Result<Option<Observation>, LaneError> {
    let mut connection = store.pool().acquire().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *connection)
        .await?;
    let mut tx = connection.begin().await?;
    let plan = plan_as_of(&mut tx, config, event, now, None).await?;
    let observation = insert(&mut tx, plan, now).await?;
    tx.commit().await?;
    Ok(observation)
}

async fn plan_as_of(
    db: &mut MySqlConnection,
    config: &Config,
    event: &Kline,
    now: NaiveDateTime,
    before: Option<NaiveDateTime>,
) -> Result<RuntimePlan, LaneError> {
    let mut plan = RuntimePlan::default();
    if !config.evaluation_enabled() || !matches_scope(event) {
        return Ok(plan);
    }
    if !config.runtime_evidence_enabled {
        tracing::warn!("[BtcDraRuntime] runtime evidence disabled; bar ignored");
        return Ok(plan);
    }
    let Some(open_time) = event.open_time else {
        return Ok(plan);
    };
    let lane = Lane {
        db: Mutex::new(db),
        config,
        before,
    };
    if lane.audit_exists(open_time, EVENT_TYPE).await? {
        return Ok(plan);
    }
    let expected_close = open_time + TimeDelta::hours(1);
    if event.close_time != Some(expected_close) || expected_close > now + TimeDelta::minutes(1) {
        lane.blocked(
            &mut plan,
            event,
            None,
            "EVENT_NOT_PROVEN_CLOSED",
            false,
            false,
            0,
        )
        .await?;
        return Ok(plan);
    }

    let restored = lane.restore().await?;
    let invalid = restored.as_ref().map_or(0, |r| r.invalid);
    let seen = restored.as_ref().is_some_and(|r| r.current_schema_seen);
    let state = restored.and_then(|r| r.state);
    let Some(state) = state else {
        if seen {
            lane.blocked(
                &mut plan,
                event,
                None,
                "STATE_RESTORE_FAILED",
                false,
                false,
                invalid,
            )
            .await?;
        } else {
            lane.bootstrap(&mut plan, event, open_time, invalid).await?;
        }
        return Ok(plan);
    };
    let Some(last) = state.last_processed_bar_open_time else {
        return Err(LaneError {
            class: "NullPointerException",
            message: "restored state has no processed bar".into(),
        });
    };
    if last >= open_time {
        return Ok(plan);
    }
    lane.catch_up(&mut plan, event, open_time, state, last, invalid)
        .await?;
    Ok(plan)
}

/// Open time of the last bar the stored state has processed.
pub(crate) async fn last_processed(
    db: &mut MySqlConnection,
    config: &Config,
) -> Result<Option<NaiveDateTime>, LaneError> {
    let lane = Lane {
        db: Mutex::new(db),
        config,
        before: None,
    };
    Ok(lane
        .restore()
        .await?
        .and_then(|restored| restored.state)
        .and_then(|state| state.last_processed_bar_open_time))
}

/// Inserts the planned rows and returns the observation.
async fn insert(
    db: &mut MySqlConnection,
    plan: RuntimePlan,
    now: NaiveDateTime,
) -> Result<Option<Observation>, LaneError> {
    if plan.records.is_empty() {
        return Ok(None);
    }
    let at = stamp(now);
    let mut last_evidence = 0;
    for record in &plan.records {
        let decision_id = sqlx::query(
            "INSERT INTO bt_decision_audit (event_time, symbol, interval_code, bar_open_time, \
             event_type, outcome, blocker, reason, context_json) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&at)
        .bind(record.symbol)
        .bind(record.interval)
        .bind(stamp(record.bar_open_time))
        .bind(record.event_type)
        .bind(record.outcome)
        .bind(record.blocker.as_deref())
        .bind(&record.audit_reason)
        .bind(&record.context_json)
        .execute(&mut *db)
        .await?
        .last_insert_id();
        last_evidence = sqlx::query(
            "INSERT INTO bt_runtime_decision_evidence (decision_id, evidence_time, symbol, side, \
             interval_code, signal_source, policy_mode, policy_reason, execution_mode, \
             order_sent, suppression_reason, oco_plan_created, features_snapshot_json, \
             freshness_state, selected_action, reason, final_outcome, score, threshold_value, \
             decision, intent_created, blocker_reason, terminal_blocker, policy_inputs_json, \
             exposure_snapshot_json, execution_preview_json, created_at, updated_at) \
             VALUES (?, ?, ?, 'LONG', ?, ?, ?, ?, ?, 0, ?, 0, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
             ?, ?, ?, ?)",
        )
        .bind(decision_id)
        .bind(&at)
        .bind(record.symbol)
        .bind(record.interval)
        .bind(record.signal_source)
        .bind(record.policy_mode)
        .bind(record.policy_reason)
        .bind(record.execution_mode)
        .bind(record.suppression_reason)
        .bind(&record.features_snapshot_json)
        .bind(record.freshness_state)
        .bind(&record.selected_action)
        .bind(&record.reason)
        .bind(record.final_outcome)
        .bind(record.score)
        .bind(record.threshold)
        .bind(record.decision)
        .bind(record.intent_created)
        .bind(record.blocker_reason.as_deref())
        .bind(record.terminal_blocker.as_deref())
        .bind(&record.policy_inputs_json)
        .bind(record.exposure_snapshot_json.as_deref())
        .bind(&record.execution_preview_json)
        .bind(&at)
        .bind(&at)
        .execute(&mut *db)
        .await?
        .last_insert_id();
    }
    Ok(plan.observation.map(|mut observation| {
        observation.evidence_id = last_evidence as i64;
        observation
    }))
}

fn matches_scope(kline: &Kline) -> bool {
    kline.symbol.to_uppercase().replace(['-', '/', '_'], "") == dra::SYMBOL
        && kline.interval_code.eq_ignore_ascii_case(dra::INTERVAL)
        && kline.source.eq_ignore_ascii_case(dra::SOURCE)
}

/// `ISO_LOCAL_DATE_TIME`, which always prints the seconds.
fn iso(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn safe_code(value: &str) -> String {
    if value.trim().is_empty() {
        return "UNKNOWN_FAIL_CLOSED".into();
    }
    let clean: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_:->".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    cut(&clean, 128)
}

fn engine_bar(kline: &Kline) -> Result<Bar, LaneError> {
    let (Some(open_time), Some(close_time)) = (kline.open_time, kline.close_time) else {
        return Err(LaneError {
            class: "NullPointerException",
            message: "bar time is null".into(),
        });
    };
    Ok(Bar {
        symbol: kline.symbol.clone(),
        interval: kline.interval_code.clone(),
        source: kline.source.clone(),
        open_time,
        close_time,
        open: kline.open.clone(),
        close: kline.close.clone(),
    })
}

struct Restored {
    state: Option<dra::State>,
    invalid: u32,
    current_schema_seen: bool,
}

/// Jackson `JsonNode#asText("")` of an object member.
fn member(root: &Value, name: &str) -> String {
    match root.get(name) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Null) => "null".into(),
        _ => String::new(),
    }
}

struct Lane<'a> {
    /// The one connection every read of a plan goes through.
    db: Mutex<&'a mut MySqlConnection>,
    config: &'a Config,
    /// Rows for bars from this time on are treated as not written yet.
    before: Option<NaiveDateTime>,
}

impl Lane<'_> {
    async fn audit_exists(&self, bar: NaiveDateTime, event_type: &str) -> Result<bool, LaneError> {
        if self.before.is_some_and(|before| bar >= before) {
            return Ok(false);
        }
        Ok(sqlx::query(
            "SELECT 1 FROM bt_decision_audit WHERE symbol = ? AND interval_code = ? \
             AND bar_open_time = ? AND event_type = ? LIMIT 1",
        )
        .bind(dra::SYMBOL)
        .bind(dra::INTERVAL)
        .bind(stamp(bar))
        .bind(event_type)
        .fetch_optional(&mut **self.db.lock().await)
        .await?
        .is_some())
    }

    /// Both ends inclusive, oldest first.
    async fn bars(&self, from: NaiveDateTime, to: NaiveDateTime) -> Result<Vec<Kline>, LaneError> {
        let query = format!(
            "SELECT /*+ SET_VAR(use_secondary_engine=OFF) */ {} FROM md_kline \
             WHERE symbol = ? AND interval_code = ? AND source = ? AND open_time BETWEEN ? AND ? \
             ORDER BY md_kline.open_time",
            sql::columns(&[
                "symbol",
                "interval_code",
                "source",
                "open_time",
                "close_time",
                "open_price",
                "high_price",
                "low_price",
                "close_price",
            ])
        );
        let rows = sqlx::query(&query)
            .bind(dra::SYMBOL)
            .bind(dra::INTERVAL)
            .bind(dra::SOURCE)
            .bind(stamp(from))
            .bind(stamp(to))
            .fetch_all(&mut **self.db.lock().await)
            .await?;
        rows.iter()
            .map(|row| {
                let price = |column| -> Result<Dec, LaneError> {
                    sql::dec(row, column)?.ok_or_else(|| LaneError::state("bar price is null"))
                };
                Ok(Kline {
                    symbol: sql::required(row, "symbol")?,
                    interval_code: sql::required(row, "interval_code")?,
                    source: sql::required(row, "source")?,
                    open_time: sql::moment(row, "open_time")?,
                    close_time: sql::moment(row, "close_time")?,
                    open: price("open_price")?,
                    high: price("high_price")?,
                    low: price("low_price")?,
                    close: price("close_price")?,
                })
            })
            .collect()
    }

    async fn restore(&self) -> Result<Option<Restored>, LaneError> {
        let query = format!(
            "SELECT {} FROM bt_runtime_decision_evidence \
             WHERE policy_mode = ? AND symbol = ? AND interval_code = ? \
             AND (? IS NULL OR NOT EXISTS (SELECT 1 FROM bt_decision_audit a \
             WHERE a.id = bt_runtime_decision_evidence.decision_id AND a.bar_open_time >= ?)) \
             ORDER BY bt_runtime_decision_evidence.id DESC LIMIT 50",
            sql::columns(&["features_snapshot_json", "execution_mode", "final_outcome"])
        );
        let rows = sqlx::query(&query)
            .bind(POLICY_MODE)
            .bind(dra::SYMBOL)
            .bind(dra::INTERVAL)
            .bind(self.before.map(stamp))
            .bind(self.before.map(stamp))
            .fetch_all(&mut **self.db.lock().await)
            .await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut invalid = 0;
        let mut seen = false;
        for row in &rows {
            let snapshot = sql::text(row, "features_snapshot_json")?;
            let mode = sql::text(row, "execution_mode")?;
            let outcome = sql::text(row, "final_outcome")?;
            let root: Option<Value> = snapshot.and_then(|s| serde_json::from_str(&s).ok());
            let Some(root) = root else {
                invalid += 1;
                continue;
            };
            if member(&root, "evidenceSchemaVersion") != EVIDENCE_SCHEMA {
                invalid += 1;
                continue;
            }
            seen = true;
            if !matches!(
                mode.as_deref(),
                Some("SHADOW_ONLY" | "OKX_SPOT_LIVE_CANARY")
            ) {
                invalid += 1;
                continue;
            }
            let canonical = member(&root, "stateAfterCanonicalJson");
            let expected = member(&root, "stateAfterSha256");
            if canonical.trim().is_empty()
                || expected.trim().is_empty()
                || expected != dra::state_sha256(&canonical)
            {
                invalid += 1;
                continue;
            }
            let Ok(state) = dra::from_json(&canonical) else {
                invalid += 1;
                continue;
            };
            if expected != dra::state_sha256(&dra::state_json(&state)) {
                invalid += 1;
                continue;
            }
            if outcome.as_deref() != Some("BLOCKED_DATA_QUALITY") {
                let bar = parse(&member(&root, "barOpenTime"));
                if bar.is_none() || state.last_processed_bar_open_time != bar {
                    invalid += 1;
                    continue;
                }
            }
            return Ok(Some(Restored {
                state: Some(state),
                invalid,
                current_schema_seen: true,
            }));
        }
        Ok(Some(Restored {
            state: None,
            invalid,
            current_schema_seen: seen,
        }))
    }

    async fn bootstrap(
        &self,
        plan: &mut RuntimePlan,
        event: &Kline,
        open_time: NaiveDateTime,
        invalid: u32,
    ) -> Result<(), LaneError> {
        let hours = dra::BOOTSTRAP_HISTORY_HOURS;
        let start = open_time - TimeDelta::hours(hours as i64 - 1);
        let bars = self.bars(start, open_time).await?;
        if bars.len() != hours
            || bars[0].open_time != Some(start)
            || bars[hours - 1].open_time != Some(open_time)
        {
            return self
                .blocked(
                    plan,
                    event,
                    None,
                    "BOOTSTRAP_HISTORY_INCOMPLETE",
                    true,
                    false,
                    invalid,
                )
                .await;
        }
        let mut state = dra::initial_state();
        let mut entry = dra::EntryState::default();
        let mut current = None;
        for (index, kline) in bars.iter().enumerate() {
            let bar = engine_bar(kline)?;
            let step = if index == hours - 1 {
                dra::seed_bootstrap_entry_state(&state, &entry)
                    .and_then(|seeded| dra::step(&seeded, &bar))
            } else {
                dra::warmup(&state, &bar)
            };
            let step = match step {
                Ok(step) => step,
                Err(error) => {
                    let blocker = format!("BOOTSTRAP_{}", safe_code(error.0));
                    return self
                        .blocked(plan, event, None, &blocker, true, false, invalid)
                        .await;
                }
            };
            if index != hours - 1 {
                entry =
                    dra::observe_entry(&entry, bar.open_time, step.signal.daily_reversal_confirmed)
                        .state;
            }
            state = step.state.clone();
            current = Some(step);
        }
        let step = current.expect("bootstrap history is not empty");
        self.observed(plan, event, step, true, false, hours, invalid)
    }

    async fn catch_up(
        &self,
        plan: &mut RuntimePlan,
        event: &Kline,
        open_time: NaiveDateTime,
        initial: dra::State,
        last: NaiveDateTime,
        invalid: u32,
    ) -> Result<(), LaneError> {
        let next = last + TimeDelta::hours(1);
        let expected = (open_time - next).num_hours() + 1;
        if expected <= 0 {
            return Ok(());
        }
        if expected > dra::MAX_CATCH_UP_BARS as i64 {
            return self
                .blocked(
                    plan,
                    event,
                    Some(&initial),
                    "CATCH_UP_LIMIT_EXCEEDED",
                    false,
                    true,
                    invalid,
                )
                .await;
        }
        let bars = self.bars(next, open_time).await?;
        let count = bars.len();
        if count as i64 != expected
            || bars[0].open_time != Some(next)
            || bars[count - 1].open_time != Some(open_time)
        {
            return self
                .blocked(
                    plan,
                    event,
                    Some(&initial),
                    "CATCH_UP_HISTORY_INCOMPLETE",
                    false,
                    true,
                    invalid,
                )
                .await;
        }
        let mut state = initial;
        for (index, kline) in bars.iter().enumerate() {
            let bar = engine_bar(kline)?;
            if self.audit_exists(bar.open_time, EVENT_TYPE).await? {
                plan.observation = None;
                return self
                    .blocked(
                        plan,
                        event,
                        Some(&state),
                        "AUDIT_STATE_DIVERGENCE",
                        false,
                        true,
                        invalid,
                    )
                    .await;
            }
            let step = match dra::step(&state, &bar) {
                Ok(step) => step,
                Err(error) => {
                    let blocker = format!("CATCH_UP_{}", safe_code(error.0));
                    plan.observation = None;
                    return self
                        .blocked(plan, kline, Some(&state), &blocker, false, true, invalid)
                        .await;
                }
            };
            state = step.state.clone();
            self.observed(plan, kline, step, false, index < count - 1, count, invalid)?;
        }
        Ok(())
    }

    fn execution_contract(&self) -> Result<Value, LaneError> {
        let mut contract = self.base_execution_contract()?;
        if self.config.trailing_exit {
            contract["trailingExit"] = json!({
                "armedAtNetReturn": number(&dra::net_profit_trigger()),
                "fallFromPeak": number(&dra::trailing_fall()),
                "exitAtNetReturn": number(&dra::trailing_exit_net()),
                "minimumFillNetReturn": number(&dra::min_realized_net_profit()),
                "peakBasis": "HIGHEST_HOURLY_CLOSE_SINCE_SIGNAL_OR_CURRENT_QUOTE",
            });
        }
        Ok(contract)
    }

    fn base_execution_contract(&self) -> Result<Value, LaneError> {
        let notional = self.config.new_buy_notional()?;
        let trigger = dra::net_profit_trigger();
        Ok(Value::Object(object([
            ("profile", json!("DRA_NEW_BUY_RISK_MODE_V1")),
            ("signalSource", json!("VIRTUAL_ENTRY_QUEUED")),
            ("signalReferenceCapUsdt", number(&dra::max_open_cost())),
            ("liveNotionalUsdt", number(&notional)),
            ("maximumLiveLots", json!(1)),
            (
                "cooldownBasis",
                json!("VIRTUAL_QUEUED_SIGNAL_INCLUDING_LIVE_BLOCKED_SIGNALS"),
            ),
            (
                "liveExitBasis",
                json!("CURRENT_PROVIDER_QUOTE_ON_FRESH_CLOSED_HOURLY_EVALUATION"),
            ),
            (
                "referenceExitBasis",
                json!("CLOSED_BAR_TRIGGER_NEXT_OPEN_WITH_ONE_PERCENT_FLOOR"),
            ),
            ("sameEvaluationExitAndEntry", json!(false)),
            ("referencePerformanceIsLivePerformance", json!(false)),
            (
                "signalReferenceProfile",
                json!("DRA_V1_VIRTUAL250_SINGLE30_CURRENT_QUOTE"),
            ),
            ("riskMode", json!(self.config.risk_mode.name())),
            (
                "authorizedBaseNotionalUsdt",
                number(&self.config.live_notional_usdt),
            ),
            (
                "maxLiveExposureUsdt",
                number(&self.config.max_live_exposure_usdt),
            ),
            (
                "modeChangeScope",
                json!("NEW_BUYS_ONLY_EXISTING_LOTS_UNCHANGED"),
            ),
            (
                "lossAndDrawdownResponse",
                json!("OBSERVE_NO_AUTOMATIC_REBALANCE_OR_LOSS_EXIT"),
            ),
            (
                "holdingTimeLimit",
                json!("NONE_PROFIT_EXIT_MAY_TAKE_INDEFINITE_TIME"),
            ),
            ("profitExitNetReturn", number(&trigger)),
            ("profitExitIsExpectedReturn", json!(false)),
            ("automaticRiskModeSwitch", json!(false)),
            ("maximumLossGuarantee", json!(false)),
            (
                "capitalRiskBasis",
                json!("SPOT_ALLOCATION_CAN_LOSE_ITS_FULL_COST"),
            ),
            (
                "riskBudgetScope",
                json!("DRA_ONLY_SHARED_ACROSS_BOTH_MODES_NOT_WHOLE_EXCHANGE_ACCOUNT"),
            ),
            ("liveExitProfile", json!("DRA_PROFIT_EXIT_IOC_V1")),
            (
                "exitOrderType",
                json!("IOC_LIMIT_WITH_FEE_AWARE_PRICE_FLOOR"),
            ),
            (
                "exitUnfilledResponse",
                json!("CANCEL_REMAINDER_REEVALUATE_NEXT_FRESH_HOURLY_BAR_NO_MARKET_FALLBACK"),
            ),
            ("exitEvaluationIntervalMinutes", json!(60)),
            ("intrahourProfitCaptureGuaranteed", json!(false)),
            (
                "receiptMaintenance",
                json!("EXISTING_TEN_MINUTE_CLOCK_INDEPENDENT_OF_ENTRY_MODE_AND_BARS"),
            ),
            ("ownedQuantityProfile", json!("DRA_OWNED_QUANTITY_V1")),
            (
                "sellQuantityBasis",
                json!("FLOORED_POSITION_CAPPED_BY_RECONCILED_BUY_NET_MINUS_SELL_FILLS"),
            ),
            (
                "baseDustPolicy",
                json!("RETAIN_EXACT_PROVIDER_LEDGER_NO_TRANSFER_NO_FALSE_FULL_LIFECYCLE_CLAIM"),
            ),
            (
                "modeMeaning",
                json!("NEW_BUY_CAPITAL_ONLY_NOT_SIGNAL_QUALITY_OR_FREQUENCY"),
            ),
            (
                "newBuyProfitAtExitThresholdUsdt",
                number(&notional.mul(&trigger)),
            ),
            ("profitCycleDuration", json!("UNKNOWN_MAY_NEVER_COMPLETE")),
            (
                "monthlyExpectedReturn",
                json!("MISSING_PROOF_NOT_INFERRED_FROM_EXIT_THRESHOLD"),
            ),
            (
                "singleLotOpportunityCost",
                json!("OPEN_LOT_BLOCKS_NEW_BUYS_VIRTUAL_SIGNALS_STILL_ADVANCE_COOLDOWN"),
            ),
        ])))
    }

    fn policy_inputs(&self, state_hash: Option<&str>) -> Result<String, LaneError> {
        let live = self.config.live_order_enabled();
        Ok(render(&object([
            ("policyMode", json!(POLICY_MODE)),
            ("dailyDecisionHourUtc", json!(23)),
            ("dailyEmaPeriodDays", json!(20)),
            ("emaSlopeLookbackDays", json!(dra::EMA_SLOPE_LOOKBACK_DAYS)),
            ("momentumLookbackHours", json!(dra::MOMENTUM_LOOKBACK_HOURS)),
            ("entryCooldownDays", json!(dra::ENTRY_COOLDOWN_DAYS)),
            ("armExpiryDays", json!(dra::ARM_EXPIRY_DAYS)),
            ("meiGatePresent", json!(false)),
            ("drawdownGatePresent", json!(false)),
            ("baseNotionalUsdt", number(&dra::base_notional())),
            ("maxOpenCostUsdt", number(&dra::max_open_cost())),
            ("feeRatePerSide", number(&dra::fee_rate())),
            ("adverseSlippageRatePerSide", number(&dra::slippage_rate())),
            ("netProfitTrigger", number(&dra::net_profit_trigger())),
            (
                "minRealizedNetProfit",
                number(&dra::min_realized_net_profit()),
            ),
            ("signalExecution", json!("NEXT_1H_OPEN")),
            ("signalExecutionScope", json!("VIRTUAL_REFERENCE_ONLY")),
            ("executionContract", self.execution_contract()?),
            ("forcedExit", json!(false)),
            ("stateAfterSha256", json!(state_hash)),
            ("liveImplementationPresent", json!(live)),
            ("orderAllowed", json!(live)),
            ("liveNotionalUsdt", number(&self.config.new_buy_notional()?)),
            ("riskMode", json!(self.config.risk_mode.name())),
            (
                "maxLiveExposureUsdt",
                number(&self.config.max_live_exposure_usdt),
            ),
        ])))
    }

    #[allow(clippy::too_many_arguments)]
    fn observed(
        &self,
        plan: &mut RuntimePlan,
        bar: &Kline,
        step: StepResult,
        bootstrap: bool,
        catch_up: bool,
        batch_bars: usize,
        invalid: u32,
    ) -> Result<(), LaneError> {
        let live = self.config.live_order_enabled();
        let engine = engine_bar(bar)?;
        let events = &step.events;
        let selected = selected_action(events);
        let state_json = dra::state_json(&step.state);
        let hash = dra::state_sha256(&state_json);
        let events_json: Value = json_value(&dra::events_json(events))?;

        let context = object([
            ("policyMode", json!(POLICY_MODE)),
            ("source", json!(dra::SOURCE)),
            (
                "dailyReversalConfirmed",
                json!(step.signal.daily_reversal_confirmed),
            ),
            ("entryEligible", json!(step.signal.entry_eligible)),
            ("armed", json!(step.state.armed_at.is_some())),
            ("selectedAction", json!(selected)),
            ("stateAfterSha256", json!(hash)),
            ("orderSent", json!(false)),
            ("liveImplementationPresent", json!(live)),
        ]);
        let contract = self.execution_contract()?;
        let snapshot = object([
            ("evidenceSchemaVersion", json!(EVIDENCE_SCHEMA)),
            ("policyMode", json!(POLICY_MODE)),
            ("symbol", json!(dra::SYMBOL)),
            ("intervalCode", json!(dra::INTERVAL)),
            ("source", json!(dra::SOURCE)),
            ("barOpenTime", json!(iso(engine.open_time))),
            ("barCloseTime", json!(iso(engine.close_time))),
            ("bootstrap", json!(bootstrap)),
            ("catchUp", json!(catch_up)),
            ("batchBars", json!(batch_bars)),
            ("invalidStateRowsScanned", json!(invalid)),
            ("timingCausal", json!(true)),
            ("hourlyLatticeComplete", json!(true)),
            ("feeModelComplete", json!(true)),
            ("slippageModelComplete", json!(true)),
            ("signal", json_value(&dra::signal_json(&step.signal))?),
            ("executionContract", contract),
            (
                "entryDecision",
                entry_decision(&step, engine.open_time, bootstrap, catch_up),
            ),
            ("stateAfterSha256", json!(hash)),
            ("stateAfterCanonicalJson", json!(state_json)),
            ("events", events_json.clone()),
            ("orderSent", json!(false)),
            ("ocoModified", json!(false)),
            ("gridModified", json!(false)),
            ("telegramSent", json!(false)),
            ("liveImplementationPresent", json!(live)),
        ]);
        let signal_event = events.iter().any(|e| {
            matches!(
                e.event_type,
                EventType::VirtualEntryQueued | EventType::VirtualExitQueued
            )
        });
        let record = PlannedRecord {
            symbol: dra::SYMBOL,
            interval: dra::INTERVAL,
            bar_open_time: engine.open_time,
            event_type: EVENT_TYPE,
            outcome: if events.is_empty() { "INFO" } else { "PASS" },
            blocker: None,
            audit_reason: selected.to_string(),
            context_json: render(&context),
            signal_source: SIGNAL_SOURCE,
            policy_mode: POLICY_MODE,
            policy_reason: POLICY_REASON,
            execution_mode: execution_mode(live),
            suppression_reason: suppression(live),
            features_snapshot_json: render(&snapshot),
            freshness_state: if catch_up {
                "CAUSAL_CATCH_UP_COMPLETE"
            } else {
                "CURRENT_CLOSED_BAR"
            },
            selected_action: selected.to_string(),
            reason: event_reason(&step),
            final_outcome: if live {
                "DRA_LIVE_OBSERVED_NO_ORDER"
            } else {
                "SHADOW_OBSERVED"
            },
            score: Some(if step.signal.entry_eligible { 1.0 } else { 0.0 }),
            threshold: Some(1.0),
            decision: decision(events),
            intent_created: signal_event,
            blocker_reason: None,
            terminal_blocker: None,
            policy_inputs_json: self.policy_inputs(Some(&hash))?,
            exposure_snapshot_json: Some(exposure(&step.state)),
            execution_preview_json: render(&object([
                ("events", events_json),
                ("virtualExecutionOnly", json!(!live)),
                ("orderSent", json!(false)),
                ("liveImplementationPresent", json!(live)),
            ])),
            state_json: Some(state_json),
            state_sha256: Some(hash),
        };
        plan.records.push(record);
        plan.observation = Some(Observation {
            bar: bar.clone(),
            step,
            bootstrap,
            catch_up,
            batch_bars,
            invalid_state_rows: invalid,
            evidence_id: 0,
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn blocked(
        &self,
        plan: &mut RuntimePlan,
        bar: &Kline,
        state: Option<&dra::State>,
        blocker: &str,
        bootstrap: bool,
        catch_up: bool,
        invalid: u32,
    ) -> Result<(), LaneError> {
        let Some(open_time) = bar.open_time else {
            return Ok(());
        };
        if self.audit_exists(open_time, BLOCK_EVENT_TYPE).await?
            || plan
                .records
                .iter()
                .any(|r| r.event_type == BLOCK_EVENT_TYPE && r.bar_open_time == open_time)
        {
            return Ok(());
        }
        let live = self.config.live_order_enabled();
        let blocker = safe_code(blocker);
        let state_json = state.map(dra::state_json);
        let hash = state_json.as_deref().map(dra::state_sha256);
        let context = object([
            ("policyMode", json!(POLICY_MODE)),
            ("source", json!(dra::SOURCE)),
            ("terminalBlocker", json!(blocker)),
            ("stateAfterSha256", json!(hash)),
            ("orderSent", json!(false)),
            ("liveImplementationPresent", json!(live)),
        ]);
        let mut snapshot = object([
            ("evidenceSchemaVersion", json!(EVIDENCE_SCHEMA)),
            ("policyMode", json!(POLICY_MODE)),
            ("barOpenTime", json!(iso(open_time))),
            ("barCloseTime", json!(bar.close_time.map(iso))),
            ("bootstrap", json!(bootstrap)),
            ("catchUp", json!(catch_up)),
            ("invalidStateRowsScanned", json!(invalid)),
            ("terminalBlocker", json!(blocker)),
            ("timingCausal", json!(false)),
            ("hourlyLatticeComplete", json!(false)),
            ("stateAfterSha256", json!(hash)),
        ]);
        if let Some(state_json) = &state_json {
            snapshot.insert("stateAfterCanonicalJson".into(), json!(state_json));
        }
        for (name, value) in object([
            ("events", json!([])),
            ("orderSent", json!(false)),
            ("ocoModified", json!(false)),
            ("gridModified", json!(false)),
            ("telegramSent", json!(false)),
            ("liveImplementationPresent", json!(live)),
        ]) {
            snapshot.insert(name, value);
        }
        plan.records.push(PlannedRecord {
            symbol: dra::SYMBOL,
            interval: dra::INTERVAL,
            bar_open_time: open_time,
            event_type: BLOCK_EVENT_TYPE,
            outcome: "BLOCKED",
            blocker: Some(cut(&blocker, 64)),
            audit_reason: "DRA_SHADOW_BLOCKED".into(),
            context_json: render(&context),
            signal_source: SIGNAL_SOURCE,
            policy_mode: POLICY_MODE,
            policy_reason: POLICY_REASON,
            execution_mode: execution_mode(live),
            suppression_reason: suppression(live),
            features_snapshot_json: render(&snapshot),
            freshness_state: "INCOMPLETE_FAIL_CLOSED",
            selected_action: "DRA_SHADOW_BLOCKED".into(),
            reason: blocker.clone(),
            final_outcome: "BLOCKED_DATA_QUALITY",
            score: None,
            threshold: None,
            decision: "HOLD",
            intent_created: false,
            blocker_reason: Some(blocker.clone()),
            terminal_blocker: Some(blocker.clone()),
            policy_inputs_json: self.policy_inputs(hash.as_deref())?,
            exposure_snapshot_json: None,
            execution_preview_json: render(&object([
                ("virtualExecutionOnly", json!(!live)),
                ("orderSent", json!(false)),
                ("blocked", json!(true)),
                ("blocker", json!(blocker)),
            ])),
            state_json,
            state_sha256: hash,
        });
        Ok(())
    }
}

fn json_value(text: &str) -> Result<Value, LaneError> {
    serde_json::from_str(text).map_err(|e| LaneError::state(e.to_string()))
}

fn execution_mode(live: bool) -> &'static str {
    if live {
        "OKX_SPOT_LIVE_CANARY"
    } else {
        "SHADOW_ONLY"
    }
}

fn suppression(live: bool) -> &'static str {
    if live {
        "NO_ORDER_FOR_THIS_BAR"
    } else {
        "SHADOW_ONLY_NO_ORDER_CAPABILITY"
    }
}

/// `BtcDraExecutionContract#entryDecision`.
fn entry_decision(
    step: &StepResult,
    bar_open: NaiveDateTime,
    bootstrap: bool,
    catch_up: bool,
) -> Value {
    let has = |kind| step.events.iter().any(|e| e.event_type == kind);
    let last = step.state.last_entry_signal_bar_open_time;
    Value::Object(object([
        ("schema", json!("DRA_ENTRY_DECISION_V1")),
        ("profile", json!("DRA_V1_VIRTUAL250_SINGLE30_CURRENT_QUOTE")),
        ("barOpenUtc", json!(iso(bar_open))),
        (
            "stage",
            json!(dra::entry_stage(step, bar_open, bootstrap, catch_up)),
        ),
        ("queuedCandidate", json!(has(EventType::VirtualEntryQueued))),
        (
            "virtualCapacityBlocked",
            json!(has(EventType::VirtualEntryBlocked)),
        ),
        ("armedAfterEvaluation", json!(step.state.armed_at.is_some())),
        ("lastVirtualSignalBarOpenUtc", json!(last.map(java_local))),
        (
            "cooldownUntilBarOpenUtc",
            json!(last.map(|l| java_local(l + TimeDelta::days(dra::ENTRY_COOLDOWN_DAYS)))),
        ),
        (
            "liveExecutionStatus",
            json!("SEPARATE_EXECUTION_EVIDENCE_REQUIRED"),
        ),
    ]))
}

fn selected_action(events: &[Event]) -> &'static str {
    if events.is_empty() {
        return "DRA_STATE_ADVANCE";
    }
    [
        (EventType::VirtualSellFill, "DRA_VIRTUAL_SELL"),
        (EventType::VirtualEntryQueued, "DRA_ENTRY_SIGNAL"),
        (EventType::VirtualExitQueued, "DRA_EXIT_SIGNAL"),
        (EventType::VirtualBuyFill, "DRA_VIRTUAL_BUY"),
        (EventType::VirtualEntryBlocked, "DRA_ENTRY_BLOCKED"),
        (EventType::Armed, "DRA_ARMED"),
        (EventType::ArmExpired, "DRA_ARM_EXPIRED"),
    ]
    .iter()
    .find(|(kind, _)| events.iter().any(|e| e.event_type == *kind))
    .map_or("DRA_EXIT_DEFERRED", |(_, action)| action)
}

fn event_reason(step: &StepResult) -> String {
    if step.events.is_empty() {
        return cut(&step.signal.reason, 500);
    }
    let mut names: Vec<&str> = Vec::new();
    for event in &step.events {
        if !names.contains(&event.event_type.name()) {
            names.push(event.event_type.name());
        }
    }
    cut(&names.join(","), 500)
}

fn decision(events: &[Event]) -> &'static str {
    let buy = events
        .iter()
        .any(|e| e.event_type == EventType::VirtualEntryQueued);
    let exit = events.iter().any(|e| {
        matches!(
            e.event_type,
            EventType::VirtualExitQueued | EventType::VirtualSellFill
        )
    });
    match (buy, exit) {
        (true, true) => "BUY_AND_EXIT",
        (true, false) => "BUY_SIGNAL",
        (false, true) => "EXIT",
        _ => "HOLD",
    }
}

fn exposure(state: &dra::State) -> String {
    let oldest = state
        .open_lots
        .iter()
        .map(|l| l.buy_fill_bar_open_time)
        .min();
    let average = if state.inventory_qty.is_positive() {
        state
            .open_cost_usdt
            .div(&state.inventory_qty, 8, Rounding::HalfUp)
    } else {
        Some(Dec::zero())
    };
    render(&object([
        ("accountingScope", json!("VIRTUAL_REFERENCE_NOT_LIVE")),
        ("referenceCapitalUsdt", number(&dra::max_open_cost())),
        ("realizedPnlUsdt", number(&state.realized_pnl_usdt)),
        ("openLotCount", json!(state.open_lots.len())),
        ("openCostUsdt", number(&state.open_cost_usdt)),
        ("openAverageCostPrice", optional_number(average.as_ref())),
        ("oldestOpenLotTime", json!(oldest.map(iso))),
        (
            "maximumObservedOpenCostUsdt",
            number(&state.max_open_cost_usdt),
        ),
        (
            "maximumOpenCapitalLossPct",
            number(&state.max_open_capital_loss_pct),
        ),
        (
            "peakVirtualEquityUsdt",
            number(&state.peak_virtual_equity_usdt),
        ),
        (
            "maximumVirtualDrawdownPct",
            number(&state.max_virtual_drawdown_pct),
        ),
    ]))
}
