//! `TradingViewScoreBuyAutoExitLiveService`, in Java's order of reads, writes and orders.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use agora_core::dec::{Dec, Rounding};
use agora_core::execution::tv509_client_order_id;
use agora_core::lifecycle::Side;
use agora_trade::{Broker, BrokerError, Lookup, Store, TradeResult};
use chrono::{NaiveDateTime, TimeDelta, Utc};
use serde_json::Value;
use sqlx::MySqlPool;

use crate::audit::{self, AuditRecord};
use crate::config::Config;
use crate::decide::{self, Decision, LiveInput};
use crate::messages::{self, Alert, Level, Plan};
use crate::rows::{self, positive, Applied, Fill, Lot, Reservation};
use crate::text::{dec, json_time, opt_dec, put, truncate, Context};
use crate::{contract, Bar, Error};

/// What handling one bar did. Java logs `error` and carries on.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub decision: Decision,
    /// How the live path ended, as `SPOT_ENTRY_EVAL_V1` records it; `None` when it did
    /// not run or failed. The row itself is only written for a bar closed within two
    /// minutes.
    pub disposition: Option<String>,
    /// For the caller to send.
    pub alerts: Vec<Alert>,
    /// Rows written, or attempted: the id is `None` when the write failed.
    pub audits: Vec<(Option<u64>, AuditRecord)>,
    pub error: Option<String>,
    /// Open lots whose exit could not be judged, for a reason no audit row records.
    pub exit_skipped: Option<&'static str>,
}

pub struct Lane<B> {
    store: Store,
    broker: B,
    config: Config,
    /// `seenKeys` of the evaluator.
    seen: Mutex<HashMap<String, Instant>>,
    /// Java's `synchronized` on the live service.
    live: tokio::sync::Mutex<()>,
}

#[derive(Clone, Copy)]
enum Outcome {
    Pass,
    Error,
    Blocked,
}

/// One run of the live path: where its rows and messages collect.
struct Run<'a> {
    input: &'a LiveInput,
    report: &'a mut Report,
}

fn safe(value: &str, max: usize) -> String {
    truncate(value, max)
}

fn with_error(context: &Context, error: &str) -> Context {
    let mut copy = context.clone();
    put(&mut copy, "error", safe(error, 420));
    copy
}

fn one(key: &str, value: impl Into<Value>) -> Context {
    let mut context = Context::new();
    put(&mut context, key, value);
    context
}

fn client_order_id(side: Side, bar: &Bar) -> Result<String, Error> {
    Ok(tv509_client_order_id(side, bar.open_time)?)
}

fn scope_blocker(config: &Config, input: &LiveInput, now: NaiveDateTime) -> Option<String> {
    if input.strategy_id != contract::STRATEGY_ID {
        return Some("DATABASE_STRATEGY_MAPPING_MISMATCH".into());
    }
    let bar = &input.bar;
    let symbol = bar
        .symbol
        .trim()
        .to_uppercase()
        .replace(['-', '/', '_'], "");
    let interval = bar.interval_code.trim().to_lowercase();
    let interval = if interval == "d" {
        "1d"
    } else {
        interval.as_str()
    };
    let source = input.source.trim().to_lowercase();
    if !symbol.eq_ignore_ascii_case(contract::SYMBOL)
        || interval != contract::INTERVAL
        || source != contract::SOURCE
    {
        return Some("LIVE_SCOPE_NOT_ALLOWLISTED".into());
    }
    if bar.close_time > now + TimeDelta::minutes(1) {
        return Some("BAR_NOT_CONFIRMED_CLOSED".into());
    }
    let age = (now - bar.close_time).num_minutes().max(0);
    if age > config.live_max_signal_age_minutes {
        return Some(format!("LIVE_SIGNAL_STALE_{age}_MINUTES"));
    }
    if !config.okx_enabled {
        return Some("OKX_TRADING_DISABLED".into());
    }
    if !config.okx_has_private_credentials {
        return Some("OKX_PRIVATE_CREDENTIALS_MISSING".into());
    }
    None
}

fn require_valid_fill(fill: &Fill) -> Result<(), Error> {
    if fill.order_id.trim().is_empty()
        || !positive(fill.avg_price.as_ref())
        || !fill.qty.is_positive()
    {
        return Err(Error::rule("OKX_FILL_INCOMPLETE"));
    }
    Ok(())
}

