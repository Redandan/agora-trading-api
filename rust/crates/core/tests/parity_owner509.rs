mod fixtures;

use agora_core::jmath::JavaExp;
use agora_core::owner509::{intents, series, Bar};
use agora_core::time::parse;

/// `PARITY_OWNER509_DIR` points at another export (real klines) kept outside the repo.
fn read(name: &str) -> String {
    match std::env::var("PARITY_OWNER509_DIR") {
        Ok(dir) => std::fs::read_to_string(std::path::Path::new(&dir).join(name)).unwrap(),
        Err(_) => fixtures::read(&format!("owner509/{name}")),
    }
}

fn replay(java: JavaExp, series_fixture: &str) {
    let input = read("bars.csv");
    let bars: Vec<Bar> = fixtures::rows(&input)
        .map(|row| Bar {
            open_time: parse(row[0]).unwrap(),
            high: row[2].parse().unwrap(),
            low: row[3].parse().unwrap(),
            close: row[4].parse().unwrap(),
            volume: row[5].parse().unwrap(),
        })
        .collect();
    let computed = series(&bars, java);
    let columns = [
        ("rsi", &computed.rsi),
        ("bollMid", &computed.boll_middle),
        ("bollUp", &computed.boll_upper),
        ("bollLow", &computed.boll_lower),
        ("volumeMa20", &computed.volume_average),
        ("macdLine", &computed.macd_line),
        ("macdSignal", &computed.macd_signal),
        ("nnOutput", &computed.nn_output),
        ("nnInputSum", &computed.nn_input_sum),
        ("nnWeight", &computed.nn_weight),
        ("nnBias", &computed.nn_bias),
    ];

    let expected = read(series_fixture);
    let mut compared = 0;
    for (i, row) in fixtures::rows(&expected).enumerate() {
        for (column, (name, values)) in columns.iter().enumerate() {
            let java = f64::from_bits(u64::from_str_radix(row[column + 2], 16).unwrap());
            // Java's doubleToLongBits folds every NaN into one pattern.
            let same = java.is_nan() && values[i].is_nan() || java.to_bits() == values[i].to_bits();
            assert!(
                same,
                "bar {i} {} {name}: java {java:e} rust {:e}",
                row[0], values[i]
            );
        }
        let found = intents(&bars, &computed, i);
        let text: Vec<String> = found
            .iter()
            .map(|x| format!("{}:{}", x.reason(), x.pine_quantity()))
            .collect();
        assert_eq!(text.join("|"), row[13], "intents at bar {i} {}", row[0]);
        assert_eq!(
            if found.is_empty() { "HOLD" } else { "BUY" },
            row[1],
            "signal at bar {i}"
        );
        compared += 1;
    }
    assert_eq!(compared, bars.len());
    if std::env::var_os("PARITY_OWNER509_DIR").is_none() {
        assert_eq!(compared, 3415);
    }
}

#[test]
fn matches_the_production_platform_bit_for_bit() {
    replay(JavaExp::PRODUCTION, "series-aarch64.csv");
}

#[test]
fn matches_an_x86_64_jvm_bit_for_bit() {
    replay(JavaExp::X86_64, "series.csv");
}
