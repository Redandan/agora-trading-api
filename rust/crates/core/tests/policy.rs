//! The pure-logic Java tests, ported with the same inputs and expectations.

use agora_core::dec::Dec;
use agora_core::dra::*;
use agora_core::execution::*;
use agora_core::lifecycle::{
    check_owned_sell_quantity, is_outstanding, realized_pnl_delta, required_exit_price,
    rounding_correction, state_from_provider, weighted_exit_price, FeeStatus, Side, State,
};
use agora_core::position::*;
use agora_core::risk::{exact_canary_limits, RiskMode};
use agora_core::time::{at, NaiveDateTime, TimeDelta};

fn d(text: &str) -> Dec {
    Dec::lit(text)
}

fn time(month: u32, day: u32, hour: u32) -> NaiveDateTime {
    at(2026, month, day, hour).unwrap()
}

/// Value and scale, like `assertEquals` on two `BigDecimal`s.
#[track_caller]
fn same(actual: Dec, expected: &str) {
    assert_eq!(actual.to_string(), d(expected).to_string());
}

#[test]
fn client_order_ids_are_the_accepted_ones() {
    let bar = time(7, 26, 23);
    assert_eq!(dra_buy_client_order_id(bar).unwrap(), "DRA1B20260726230000");
    assert_eq!(
        dra_sell_client_order_id(bar, 1).unwrap(),
        "DRA1S20260726230000"
    );
    assert_eq!(
        dra_sell_client_order_id(bar, 2).unwrap(),
        "DRA1S20260726230000A002"
    );
    assert!(dra_sell_client_order_id(bar, 0).is_err());
    assert_eq!(
        tv509_client_order_id(Side::Buy, time(7, 26, 0)).unwrap(),
        "TV509B20260726000000"
    );
    assert_eq!(
        tv509_client_order_id(Side::Sell, time(7, 26, 0)).unwrap(),
        "TV509S20260726000000"
    );
}

#[test]
fn fill_delta_is_idempotent_and_cannot_consume_another_lot() {
    let delta = |a, b, c| unapplied_fill_delta(&d(a), &d(b), &d(c));
    same(
        delta("0.00030000", "0.00010000", "0.00035767").unwrap(),
        "0.00020000",
    );
    same(
        delta("0.00030000", "0.00030000", "0.00015767").unwrap(),
        "0",
    );
    same(
        delta("0.00050000", "0.00030000", "0.00015767").unwrap(),
        "0.00015767",
    );
    assert!(delta("-0.1", "0", "1").is_err());
}

#[test]
fn cumulative_reconciliation_applies_quantity_quote_and_fee_once() {
    let sum = |filled, quote, fee| Cumulative {
        filled: d(filled),
        gross_quote: d(quote),
        fee_usdt: d(fee),
    };
    let provider = sum("0.00030000", "19.50000000", "0.01950000");
    let delta = reconciliation_delta(
        &provider,
        &sum("0.00010000", "6.40000000", "0.00640000"),
        &d("0.00035767"),
    )
    .unwrap();
    same(delta.fill_quantity, "0.00020000");
    same(delta.gross_quote_amount, "13.10000000");
    same(delta.fee_usdt, "0.01310000");
    let replay = reconciliation_delta(&provider, &provider, &d("0.00015767")).unwrap();
    assert_eq!(replay.fill_quantity.signum(), 0);
    assert_eq!(replay.gross_quote_amount.signum(), 0);
    assert_eq!(replay.fee_usdt.signum(), 0);
    let overfill = reconciliation_delta(
        &sum("0.00060000", "39.00000000", "0"),
        &sum("0.00010000", "6.40000000", "0"),
        &d("0.00035767"),
    );
    assert!(overfill.is_err());
}

#[test]
fn fees_change_either_quantity_or_cash_cost() {
    let gross = d("0.00045859000");
    let buffer = d("0.002");
    let net = |fee: &str, currency: Option<&str>| {
        buy_net_quantity(&gross, Some(&d(fee)), currency, "BTC", &buffer).unwrap()
    };
    same(net("0", None), "0.00045767282");
    same(net("-0.00000045859", Some("BTC")), "0.00045813141");
    let quote_fee = net("-0.03000000", Some("USDT"));
    same(quote_fee.clone(), "0.00045859000");
    same(
        effective_buy_entry_price(
            &d("65416.7"),
            &gross,
            &quote_fee,
            Some(&d("0.03000000")),
            Some("USDT"),
        )
        .unwrap(),
        "65482.11791142",
    );
}