fn fill_of(result: TradeResult) -> Fill {
    Fill {
        order_id: result.order_id,
        avg_price: Some(result.avg_price),
        gross: result.gross_qty,
        qty: result.qty,
        fee_amount: result.fee_amount,
        fee_currency: result.fee_currency,
        fee_usdt: result.fee_usdt,
    }
}

fn effective_cost_per_net_unit(fill: &Fill) -> Result<Dec, Error> {
    let gross = if fill.gross.is_positive() {
        &fill.gross
    } else {
        &fill.qty
    };
    let missing = || Error::rule("OKX_FILL_INCOMPLETE");
    let mut cost = fill.avg_price.as_ref().ok_or_else(missing)?.mul(gross);
    if let (Some(currency), Some(fee)) = (&fill.fee_currency, &fill.fee_usdt) {
        if currency.eq_ignore_ascii_case("USDT") && fee.is_positive() {
            cost = cost.add(fee);
        }
    }
    cost.div(&fill.qty.set_scale(8, Rounding::Down), 8, Rounding::HalfUp)
        .ok_or_else(missing)
}

fn estimated_net_return(lot: &Lot, price: &Dec) -> Dec {
    let (Some(entry), Some(quantity)) = (&lot.entry_price, &lot.traded_qty) else {
        return Dec::int(-1);
    };
    let cost = entry.mul(quantity);
    let net = price
        .mul(quantity)
        .mul(&Dec::int(1).sub(&Dec::lit("0.0010")));
    net.sub(&cost)
        .div(&cost, 12, Rounding::HalfUp)
        .filter(|_| cost.is_positive())
        .unwrap_or_else(|| Dec::int(-1))
}

fn floor_to_lot(quantity: &Dec, lot_size: &Dec) -> Dec {
    if !quantity.is_positive() || !lot_size.is_positive() {
        return Dec::zero();
    }
    quantity
        .div(lot_size, 0, Rounding::Down)
        .map_or_else(Dec::zero, |lots| lots.mul(lot_size).strip_trailing_zeros())
}

impl<B: Broker> Lane<B> {
    pub fn new(store: Store, broker: B, config: Config) -> Self {
        Lane {
            store,
            broker,
            config,
            seen: Mutex::default(),
            live: tokio::sync::Mutex::new(()),
        }
    }

    fn pool(&self) -> &MySqlPool {
        self.store.pool()
    }

    /// A closed bar arrived from the market data stream.
    pub async fn on_closed_bar(&self, bar: &Bar) -> Report {
        let mut report = Report::default();
        match decide::decide(self.pool(), &self.config, bar).await {
            Ok(decision) => report.decision = decision,
            Err(error) => {
                tracing::warn!(%error, "[LocalTradingView] evaluate failed");
                report.error = Some(error.to_string());
                return report;
            }
        }
        if let Some(input) = report.decision.live.clone() {
            if let Err(error) = self.evaluate_live(&input, &mut report).await {
                tracing::warn!(%error, "[LocalTradingView] evaluate failed");
                report.error = Some(error.to_string());
                return report;
            }
        }
        for audit in report.decision.audits.clone() {
            if self.first_sighting(&audit.key) {
                let id = audit::write(
                    self.pool(),
                    &audit.record,
                    self.config.runtime_evidence_enabled,
                )
                .await;
                report.audits.push((id, audit.record));
            }
        }
        report.error = report.decision.audit_error.clone();
        report
    }

    fn first_sighting(&self, key: &str) -> bool {
        let day = Duration::from_secs(24 * 3600);
        let mut seen = self
            .seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if seen.contains_key(key) {
            return false;
        }
        seen.insert(key.to_string(), Instant::now());
        seen.retain(|_, at| at.elapsed() <= day);
        true
    }

    async fn evaluate_live(&self, input: &LiveInput, report: &mut Report) -> Result<(), Error> {
        if !self.config.live() {
            return Ok(());
        }
        let _serial = self.live.lock().await;
        let mut run = Run { input, report };
        let result = self.entry_and_exit(&mut run).await;
        let disposition = match &result {
            Ok(disposition) => disposition.clone(),
            Err(_) => "UNCONFIRMED_EXCEPTION".into(),
        };
        let now = Utc::now().naive_utc();
        let close = input.bar.close_time;
        if close >= now - TimeDelta::minutes(2) && close <= now {
            let mut context = Context::new();
            put(&mut context, "schema", "SPOT_ENTRY_EVAL_V1");
            put(&mut context, "owner", "TV509");
            put(&mut context, "candidate", !input.intents.is_empty());
            put(
                &mut context,
                "candidateBasis",
                "FROZEN_WEIGHTED_BUY_INTENTS",
            );
            put(&mut context, "disposition", disposition);
            self.write(
                &mut run,
                AuditRecord {
                    event_type: "SPOT_ENTRY_EVAL_V1",
                    outcome: "INFO",
                    strategy_id: Some(input.strategy_id),
                    symbol: contract::SYMBOL.into(),
                    interval_code: Some(contract::INTERVAL.into()),
                    bar_open_time: Some(input.bar.open_time),
                    blocker: None,
                    reason: Some("FORWARD_ENTRY_EVALUATION".into()),
                    context,
                    live_signal_id: None,
                },
            )
            .await;
        }
        run.report.disposition = Some(result?);
        Ok(())
    }

