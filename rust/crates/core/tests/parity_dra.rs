mod fixtures;

use agora_core::dec::Dec;
use agora_core::dra::*;
use agora_core::time::{parse, TimeDelta};
use serde_json::Value;

fn parse_bars(text: &str) -> Vec<Bar> {
    fixtures::rows(text)
        .map(|row| {
            let open_time = parse(row[0]).unwrap();
            Bar {
                symbol: "BTCUSDT".into(),
                interval: "1h".into(),
                source: "okx".into(),
                open_time,
                close_time: open_time + TimeDelta::hours(1),
                open: Dec::lit(row[1]),
                close: Dec::lit(row[4]),
            }
        })
        .collect()
}

/// Replays the lane bootstrap and then every bar, comparing each persisted state.
fn replay(directory: &str) {
    // `PARITY_DRA_DIR` points at another export (real klines) kept outside the repo.
    let outside = std::env::var("PARITY_DRA_DIR").ok();
    let read = |name: &str| match &outside {
        Some(dir) => std::fs::read_to_string(std::path::Path::new(dir).join(name)).unwrap(),
        None => fixtures::read(&format!("{directory}/{name}")),
    };
    let mut bars = parse_bars(&read("bars.csv"));
    let steps = read("steps.jsonl");
    let last = BOOTSTRAP_HISTORY_HOURS - 1;
    let mut state = initial_state();
    let mut entry = EntryState::default();
    for bar in &bars[..last] {
        let warm = warmup(&state, bar).unwrap();
        entry = observe_entry(&entry, bar.open_time, warm.signal.daily_reversal_confirmed).state;
        state = warm.state;
    }
    state = seed_bootstrap_entry_state(&state, &entry).unwrap();

    let mut compared = 0;
    for (line, bar) in steps.lines().zip(bars.drain(last..)) {
        let expected: Value = serde_json::from_str(line).unwrap();
        let index = expected["barIndex"].as_u64().unwrap();
        assert_eq!(index as usize, last + compared);
        let result = step(&state, &bar).unwrap();
        let json = state_json(&result.state);
        if let Some(java) = expected.get("stateCanonicalJson") {
            assert_eq!(
                json,
                java.as_str().unwrap(),
                "{directory} state at bar {index}"
            );
            assert_eq!(
                signal_json(&result.signal),
                expected["signalJson"].as_str().unwrap(),
                "bar {index}"
            );
            assert_eq!(
                events_json(&result.events),
                expected["eventsJson"].as_str().unwrap(),
                "bar {index}"
            );
        } else {
            assert!(
                result.events.is_empty(),
                "{directory} unexpected event at bar {index}"
            );
        }
        assert_eq!(
            state_sha256(&json),
            expected["stateSha256"].as_str().unwrap(),
            "{directory} bar {index}"
        );
        // A restart between any two bars must not change anything.
        state = from_json(&json).unwrap();
        assert_eq!(
            state_json(&state),
            json,
            "restore round trip at bar {index}"
        );
        compared += 1;
    }
    assert_eq!(compared, steps.lines().count());
    if outside.is_none() {
        assert_eq!(compared, 6001);
    }
}

#[test]
fn state_chain_matches_java() {
    replay("dra");
}

#[test]
fn capacity_blocked_chain_matches_java() {
    replay("dra-capacity");
}