#[test]
fn net_exit_return_is_after_both_sell_costs() {
    same(
        estimated_net_return(&d("1"), &d("100"), &d("105")),
        "0.048425525000",
    );
    assert!(estimated_net_return(&d("0.00031"), &d("100"), &d("105.16"))
        .compare(&net_profit_trigger())
        .is_gt());
    assert!(estimated_net_return(&d("1"), &d("100"), &d("101.2"))
        .compare(&net_profit_trigger())
        .is_lt());
    same(estimated_net_return(&d("0"), &d("1"), &d("1")), "-1");
}

#[test]
fn the_trailing_exit_waits_for_a_fall_and_never_starts_below_the_trigger() {
    let due = |price, peak| trailing_exit_due(&d("1"), &d("100"), &d(price), &d(peak));
    // The peak never reached 5% net: no exit, however far the price falls.
    assert!(!due("90", "104"));
    // Armed, still near the peak.
    assert!(!due("130", "130"));
    assert!(!due("117.01", "130"));
    // Ten percent under the peak.
    assert!(due("117", "130"));
    // A small rise: back to 2% net is reached before a ten percent fall.
    assert!(!due("103", "106"));
    assert!(due("102", "106"));
}

#[test]
fn tick_rounding_never_lets_execution_slip_below_the_net_profit_floor() {
    let cost = d("84763.21948371");
    let target = cost.mul(&d("1.05"));
    for fee in ["0", "0.001", "0.005"] {
        for tick in ["0.1", "1", "0.00001"] {
            let (rate, step) = (d(fee), d(tick));
            let floor = minimum_sell_price(&cost, &step, &rate).unwrap();
            let ticks = floor
                .div(&step, 0, agora_core::dec::Rounding::Down)
                .unwrap();
            assert_eq!(ticks.mul(&step), floor);
            assert!(!floor.mul(&d("1").sub(&rate)).compare(&target).is_lt());
            let conservative = d("1").sub(rate.max(&d("0.001"))).mul(&d("0.9995"));
            assert!(floor.sub(&step).mul(&conservative).compare(&target).is_lt());
        }
    }
    for (entry, tick, fee) in [
        ("0", "1", "0"),
        ("1", "0", "0"),
        ("1", "1", "1"),
        ("1", "1", "-0.1"),
    ] {
        assert!(minimum_sell_price(&d(entry), &d(tick), &d(fee)).is_err());
    }
}

#[test]
fn accumulation_plan_rejects_quantities_that_are_not_weights() {
    let base = d("10.0");
    let cap = d("80.0");
    for bad in [0, 500, 1500] {
        assert!(accumulation_plan(&[("x", bad)], &base, &cap).is_err());
    }
    assert!(accumulation_plan(&[], &base, &cap).is_err());
    assert!(
        !accumulation_plan(&[("x", 9000)], &base, &cap)
            .unwrap()
            .within_order_cap
    );
}

#[test]
fn markers_separate_legacy_tv509_and_dra_exit_ownership() {
    let cases = [
        (
            format!("{ADOPTED_FROM_OCO_PREFIX}123"),
            "ADOPTED_FROM_OCO",
            "NONE",
            "LEGACY_BTC_BASE",
        ),
        (
            format!("{TV509_POSITION_PREFIX}OPEN:bar=1"),
            "TV509_OWNED",
            "PER_LOT_NET_PROFIT_TARGET",
            "TV509",
        ),
        (
            format!("{DRA_V1_POSITION_PREFIX}OPEN:bar=1"),
            "DRA_V1_OWNED",
            "PER_LOT_NET_PROFIT_TARGET",
            "DRA_V1",
        ),
        (
            format!("{BTC_BASE_PREFIX}MANUAL"),
            "NATIVE_BTC_BASE",
            "NONE",
            "BTC_BASE_OTHER",
        ),
        (
            format!("{DRA_V1_POSITION_PREFIX}BUY_PENDING:CL=x"),
            "DRA_V1_OWNED",
            "WAIT_FOR_EXECUTION_RECONCILIATION",
            "DRA_V1",
        ),
    ];
    for (reason, state, exit, owner) in cases {
        let position = Position {
            filter_reason: Some(&reason),
            auto_traded: Some(true),
            exited: false,
        };
        assert_eq!(
            (
                position.management_state(),
                position.automatic_exit_policy(),
                position.economic_owner()
            ),
            (state, exit, owner),
            "{reason}"
        );
    }
}

#[test]
fn a_historical_signal_starts_the_cooldown_and_prevents_startup_chase() {
    let armed = observe_entry(&EntryState::default(), time(7, 25, 22), false);
    assert!(armed.arm_created);
    let observed = observe_entry(&armed.state, time(7, 25, 23), true);
    assert!(observed.signal_observed);
    assert_eq!(
        observed.state.last_entry_signal_bar_open_time,
        Some(time(7, 25, 23))
    );
    assert!(observed.state.arm.is_none());
    let startup = observe_entry(&observed.state, time(7, 26, 23), true);
    assert!(!startup.signal_observed && !startup.arm_created);
}