    async fn write(&self, run: &mut Run<'_>, record: AuditRecord) {
        let id = audit::write(self.pool(), &record, self.config.runtime_evidence_enabled).await;
        run.report.audits.push((id, record));
    }

    #[allow(clippy::too_many_arguments)]
    async fn audit(
        &self,
        run: &mut Run<'_>,
        outcome: Outcome,
        final_outcome: &str,
        decision: &str,
        order_sent: bool,
        live_signal_id: Option<i64>,
        mut context: Context,
    ) {
        put(&mut context, "ownerAlias", contract::OWNER_ALIAS);
        put(&mut context, "executionMode", "OKX_SPOT_LIVE");
        put(&mut context, "decision", decision);
        put(&mut context, "finalOutcome", final_outcome);
        put(&mut context, "orderSent", order_sent);
        let mut record = AuditRecord {
            event_type: "EXIT",
            outcome: "INFO",
            strategy_id: Some(run.input.strategy_id),
            symbol: contract::SYMBOL.into(),
            interval_code: None,
            bar_open_time: None,
            blocker: None,
            reason: Some(final_outcome.to_string()),
            context,
            live_signal_id,
        };
        match outcome {
            Outcome::Pass if decision == "SELL" => {}
            Outcome::Pass => {
                record.event_type = "AUTOTRADE_OK";
                record.outcome = "PASS";
                record.reason = None;
            }
            Outcome::Error => {
                record.event_type = "AUTOTRADE_FAIL";
                record.outcome = "ERROR";
                record.live_signal_id = None;
            }
            Outcome::Blocked => {
                put(&mut record.context, "entryEvidenceSchema", "LIVE_ENTRY_V1");
                put(&mut record.context, "entryCandidate", decision == "BUY");
                put(
                    &mut record.context,
                    "freshSignal",
                    !final_outcome.starts_with("LIVE_SIGNAL_STALE")
                        && final_outcome != "BAR_NOT_CONFIRMED_CLOSED",
                );
                record.event_type = "ENTRY_SKIP";
                record.outcome = "BLOCKED";
                record.interval_code = Some(contract::INTERVAL.into());
                record.bar_open_time = Some(run.input.bar.open_time);
                record.blocker = Some(safe(final_outcome, 64));
            }
        }
        self.write(run, record).await;
    }

    fn alert(run: &mut Run<'_>, level: Level, message: String) {
        run.report.alerts.push(Alert { level, message });
    }

    async fn entry_and_exit(&self, run: &mut Run<'_>) -> Result<String, Error> {
        let input = run.input;
        if let Some(blocker) = scope_blocker(&self.config, input, Utc::now().naive_utc()) {
            let context = one("blocker", blocker.as_str());
            self.audit(
                run,
                Outcome::Blocked,
                &blocker,
                "HOLD",
                false,
                None,
                context,
            )
            .await;
            return Ok(format!("SCOPE_BLOCKED:{blocker}"));
        }
        if self.reconcile_pending(run).await? {
            return Ok("RECONCILIATION_ONLY_NO_NEW_ORDER".into());
        }
        self.eligible_exits(run).await?;
        if input.intents.is_empty() {
            return Ok("NO_BUY_INTENT".into());
        }
        let (plan, blocker) = match messages::plan(&input.intents, &self.config) {
            Ok(plan) => {
                let blocker = self.buy_blocker(&input.bar, &plan).await?;
                (Some(plan), blocker)
            }
            Err(error) => (
                None,
                Some(format!(
                    "INVALID_WEIGHTED_NOTIONAL:{}",
                    safe(&error.to_string(), 160)
                )),
            ),
        };
        match (plan, blocker) {
            (Some(plan), None) => Ok(if self.execute_buy(run, &plan).await? {
                "BUY_PATH_HANDLED"
            } else {
                "BUY_PATH_BLOCKED_OR_UNCONFIRMED"
            }
            .into()),
            (plan, blocker) => {
                let blocker = blocker.unwrap_or_default();
                let context = match plan {
                    Some(plan) => self.buy_context(&plan, input),
                    None => one("blocker", blocker.as_str()),
                };
                self.audit(run, Outcome::Blocked, &blocker, "BUY", false, None, context)
                    .await;
                Ok(format!("BLOCKED:{blocker}"))
            }
        }
    }

