mod fixtures;

use agora_core::dec::Dec;
use agora_core::execution::*;
use agora_core::time::parse;
use serde_json::Value;

fn run(function: &str, args: &[Option<&str>]) -> String {
    let dec = |i: usize| Dec::lit(args[i].unwrap());
    let time = |i: usize| parse(args[i].unwrap()).unwrap();
    match function {
        "buyNetQuantity" => buy_net_quantity(
            &dec(0),
            args[1].map(Dec::lit).as_ref(),
            args[2],
            "BTC",
            &Dec::lit("0.002"),
        )
        .unwrap()
        .to_string(),
        "positionQuantity" => position_quantity(&dec(0)).unwrap().to_string(),
        "effectiveBuyEntryPrice" => {
            effective_buy_entry_price(&dec(0), &dec(1), &dec(2), Some(&dec(3)), args[4])
                .unwrap()
                .to_string()
        }
        "estimatedNetReturn" => estimated_net_return(&dec(0), &dec(1), &dec(2)).to_string(),
        "minimumSellPrice" => minimum_sell_price(&dec(0), &dec(1), &dec(2))
            .unwrap()
            .to_string(),
        "draBuyClientOrderId" => dra_buy_client_order_id(time(0)).unwrap(),
        "draSellClientOrderId" => {
            dra_sell_client_order_id(time(0), args[1].unwrap().parse().unwrap()).unwrap()
        }
        "accumulationPlan" => {
            let names: Vec<(String, u32)> = args[0]
                .unwrap()
                .trim_matches(['[', ']'])
                .split(", ")
                .map(|q| {
                    let quantity = q.parse::<f64>().unwrap() as u32;
                    (format!("R{quantity}"), quantity)
                })
                .collect();
            let intents: Vec<(&str, u32)> =
                names.iter().map(|(name, q)| (name.as_str(), *q)).collect();
            let plan = accumulation_plan(&intents, &Dec::lit("10.0"), &Dec::lit("80.0")).unwrap();
            format!(
                "{}|{}|{}|{}",
                plan.aggregate_weight,
                plan.requested_notional_usdt,
                plan.within_order_cap,
                plan.aggregate_reasons
            )
        }
        other => panic!("unknown case {other}"),
    }
}

#[test]
fn order_arithmetic_matches_java_including_scale() {
    let text = fixtures::read("execution/cases.jsonl");
    let mut count = 0;
    for line in text.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let args: Vec<Option<&str>> = case["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::as_str)
            .collect();
        let function = case["fn"].as_str().unwrap();
        assert_eq!(
            run(function, &args),
            case["out"].as_str().unwrap(),
            "{line}"
        );
        count += 1;
    }
    assert!(count > 2000, "{count}");
}