#[test]
fn entry_lifecycle_resumes_after_cooldown_and_replaces_expired_arms() {
    let state = observe_entry(&EntryState::default(), time(7, 1, 0), false).state;
    let state = observe_entry(&state, time(7, 1, 23), true).state;
    let rearmed = observe_entry(&state, time(7, 8, 23), false);
    assert!(rearmed.arm_created);
    let next = observe_entry(&rearmed.state, time(7, 9, 23), true);
    assert!(next.signal_observed);
    assert_eq!(next.state.observed_signal_count, 2);

    let state = observe_entry(&EntryState::default(), time(1, 1, 0), false).state;
    let expired = observe_entry(&state, time(1, 31, 0), false);
    assert!(expired.arm_expired && expired.arm_created && !expired.signal_observed);
    assert_eq!(
        (expired.state.arm_count, expired.state.expired_arm_count),
        (2, 1)
    );
}

fn bar(open_time: NaiveDateTime, close: Dec) -> Bar {
    Bar {
        symbol: SYMBOL.into(),
        interval: INTERVAL.into(),
        source: SOURCE.into(),
        open_time,
        close_time: open_time + TimeDelta::hours(1),
        open: close.clone(),
        close,
    }
}

#[test]
fn a_seeded_historical_signal_blocks_an_otherwise_eligible_bootstrap_entry() {
    let mut state = initial_state();
    for hour in 0..144 {
        let close = d("100").add(&Dec::lit(&format!("{hour}E-2")));
        state = warmup(
            &state,
            &bar(time(7, 20, 23) + TimeDelta::hours(hour), close),
        )
        .unwrap()
        .state;
    }
    let confirmation = bar(time(7, 26, 23), d("110"));

    let startup_only = EntryState {
        arm: Some((time(7, 26, 15), time(8, 25, 15))),
        arm_count: 1,
        ..Default::default()
    };
    let eligible = step(
        &seed_bootstrap_entry_state(&state, &startup_only).unwrap(),
        &confirmation,
    )
    .unwrap();
    assert!(eligible.signal.daily_reversal_confirmed && eligible.signal.entry_eligible);
    assert_eq!(
        entry_stage(&eligible, confirmation.open_time, false, false),
        "QUEUED_AWAITING_LIVE_GATES"
    );
    assert_eq!(
        entry_stage(&eligible, confirmation.open_time, true, false),
        "BOOTSTRAP_NO_LIVE_EXECUTION"
    );
    assert_eq!(
        entry_stage(&eligible, confirmation.open_time, false, true),
        "CATCH_UP_NO_LIVE_EXECUTION"
    );

    let replayed = EntryState {
        last_entry_signal_bar_open_time: Some(time(7, 25, 23)),
        observed_signal_count: 1,
        arm_count: 4,
        ..Default::default()
    };
    let blocked = step(
        &seed_bootstrap_entry_state(&state, &replayed).unwrap(),
        &confirmation,
    )
    .unwrap();
    assert!(blocked.signal.daily_reversal_confirmed && !blocked.signal.entry_eligible);
    assert!(blocked
        .events
        .iter()
        .all(|e| e.event_type != EventType::VirtualEntryQueued));
    assert_eq!(blocked.state.armed_at, None);
    assert_eq!(
        entry_stage(&blocked, confirmation.open_time, false, false),
        "VIRTUAL_SIGNAL_COOLDOWN"
    );
}

#[test]
fn untrusted_bars_and_states_are_refused() {
    let good = bar(time(1, 1, 0), d("100"));
    let state = step(&initial_state(), &good).unwrap().state;
    let code = |bar: Bar| step(&state, &bar).unwrap_err().0;
    assert_eq!(
        code(bar(time(1, 1, 2), d("100"))),
        "HOURLY_BAR_SEQUENCE_GAP"
    );
    assert_eq!(code(good.clone()), "HOURLY_BAR_SEQUENCE_GAP");
    assert_eq!(code(bar(time(1, 1, 1), d("0"))), "BAR_PRICE_INVALID");
    assert_eq!(
        code(Bar {
            source: "binance".into(),
            ..bar(time(1, 1, 1), d("1"))
        }),
        "BAR_SCOPE_MISMATCH"
    );
    let json = state_json(&state);
    assert!(from_json(&json.replace("\"armCount\":1,", "")).is_err());
    assert!(from_json("{}").is_err());
    assert!(from_json("not json").is_err());
}

#[test]
fn an_ambiguous_submission_cannot_return_to_submitting() {
    assert!(State::Submitting.can_transition(State::SubmissionUnknown));
    assert!(State::SubmissionUnknown.can_transition(State::ProviderAccepted));
    assert!(!State::SubmissionUnknown.can_transition(State::Submitting));
    assert!(!State::ReconciledPartial.can_transition(State::Submitting));
}