    async fn buy_blocker(&self, bar: &Bar, plan: &Plan) -> Result<Option<String>, Error> {
        let strategy = self.config.strategy_id;
        let requested = &plan.total.requested_notional_usdt;
        let block = |reason: &str| Ok(Some(reason.to_string()));
        if !plan.total.within_order_cap {
            return Ok(Some(format!(
                "AGGREGATE_NOTIONAL_EXCEEDS_{}_USDT",
                crate::text::plain(&self.config.max_notional_usdt)
            )));
        }
        if rows::bar_reserved(self.pool(), strategy, bar.open_time).await? {
            return block("DUPLICATE_BAR_ALREADY_RESERVED");
        }
        if rows::owned(self.pool(), strategy)
            .await?
            .iter()
            .any(Lot::unresolved)
        {
            return block("UNRESOLVED_509_ORDER_RESERVATION");
        }
        let open_cost = rows::owned(self.pool(), strategy)
            .await?
            .iter()
            .filter(|lot| lot.auto_traded == Some(true))
            .filter(|lot| positive(lot.entry_price.as_ref()) && positive(lot.traded_qty.as_ref()))
            .filter_map(|lot| Some(lot.entry_price.as_ref()?.mul(lot.traded_qty.as_ref()?)))
            .fold(Dec::zero(), |sum, cost| sum.add(&cost));
        if open_cost
            .add(requested)
            .compare(&self.config.btc_base_max_exposure_usdt)
            .is_gt()
        {
            return Ok(Some(format!(
                "STRATEGY_EXPOSURE_CAP_{}_USDT",
                crate::text::plain(&self.config.btc_base_max_exposure_usdt)
            )));
        }
        let Ok(available) = self.broker.usdt_balance().await else {
            return block("OKX_USDT_BALANCE_UNAVAILABLE");
        };
        if available.compare(requested).is_lt() {
            return block("INSUFFICIENT_AVAILABLE_USDT");
        }
        let current = self.broker.last_price(contract::SYMBOL).await;
        let rules = match self.broker.instrument_rules(contract::SYMBOL).await {
            Ok(rules) => rules,
            Err(error) => {
                return Ok(Some(format!(
                    "OKX_PREFLIGHT_UNAVAILABLE:{}",
                    safe(&error.0, 100)
                )))
            }
        };
        let (Some(current), Some(minimum)) = (
            current.filter(Dec::is_positive),
            rules.min_size.filter(Dec::is_positive),
        ) else {
            return block("OKX_INSTRUMENT_RULES_UNAVAILABLE");
        };
        match requested.div(&current, 12, Rounding::Down) {
            Some(estimated) if !estimated.compare(&minimum).is_lt() => Ok(None),
            _ => block("OKX_MINIMUM_SIZE_NOT_MET"),
        }
    }

    fn buy_context(&self, plan: &Plan, input: &LiveInput) -> Context {
        let mut context = Context::new();
        put(&mut context, "ownerAlias", contract::OWNER_ALIAS);
        put(&mut context, "strategyContract", contract::KEY);
        put(
            &mut context,
            "aggregateWeight",
            dec(&plan.total.aggregate_weight),
        );
        put(
            &mut context,
            "requestedNotionalUsdt",
            dec(&plan.total.requested_notional_usdt),
        );
        put(
            &mut context,
            "maxOrderNotionalUsdt",
            dec(&self.config.max_notional_usdt),
        );
        put(
            &mut context,
            "maxExposureUsdt",
            dec(&self.config.btc_base_max_exposure_usdt),
        );
        put(
            &mut context,
            "intentReasons",
            plan.total.aggregate_reasons.as_str(),
        );
        for (key, value) in &input.details {
            context.insert(format!("strategy.{key}"), value.clone());
        }
        context
    }

