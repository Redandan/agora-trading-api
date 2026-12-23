mod fixtures;

use agora_core::owner509::{intents, series, Bar};
use agora_core::time::parse;

#[test]
fn indicators_network_and_intents_match_java_bit_for_bit() {
    let input = fixtures::read("owner509/bars.csv");
    let bars: Vec<Bar> = fixtures::rows(&input)
        .map(|row| Bar {
            open_time: parse(row[0]).unwrap(),
            high: row[2].parse().unwrap(),
            low: row[3].parse().unwrap(),
            close: row[4].parse().unwrap(),
            volume: row[5].parse().unwrap(),
        })
        .collect();
    let computed = series(&bars);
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

    let expected = fixtures::read("owner509/series.csv");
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
    assert_eq!(compared, 3415);
}