#[test]
fn attempts_stay_outstanding_until_state_and_fee_are_settled() {
    for state in [
        State::Reserved,
        State::Submitting,
        State::SubmissionUnknown,
        State::ProviderAccepted,
    ] {
        assert!(
            is_outstanding(state, FeeStatus::Reconciled, true),
            "{}",
            state.name()
        );
    }
    assert!(is_outstanding(
        State::ReconciledFilled,
        FeeStatus::Pending,
        true
    ));
    assert!(!is_outstanding(
        State::ReconciledFilled,
        FeeStatus::Reconciled,
        true
    ));
    assert!(!is_outstanding(State::Rejected, FeeStatus::Pending, false));
}

#[test]
fn provider_states_map_like_java() {
    let state = |side, text, filled, remaining| {
        state_from_provider(side, text, &d(filled), &d(remaining)).unwrap()
    };
    use Side::{Buy, Sell};
    assert_eq!(state(Buy, "filled", "1", "1"), State::ReconciledFilled);
    assert_eq!(
        state(Sell, "filled", "1", "0.00000001"),
        State::ReconciledFilled
    );
    assert_eq!(
        state(Sell, "FILLED", "1", "0.00000002"),
        State::ReconciledPartial
    );
    assert_eq!(state(Sell, "canceled", "0", "1"), State::Rejected);
    assert_eq!(
        state(Buy, "mmp_canceled", "0.1", "0"),
        State::ReconciledPartial
    );
    assert_eq!(
        state(Buy, "partially_filled", "0.1", "0"),
        State::ProviderAccepted
    );
    assert!(state_from_provider(Buy, "", &d("0"), &d("0")).is_err());
}

#[test]
fn every_sub_satoshi_tail_is_floored_never_rounded_up() {
    for quantity in [
        "0.00035360001",
        "0.00035360499",
        "0.000353605",
        "0.00035360604",
        "0.00035360999",
    ] {
        same(position_quantity(&d(quantity)).unwrap(), "0.00035360");
    }
    assert!(position_quantity(&d("-1")).is_err());
}

#[test]
fn a_rounded_row_is_corrected_once_and_only_for_rounding() {
    let net = d("0.00035360604");
    let rounded = d("0.00035361");
    same(
        rounding_correction(&rounded, &rounded, &net)
            .unwrap()
            .unwrap(),
        "0.00035360",
    );
    let fixed = d("0.00035360");
    assert_eq!(rounding_correction(&fixed, &fixed, &net).unwrap(), None);
    assert!(rounding_correction(&d("0.1"), &d("0.1"), &net).is_err());
    assert!(rounding_correction(&rounded, &fixed, &net).is_err());
}

#[test]
fn a_sell_cannot_exceed_the_quantity_the_receipt_delivered() {
    let net = d("0.00035360604");
    assert!(check_owned_sell_quantity(&net, &[], &d("0.00035361")).is_err());
    assert!(check_owned_sell_quantity(&net, &[], &d("0.00035360")).is_ok());
    assert!(check_owned_sell_quantity(&net, &[d("0.00030000")], &d("0.00005360")).is_ok());
    assert!(check_owned_sell_quantity(&net, &[d("0.00030000")], &d("0.00005361")).is_err());
    assert!(check_owned_sell_quantity(&net, &[d("0.001")], &d("0")).is_err());
}

#[test]
fn sell_accounting_rounds_like_java() {
    let delta = ReconciliationDelta {
        fill_quantity: d("0.00020000"),
        gross_quote_amount: d("13.10000000"),
        fee_usdt: d("0.01310000"),
    };
    same(
        realized_pnl_delta(&delta, &d("60000")).unwrap(),
        "1.08690000",
    );
    same(
        weighted_exit_price(&d("19.5"), &d("0.0003")).unwrap(),
        "65000.00000000",
    );
    same(required_exit_price(&d("100")), "105.15768395");
    assert!(weighted_exit_price(&d("1"), &d("0")).is_err());
}

#[test]
fn risk_mode_sizes_new_buys_and_never_defaults_from_bad_input() {
    for bad in ["AGRESSIVE", "", " ", "conservative"] {
        assert!(RiskMode::parse(bad).is_err());
    }
    let base = d("30.00");
    same(
        RiskMode::Aggressive.new_buy_notional(&base).unwrap(),
        "30.00",
    );
    same(
        RiskMode::Conservative.new_buy_notional(&base).unwrap(),
        "15.00",
    );
    assert!(exact_canary_limits(&d("30"), &d("30.00")));
    assert!(!exact_canary_limits(&d("60"), &d("30")));
    assert!(!exact_canary_limits(&d("30"), &d("60")));
}