    async fn execute_buy(&self, run: &mut Run<'_>, plan: &Plan) -> Result<bool, Error> {
        let input = run.input;
        let bar = &input.bar;
        let client_id = client_order_id(Side::Buy, bar)?;
        let mut context = self.buy_context(plan, input);
        put(&mut context, "clientOrderId", client_id.as_str());
        put(&mut context, "barOpenTime", json_time(bar.open_time));
        put(&mut context, "barCloseTime", json_time(bar.close_time));
        put(&mut context, "signalVenue", contract::SOURCE);
        put(&mut context, "executionVenue", "okx");

        let weight = crate::text::plain(&plan.total.aggregate_weight);
        let reservation = Reservation {
            strategy_id: input.strategy_id,
            bar_open_time: bar.open_time,
            close: &bar.close,
            client_id: &client_id,
            weight: &weight,
            reasons: &plan.total.aggregate_reasons,
        };
        let lot_id = match rows::reserve_buy(self.pool(), reservation).await {
            Ok(id) => id,
            Err(error) if integrity_violation(&error) => {
                let outcome = "DUPLICATE_BAR_RESERVATION";
                self.audit(run, Outcome::Blocked, outcome, "BUY", false, None, context)
                    .await;
                return Ok(false);
            }
            Err(error) => {
                let text = error.to_string();
                let context = with_error(&context, &text);
                let outcome = "BUY_RESERVATION_FAILED";
                self.audit(run, Outcome::Error, outcome, "BUY", false, None, context)
                    .await;
                Self::alert(run, Level::Critical, messages::not_submitted("BUY", &text));
                return Ok(false);
            }
        };

        // Java passes the amount as a double.
        let amount = plan
            .total
            .requested_notional_usdt
            .set_scale(2, Rounding::HalfUp)
            .to_f64();
        let answer = self
            .broker
            .market_buy(contract::SYMBOL, amount, &client_id)
            .await;
        if let Err(BrokerError(text, Some(reason))) = &answer {
            let fill = not_placed(reason);
            let now = Utc::now().naive_utc();
            rows::apply_buy(
                self.pool(),
                input.strategy_id,
                lot_id,
                &client_id,
                &fill,
                now,
            )
            .await?;
            put(&mut context, "liveSignalId", lot_id);
            let context = with_error(&context, text);
            let outcome = "BUY_SUBMISSION_REJECTED";
            self.audit(
                run,
                Outcome::Error,
                outcome,
                "BUY",
                false,
                Some(lot_id),
                context,
            )
            .await;
            let message = messages::rejected("BUY", &client_id, text);
            Self::alert(run, Level::Critical, message);
            return Ok(false);
        }
        let fill = match answer
            .map_err(Error::from)
            .map(fill_of)
            .and_then(|fill| require_valid_fill(&fill).map(|()| fill))
        {
            Ok(fill) => fill,
            Err(error) => {
                // The V2 reservation stays as written, for reconciliation by client id.
                let text = error.to_string();
                put(&mut context, "liveSignalId", lot_id);
                let context = with_error(&context, &text);
                let outcome = "BUY_SUBMISSION_UNCONFIRMED";
                self.audit(
                    run,
                    Outcome::Error,
                    outcome,
                    "BUY",
                    false,
                    Some(lot_id),
                    context,
                )
                .await;
                let message = messages::unconfirmed("BUY", &client_id, &text);
                Self::alert(run, Level::Critical, message);
                return Ok(false);
            }
        };

        let applied = async {
            let applied = rows::apply_buy(
                self.pool(),
                input.strategy_id,
                lot_id,
                &client_id,
                &fill,
                Utc::now().naive_utc(),
            )
            .await?;
            self.record_applied(run, "BUY", &client_id, &fill, &applied)
                .await;
            effective_cost_per_net_unit(&fill)
        }
        .await;
        match applied {
            Ok(effective) => {
                put(&mut context, "liveSignalId", lot_id);
                put(&mut context, "providerOrderId", fill.order_id.as_str());
                put(&mut context, "avgPrice", opt_dec(fill.avg_price.as_ref()));
                put(&mut context, "grossQty", dec(&fill.gross));
                put(&mut context, "netQty", dec(&fill.qty));
                put(&mut context, "feeAmount", opt_dec(fill.fee_amount.as_ref()));
                put(&mut context, "feeCurrency", fill.fee_currency.clone());
                put(&mut context, "feeUsdt", opt_dec(fill.fee_usdt.as_ref()));
                put(&mut context, "effectiveEntryPrice", dec(&effective));
                self.audit(
                    run,
                    Outcome::Pass,
                    "BUY_FILLED",
                    "BUY",
                    true,
                    Some(lot_id),
                    context,
                )
                .await;
                let message = messages::buy_filled(bar.close_time, &input.intents, plan, &fill);
                Self::alert(run, Level::Info, message);
                Ok(true)
            }
            Err(error) => {
                let text = error.to_string();
                let context = with_error(&context, &text);
                let outcome = "BUY_FILL_RECONCILIATION_PENDING";
                self.audit(
                    run,
                    Outcome::Error,
                    outcome,
                    "BUY",
                    true,
                    Some(lot_id),
                    context,
                )
                .await;
                let message =
                    messages::reconciliation_pending("BUY", &fill.order_id, &client_id, &text);
                Self::alert(run, Level::Critical, message);
                Ok(false)
            }
        }
    }

