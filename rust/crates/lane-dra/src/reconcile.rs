//! `BtcDraOrderReconciliationService`: receipt maintenance. It never creates, claims,
//! retries, cancels or submits an order.

use agora_core::lifecycle::Side;
use agora_trade::{Broker, Lookup};
use serde_json::{json, Map, Value};

use crate::attempts::{self, fee_name, side_name, Attempt, Fill, POLICY_MODE};
use crate::audit::{self, NewAudit};
use crate::error::LaneError;
use crate::sql::{number, object};
use crate::{Context, MaintenanceReport};

const SYMBOL: &str = "BTCUSDT";

pub(crate) async fn run<B: Broker>(context: &Context<B>) -> MaintenanceReport {
    let mut report = MaintenanceReport::default();
    let config = &context.config;
    let Some(broker) = context.broker.as_ref() else {
        return report;
    };
    if !config.okx_enabled || !config.okx_private_credentials {
        return report;
    }
    // Isolate the sides so a broken buy receipt cannot starve sell reconciliation.
    for side in [Side::Buy, Side::Sell] {
        if let Err(error) = reconcile_side(context, broker, side, &mut report).await {
            tracing::warn!(
                "[DRA-Reconciliation] side={} {}",
                side_name(side),
                error.class
            );
            report.errors.push(error);
        }
    }
    if let Err(error) = reconcile_quantity(context, broker, &mut report).await {
        tracing::warn!(
            "[DRA-Reconciliation] quantity correction requires review {}",
            error.class
        );
        report.errors.push(error);
    }
    report
}

async fn reconcile_side<B: Broker>(
    context: &Context<B>,
    broker: &B,
    side: Side,
    report: &mut MaintenanceReport,
) -> Result<(), LaneError> {
    let Some(attempt) = attempts::find_outstanding(&context.store, side).await? else {
        return Ok(());
    };
    if attempt.state == agora_core::lifecycle::State::Reserved {
        return Ok(());
    }
    let mut values = object([
        ("schema", json!("DRA_RECEIPT_MAINTENANCE_V1")),
        ("executionAttemptId", json!(attempt.id)),
        ("clientOrderId", json!(attempt.client_order_id)),
        ("side", json!(side_name(side))),
        ("orderSent", json!(false)),
    ]);
    if let Err(error) = receipt(context, broker, &attempt, side, &mut values, report).await {
        attempts::mark_lookup_blocked(
            &context.store,
            attempt.id,
            &format!("RECEIPT_MAINTENANCE:{}", error.class),
            context.now(),
        )
        .await?;
        let audit = NewAudit::auto_trade_fail("DRA_RECEIPT_MAINTENANCE_UNRESOLVED", values);
        audit::write(context, &mut report.events, audit).await;
        report.errors.push(error);
    }
    Ok(())
}

async fn receipt<B: Broker>(
    context: &Context<B>,
    broker: &B,
    attempt: &Attempt,
    side: Side,
    values: &mut Map<String, Value>,
    report: &mut MaintenanceReport,
) -> Result<(), LaneError> {
    if attempt.strategy_contract != POLICY_MODE || attempt.side != side {
        return Err(LaneError::state("DRA_ATTEMPT_OWNERSHIP_MISMATCH"));
    }
    let Lookup::Found(snapshot) = broker.lookup(SYMBOL, &attempt.client_order_id).await? else {
        return attempts::mark_lookup_blocked(
            &context.store,
            attempt.id,
            "PROVIDER_ORDER_NOT_FOUND_NO_RETRY",
            context.now(),
        )
        .await;
    };
    let fill = Fill::from_lookup(&snapshot, side_name(side))?;
    let applied = match side {
        Side::Buy => attempts::apply_buy(&context.store, attempt.id, &fill, context.now()).await?,
        Side::Sell => {
            attempts::apply_sell(&context.store, attempt.id, &fill, context.now()).await?
        }
    };
    for (name, value) in object([
        ("providerOrderId", json!(fill.provider_order_id)),
        ("providerState", json!(fill.provider_state)),
        ("attemptState", json!(applied.state.name())),
        ("feeStatus", json!(fee_name(applied.fee_status))),
        ("appliedQuantityDelta", number(&applied.fill_quantity)),
        ("appliedFeeDeltaUsdt", number(&applied.fee_usdt)),
        ("realizedPnlDeltaUsdt", number(&applied.realized_pnl_delta)),
    ]) {
        values.insert(name, value);
    }
    if applied.fill_quantity.is_positive() {
        let audit = match side {
            Side::Sell => NewAudit::exit(
                attempt.live_signal_id,
                "DRA_RECEIPT_RECONCILED",
                values.clone(),
            ),
            Side::Buy => NewAudit::auto_trade_ok(attempt.live_signal_id, values.clone()),
        };
        audit::write(context, &mut report.events, audit).await;
    }
    Ok(())
}

async fn reconcile_quantity<B: Broker>(
    context: &Context<B>,
    broker: &B,
    report: &mut MaintenanceReport,
) -> Result<(), LaneError> {
    let Some(attempt) = attempts::find_quantity_correction(&context.store).await? else {
        return Ok(());
    };
    let Lookup::Found(snapshot) = broker.lookup(SYMBOL, &attempt.client_order_id).await? else {
        return Err(LaneError::state("DRA_QUANTITY_RECEIPT_NOT_FOUND"));
    };
    let fresh = Fill::from_lookup(&snapshot, "buy")?;
    let Some(correction) =
        attempts::correct_open_buy_quantity(&context.store, attempt.id, &fresh).await?
    else {
        return Ok(());
    };
    let values = object([
        ("schema", json!("DRA_OWNED_QUANTITY_V1")),
        ("executionAttemptId", json!(attempt.id)),
        ("providerOrderId", json!(fresh.provider_order_id)),
        ("previousQuantity", number(&correction.previous)),
        ("tradableQuantity", number(&correction.tradable)),
        ("providerNetQuantity", number(&correction.provider_net)),
        ("untradableDustQuantity", number(&correction.dust)),
        ("orderSent", json!(false)),
    ]);
    let audit = NewAudit::quantity_correction(correction.lot_id, values);
    audit::write(context, &mut report.events, audit).await;
    Ok(())
}
