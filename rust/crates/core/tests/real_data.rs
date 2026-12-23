//! Checks the DRA states production Java stored, from an export made by
//! `scripts/rust/export_prod.sh`. `PARITY_REAL_DIR` names the export, outside the repo.

use std::collections::BTreeMap;
use std::path::Path;

use agora_core::dec::Dec;
use agora_core::dra::*;
use agora_core::time::{parse, TimeDelta};
use serde_json::Value;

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
                    states.insert(time, (id, canonical.to_string(), state));
                }
            }
            _ => bad_restore.push(id),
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
        match step(state, bar) {
            Ok(result) if state_json(&result.state) == *java => same += 1,
            _ => different.push(format!("{id}@{next}")),
        }
    }

    println!(
        "klines1h={} rows={rows} with_state={with_state} bars_with_state={} \
         bad_hash={} bad_restore={} transitions_same={same} transitions_different={}",
        bars.len(),
        states.len(),
        bad_hash.len(),
        bad_restore.len(),
        different.len()
    );
    for (name, list) in [
        ("bad_hash", &bad_hash),
        ("bad_restore", &bad_restore),
        ("different", &different),
    ] {
        if !list.is_empty() {
            println!("{name}: {}", list[..list.len().min(20)].join(" "));
        }
    }
    assert!(with_state > 0, "no stored state in the export");
    assert!(bad_hash.is_empty() && bad_restore.is_empty() && different.is_empty());
}
