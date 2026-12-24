//! `getExchangeAccountSafetySnapshot` and the balance risk observation.

use agora_adapters::okx::{Holding, Okx};
use agora_core::dec::Dec;
use chrono::Utc;
use serde_json::{json, Map, Value};

use crate::text::{compact, divide, instant, num, opt_num, plain};

fn lines(out: &mut String, account: &str, holdings: &[Holding]) {
    out.push_str(&format!("{account}:\n"));
    if holdings.is_empty() {
        out.push_str("- empty\n");
        return;
    }
    for h in holdings {
        out.push_str(&format!(
            "- ccy={} cashBalance={} available={} cashEstimatedUsd={} equityQuantity={} equityUsd={} botEquityIncludedQuantity={}\n",
            h.ccy,
            plain(Some(&h.cash)),
            plain(Some(&h.available)),
            plain(h.estimated_usd.as_ref()),
            plain(Some(&h.equity)),
            plain(Some(&h.equity_usd)),
            plain(Some(&h.strategy_equity)),
        ));
    }
}

fn valid(h: &Holding) -> bool {
    [
        &h.cash,
        &h.available,
        &h.equity,
        &h.strategy_equity,
        &h.equity_usd,
    ]
    .iter()
    .all(|v| v.signum() >= 0)
        && h.cash.compare(&h.equity).is_le()
        && h.available.compare(&h.cash).is_le()
        && h.strategy_equity.compare(&h.equity).is_le()
        && if h.equity.signum() == 0 {
            h.equity_usd.signum() == 0
        } else {
            h.equity_usd.signum() > 0
        }
}

fn risk(trading: Option<&[Holding]>, funding: Option<&[Holding]>) -> Value {
    let mut out = Map::new();
    let mut put = |key: &str, value: Value| out.insert(key.to_string(), value);
    put("schema", json!("SPOT_ACCOUNT_RISK_OBSERVATION_V2"));
    put("action", json!("OBSERVE_ONLY"));
    put(
        "coverage",
        json!("PROVIDER_TRADING_EQUITY_INCLUDING_REPORTED_BOT_EQUITY_PLUS_FUNDING_EARN_EXCLUDED"),
    );
    put(
        "valuationBasis",
        json!("TRADING_EQ_PAIRED_WITH_EQ_USD_FUNDING_BAL_PAIRED_WITH_ESTIMATED_USD"),
    );
    put(
        "botEquityAccounting",
        json!("STGY_EQ_IS_A_COMPONENT_OF_EQ_DO_NOT_ADD_GRID_INVESTMENT_OR_PNL_AGAIN"),
    );
    put(
        "botLifecycleReconciliation",
        json!("NOT_PROVEN_BY_ACCOUNT_BALANCES"),
    );
    put("wholeAccountRiskComplete", json!(false));
    put(
        "wholeAccountLossLimit",
        json!("NOT_CONFIGURED_NO_AUTOMATIC_POSITION_CHANGE"),
    );
    put(
        "strategyBudgets",
        json!("SEPARATE_STRATEGY_ALLOCATION_CAPS_ARE_NOT_ACCOUNT_LOSS_LIMITS"),
    );
    put(
        "scenarioAssumptions",
        json!("BTC_PRICE_ONLY_OTHER_BALANCES_FIXED_NO_PROBABILITY_FEES_OR_USDT_DEPEG_MODEL"),
    );
    let (Some(trading), Some(funding)) = (trading, funding) else {
        put(
            "valuationStatus",
            json!("MISSING_PROOF_ACCOUNT_READ_FAILED"),
        );
        return Value::Object(out);
    };
    let all = || trading.iter().chain(funding);
    if !all().all(valid) {
        put(
            "valuationStatus",
            json!("MISSING_PROOF_UNPRICED_OR_INVALID_BALANCE"),
        );
        return Value::Object(out);
    }
    let sum = |values: &mut dyn Iterator<Item = &Dec>| values.fold(Dec::zero(), |a, b| a.add(b));
    let total = sum(&mut all().map(|h| &h.equity_usd));
    let btc = sum(&mut all()
        .filter(|h| h.ccy.eq_ignore_ascii_case("BTC"))
        .map(|h| &h.equity_usd));
    let usdt = sum(&mut trading
        .iter()
        .filter(|h| h.ccy.eq_ignore_ascii_case("USDT"))
        .map(|h| &h.available));
    put("valuationStatus", json!("OBSERVED_BALANCES_ESTIMATED_USD"));
    put("observedBalanceEquityUsd", num(&total));
    put("observedBtcExposureUsd", num(&btc));
    let share = (total.signum() > 0)
        .then(|| divide(&btc, &total, 8))
        .flatten();
    put("btcShareOfObservedBalances", opt_num(share.as_ref()));
    put("availableTradingUsdt", num(&usdt));
    let shocks: Map<String, Value> = ["10", "30", "50"]
        .iter()
        .map(|pct| {
            // `movePointLeft(2)` is a multiplication by 0.01 with the same resulting scale.
            let change = Dec::zero().sub(&btc.mul(&Dec::lit(pct)).mul(&Dec::lit("0.01")));
            (format!("btcDown{pct}PercentEquityChangeUsd"), num(&change))
        })
        .collect();
    put("hypotheticalBtcPriceShocks", Value::Object(shocks));
    Value::Object(out)
}

pub async fn snapshot(okx: &Okx) -> String {
    let mut out = String::from("OKX_ACCOUNT_SAFETY_SNAPSHOT\n");
    let trading = okx.trading_holdings().await.ok();
    match &trading {
        Some(rows) => lines(&mut out, "trading", rows),
        None => out.push_str("trading: MISSING_PROOF_FRESH_READ_FAILED\n"),
    }
    let funding = okx.funding_holdings().await.ok();
    match &funding {
        Some(rows) => lines(&mut out, "funding", rows),
        None => out.push_str("funding: MISSING_PROOF_FRESH_READ_FAILED\n"),
    }
    out.push_str(&format!(
        "asOfUtc={}\nSPOT_ACCOUNT_RISK_OBSERVATION\n{}",
        instant(Utc::now()),
        compact(&risk(trading.as_deref(), funding.as_deref()))
    ));
    out
}
