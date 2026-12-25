//! `BtcDraLiveExecutionService`: at most one buy or one protected sell per fresh bar.

use agora_core::dec::{Dec, Rounding};
use agora_core::dra::{self, Event};
use agora_core::execution::{
    dra_buy_client_order_id, estimated_net_return, minimum_sell_price_for, trailing_exit_due,
};
use agora_core::lifecycle::{required_exit_price, Side, State};
use agora_core::position::DRA_V1_POSITION_PREFIX;
use agora_core::time::{java_json, TimeDelta};
use agora_trade::{stamp, Broker, BrokerError, Lookup, Snapshot, TradeResult};
use chrono::Timelike;
use serde_json::{json, Map, Value};

use crate::attempts::{self, fee_name, Attempt, Fill, Lot, POLICY_MODE};
use crate::audit::{self, NewAudit, LEDGER_STRATEGY_ID};
use crate::error::LaneError;
use crate::runtime::Observation;
use crate::sql::{self, cut, number, object, render};
use crate::{Context, LaneEvent};

const EXECUTION_MODE: &str = "OKX_SPOT_LIVE_CANARY";
const SYMBOL: &str = "BTCUSDT";
const RISK_PROFILE: &str = "DRA_NEW_BUY_RISK_MODE_V1";

type Values = Map<String, Value>;

fn put(values: &mut Values, name: &str, value: Value) {
    values.insert(name.to_string(), value);
}

fn optional(value: Option<&Dec>) -> Value {
    sql::optional_number(value)
}

/// Runs the adapter and records `SPOT_ENTRY_EVAL_V1` for a fresh bar, even on failure.
pub(crate) async fn evaluate<B: Broker>(
    context: &Context<B>,
    observation: &Observation,
    events: &mut Vec<LaneEvent>,
    exit_price_unavailable: &mut bool,
) -> (String, Option<LaneError>) {
    let mut run = Run {
        context,
        observation,
        events,
        exit_price_unavailable,
    };
    let (disposition, error) = match run.entry_and_exit().await {
        Ok(disposition) => (disposition, None),
        Err(error) => ("UNCONFIRMED_EXCEPTION".to_string(), Some(error)),
    };
    run.entry_evaluation(&disposition).await;
    (disposition, error)
}

struct Run<'a, B> {
    context: &'a Context<B>,
    observation: &'a Observation,
    events: &'a mut Vec<LaneEvent>,
    exit_price_unavailable: &'a mut bool,
}

impl<'a, B: Broker> Run<'a, B> {
    async fn entry_evaluation(&mut self, disposition: &str) {
        let bar = &self.observation.bar;
        let now = self.context.now();
        let (Some(open), Some(close)) = (bar.open_time, bar.close_time) else {
            return;
        };
        let fresh = self.observation.exact_fresh_single_bar()
            && bar.symbol == SYMBOL
            && bar.source == dra::SOURCE
            && bar.interval_code == dra::INTERVAL
            && open.minute() == 0
            && open.second() == 0
            && open.nanosecond() == 0
            && open + TimeDelta::hours(1) == close
            && close <= now
            && close >= now - TimeDelta::minutes(2)
            && bar.close.is_positive();
        if !fresh {
            return;
        }
        let Ok(notional) = self.context.config.new_buy_notional() else {
            return;
        };
        let values = object([
            ("schema", json!("SPOT_ENTRY_EVAL_V1")),
            ("owner", json!("DRA_V1")),
            ("candidate", json!(self.has_entry_signal())),
            ("candidateBasis", json!("VIRTUAL_ENTRY_QUEUED")),
            (
                "dailyDecision",
                json!(self.observation.step.signal.daily_decision),
            ),
            ("riskMode", json!(self.context.config.risk_mode.name())),
            ("riskProfile", json!(RISK_PROFILE)),
            ("newBuyNotionalUsdt", number(&notional)),
            ("disposition", json!(disposition)),
        ]);
        audit::write_entry_evaluation(self.context, self.events, open, values).await;
    }

