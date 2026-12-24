//! The recorded results of the retired Java tools on the synthetic DRA bars
//! (`fixtures/dra/bars.csv`) must be reproduced. The Java runs differed from the frozen
//! tools only in skipping the sealed-input check and using the windows below.

use agora_core::time::{self, TimeDelta};
use agora_research::{contract, date, ledger, parity, parse_bars, sha256, Window};
use serde_json::Value;
use std::path::PathBuf;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// The CSV of the DRA fixtures in the TSV layout the research tools read.
fn input() -> Vec<u8> {
    let csv = std::fs::read_to_string(fixtures().join("dra/bars.csv")).unwrap();
    let mut out = String::new();
    for line in csv.lines().skip(1) {
        let fields: Vec<&str> = line.split(',').collect();
        let open = time::parse(fields[0]).unwrap();
        let stamp = |t: time::NaiveDateTime| t.format("%Y-%m-%dT%H:%M:%S").to_string();
        out.push_str(&format!(
            "{}\t{}\t{}\n",
            stamp(open),
            stamp(open + TimeDelta::hours(1)),
            fields[1..].join("\t")
        ));
    }
    out.into_bytes()
}

const DESIGN: (u32, u32) = (4, 8);

fn windows(first: &'static str, second: &'static str) -> [(&'static str, Window); 2] {
    let split = date(2025, DESIGN.1, 1);
    [
        (first, (date(2025, DESIGN.0, 1), split)),
        (second, (split, date(2025, 12, 7))),
    ]
}

/// Java and Rust name themselves; everything else must agree.
fn comparable(mut value: Value) -> Value {
    let map = value.as_object_mut().unwrap();
    for key in ["schema_version", "status", "engine"] {
        map.remove(key);
    }
    value
}

/// Equal JSON, with numbers compared by value: Java and Rust may write one decimal with a
/// different exponent. Floating point statistics may differ in the last bits.
fn assert_same(java: &Value, rust: &Value, path: &str) {
    match (java, rust) {
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
            assert!(
                (a - b).abs() <= 1e-12 * a.abs().max(1.0),
                "{path}: {a} != {b}"
            );
        }
        (Value::Object(a), Value::Object(b)) => {
            // Object order depends on which serde_json features the build enables.
            let keys = |map: &serde_json::Map<String, Value>| {
                map.keys()
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>()
            };
            assert_eq!(keys(a), keys(b), "{path}");
            for (key, value) in a {
                assert_same(value, &b[key], &format!("{path}.{key}"));
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{path}");
            for (index, (a, b)) in a.iter().zip(b).enumerate() {
                assert_same(a, b, &format!("{path}[{index}]"));
            }
        }
        _ => assert_eq!(java, rust, "{path}"),
    }
}

fn recorded(name: &str) -> Value {
    let text = std::fs::read_to_string(fixtures().join("research").join(name)).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn parity_matches_java() {
    let bytes = input();
    let bars = parse_bars(&bytes).unwrap();
    let (report, _) = parity::report(
        &bars,
        &windows("design", "validation"),
        "fixture.tsv",
        &sha256(&bytes),
    )
    .unwrap();
    assert_same(
        &comparable(recorded("parity.json")),
        &comparable(report),
        "parity",
    );
}

#[test]
fn ledger_matches_java() {
    let bytes = input();
    let bars = parse_bars(&bytes).unwrap();
    let output = std::env::temp_dir().join(format!("agora-ledger-{}", std::process::id()));
    let (report, _) = ledger::report(
        &bars,
        &windows("design", "validation"),
        &sha256(&bytes),
        &output,
    )
    .unwrap();
    std::fs::remove_dir_all(&output).unwrap();
    // The ledger file hashes make this a byte comparison of the four ledgers.
    assert_same(
        &comparable(recorded("ledger.json")),
        &comparable(report),
        "ledger",
    );
}

#[test]
fn live_contract_matches_java() {
    let bytes = input();
    let bars = parse_bars(&bytes).unwrap();
    let ranges: Vec<(String, Window)> = windows("a", "b")
        .iter()
        .map(|&(name, range)| (name.to_string(), range))
        .collect();
    let report = contract::report(&bars, &ranges, &sha256(&bytes)).unwrap();
    let mut java = recorded("live-contract.json");
    // Java records the hash of the sealed input it normally requires.
    java["inputSha256"] = report["inputSha256"].clone();
    assert_same(&java, &report, "live-contract");
}

/// Runs the three reports over `AGORA_RESEARCH_INPUT` with the frozen windows, into the
/// directory `AGORA_RESEARCH_OUTPUT`, for comparison with another implementation.
#[test]
#[ignore = "needs AGORA_RESEARCH_INPUT and AGORA_RESEARCH_OUTPUT"]
fn write_frozen_window_reports() {
    let var = |name: &str| PathBuf::from(std::env::var(name).expect(name));
    let bytes = std::fs::read(var("AGORA_RESEARCH_INPUT")).unwrap();
    let output = var("AGORA_RESEARCH_OUTPUT");
    std::fs::create_dir_all(&output).unwrap();
    let bars = parse_bars(&bytes).unwrap();
    let hash = sha256(&bytes);
    let frozen = agora_research::frozen_windows();
    let save = |name: &str, value: &Value| {
        std::fs::write(output.join(name), format!("{value:#}\n")).unwrap();
    };
    let (report, _) = parity::report(&bars, &frozen, "input.tsv", &hash).unwrap();
    save("parity.json", &report);
    let (report, _) = ledger::report(&bars, &frozen, &hash, &output.join("ledger")).unwrap();
    save("ledger/result.json", &report);
    let report = contract::report(&bars, &contract::frozen_windows(), &hash).unwrap();
    save("contract.json", &report);
}
