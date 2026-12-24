//! `BtcDraEconomicLedgerParityCli`: normalized event, fill, state and lot ledgers, byte
//! for byte the files the Java and Python ledger tools write.

use crate::{replay, sha256, Checkpoint, Result, Window};
use agora_core::dec::{Dec, Rounding};
use agora_core::dra::{Bar, Event, EventType, Lot, State};
use agora_core::time::NaiveDateTime;
use serde_json::{json, Value};
use std::path::Path;

fn stamp(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn optional(value: Option<NaiveDateTime>) -> String {
    value.map(stamp).unwrap_or_default()
}

fn money(value: &Dec) -> String {
    value.set_scale(8, Rounding::HalfUp).to_plain_string()
}

fn quantity(value: &Dec) -> String {
    value.set_scale(12, Rounding::Down).to_plain_string()
}

fn event_line(event: &Event) -> String {
    [
        event.event_type.name().to_string(),
        stamp(event.event_bar_open_time),
        stamp(event.signal_bar_open_time),
        event.lot_id.clone(),
        money(&event.notional_usdt),
        money(&event.fill_price),
        quantity(&event.fill_qty),
        money(&event.fee_usdt),
        money(&event.net_pnl_usdt),
        money(&event.net_return),
        event.reason.clone(),
    ]
    .join("\t")
}

fn lot_line(lot: &Lot) -> String {
    [
        lot.lot_id.clone(),
        stamp(lot.signal_bar_open_time),
        stamp(lot.buy_fill_bar_open_time),
        money(&lot.gross_buy_notional_usdt),
        money(&lot.buy_fill_price),
        quantity(&lot.quantity),
        lot.entry_reason.clone(),
        optional(lot.exit_queued_at_bar_open_time),
    ]
    .join("\t")
}

fn state_line(state: &State) -> String {
    let lot_book: String = state
        .open_lots
        .iter()
        .map(|lot| lot_line(lot) + "\n")
        .collect();
    [
        optional(state.last_processed_bar_open_time),
        optional(state.armed_at),
        optional(state.arm_expires_at),
        optional(state.last_entry_signal_bar_open_time),
        optional(state.pending_signal_bar_open_time),
        money(&state.pending_buy_notional_usdt),
        state.pending_reason.clone(),
        state.open_lots.len().to_string(),
        sha256(lot_book.as_bytes()),
        money(&state.total_buy_notional_usdt),
        money(&state.total_sell_proceeds_usdt),
        money(&state.realized_pnl_usdt),
        money(&state.total_fees_usdt),
        money(&state.open_cost_usdt),
        quantity(&state.inventory_qty),
        money(&state.inventory_value_usdt),
        money(&state.unrealized_pnl_usdt),
        money(&state.total_pnl_usdt),
        state.buy_fill_count.to_string(),
        state.sell_fill_count.to_string(),
        state.winning_exit_count.to_string(),
        state.deferred_exit_count.to_string(),
        state.queued_entry_count.to_string(),
        state.blocked_entry_count.to_string(),
        state.arm_count.to_string(),
        state.expired_arm_count.to_string(),
        money(&state.max_open_cost_usdt),
        money(&state.max_open_capital_loss_pct),
        money(&state.peak_virtual_equity_usdt),
        money(&state.max_virtual_drawdown_pct),
    ]
    .join("\t")
}

/// Refuses to replace an existing file.
pub(crate) fn create_new(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|error| format!("cannot create {}: {error}", path.display()))
}

fn write(path: &Path, lines: &[String]) -> Result<Value> {
    let payload: String = lines.iter().map(|line| format!("{line}\n")).collect();
    create_new(path, payload.as_bytes())?;
    Ok(json!({ "rows": lines.len(), "sha256": sha256(payload.as_bytes()) }))
}

fn window(name: &str, bars: &[Bar], range: Window, output: &Path) -> Result<(Value, bool)> {
    std::fs::create_dir_all(output).map_err(|error| error.to_string())?;
    let (mut events, mut fills, mut states) = (Vec::new(), Vec::new(), Vec::new());
    let replayed = replay(bars, range, |state, emitted| {
        for event in emitted {
            let line = event_line(event);
            if matches!(
                event.event_type,
                EventType::VirtualBuyFill | EventType::VirtualSellFill
            ) {
                fills.push(line.clone());
            }
            events.push(line);
        }
        states.push(state_line(state));
    })?;
    let lots: Vec<String> = replayed.state.open_lots.iter().map(lot_line).collect();
    let parity = replayed.checkpoint == Checkpoint::expected(name);
    Ok((
        json!({
            "checkpoint": replayed.checkpoint.list(),
            "checkpoint_parity": parity,
            "event_counts": replayed.counts(),
            "events": write(&output.join("events.tsv"), &events)?,
            "fills": write(&output.join("fills.tsv"), &fills)?,
            "states": write(&output.join("states.tsv"), &states)?,
            "terminal_lots": write(&output.join("lots.tsv"), &lots)?,
        }),
        parity,
    ))
}

/// Writes the ledgers below `output` and returns the `result.json` contents.
pub fn report(
    bars: &[Bar],
    windows: &[(&str, Window)],
    input_sha256: &str,
    output: &Path,
) -> Result<(Value, bool)> {
    let mut reports = serde_json::Map::new();
    let mut passed = true;
    for &(name, range) in windows {
        let (value, parity) = window(name, bars, range, &output.join(name))?;
        passed &= parity;
        reports.insert(name.to_string(), value);
    }
    let status = if passed {
        "RUST_LEDGER_GENERATED"
    } else {
        "RUST_LEDGER_BASELINE_REJECT"
    };
    let report = json!({
        "schema_version": "RUST_DRA_ECONOMIC_LEDGER_V2",
        "status": status,
        "authorization": crate::AUTHORIZATION,
        "input_rows": bars.len(),
        "input_sha256": input_sha256,
        "engine": crate::ENGINE,
        "policy": crate::POLICY,
        "windows": reports,
    });
    Ok((report, passed))
}