    fn broker(&self) -> Result<&'a B, LaneError> {
        self.context
            .broker
            .as_ref()
            .ok_or_else(|| LaneError::state("DRA_LIVE_NOT_ARMED"))
    }

    fn profit_exit_armed(&self) -> bool {
        let config = &self.context.config;
        config.live_order_enabled()
            && config.okx_enabled
            && config.okx_private_credentials
            && self.context.broker.is_some()
    }

    fn has_entry_signal(&self) -> bool {
        self.observation.entry_event().is_some()
    }

    fn exit_scope_blocker(&self) -> Option<String> {
        if !self.profit_exit_armed() {
            return Some("DRA_LIVE_NOT_ARMED".into());
        }
        if !self.observation.exact_fresh_single_bar() {
            return Some("DRA_LIVE_REQUIRES_EXACT_FRESH_SINGLE_BAR".into());
        }
        let bar = &self.observation.bar;
        if bar.symbol.to_uppercase().replace(['-', '/', '_'], "") != SYMBOL
            || !bar.interval_code.eq_ignore_ascii_case(dra::INTERVAL)
            || !bar.source.eq_ignore_ascii_case(dra::SOURCE)
        {
            return Some("DRA_LIVE_SCOPE_NOT_ALLOWLISTED".into());
        }
        let now = self.context.now();
        let close = match (bar.open_time, bar.close_time) {
            (Some(open), Some(close))
                if open + TimeDelta::hours(1) == close && close <= now + TimeDelta::minutes(1) =>
            {
                close
            }
            _ => return Some("DRA_LIVE_BAR_NOT_CONFIRMED_CLOSED".into()),
        };
        let age = (now - close).num_minutes().max(0);
        if age > self.context.config.live_max_signal_age_minutes {
            return Some(format!("DRA_LIVE_SIGNAL_STALE_{age}_MINUTES"));
        }
        None
    }

    async fn entry_and_exit(&mut self) -> Result<String, LaneError> {
        if let Some(blocker) = self.exit_scope_blocker() {
            if self.has_entry_signal() {
                self.skip(&blocker, None).await;
            }
            return Ok(format!("SCOPE_BLOCKED:{blocker}"));
        }
        if self.reconcile_outstanding_buy().await? {
            if self.has_entry_signal() {
                self.skip("DRA_ENTRY_DEFERRED_BUY_RECONCILIATION", None)
                    .await;
            }
            return Ok("DEFERRED_BUY_RECONCILIATION".into());
        }
        let exit = self.eligible_exit().await?;
        if !(self.profit_exit_armed() && self.context.config.exact_canary()) {
            return Ok("SCOPE_BLOCKED:DRA_LIVE_NOT_ARMED".into());
        }
        if !exit && self.has_entry_signal() {
            return self.buy().await;
        } else if exit && self.has_entry_signal() {
            self.skip("DRA_ENTRY_DEFERRED_EXIT_HANDLING", None).await;
            return Ok("DEFERRED_EXIT_HANDLING".into());
        }
        Ok("NO_QUEUED_ENTRY".into())
    }

    async fn buy(&mut self) -> Result<String, LaneError> {
        let observation = self.observation;
        let context = self.context;
        let Some(entry) = observation.entry_event() else {
            return Ok("NO_QUEUED_ENTRY".into());
        };
        if let Some(blocker) = self.buy_blocker(entry).await? {
            self.skip(&blocker, None).await;
            return Ok(format!("BLOCKED:{blocker}"));
        }
        let client_order_id = dra_buy_client_order_id(entry.signal_bar_open_time)?;
        let notional = context.config.new_buy_notional()?;
        let mut values = self.base_context();
        put(&mut values, "action", json!("BUY"));
        put(&mut values, "clientOrderId", json!(client_order_id));
        put(
            &mut values,
            "signalBarOpenTime",
            json!(java_json(entry.signal_bar_open_time)),
        );
        put(&mut values, "requestedNotionalUsdt", number(&notional));
        put(&mut values, "entryReason", json!(entry.reason));

        let reservation = match self.reserve_row(entry, &client_order_id).await {
            Ok(reservation) => reservation,
            Err(error) if error.class == "DataIntegrityViolationException" => {
                self.skip("DRA_DUPLICATE_SIGNAL_RESERVATION", None).await;
                return Ok("DUPLICATE_SIGNAL_RESERVATION".into());
            }
            Err(error) => {
                self.failure("DRA_BUY_RESERVATION_FAILED", &values, &error.message)
                    .await;
                return Ok("UNCONFIRMED_RESERVATION_FAILED".into());
            }
        };
        put(&mut values, "liveSignalId", json!(reservation.id));
        let trigger = observation
            .bar
            .open_time
            .ok_or_else(|| LaneError::state("bar has no open time"))?;
        let attempt = attempts::reserve_buy(
            &context.store,
            reservation.id,
            trigger,
            &notional,
            context.now(),
        )
        .await;
        let attempt = match attempt {
            Ok(attempt) => attempt,
            Err(error) => {
                self.mark_row(
                    &reservation,
                    &format!("BUY_ATTEMPT_RESERVATION_FAILED:CL={client_order_id}"),
                )
                .await;
                self.failure(
                    "DRA_BUY_ATTEMPT_RESERVATION_FAILED",
                    &values,
                    &error.message,
                )
                .await;
                return Ok("UNCONFIRMED_ATTEMPT_RESERVATION_FAILED".into());
            }
        };
        put(&mut values, "executionAttemptId", json!(attempt.id));
        put(
            &mut values,
            "attemptSequence",
            json!(attempt.attempt_sequence),
        );
        put(
            &mut values,
            "reservedQuoteAmountUsdt",
            optional(attempt.requested_quote_amount.as_ref()),
        );
        let requested = match &attempt.requested_quote_amount {
            Some(requested) if *requested == notional => requested.clone(),
            _ => {
                self.skip("DRA_RESERVED_NOTIONAL_MISMATCH", Some(reservation.id))
                    .await;
                return Ok("UNCONFIRMED_RESERVED_NOTIONAL_MISMATCH".into());
            }
        };
        if !self
            .update_evidence(
                reservation.id,
                "DRA_LIVE_BUY_RESERVED",
                "LIVE_BUY_RESERVED",
                Some(false),
                &values,
            )
            .await
        {
            self.mark_row(
                &reservation,
                &format!("BUY_EVIDENCE_RESERVATION_FAILED:CL={client_order_id}"),
            )
            .await;
            self.failure(
                "DRA_BUY_EVIDENCE_RESERVATION_FAILED",
                &values,
                "DRA_EVIDENCE_UPDATE_FAILED",
            )
            .await;
            return Ok("UNCONFIRMED_EVIDENCE_RESERVATION_FAILED".into());
        }

        let broker = self.broker()?;
        let lookup = match broker.lookup(SYMBOL, &client_order_id).await {
            Ok(lookup) => lookup,
            Err(error) => {
                self.unresolved_lookup("BUY", &attempt, reservation.id, &mut values, &error)
                    .await?;
                return Ok("UNCONFIRMED_PROVIDER_LOOKUP".into());
            }
        };
        if let Lookup::Found(snapshot) = lookup {
            let fill = Fill::from_lookup(&snapshot, "buy")?;
            let handled = self
                .apply_buy(
                    &attempt,
                    &fill,
                    &mut values,
                    false,
                    "DRA_LIVE_BUY_PROVIDER_FOUND",
                )
                .await?;
            return Ok(buy_disposition(handled));
        }
        if !attempts::claim_for_submission(&context.store, attempt.id, context.now()).await? {
            self.skip("DRA_BUY_SUBMISSION_CLAIM_LOST", Some(reservation.id))
                .await;
            return Ok("UNCONFIRMED_SUBMISSION_CLAIM_LOST".into());
        }
        let amount = requested.set_scale(2, Rounding::HalfUp).to_f64();
        let fill = broker
            .market_buy(SYMBOL, amount, &client_order_id)
            .await
            .and_then(valid_fill);
        match fill {
            Ok(result) => {
                let fill = Fill::from_trade(&result, context.now());
                let handled = self
                    .apply_buy(&attempt, &fill, &mut values, true, "DRA_LIVE_BUY_FILLED")
                    .await?;
                Ok(buy_disposition(handled))
            }
            Err(BrokerError(text, Some(reason))) => {
                let fill = Fill::not_placed(&reason, &attempt.client_order_id, context.now());
                put(&mut values, "error", json!(cut(&text, 320)));
                self.apply_buy(
                    &attempt,
                    &fill,
                    &mut values,
                    false,
                    "DRA_LIVE_BUY_SUBMISSION_REJECTED",
                )
                .await?;
                self.failure("DRA_BUY_SUBMISSION_REJECTED", &values, &text)
                    .await;
                Ok("BUY_SUBMISSION_REJECTED".into())
            }
            Err(error) => {
                attempts::mark_submission_unknown(
                    &context.store,
                    attempt.id,
                    &format!("BUY_SUBMISSION:{}", cut(&error.0, 420)),
                    context.now(),
                )
                .await?;
                self.mark_row(
                    &reservation,
                    &format!(
                        "BUY_SUBMISSION_UNCONFIRMED:CL={client_order_id}:ERR={}",
                        cut(&error.0, 220)
                    ),
                )
                .await;
                put(&mut values, "submissionAmbiguous", json!(true));
                put(&mut values, "error", json!(cut(&error.0, 320)));
                self.update_evidence(
                    reservation.id,
                    "DRA_LIVE_BUY_SUBMISSION_UNCONFIRMED",
                    "LIVE_BUY_SUBMISSION_UNCONFIRMED",
                    None,
                    &values,
                )
                .await;
                self.failure("DRA_BUY_SUBMISSION_UNCONFIRMED", &values, &error.0)
                    .await;
                Ok("UNCONFIRMED_PROVIDER_SUBMISSION".into())
            }
        }
    }

    /// The lookup before a submission failed: nothing is posted.
    async fn unresolved_lookup(
        &mut self,
        side: &str,
        attempt: &Attempt,
        lot: i64,
        values: &mut Values,
        error: &BrokerError,
    ) -> Result<(), LaneError> {
        attempts::mark_lookup_blocked(
            &self.context.store,
            attempt.id,
            &format!("PRE_SUBMIT_LOOKUP:{}", cut(&error.0, 420)),
            self.context.now(),
        )
        .await?;
        put(values, "submissionAmbiguous", json!(true));
        put(values, "error", json!(cut(&error.0, 320)));
        self.update_evidence(
            lot,
            &format!("DRA_LIVE_{side}_LOOKUP_UNRESOLVED"),
            &format!("LIVE_{side}_LOOKUP_UNRESOLVED"),
            None,
            values,
        )
        .await;
        self.failure(&format!("DRA_{side}_LOOKUP_UNRESOLVED"), values, &error.0)
            .await;
        Ok(())
    }

    async fn reconcile_outstanding_buy(&mut self) -> Result<bool, LaneError> {
        let context = self.context;
        let Some(attempt) = attempts::find_outstanding(&context.store, Side::Buy).await? else {
            self.release_unattempted_reservations().await?;
            return Ok(false);
        };
        if attempt.state == State::Reserved {
            if Some(attempt.trigger_bar_open_time) == self.observation.bar.open_time {
                return Ok(true);
            }
            if let Err(error) = attempts::reject_stale_unsubmitted_buy(
                &context.store,
                attempt.id,
                "STALE_RESERVED_BUY_NOT_SUBMITTED",
                context.now(),
            )
            .await
            {
                let values = self.base_context();
                self.failure(
                    "DRA_STALE_BUY_RESERVATION_REJECT_FAILED",
                    &values,
                    &error.message,
                )
                .await;
            }
            return Ok(true);
        }
        let mut values = self.attempt_context("BUY_RECONCILIATION", &attempt);
        let receipt = match self
            .broker()?
            .lookup(SYMBOL, &attempt.client_order_id)
            .await
        {
            Ok(Lookup::NotFound) => Ok(None),
            Ok(Lookup::Found(snapshot)) => Fill::from_lookup(&snapshot, "buy").map(Some),
            Err(error) => Err(error.into()),
        };
        match receipt {
            Ok(None) => {
                attempts::mark_lookup_blocked(
                    &context.store,
                    attempt.id,
                    "PROVIDER_ORDER_NOT_FOUND_NO_RETRY",
                    context.now(),
                )
                .await?;
                put(&mut values, "providerOrderFound", json!(false));
                put(&mut values, "submissionAmbiguous", json!(true));
                self.update_evidence(
                    attempt.live_signal_id,
                    "DRA_LIVE_BUY_SUBMISSION_UNRESOLVED",
                    "LIVE_BUY_SUBMISSION_UNRESOLVED",
                    None,
                    &values,
                )
                .await;
                Ok(true)
            }
            Ok(Some(fill)) => {
                self.apply_buy(
                    &attempt,
                    &fill,
                    &mut values,
                    false,
                    "DRA_LIVE_BUY_RECONCILED",
                )
                .await
            }
            Err(error) => {
                self.unresolved_reconciliation(
                    "BUY",
                    "BUY_RECONCILIATION_LOOKUP:",
                    &attempt,
                    values,
                    &error,
                )
                .await?;
                Ok(true)
            }
        }
    }

    async fn unresolved_reconciliation(
        &mut self,
        side: &str,
        prefix: &str,
        attempt: &Attempt,
        mut values: Values,
        error: &LaneError,
    ) -> Result<(), LaneError> {
        attempts::mark_lookup_blocked(
            &self.context.store,
            attempt.id,
            &format!("{prefix}{}", cut(&error.message, 420)),
            self.context.now(),
        )
        .await?;
        put(&mut values, "submissionAmbiguous", json!(true));
        put(&mut values, "error", json!(cut(&error.message, 320)));
        self.update_evidence(
            attempt.live_signal_id,
            &format!("DRA_LIVE_{side}_RECONCILIATION_UNRESOLVED"),
            &format!("LIVE_{side}_RECONCILIATION_UNRESOLVED"),
            None,
            &values,
        )
        .await;
        self.failure(
            &format!("DRA_{side}_RECONCILIATION_UNRESOLVED"),
            &values,
            &error.message,
        )
        .await;
        Ok(())
    }

    async fn apply_buy(
        &mut self,
        attempt: &Attempt,
        fill: &Fill,
        values: &mut Values,
        sent_now: bool,
        action: &str,
    ) -> Result<bool, LaneError> {
        let context = self.context;
        match attempts::apply_buy(&context.store, attempt.id, fill, context.now()).await {
            Ok(applied) => {
                put(values, "providerOrderId", json!(fill.provider_order_id));
                put(values, "providerState", json!(fill.provider_state));
                put(values, "avgPrice", optional(fill.average_price.as_ref()));
                put(values, "grossQty", number(&fill.cumulative_gross));
                put(values, "netQty", number(&fill.net_quantity));
                put(values, "feeAmount", optional(fill.signed_fee.as_ref()));
                put(values, "feeCurrency", json!(fill.fee_currency));
                put(values, "feeUsdt", optional(fill.fee_usdt.as_ref()));
                put(values, "attemptState", json!(applied.state.name()));
                put(values, "feeStatus", json!(fee_name(applied.fee_status)));
                self.update_evidence(
                    attempt.live_signal_id,
                    action,
                    applied.state.name(),
                    Some(sent_now),
                    values,
                )
                .await;
                if applied.fill_quantity.is_positive()
                    && matches!(
                        applied.state,
                        State::ReconciledFilled | State::ReconciledPartial
                    )
                {
                    let audit = NewAudit::auto_trade_ok(attempt.live_signal_id, values.clone());
                    audit::write(context, self.events, audit).await;
                }
                Ok(true)
            }
            Err(error) => {
                self.unapplied(
                    "BUY",
                    "BUY_FILL_APPLY:",
                    attempt,
                    fill,
                    values,
                    sent_now,
                    &error,
                )
                .await?;
                Ok(false)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn unapplied(
        &mut self,
        side: &str,
        prefix: &str,
        attempt: &Attempt,
        fill: &Fill,
        values: &mut Values,
        sent_now: bool,
        error: &LaneError,
    ) -> Result<(), LaneError> {
        attempts::mark_lookup_blocked(
            &self.context.store,
            attempt.id,
            &format!("{prefix}{}", cut(&error.message, 420)),
            self.context.now(),
        )
        .await?;
        put(values, "providerOrderId", json!(fill.provider_order_id));
        put(values, "orderSent", json!(sent_now));
        put(values, "error", json!(cut(&error.message, 320)));
        self.update_evidence(
            attempt.live_signal_id,
            &format!("DRA_LIVE_{side}_FILL_APPLY_UNRESOLVED"),
            &format!("LIVE_{side}_FILL_APPLY_UNRESOLVED"),
            sent_now.then_some(true),
            values,
        )
        .await;
        self.failure(
            &format!("DRA_{side}_FILL_APPLY_UNRESOLVED"),
            values,
            &error.message,
        )
        .await;
        Ok(())
    }

    /// A crash between the lot row and its attempt row leaves a reservation no order can
    /// belong to: nothing is sent before the attempt exists. Java keeps it for good.
    async fn release_unattempted_reservations(&mut self) -> Result<(), LaneError> {
        for lot in self.owned_open_rows().await? {
            let marker = lot.filter_reason.as_deref().unwrap_or("");
            let reserved = [":BUY_RESERVED:", ":BUY_ATTEMPT_RESERVATION_FAILED:"]
                .iter()
                .any(|state| marker.contains(state));
            if lot.auto_traded == Some(true) || !reserved {
                continue;
            }
            let client_order_id = marker
                .split(':')
                .find_map(|part| part.strip_prefix("CL="))
                .unwrap_or("");
            let released = sqlx::query(
                "UPDATE bt_live_signal SET exit_time = ?, \
                 exit_reason = 'DRA_BUY_RESERVATION_EXPIRED', filter_reason = ? \
                 WHERE id = ? AND exit_time IS NULL AND auto_traded = 0 AND NOT EXISTS \
                 (SELECT 1 FROM bt_spot_execution_attempt a WHERE a.live_signal_id = ?)",
            )
            .bind(stamp(self.context.now()))
            .bind(position_reason(&format!(
                "BUY_RESERVATION_EXPIRED:CL={client_order_id}"
            )))
            .bind(lot.id)
            .bind(lot.id)
            .execute(self.context.store.pool())
            .await?;
            if released.rows_affected() == 1 {
                self.skip("DRA_UNATTEMPTED_BUY_RESERVATION_RELEASED", Some(lot.id))
                    .await;
            }
        }
        Ok(())
    }

    /// The highest hourly close since the lot was bought, or the price now if higher.
    /// Read from the stored bars each time, so a restart loses nothing.
    async fn peak_since(&self, lot: &Lot, price: &Dec) -> Result<Dec, LaneError> {
        // `bar_open_time` is the signal bar; the buy opens the hour after it.
        let row = sqlx::query(
            "SELECT /*+ SET_VAR(use_secondary_engine=OFF) */ CAST(MAX(close_price) AS CHAR) \
             AS peak FROM md_kline WHERE symbol = ? AND interval_code = ? AND source = ? \
             AND open_time > ?",
        )
        .bind(dra::SYMBOL)
        .bind(dra::INTERVAL)
        .bind(dra::SOURCE)
        .bind(stamp(lot.bar_open_time))
        .fetch_one(self.context.store.pool())
        .await?;
        Ok(match sql::dec(&row, "peak")? {
            Some(highest) if highest.compare(price).is_gt() => highest,
            _ => price.clone(),
        })
    }

    async fn eligible_exit(&mut self) -> Result<bool, LaneError> {
        let context = self.context;
        let outstanding = attempts::find_outstanding(&context.store, Side::Sell).await?;
        if let Some(attempt) = outstanding.filter(|a| a.state != State::Reserved) {
            self.reconcile_outstanding_sell(&attempt).await?;
            return Ok(true);
        }
        let open: Vec<Lot> = self
            .owned_open_rows()
            .await?
            .into_iter()
            .filter(|lot| {
                lot.auto_traded == Some(true)
                    && lot
                        .filter_reason
                        .as_deref()
                        .is_some_and(|r| r.contains(":OPEN:") || r.contains(":OPEN_PARTIAL:"))
            })
            .collect();
        let Some(lot) = open.first() else {
            return Ok(false);
        };
        if open.len() != 1 {
            self.skip("DRA_SINGLE_LOT_INVARIANT_BROKEN", Some(lot.id))
                .await;
            return Ok(false);
        }
        let (Some(entry), Some(traded)) = (
            lot.entry_price.as_ref().filter(|v| v.is_positive()),
            lot.traded_qty.as_ref().filter(|v| v.is_positive()),
        ) else {
            self.skip("DRA_OPEN_LOT_ACCOUNTING_INCOMPLETE", Some(lot.id))
                .await;
            return Ok(false);
        };
        let broker = self.broker()?;
        let price = match broker.last_price(SYMBOL).await {
            Some(price) if price.is_positive() => price,
            _ => {
                *self.exit_price_unavailable = true;
                return Ok(false);
            }
        };
        let net_return = estimated_net_return(traded, entry, &price);
        // `floor` is the least net return the order may fill at.
        let (floor, peak) = if self.context.config.trailing_exit {
            let peak = self.peak_since(lot, &price).await?;
            if !trailing_exit_due(traded, entry, &price, &peak) {
                return Ok(false);
            }
            (dra::min_realized_net_profit(), Some(peak))
        } else {
            if net_return.compare(&dra::net_profit_trigger()).is_lt() {
                return Ok(false);
            }
            (dra::net_profit_trigger(), None)
        };
        let rules = match broker.instrument_rules(SYMBOL).await {
            Ok(rules) => rules,
            Err(error) => {
                let values = self.base_context();
                self.failure("DRA_EXIT_INSTRUMENT_RULES_UNAVAILABLE", &values, &error.0)
                    .await;
                return Ok(false);
            }
        };
        let quantity = floor_to_lot(traded, rules.lot_size.as_ref());
        let too_small = if !quantity.is_positive() {
            true
        } else {
            let minimum = rules.min_size.as_ref().ok_or_else(|| LaneError {
                class: "NullPointerException",
                message: "minSz is null".into(),
            })?;
            quantity.compare(minimum).is_lt()
        };
        if too_small {
            self.skip("DRA_EXIT_MINIMUM_SIZE_NOT_MET", Some(lot.id))
                .await;
            return Ok(false);
        }
        let protection = match broker.taker_fee_rate(SYMBOL).await {
            Ok(rate) => rules
                .tick_size
                .as_ref()
                .ok_or_else(|| "INVALID_PROFIT_PRICE_INPUT".to_string())
                .and_then(|tick| {
                    minimum_sell_price_for(entry, tick, &rate, &floor).map_err(|e| e.0.to_string())
                })
                .map(|minimum| (rate, minimum)),
            Err(error) => Err(error.0),
        };
        let (fee_rate, minimum) = match protection {
            Ok(protection) => protection,
            Err(error) => {
                let values = self.base_context();
                self.failure("DRA_EXIT_PRICE_PROTECTION_UNAVAILABLE", &values, &error)
                    .await;
                return Ok(false);
            }
        };
        if price.compare(&minimum).is_lt() {
            return Ok(false);
        }
        let available = match broker.spot_holdings().await {
            Ok(holdings) => holdings
                .into_iter()
                .find(|h| h.ccy.eq_ignore_ascii_case("BTC"))
                .map_or_else(Dec::zero, |h| h.available),
            Err(error) => {
                let values = self.base_context();
                self.failure("DRA_EXIT_BTC_BALANCE_UNAVAILABLE", &values, &error.0)
                    .await;
                return Ok(false);
            }
        };
        if available.compare(&quantity).is_lt() {
            self.skip("DRA_OWNED_BTC_NOT_FULLY_AVAILABLE", Some(lot.id))
                .await;
            return Ok(false);
        }

        let trigger = self
            .observation
            .bar
            .open_time
            .ok_or_else(|| LaneError::state("bar has no open time"))?;
        let attempt =
            match attempts::reserve_sell(&context.store, lot.id, trigger, &quantity, context.now())
                .await
            {
                Ok(attempt) => attempt,
                Err(error) => {
                    let values = self.base_context();
                    self.failure(
                        "DRA_SELL_ATTEMPT_RESERVATION_FAILED",
                        &values,
                        &error.message,
                    )
                    .await;
                    return Ok(false);
                }
            };
        if attempt.state != State::Reserved {
            self.reconcile_outstanding_sell(&attempt).await?;
            return Ok(true);
        }

        let client_order_id = attempt.client_order_id.clone();
        let mut values = self.base_context();
        put(&mut values, "action", json!("SELL"));
        put(&mut values, "executionAttemptId", json!(attempt.id));
        put(
            &mut values,
            "attemptSequence",
            json!(attempt.attempt_sequence),
        );
        put(&mut values, "clientOrderId", json!(client_order_id));
        put(&mut values, "liveSignalId", json!(lot.id));
        put(&mut values, "currentPrice", number(&price));
        put(&mut values, "requestedQty", number(&quantity));
        put(&mut values, "exitProfile", json!("DRA_PROFIT_EXIT_IOC_V1"));
        put(&mut values, "orderType", json!("ioc"));
        put(&mut values, "minimumSellPrice", number(&minimum));
        put(&mut values, "observedTakerFeeRate", number(&fee_rate));
        put(&mut values, "estimatedNetReturn", number(&net_return));
        if let Some(peak) = &peak {
            put(&mut values, "trailingPeakPrice", number(peak));
        }
        if attempt.requested_base_quantity.as_ref() != Some(&quantity) {
            self.failure(
                "DRA_RESERVED_SELL_QUANTITY_MISMATCH",
                &values,
                "Reserved quantity differs from owned sell quantity",
            )
            .await;
            return Ok(false);
        }
        if !self
            .update_evidence(
                lot.id,
                "DRA_LIVE_SELL_RESERVED",
                "LIVE_SELL_RESERVED",
                Some(false),
                &values,
            )
            .await
        {
            self.failure(
                "DRA_SELL_EVIDENCE_RESERVATION_FAILED",
                &values,
                "DRA_EVIDENCE_UPDATE_FAILED",
            )
            .await;
            return Ok(false);
        }

        let lookup = match broker.lookup(SYMBOL, &client_order_id).await {
            Ok(lookup) => lookup,
            Err(error) => {
                self.unresolved_lookup("SELL", &attempt, lot.id, &mut values, &error)
                    .await?;
                return Ok(false);
            }
        };
        if let Lookup::Found(snapshot) = lookup {
            let fill = Fill::from_lookup(&snapshot, "sell")?;
            return self
                .apply_sell(
                    &attempt,
                    &fill,
                    &mut values,
                    false,
                    "DRA_LIVE_SELL_PROVIDER_FOUND",
                )
                .await;
        }
        if !attempts::claim_for_submission(&context.store, attempt.id, context.now()).await? {
            self.skip("DRA_SELL_SUBMISSION_CLAIM_LOST", Some(lot.id))
                .await;
            return Ok(false);
        }
        let snapshot: Snapshot = match broker
            .ioc_sell(SYMBOL, &quantity, &minimum, &client_order_id)
            .await
        {
            Ok(snapshot) => snapshot,
            Err(BrokerError(text, Some(reason))) => {
                let fill = Fill::not_placed(&reason, &attempt.client_order_id, context.now());
                put(&mut values, "error", json!(cut(&text, 320)));
                self.apply_sell(
                    &attempt,
                    &fill,
                    &mut values,
                    false,
                    "DRA_LIVE_SELL_SUBMISSION_REJECTED",
                )
                .await?;
                self.failure("DRA_SELL_SUBMISSION_REJECTED", &values, &text)
                    .await;
                // Nothing is bought on a bar whose exit failed.
                return Ok(true);
            }
            Err(error) => {
                attempts::mark_submission_unknown(
                    &context.store,
                    attempt.id,
                    &format!("SELL_SUBMISSION:{}", cut(&error.0, 420)),
                    context.now(),
                )
                .await?;
                put(&mut values, "submissionAmbiguous", json!(true));
                put(&mut values, "error", json!(cut(&error.0, 320)));
                self.update_evidence(
                    lot.id,
                    "DRA_LIVE_SELL_SUBMISSION_UNCONFIRMED",
                    "LIVE_SELL_SUBMISSION_UNCONFIRMED",
                    None,
                    &values,
                )
                .await;
                self.failure("DRA_SELL_SUBMISSION_UNCONFIRMED", &values, &error.0)
                    .await;
                return Ok(false);
            }
        };
        let fill = Fill::from_lookup(&snapshot, "sell")?;
        self.apply_sell(
            &attempt,
            &fill,
            &mut values,
            true,
            "DRA_LIVE_SELL_PROVIDER_RESPONSE",
        )
        .await
    }

    async fn reconcile_outstanding_sell(&mut self, attempt: &Attempt) -> Result<(), LaneError> {
        let context = self.context;
        let mut values = self.attempt_context("SELL_RECONCILIATION", attempt);
        let receipt = match self
            .broker()?
            .lookup(SYMBOL, &attempt.client_order_id)
            .await
        {
            Ok(Lookup::NotFound) => Ok(None),
            Ok(Lookup::Found(snapshot)) => Fill::from_lookup(&snapshot, "sell").map(Some),
            Err(error) => Err(error.into()),
        };
        match receipt {
            Ok(None) => {
                attempts::mark_lookup_blocked(
                    &context.store,
                    attempt.id,
                    "PROVIDER_ORDER_NOT_FOUND_NO_RETRY",
                    context.now(),
                )
                .await?;
                put(&mut values, "providerOrderFound", json!(false));
                put(&mut values, "submissionAmbiguous", json!(true));
                self.update_evidence(
                    attempt.live_signal_id,
                    "DRA_LIVE_SELL_SUBMISSION_UNRESOLVED",
                    "LIVE_SELL_SUBMISSION_UNRESOLVED",
                    None,
                    &values,
                )
                .await;
            }
            Ok(Some(fill)) => {
                self.apply_sell(
                    attempt,
                    &fill,
                    &mut values,
                    false,
                    "DRA_LIVE_SELL_RECONCILED",
                )
                .await?;
            }
            Err(error) => {
                self.unresolved_reconciliation(
                    "SELL",
                    "RECONCILIATION_LOOKUP:",
                    attempt,
                    values,
                    &error,
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn apply_sell(
        &mut self,
        attempt: &Attempt,
        fill: &Fill,
        values: &mut Values,
        sent_now: bool,
        action: &str,
    ) -> Result<bool, LaneError> {
        let context = self.context;
        match attempts::apply_sell(&context.store, attempt.id, fill, context.now()).await {
            Ok(applied) => {
                put(values, "providerOrderId", json!(fill.provider_order_id));
                put(values, "providerState", json!(fill.provider_state));
                put(values, "avgPrice", optional(fill.average_price.as_ref()));
                put(
                    values,
                    "providerCumulativeGrossQty",
                    number(&fill.cumulative_gross),
                );
                put(values, "appliedSoldQty", number(&applied.fill_quantity));
                put(
                    values,
                    "remainingQty",
                    number(&applied.remaining_lot_quantity),
                );
                put(values, "appliedFeeUsdt", number(&applied.fee_usdt));
                put(
                    values,
                    "realizedPnlDeltaUsdt",
                    number(&applied.realized_pnl_delta),
                );
                put(values, "attemptState", json!(applied.state.name()));
                put(values, "feeStatus", json!(fee_name(applied.fee_status)));
                self.update_evidence(
                    attempt.live_signal_id,
                    action,
                    applied.state.name(),
                    Some(sent_now),
                    values,
                )
                .await;
                if applied.fill_quantity.is_positive() {
                    let audit = NewAudit::exit(
                        attempt.live_signal_id,
                        "DRA_LIVE_SELL_FILLED",
                        values.clone(),
                    );
                    audit::write(context, self.events, audit).await;
                }
                Ok(true)
            }
            Err(error) => {
                self.unapplied(
                    "SELL",
                    "FILL_APPLY:",
                    attempt,
                    fill,
                    values,
                    sent_now,
                    &error,
                )
                .await?;
                Ok(false)
            }
        }
    }

    async fn buy_blocker(&self, entry: &Event) -> Result<Option<String>, LaneError> {
        let context = self.context;
        let blocked = |code: &str| Ok(Some(code.to_string()));
        if !context.config.exact_canary() {
            return blocked("DRA_CANARY_CONFIGURATION_NOT_EXACT_30_USDT");
        }
        let duplicate = sqlx::query(
            "SELECT id FROM bt_live_signal WHERE strategy_id = ? AND symbol = ? \
             AND interval_code = ? AND bar_open_time = ?",
        )
        .bind(LEDGER_STRATEGY_ID)
        .bind(SYMBOL)
        .bind(dra::INTERVAL)
        .bind(stamp(entry.signal_bar_open_time))
        .fetch_optional(context.store.pool())
        .await?;
        if duplicate.is_some() {
            return blocked("DRA_DUPLICATE_SIGNAL_ALREADY_RESERVED");
        }
        let open = self.owned_open_rows().await?;
        if open.iter().any(|lot| lot.auto_traded != Some(true)) {
            return blocked("DRA_UNRESOLVED_ORDER_RESERVATION");
        }
        if !open.is_empty() {
            return blocked("DRA_SINGLE_LOT_ALREADY_OPEN");
        }
        let broker = self.broker()?;
        let notional = context.config.new_buy_notional()?;
        let Ok(available) = broker.usdt_balance().await else {
            return blocked("DRA_OKX_USDT_BALANCE_UNAVAILABLE");
        };
        if available.compare(&notional).is_lt() {
            return blocked("DRA_INSUFFICIENT_AVAILABLE_USDT");
        }
        let current = broker.last_price(SYMBOL).await;
        let rules = match broker.instrument_rules(SYMBOL).await {
            Ok(rules) => rules,
            Err(error) => {
                return Ok(Some(format!(
                    "DRA_OKX_PREFLIGHT_UNAVAILABLE:{}",
                    cut(&error.0, 100)
                )))
            }
        };
        let (Some(current), Some(minimum)) = (
            current.filter(Dec::is_positive),
            rules.min_size.filter(Dec::is_positive),
        ) else {
            return blocked("DRA_OKX_INSTRUMENT_RULES_UNAVAILABLE");
        };
        let estimated = notional.div(&current, 12, Rounding::Down);
        if estimated.is_none_or(|quantity| quantity.compare(&minimum).is_lt()) {
            return blocked("DRA_OKX_MINIMUM_SIZE_NOT_MET");
        }
        Ok(None)
    }

    /// Inserts the durable `BUY_RESERVED` row; its unique key stops a second buy.
    async fn reserve_row(
        &self,
        entry: &Event,
        client_order_id: &str,
    ) -> Result<Reservation, LaneError> {
        let close = &self.observation.bar.close;
        let now = self.context.now();
        let mut row = Reservation {
            id: 0,
            bar_open_time: stamp(entry.signal_bar_open_time),
            entry_price: close.to_plain_string(),
            suggested_tp: if close.is_positive() {
                required_exit_price(close)
            } else {
                close.clone()
            }
            .to_plain_string(),
            notified_at: stamp(now),
            exchange_order_id: cut(&format!("PENDING:{client_order_id}"), 50),
            filter_reason: position_reason(&format!(
                "BUY_RESERVED:CL={client_order_id}:REASON={}",
                cut(&entry.reason, 240)
            )),
        };
        row.id = sqlx::query(
            "INSERT INTO bt_live_signal (strategy_id, symbol, interval_code, bar_open_time, \
             entry_price, suggested_tp, score, nn_output, notified_at, auto_traded, \
             exchange_order_id, side, filter_reason, created_at, trailing_state) \
             VALUES (?, ?, ?, ?, ?, ?, 1.0000, 0.0000, ?, 0, ?, 'LONG', ?, ?, 'ENTERED')",
        )
        .bind(LEDGER_STRATEGY_ID)
        .bind(SYMBOL)
        .bind(dra::INTERVAL)
        .bind(&row.bar_open_time)
        .bind(&row.entry_price)
        .bind(&row.suggested_tp)
        .bind(&row.notified_at)
        .bind(&row.exchange_order_id)
        .bind(&row.filter_reason)
        .bind(stamp(now))
        .execute(self.context.store.pool())
        .await?
        .last_insert_id() as i64;
        Ok(row)
    }

    /// Java saves the detached entity it inserted, so every column returns to its value
    /// at insertion, even if another process has filled the lot since.
    async fn mark_row(&self, row: &Reservation, state: &str) {
        let result = sqlx::query(
            "UPDATE bt_live_signal SET strategy_id = ?, symbol = ?, interval_code = ?, \
             bar_open_time = ?, entry_price = ?, suggested_sl = NULL, suggested_tp = ?, \
             score = 1.0000, nn_output = 0.0000, notified_at = ?, exit_price = NULL, \
             exit_time = NULL, exit_reason = NULL, realized_pnl = NULL, auto_traded = 0, \
             exchange_order_id = ?, actual_entry_price = NULL, traded_qty = NULL, \
             oco_qty = NULL, oco_order_list_id = NULL, side = 'LONG', filter_reason = ?, \
             last_aging_alert_at = NULL, trailing_state = 'ENTERED', trailing_atr = NULL, \
             trailing_high = NULL, trailing_last_transition_at = NULL WHERE id = ?",
        )
        .bind(LEDGER_STRATEGY_ID)
        .bind(SYMBOL)
        .bind(dra::INTERVAL)
        .bind(&row.bar_open_time)
        .bind(&row.entry_price)
        .bind(&row.suggested_tp)
        .bind(&row.notified_at)
        .bind(&row.exchange_order_id)
        .bind(position_reason(state))
        .bind(row.id)
        .execute(self.context.store.pool())
        .await;
        if let Err(error) = result {
            tracing::error!(
                "[DRA-LIVE] failed to persist reservation state liveSignal={} {error}",
                row.id
            );
        }
    }

    async fn owned_open_rows(&self) -> Result<Vec<Lot>, LaneError> {
        let rows = sqlx::query(&attempts::select_lot(
            "WHERE strategy_id = ? AND symbol = ? AND interval_code = ? AND exit_time IS NULL \
             AND notified_at IS NOT NULL ORDER BY bt_live_signal.id",
        ))
        .bind(LEDGER_STRATEGY_ID)
        .bind(SYMBOL)
        .bind(dra::INTERVAL)
        .fetch_all(self.context.store.pool())
        .await?;
        let mut owned = Vec::new();
        for row in &rows {
            let lot = attempts::lot_row(row)?;
            if lot.owned() {
                owned.push(lot);
            }
        }
        Ok(owned)
    }

    /// Writes the live outcome into the bar's evidence row. `false` when it could not.
    async fn update_evidence(
        &self,
        lot: i64,
        action: &str,
        final_outcome: &str,
        order_sent: Option<bool>,
        live: &Values,
    ) -> bool {
        match self
            .try_update_evidence(lot, action, final_outcome, order_sent, live)
            .await
        {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(
                    "[DRA-LIVE] evidence update failed evidenceId={} action={action} {error}",
                    self.observation.evidence_id
                );
                false
            }
        }
    }

    async fn try_update_evidence(
        &self,
        lot: i64,
        action: &str,
        final_outcome: &str,
        order_sent: Option<bool>,
        live: &Values,
    ) -> Result<(), LaneError> {
        let pool = self.context.store.pool();
        let id = self.observation.evidence_id;
        let query = format!(
            "SELECT {} FROM bt_runtime_decision_evidence WHERE id = ?",
            sql::columns(&["policy_mode", "features_snapshot_json"])
        );
        let row = sqlx::query(&query)
            .bind(id)
            .fetch_optional(pool)
            .await?
            .ok_or_else(|| LaneError::state("DRA_EVIDENCE_NOT_FOUND"))?;
        if sql::text(&row, "policy_mode")?.as_deref() != Some(POLICY_MODE) {
            return Err(LaneError::state("DRA_EVIDENCE_POLICY_MISMATCH"));
        }
        let snapshot = sql::required(&row, "features_snapshot_json")?;
        let mut snapshot: Values =
            serde_json::from_str(&snapshot).map_err(|e| LaneError::state(e.to_string()))?;
        put(&mut snapshot, "liveImplementationPresent", json!(true));
        put(&mut snapshot, "orderSent", json!(order_sent));
        put(&mut snapshot, "liveSignalId", json!(lot));
        put(&mut snapshot, "liveAction", json!(action));
        put(&mut snapshot, "liveExecution", Value::Object(live.clone()));
        let suppression = match order_sent {
            Some(true) => None,
            None => Some("PROVIDER_SUBMISSION_OUTCOME_UNCONFIRMED"),
            Some(false) => Some("DURABLE_RESERVATION_BEFORE_PROVIDER_SUBMISSION"),
        };
        sqlx::query(
            "UPDATE bt_runtime_decision_evidence SET features_snapshot_json = ?, \
             execution_mode = ?, order_sent = ?, live_signal_id = ?, selected_action = ?, \
             decision = ?, final_outcome = ?, reason = ?, suppression_reason = ?, \
             execution_preview_json = ?, updated_at = ? WHERE id = ?",
        )
        .bind(render(&snapshot))
        .bind(EXECUTION_MODE)
        .bind(order_sent)
        .bind(lot)
        .bind(action)
        .bind(if action.contains("SELL") {
            "SELL"
        } else {
            "BUY"
        })
        .bind(final_outcome)
        .bind(action)
        .bind(suppression)
        .bind(render(live))
        .bind(stamp(self.context.now()))
        .bind(id)
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn skip(&mut self, blocker: &str, lot: Option<i64>) {
        let mut values = self.base_context();
        put(&mut values, "blocker", json!(blocker));
        put(&mut values, "entryEvidenceSchema", json!("LIVE_ENTRY_V1"));
        put(
            &mut values,
            "entryCandidate",
            json!(self.has_entry_signal()),
        );
        put(
            &mut values,
            "freshSignal",
            json!(self.observation.exact_fresh_single_bar()),
        );
        let audit = NewAudit::entry_skip(
            self.observation.bar.open_time,
            cut(blocker, 64),
            blocker,
            values,
            lot,
        );
        audit::write(self.context, self.events, audit).await;
    }

    async fn failure(&mut self, reason: &str, values: &Values, error: &str) {
        let mut copy = values.clone();
        put(&mut copy, "error", json!(cut(error, 320)));
        audit::write(
            self.context,
            self.events,
            NewAudit::auto_trade_fail(reason, copy),
        )
        .await;
    }

    fn base_context(&self) -> Values {
        let config = &self.context.config;
        let notional = config
            .exact_canary()
            .then(|| config.new_buy_notional().ok())
            .flatten();
        let bar = &self.observation.bar;
        object([
            ("ownerAlias", json!("DRA")),
            ("strategyContract", json!(POLICY_MODE)),
            ("runtimeLedgerStrategyId", json!(LEDGER_STRATEGY_ID)),
            ("executionMode", json!(EXECUTION_MODE)),
            ("signalVenue", json!(dra::SOURCE)),
            ("executionVenue", json!("okx")),
            ("barOpenTime", json!(bar.open_time.map(java_json))),
            ("barCloseTime", json!(bar.close_time.map(java_json))),
            ("evidenceId", json!(self.observation.evidence_id)),
            ("liveNotionalUsdt", optional(notional.as_ref())),
            ("riskModeAtEvaluation", json!(config.risk_mode.name())),
            ("riskProfile", json!(RISK_PROFILE)),
            ("riskModeScope", json!("NEW_BUYS_ONLY")),
            (
                "maxLiveExposureUsdt",
                number(&config.max_live_exposure_usdt),
            ),
            ("singleLot", json!(true)),
            ("ocoModified", json!(false)),
            ("gridModified", json!(false)),
            ("telegramSent", json!(false)),
        ])
    }

    fn attempt_context(&self, action: &str, attempt: &Attempt) -> Values {
        let mut values = self.base_context();
        put(&mut values, "action", json!(action));
        put(&mut values, "executionAttemptId", json!(attempt.id));
        put(
            &mut values,
            "attemptSequence",
            json!(attempt.attempt_sequence),
        );
        put(&mut values, "clientOrderId", json!(attempt.client_order_id));
        put(&mut values, "liveSignalId", json!(attempt.live_signal_id));
        values
    }
}

/// The inserted row, kept as Java keeps the detached entity.
struct Reservation {
    id: i64,
    bar_open_time: String,
    entry_price: String,
    suggested_tp: String,
    notified_at: String,
    exchange_order_id: String,
    filter_reason: String,
}

fn position_reason(suffix: &str) -> String {
    cut(&format!("{DRA_V1_POSITION_PREFIX}{suffix}"), 500)
}

fn buy_disposition(handled: bool) -> String {
    if handled {
        "BUY_PATH_HANDLED"
    } else {
        "UNCONFIRMED_PROVIDER_RECONCILIATION"
    }
    .to_string()
}

fn valid_fill(fill: TradeResult) -> Result<TradeResult, BrokerError> {
    if fill.order_id.trim().is_empty() || !fill.avg_price.is_positive() || !fill.qty.is_positive() {
        return Err(BrokerError("DRA_OKX_FILL_INCOMPLETE".into(), None));
    }
    Ok(fill)
}

pub(crate) async fn stranded_lot<B: Broker>(context: &Context<B>) -> Option<(i64, String)> {
    if !context.config.live_order_enabled() {
        return None;
    }
    let broker = context.broker.as_ref()?;
    let rows = sqlx::query(&attempts::select_lot(
        "WHERE strategy_id = ? AND symbol = ? AND interval_code = ? AND exit_time IS NULL \
         AND auto_traded = 1 ORDER BY bt_live_signal.id",
    ))
    .bind(LEDGER_STRATEGY_ID)
    .bind(SYMBOL)
    .bind(dra::INTERVAL)
    .fetch_all(context.store.pool())
    .await
    .ok()?;
    let lots: Vec<Lot> = rows
        .iter()
        .filter_map(|row| attempts::lot_row(row).ok())
        .collect();
    if lots.is_empty() {
        return None;
    }
    let rules = broker.instrument_rules(SYMBOL).await.ok()?;
    let minimum = rules.min_size.as_ref()?;
    lots.iter().find_map(|lot| {
        let traded = lot.traded_qty.as_ref()?;
        floor_to_lot(traded, rules.lot_size.as_ref())
            .compare(minimum)
            .is_lt()
            .then(|| (lot.id, traded.to_plain_string()))
    })
}

fn floor_to_lot(quantity: &Dec, lot_size: Option<&Dec>) -> Dec {
    let Some(lot) = lot_size.filter(|l| l.is_positive() && quantity.is_positive()) else {
        return Dec::zero();
    };
    quantity
        .div(lot, 0, Rounding::Down)
        .map_or_else(Dec::zero, |lots| lots.mul(lot).strip_trailing_zeros())
}
