//! `BtcDraResearchCli`: exact checkpoints plus event and state hashes.

use crate::{replay, sha256, Checkpoint, Result, Window};
use agora_core::dra::{self, Bar, Event, Lot};
use agora_core::time::{self, NaiveDateTime};
use serde_json::{json, Value};

fn stamp(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn event_line(event: &Event) -> String {
    [
        event.event_type.name().to_string(),
        time::java_local(event.event_bar_open_time),
        time::java_local(event.signal_bar_open_time),
        event.lot_id.clone(),
        event.notional_usdt.to_plain_string(),
        event.fill_price.to_plain_string(),
        event.fill_qty.to_plain_string(),
        event.fee_usdt.to_plain_string(),
        event.net_pnl_usdt.to_plain_string(),
        event.net_return.to_plain_string(),
        event.reason.clone(),
    ]
    .join("\t")
}

fn lot(lot: &Lot) -> Value {
    json!({
        "lotId": lot.lot_id,
        "signalBarOpenTime": stamp(lot.signal_bar_open_time),
        "buyFillBarOpenTime": stamp(lot.buy_fill_bar_open_time),
        "grossBuyNotionalUsdt": crate::number(&lot.gross_buy_notional_usdt),
        "buyFillPrice": crate::number(&lot.buy_fill_price),
        "quantity": crate::number(&lot.quantity),
        "entryReason": lot.entry_reason,
        "exitQueuedAtBarOpenTime": lot.exit_queued_at_bar_open_time.map(stamp),
    })
}

/// Returns the window's report and whether its checkpoint matched.
pub fn window(name: &str, bars: &[Bar], range: Window) -> Result<(Value, bool)> {
    let mut ledger = String::new();
    let replayed = replay(bars, range, |_, events| {
        for event in events {
            ledger.push_str(&event_line(event));
            ledger.push('\n');
        }
    })?;
    let expected = Checkpoint::expected(name);
    let parity = replayed.checkpoint == expected;
    Ok((
        json!({
            "start": stamp(range.0),
            "end_exclusive": stamp(range.1),
            "checkpoint": replayed.checkpoint.object(),
            "expected_checkpoint": expected.object(),
            "checkpoint_parity": parity,
            "event_counts": replayed.counts(),
            "event_ledger_sha256": sha256(ledger.as_bytes()),
            "runtime_state_sha256": dra::state_sha256(&dra::state_json(&replayed.state)),
            "open_lots": replayed.state.open_lots.iter().map(lot).collect::<Vec<_>>(),
        }),
        parity,
    ))
}

pub fn report(
    bars: &[Bar],
    windows: &[(&str, Window)],
    file_name: &str,
    input_sha256: &str,
) -> Result<(Value, bool)> {
    let mut reports = serde_json::Map::new();
    let mut passed = true;
    for &(name, range) in windows {
        let (value, parity) = window(name, bars, range)?;
        passed &= parity;
        reports.insert(name.to_string(), value);
    }
    let status = if passed {
        "RUST_PARITY_PASS_RESEARCH_ONLY"
    } else {
        "RUST_PARITY_REJECT"
    };
    let report = json!({
        "schema_version": "RUST_DRA_RESEARCH_PARITY_V1",
        "status": status,
        "authorization": crate::AUTHORIZATION,
        "engine": crate::ENGINE,
        "policy": crate::POLICY,
        "input": {
            "file_name": file_name,
            "rows": bars.len(),
            "sha256": input_sha256,
            "first_open_time": stamp(bars[0].open_time),
            "last_close_time": stamp(bars[bars.len() - 1].close_time),
        },
        "windows": reports,
        "phase_b_required": [
            "cross_language_event_hash",
            "cross_language_fill_and_lot_hash",
            "cross_language_economic_state_hash",
            "representative_complex_overlay_parity",
        ],
    });
    Ok((report, passed))
}
