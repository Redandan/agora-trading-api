//! Checks the DRA states production Java stored, from an export made by
//! The export script was removed with Java (see git history). `PARITY_REAL_DIR` names the export, outside the repo.

use std::collections::BTreeMap;
use std::path::Path;

use agora_core::dec::Dec;
use agora_core::dra::*;
use agora_core::time::{parse, TimeDelta};
use serde_json::Value;

/// `seeded` is false for the bootstrap Java used before 900d651e (2026-07-29), which did not
/// carry the pending entry arm over from the warm-up bars.
fn bootstrap(bars: &[&Bar], seeded: bool) -> Option<State> {
    let (last, warm_up) = bars.split_last()?;
    let mut state = initial_state();
    let mut entry = EntryState::default();
    for bar in warm_up {
        let warm = warmup(&state, bar).ok()?;
        entry = observe_entry(&entry, bar.open_time, warm.signal.daily_reversal_confirmed).state;
        state = warm.state;
    }
    if seeded {
        state = seed_bootstrap_entry_state(&state, &entry).ok()?;
    }
    Some(step(&state, last).ok()?.state)
}

#[test]
#[ignore = "needs PARITY_REAL_DIR"]
fn stored_dra_states() {
    let directory = std::env::var("PARITY_REAL_DIR").expect("PARITY_REAL_DIR");
    let read = |name: &str| std::fs::read_to_string(Path::new(&directory).join(name)).unwrap();

    let mut bars = BTreeMap::new();
    for line in read("klines1h.tsv").lines() {
        let row: Vec<&str> = line.split('\t').collect();
        let open_time = parse(row[0]).unwrap();
        let bar = Bar {
            symbol: "BTCUSDT".into(),
            interval: "1h".into(),
            source: "okx".into(),
            open_time,
            close_time: open_time + TimeDelta::hours(1),
            open: Dec::lit(row[1]),
            close: Dec::lit(row[4]),
        };
        bars.insert(open_time, bar);
    }

    // The newest stored state per bar; a later row for the same bar replaces an earlier one.
    let mut states = BTreeMap::new();
    let mut bootstrapped = BTreeMap::new();
    let (mut rows, mut with_state) = (0, 0);
    let (mut bad_hash, mut bad_restore) = (Vec::new(), Vec::new());
    for line in read("dra.tsv").lines() {
        rows += 1;
        let row: Value = serde_json::from_str(line).unwrap();
        let id = row["id"].as_str().unwrap_or("?").to_string();
        let Some(snapshot) = row["features_snapshot_json"]
            .as_str()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
        else {
            continue;
        };
        let Some(canonical) = snapshot["stateAfterCanonicalJson"].as_str() else {
            continue;
        };
        with_state += 1;
        if snapshot["stateAfterSha256"].as_str() != Some(&state_sha256(canonical)) {
            bad_hash.push(id);
            continue;
        }
        match from_json(canonical) {
            Ok(state) if state_json(&state) == canonical => {
                if let Some(time) = state.last_processed_bar_open_time {
                    if snapshot["bootstrap"].as_bool() == Some(true) {
                        bootstrapped.insert(time, (id.clone(), canonical.to_string()));
                    }
                    states.insert(time, (id, canonical.to_string(), state));
                }
            }
            _ => bad_restore.push(id),
        }
    }

    // A state Java built from history (first run, or after a state schema change) is rebuilt
    // here from the same bars.
    let (mut rebuilt, mut rebuilt_old_rule, mut rebuild_different) = (0, 0, Vec::new());
    for (time, (id, java)) in &bootstrapped {
        let history: Vec<&Bar> = bars.range(..=*time).map(|(_, bar)| bar).collect();
        let Some(start) = history.len().checked_sub(BOOTSTRAP_HISTORY_HOURS) else {
            rebuild_different.push(format!("{id}@{time} short history"));
            continue;
        };
        // The first schema had another name and otherwise the same content.
        let schema = from_json(java).unwrap().schema_version;
        let matches = |seeded| {
            bootstrap(&history[start..], seeded).is_some_and(|mut state| {
                state.schema_version = schema.clone();
                state_json(&state) == *java
            })
        };
        if matches(true) {
            rebuilt += 1;
        } else if matches(false) {
            rebuilt_old_rule += 1;
        } else {
            rebuild_different.push(format!("{id}@{time}"));
        }
    }

    // Java's state for a bar plus the next bar must give Java's state for that next bar.
    // A live fill also changes the state, so a difference needs reading, not only counting.
    let (mut same, mut different) = (0, Vec::new());
    for (time, (_, _, state)) in &states {
        let next = *time + TimeDelta::hours(1);
        let (Some((id, java, _)), Some(bar)) = (states.get(&next), bars.get(&next)) else {
            continue;
        };
        if bootstrapped.contains_key(&next) {
            continue;
        }
        match step(state, bar) {
            Ok(result) if state_json(&result.state) == *java => same += 1,
            _ => different.push(format!("{id}@{next}")),
        }
    }

    println!(
        "klines1h={} rows={rows} with_state={with_state} bars_with_state={} \
         bad_hash={} bad_restore={} rebuilt_same={rebuilt} rebuilt_same_old_rule={rebuilt_old_rule} \
         rebuilt_different={} \
         transitions_same={same} transitions_different={}",
        bars.len(),
        states.len(),
        bad_hash.len(),
        bad_restore.len(),
        rebuild_different.len(),
        different.len()
    );
    for (name, list) in [
        ("bad_hash", &bad_hash),
        ("bad_restore", &bad_restore),
        ("rebuild_different", &rebuild_different),
        ("different", &different),
    ] {
        if !list.is_empty() {
            println!("{name}: {}", list[..list.len().min(20)].join(" "));
        }
    }
    assert!(with_state > 0, "no stored state in the export");
    assert!(bad_hash.is_empty() && bad_restore.is_empty());
    assert!(rebuild_different.is_empty() && different.is_empty());
}