    /// Looks up reserved client ids only; "not found" never allows a resubmission.
    async fn reconcile_pending(&self, run: &mut Run<'_>) -> Result<bool, Error> {
        let strategy = run.input.strategy_id;
        let mut pending = rows::owned(self.pool(), strategy).await?;
        pending.retain(Lot::unresolved);
        if pending.is_empty() {
            return Ok(false);
        }
        let mut seen = HashSet::new();
        for lot in &pending {
            // Older non-atomic reservations do not prove complete membership.
            if !lot.pending_v2() {
                continue;
            }
            let Some(client_id) = lot.client_id() else {
                continue;
            };
            if !seen.insert(client_id) {
                continue;
            }
            if let Err(error) = self.reconcile_one(run, lot, client_id).await {
                tracing::warn!(client_id, %error, "[TV509] reconciliation deferred");
            }
        }
        let context = one("pendingLotsAtStart", pending.len());
        let outcome = "RECONCILIATION_ONLY_NO_NEW_ORDER";
        self.audit(run, Outcome::Blocked, outcome, "HOLD", false, None, context)
            .await;
        Ok(true)
    }

    async fn reconcile_one(
        &self,
        run: &mut Run<'_>,
        lot: &Lot,
        client_id: &str,
    ) -> Result<(), Error> {
        let side = if lot.buy_reserved() { "BUY" } else { "SELL" };
        let Lookup::Found(receipt) = self.broker.lookup(contract::SYMBOL, client_id).await? else {
            return Ok(());
        };
        if receipt.client_order_id != client_id
            || !receipt.side.eq_ignore_ascii_case(side)
            || receipt.provider_order_id.trim().is_empty()
        {
            return Err(Error::rule("TV509_PROVIDER_IDENTITY_MISMATCH"));
        }
        let canceled = receipt.provider_state == "canceled";
        if !canceled && receipt.provider_state != "filled" {
            return Ok(());
        }
        let gross = &receipt.cumulative_gross_quantity;
        if gross.is_negative() || !canceled && gross.signum() == 0 {
            return Err(Error::rule("TV509_PROVIDER_QUANTITY_INVALID"));
        }
        let fill = Fill {
            order_id: receipt.provider_order_id.clone(),
            avg_price: receipt.average_price.clone(),
            gross: gross.clone(),
            qty: receipt.net_quantity.clone(),
            fee_amount: receipt.signed_fee_amount.clone(),
            fee_currency: receipt.fee_currency.clone(),
            fee_usdt: receipt.fee_usdt.clone(),
        };
        let strategy = run.input.strategy_id;
        let at = receipt.provider_at;
        let applied = if side == "BUY" {
            rows::apply_buy(self.pool(), strategy, lot.id, client_id, &fill, at).await?
        } else {
            rows::apply_sell(self.pool(), strategy, client_id, &fill, at).await?
        };
        self.record_applied(run, side, client_id, &fill, &applied)
            .await;
        Ok(())
    }

    /// One `SPOT_FILL_V1` row per lot, under the bar being handled now.
    async fn record_applied(
        &self,
        run: &mut Run<'_>,
        side: &str,
        client_id: &str,
        fill: &Fill,
        applied: &Applied,
    ) {
        for (lot_id, allocated) in &applied.allocations {
            let mut context = Context::new();
            put(&mut context, "schema", "SPOT_FILL_V1");
            put(&mut context, "provider", "OKX");
            put(&mut context, "side", side);
            put(&mut context, "clientOrderId", client_id);
            put(&mut context, "providerOrderId", fill.order_id.as_str());
            put(
                &mut context,
                "averagePrice",
                opt_dec(fill.avg_price.as_ref()),
            );
            put(&mut context, "grossQuantity", dec(&fill.gross));
            put(&mut context, "netQuantity", dec(&fill.qty));
            put(&mut context, "signedFee", opt_dec(fill.fee_amount.as_ref()));
            put(&mut context, "feeCurrency", fill.fee_currency.clone());
            put(&mut context, "feeUsdt", opt_dec(fill.fee_usdt.as_ref()));
            put(&mut context, "allocatedQuantity", dec(allocated));
            put(
                &mut context,
                "basis",
                "NORMALIZED_PROVIDER_RECEIPT_NOT_ESTIMATED_FEE",
            );
            let record = AuditRecord {
                event_type: "SPOT_FILL_V1",
                outcome: "INFO",
                strategy_id: Some(run.input.strategy_id),
                symbol: contract::SYMBOL.into(),
                interval_code: Some(contract::INTERVAL.into()),
                bar_open_time: Some(run.input.bar.open_time),
                blocker: None,
                reason: Some("NORMALIZED_PROVIDER_RECEIPT".into()),
                context,
                live_signal_id: Some(*lot_id),
            };
            self.write(run, record).await;
        }
    }

    async fn eligible_exits(&self, run: &mut Run<'_>) -> Result<(), Error> {
        let strategy = run.input.strategy_id;
        if rows::owned(self.pool(), strategy)
            .await?
            .iter()
            .any(Lot::unresolved)
        {
            return Ok(());
        }
        let client_id = client_order_id(Side::Sell, &run.input.bar)?;
        if rows::all(self.pool(), strategy)
            .await?
            .iter()
            .any(|lot| lot.client_id() == Some(client_id.as_str()))
        {
            return Ok(());
        }
        let mut open = rows::owned(self.pool(), strategy).await?;
        open.retain(|lot| {
            lot.open() && positive(lot.entry_price.as_ref()) && positive(lot.traded_qty.as_ref())
        });
        if open.is_empty() {
            return Ok(());
        }
        let price = self.broker.last_price(contract::SYMBOL).await;
        let Some(price) = price.filter(Dec::is_positive) else {
            run.report.exit_skipped = Some("EXIT_PRICE_UNAVAILABLE");
            return Ok(());
        };
        let trigger = Dec::lit(contract::NET_PROFIT_TRIGGER);
        let mut eligible = open;
        eligible.retain(|lot| !estimated_net_return(lot, &price).compare(&trigger).is_lt());
        let Some(first) = eligible.first().map(|lot| lot.id) else {
            return Ok(());
        };
        let rules = match self.broker.instrument_rules(contract::SYMBOL).await {
            Ok(rules) => rules,
            Err(error) => {
                let context = one("error", safe(&error.0, 240));
                let outcome = "EXIT_INSTRUMENT_RULES_UNAVAILABLE";
                self.audit(run, Outcome::Error, outcome, "SELL", false, None, context)
                    .await;
                return Ok(());
            }
        };
        let (Some(minimum), Some(lot_size)) = (
            rules.min_size.filter(Dec::is_positive),
            rules.lot_size.filter(Dec::is_positive),
        ) else {
            run.report.exit_skipped = Some("EXIT_INSTRUMENT_RULES_INCOMPLETE");
            return Ok(());
        };
        let requested = floor_to_lot(
            &eligible
                .iter()
                .filter_map(|lot| lot.traded_qty.as_ref())
                .fold(Dec::zero(), |sum, quantity| sum.add(quantity)),
            &lot_size,
        );
        if !requested.is_positive() || requested.compare(&minimum).is_lt() {
            return Ok(());
        }
        // A failure here ends the whole evaluation, as the exception does in Java.
        let available = self
            .broker
            .spot_holdings()
            .await?
            .into_iter()
            .find(|holding| holding.ccy.eq_ignore_ascii_case("BTC"))
            .map_or_else(Dec::zero, |holding| holding.available);
        if available.compare(&requested).is_lt() {
            let mut context = Context::new();
            put(&mut context, "requestedQty", dec(&requested));
            put(&mut context, "availableBtc", dec(&available));
            put(&mut context, "eligibleLots", eligible.len());
            let outcome = "STRATEGY_BTC_NOT_FULLY_AVAILABLE";
            self.audit(run, Outcome::Blocked, outcome, "SELL", false, None, context)
                .await;
            return Ok(());
        }

        let mut context = Context::new();
        put(&mut context, "clientOrderId", client_id.as_str());
        put(&mut context, "currentPrice", dec(&price));
        put(&mut context, "requestedQty", dec(&requested));
        let ids: Vec<i64> = eligible.iter().map(|lot| lot.id).collect();
        put(&mut context, "eligibleLotIds", ids);
        put(&mut context, "netProfitTrigger", dec(&trigger));

        let reserved =
            rows::reserve_sell(self.pool(), strategy, &eligible, &client_id, &requested).await;
        if let Err(error) = reserved {
            let text = error.to_string();
            let context = with_error(&context, &text);
            let outcome = "SELL_RESERVATION_FAILED";
            self.audit(
                run,
                Outcome::Error,
                outcome,
                "SELL",
                false,
                Some(first),
                context,
            )
            .await;
            Self::alert(run, Level::Critical, messages::not_submitted("SELL", &text));
            return Ok(());
        }

        let answer = self
            .broker
            .market_sell(contract::SYMBOL, &requested, Some(&client_id))
            .await;
        if let Err(BrokerError(text, Some(reason))) = &answer {
            let fill = not_placed(reason);
            let now = Utc::now().naive_utc();
            rows::apply_sell(self.pool(), strategy, &client_id, &fill, now).await?;
            let context = with_error(&context, text);
            let outcome = "SELL_SUBMISSION_REJECTED";
            self.audit(
                run,
                Outcome::Error,
                outcome,
                "SELL",
                false,
                Some(first),
                context,
            )
            .await;
            let message = messages::rejected("SELL", &client_id, text);
            Self::alert(run, Level::Critical, message);
            return Ok(());
        }
        let fill = match answer
            .map_err(Error::from)
            .map(fill_of)
            .and_then(|fill| require_valid_fill(&fill).map(|()| fill))
        {
            Ok(fill) => fill,
            Err(error) => {
                // The reservation of every lot stays for reconciliation by client id.
                let text = error.to_string();
                let context = with_error(&context, &text);
                let outcome = "SELL_SUBMISSION_UNCONFIRMED";
                self.audit(
                    run,
                    Outcome::Error,
                    outcome,
                    "SELL",
                    false,
                    Some(first),
                    context,
                )
                .await;
                let message = messages::unconfirmed("SELL", &client_id, &text);
                Self::alert(run, Level::Critical, message);
                return Ok(());
            }
        };

        let sold = if fill.gross.is_positive() {
            fill.gross.clone()
        } else {
            fill.qty.clone()
        };
        let applied = rows::apply_sell(
            self.pool(),
            strategy,
            &client_id,
            &fill,
            Utc::now().naive_utc(),
        )
        .await;
        let realized = match applied {
            Ok(applied) => {
                self.record_applied(run, "SELL", &client_id, &fill, &applied)
                    .await;
                applied.realized_pnl.unwrap_or_else(Dec::zero)
            }
            Err(error) => {
                let text = error.to_string();
                put(&mut context, "providerOrderId", fill.order_id.as_str());
                put(&mut context, "soldQty", dec(&sold));
                let context = with_error(&context, &text);
                let outcome = "SELL_FILL_RECONCILIATION_PENDING";
                self.audit(
                    run,
                    Outcome::Error,
                    outcome,
                    "SELL",
                    true,
                    Some(first),
                    context,
                )
                .await;
                let message =
                    messages::reconciliation_pending("SELL", &fill.order_id, &client_id, &text);
                Self::alert(run, Level::Critical, message);
                return Ok(());
            }
        };

        put(&mut context, "providerOrderId", fill.order_id.as_str());
        put(&mut context, "avgPrice", opt_dec(fill.avg_price.as_ref()));
        put(&mut context, "soldQty", dec(&sold));
        put(&mut context, "feeUsdt", opt_dec(fill.fee_usdt.as_ref()));
        put(&mut context, "realizedPnlUsdt", dec(&realized));
        put(&mut context, "unallocatedFillQty", 0);
        self.audit(
            run,
            Outcome::Pass,
            "SELL_FILLED",
            "SELL",
            true,
            Some(first),
            context,
        )
        .await;
        let message = messages::sell_filled(&fill, &sold, &requested, &realized);
        Self::alert(run, Level::Info, message);
        Ok(())
    }
}

/// The fill of an order that certainly does not exist, to release its reservation.
fn not_placed(reason: &str) -> Fill {
    Fill {
        order_id: format!("NOT_PLACED-{reason}"),
        avg_price: None,
        gross: Dec::zero(),
        qty: Dec::zero(),
        fee_amount: None,
        fee_currency: None,
        fee_usdt: None,
    }
}

/// What Spring reports as `DataIntegrityViolationException`.
fn integrity_violation(error: &Error) -> bool {
    let Error::Db(sqlx::Error::Database(database)) = error else {
        return false;
    };
    database
        .code()
        .is_some_and(|code| code.starts_with("23") || code.starts_with("22"))
}
