//! Spot orders on OKX, request for request as `OkxTradingService` sends them.
//!
//! An order is posted exactly once. There is no retry and no redirect: when the answer is
//! lost the caller looks the order up by its client order id.

use std::future::Future;
use std::time::Duration;

use agora_adapters::okx::{as_text, instrument_id, Holding, Okx, OkxConfig};
use agora_core::dec::{Dec, Rounding};
use agora_core::execution::buy_net_quantity;
use base64::Engine as _;
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;

/// Whether this process may place orders. Only `Live` can build a broker that writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Execution {
    #[default]
    Off,
    Live,
}

/// The text of the exception Java would raise, and, when the order certainly does not
/// exist, why: OKX's rejection code or [`NOT_CONNECTED`]. `None` proves nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokerError(pub String, pub Option<String>);

/// No connection was made, so the order never left this process.
pub const NOT_CONNECTED: &str = "NOT_CONNECTED";

/// Order rejections after which no order exists. Deliberately short: a code missing here
/// only means a reservation a person has to check, while a wrong one could order twice.
/// Never add 51016 (the client order id exists) or a timeout code.
const REJECTED: [&str; 7] = [
    "51000", "51006", "51008", "51020", "51121", "51131", "51201",
];

pub(crate) fn rejection(response: &Value) -> Option<String> {
    let first = &response["data"][0];
    let code = as_text(&first["sCode"]);
    (as_text(&response["code"]) == "1"
        && as_text(&first["ordId"]).is_empty()
        && REJECTED.contains(&code.as_str()))
    .then_some(code)
}

impl std::fmt::Display for BrokerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BrokerError {}

/// `TradeResult` of a filled market order.
#[derive(Clone, Debug)]
pub struct TradeResult {
    pub order_id: String,
    pub avg_price: Dec,
    /// Net of a base fee for a buy, the filled size for a sell.
    pub qty: Dec,
    pub gross_qty: Dec,
    /// Signed as OKX reports it: negative for a charge.
    pub fee_amount: Option<Dec>,
    pub fee_currency: Option<String>,
    pub fee_usdt: Option<Dec>,
}

/// `SpotOrderSnapshot`.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub provider_order_id: String,
    pub client_order_id: String,
    pub side: String,
    pub provider_state: String,
    pub average_price: Option<Dec>,
    pub cumulative_gross_quantity: Dec,
    pub net_quantity: Dec,
    pub signed_fee_amount: Option<Dec>,
    pub fee_currency: Option<String>,
    pub fee_usdt: Option<Dec>,
    pub provider_receipt_json: String,
    pub provider_at: NaiveDateTime,
}

#[derive(Clone, Debug)]
pub enum Lookup {
    /// OKX code 51603.
    NotFound,
    Found(Box<Snapshot>),
}

#[derive(Clone, Debug)]
pub struct InstrumentRules {
    pub inst_id: String,
    pub min_size: Option<Dec>,
    pub lot_size: Option<Dec>,
    pub tick_size: Option<Dec>,
}

/// Everything a lane asks of the exchange.
pub trait Broker: Send + Sync {
    fn market_buy(
        &self,
        symbol: &str,
        usdt_amount: f64,
        client_order_id: &str,
    ) -> impl Future<Output = Result<TradeResult, BrokerError>> + Send;

    fn market_sell(
        &self,
        symbol: &str,
        quantity: &Dec,
        client_order_id: Option<&str>,
    ) -> impl Future<Output = Result<TradeResult, BrokerError>> + Send;

    /// Immediate-or-cancel sell that never fills below `minimum_price`.
    fn ioc_sell(
        &self,
        symbol: &str,
        quantity: &Dec,
        minimum_price: &Dec,
        client_order_id: &str,
    ) -> impl Future<Output = Result<Snapshot, BrokerError>> + Send;

    fn lookup(
        &self,
        symbol: &str,
        client_order_id: &str,
    ) -> impl Future<Output = Result<Lookup, BrokerError>> + Send;

    /// The order row by exchange order id, `Null` when OKX returns none.
    fn order(
        &self,
        symbol: &str,
        order_id: &str,
    ) -> impl Future<Output = Result<Value, BrokerError>> + Send;

    fn last_price(&self, symbol: &str) -> impl Future<Output = Option<Dec>> + Send;

    fn instrument_rules(
        &self,
        symbol: &str,
    ) -> impl Future<Output = Result<InstrumentRules, BrokerError>> + Send;

    fn taker_fee_rate(&self, symbol: &str)
        -> impl Future<Output = Result<Dec, BrokerError>> + Send;

    /// Trading account balances, read now.
    fn spot_holdings(&self) -> impl Future<Output = Result<Vec<Holding>, BrokerError>> + Send;

    /// `getUsdtBalance`: the available USDT.
    fn usdt_balance(&self) -> impl Future<Output = Result<Dec, BrokerError>> + Send;
}

const NOT_FOUND_CODE: &str = "51603";
const FILL_RETRIES: u32 = 6;

pub struct OkxBroker {
    reads: Okx,
    config: OkxConfig,
    http: reqwest::Client,
    fill_wait: Duration,
}

pub(crate) fn error(message: impl Into<String>) -> BrokerError {
    BrokerError(message.into(), None)
}

fn client_order_id_ok(id: &str) -> Result<(), BrokerError> {
    if (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Ok(())
    } else {
        Err(error(
            "OKX client order id must be 1-32 alphanumeric characters",
        ))
    }
}

/// `assertOkxCode`.
pub(crate) fn check_code(response: &Value) -> Result<(), BrokerError> {
    let code = match response.get("code") {
        None => "0".to_string(),
        Some(node) => as_text(node),
    };
    if code == "0" {
        return Ok(());
    }
    let first = &response["data"][0];
    let code_detail = as_text(&first["sCode"]);
    let detail = if code_detail.is_empty() {
        String::new()
    } else {
        format!(" [sCode={code_detail} sMsg={}]", as_text(&first["sMsg"]))
    };
    Err(error(format!(
        "OKX API error [code={code}]: {}{detail}",
        as_text(&response["msg"])
    )))
}

fn number(node: &Value) -> Option<Dec> {
    Dec::parse(as_text(node).trim())
}

/// `OkxCumulativeOrderFee`: a positive fee or any rebate leaves the fee unknown.
fn order_fee(order: &Value) -> Result<Option<(Dec, String)>, BrokerError> {
    let amount = as_text(&order["fee"]).trim().to_string();
    let currency = as_text(&order["feeCcy"]).trim().to_string();
    if amount.is_empty() || currency.is_empty() {
        return Ok(None);
    }
    let signed = Dec::parse(&amount).ok_or_else(|| error("OKX fee is not a number"))?;
    let rebate = as_text(&order["rebate"]).trim().to_string();
    let rebated = !rebate.is_empty()
        && Dec::parse(&rebate)
            .ok_or_else(|| error("OKX rebate is not a number"))?
            .signum()
            != 0;
    if signed.signum() > 0 || rebated {
        return Ok(None);
    }
    Ok(Some((signed, currency)))
}

/// `normalizeSpotFeeUsdt`.
fn fee_in_usdt(
    base: &str,
    average: Option<&Dec>,
    fee: Option<&Dec>,
    currency: &str,
) -> Option<Dec> {
    let absolute = fee?.abs();
    if currency.eq_ignore_ascii_case("USDT") {
        return Some(absolute);
    }
    if base.eq_ignore_ascii_case(currency) {
        return Some(absolute.mul(average?).set_scale(8, Rounding::HalfUp));
    }
    None
}

fn net_quantity(
    buy: bool,
    base: &str,
    gross: &Dec,
    fee: Option<&Dec>,
    currency: &str,
) -> Result<Dec, BrokerError> {
    if !buy {
        return Ok(gross.clone());
    }
    buy_net_quantity(gross, fee, Some(currency), base, &Dec::lit("0.002"))
        .map_err(|invalid| error(invalid.0))
}

fn parse_lookup(
    response: &Value,
    client_order_id: &str,
    inst_id: &str,
) -> Result<Lookup, BrokerError> {
    if as_text(&response["code"]) == NOT_FOUND_CODE {
        return Ok(Lookup::NotFound);
    }
    check_code(response)?;
    let order = &response["data"][0];
    let provider_order_id = as_text(&order["ordId"]);
    if provider_order_id.trim().is_empty() {
        return Err(error("OKX order lookup returned empty success payload"));
    }
    if as_text(&order["clOrdId"]) != client_order_id {
        return Err(error("OKX order lookup client id mismatch"));
    }
    if as_text(&order["instId"]) != inst_id {
        return Err(error("OKX order lookup instrument mismatch"));
    }
    let average_price = number(&order["avgPx"]);
    let gross = number(&order["accFillSz"]).unwrap_or_else(Dec::zero);
    let (signed_fee, mut currency) = match order_fee(order)? {
        Some((fee, currency)) => (Some(fee), currency),
        None => (None, String::new()),
    };
    let base = inst_id.split('-').next().unwrap_or(inst_id);
    let side = as_text(&order["side"]);
    let buy = match side.to_lowercase().as_str() {
        "buy" => true,
        "sell" => false,
        _ => return Err(error("OKX order lookup returned unsupported side")),
    };
    let fee_usdt = fee_in_usdt(base, average_price.as_ref(), signed_fee.as_ref(), &currency);
    if fee_usdt.is_none() {
        currency.clear();
    }
    let net = net_quantity(buy, base, &gross, signed_fee.as_ref(), &currency)?;
    let provider_at = as_text(&order["uTime"])
        .parse::<i64>()
        .ok()
        .and_then(DateTime::from_timestamp_millis)
        .unwrap_or_else(Utc::now)
        .naive_utc();
    Ok(Lookup::Found(Box::new(Snapshot {
        provider_order_id,
        client_order_id: client_order_id.to_string(),
        side,
        provider_state: as_text(&order["state"]),
        average_price,
        cumulative_gross_quantity: gross,
        net_quantity: net,
        signed_fee_amount: signed_fee,
        fee_currency: (!currency.is_empty()).then_some(currency),
        fee_usdt,
        provider_receipt_json: order.to_string(),
        provider_at,
    })))
}

impl OkxBroker {
    /// `None` unless this process is allowed to trade and OKX trading is enabled, so no
    /// other mode ever holds something that can post an order.
    pub fn new(execution: Execution, config: OkxConfig) -> Result<Option<Self>, BrokerError> {
        if execution != Execution::Live {
            return Ok(None);
        }
        if !config.enabled {
            return Err(error("OKX auto-trade disabled (trading.okx.enabled=false)"));
        }
        if !config.has_private_credentials() {
            return Err(error(
                "OKX private API credentials are not configured (trading.okx.api-key/secret-key/passphrase)",
            ));
        }
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            // reqwest may otherwise resend a request whose connection closed early.
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|e| error(format!("OKX client setup failed: {e}")))?;
        let reads = Okx::new(config.clone()).map_err(|e| error(e.0))?;
        Ok(Some(OkxBroker {
            reads,
            config,
            http,
            fill_wait: Duration::from_millis(500),
        }))
    }

    /// Shorter waits between fill polls, for tests.
    pub fn with_fill_wait(mut self, wait: Duration) -> Self {
        self.fill_wait = wait;
        self
    }

    pub(crate) async fn send(
        &self,
        method: &str,
        path: &str,
        body: &str,
    ) -> Result<Value, BrokerError> {
        let timestamp = java_instant(Utc::now());
        let mut mac = Hmac::<Sha256>::new_from_slice(self.config.secret_key.as_bytes())
            .map_err(|_| error("OKX signing failed"))?;
        mac.update(format!("{timestamp}{method}{path}{body}").as_bytes());
        let signature =
            base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
        let url = format!("{}{path}", self.config.base_url);
        let request = if method == "POST" {
            self.http.post(url).body(body.to_string())
        } else {
            self.http.get(url)
        };
        let failed = |e: reqwest::Error| {
            let not_sent = (method == "POST" && e.is_connect()).then(|| NOT_CONNECTED.into());
            BrokerError(format!("OKX call failed [{path}]: {e}"), not_sent)
        };
        let response = request
            .header("OK-ACCESS-KEY", &self.config.api_key)
            .header("OK-ACCESS-SIGN", signature)
            .header("OK-ACCESS-TIMESTAMP", timestamp)
            .header("OK-ACCESS-PASSPHRASE", &self.config.passphrase)
            .header("Content-Type", "application/json")
            .send()
            .await
            .map_err(failed)?;
        let status = response.status();
        let text = response.text().await.map_err(failed)?;
        if !status.is_success() {
            return Err(error(format!(
                "OKX HTTP {} [{path}]: {text}",
                status.as_u16()
            )));
        }
        serde_json::from_str(&text).map_err(|e| error(format!("OKX call failed [{path}]: {e}")))
    }

    /// Posts one order and returns its acknowledgement.
    async fn place(&self, body: &str) -> Result<Value, BrokerError> {
        let response = self.send("POST", "/api/v5/trade/order", body).await?;
        check_code(&response).map_err(|failed| BrokerError(failed.0, rejection(&response)))?;
        Ok(response["data"][0].clone())
    }

    async fn query(&self, inst_id: &str, order_id: &str) -> Result<Value, BrokerError> {
        let path = format!("/api/v5/trade/order?instId={inst_id}&ordId={order_id}");
        let response = self.send("GET", &path, "").await?;
        check_code(&response)?;
        Ok(response["data"][0].clone())
    }

    async fn poll_fill(
        &self,
        inst_id: &str,
        order_id: &str,
        buy: bool,
    ) -> Result<TradeResult, BrokerError> {
        for _ in 0..FILL_RETRIES {
            tokio::time::sleep(self.fill_wait).await;
            let mut order = self.query(inst_id, order_id).await?;
            if as_text(&order["state"]) != "filled" {
                continue;
            }
            let decimal =
                |node: &Value| number(node).ok_or_else(|| error("OKX fill is not a number"));
            let avg_price = decimal(&order["avgPx"])?;
            let gross = decimal(&order["accFillSz"])?;
            let mut fee = order_fee(&order)?;
            for _ in 0..5 {
                if fee.is_some() {
                    break;
                }
                tokio::time::sleep(self.fill_wait * 3 / 5).await;
                order = self.query(inst_id, order_id).await?;
                fee = order_fee(&order)?;
            }
            let base = inst_id.split('-').next().unwrap_or(inst_id);
            let (fee_amount, currency) = match fee {
                Some((amount, currency)) => (Some(amount), currency),
                None => (None, String::new()),
            };
            let fee_usdt = fee_in_usdt(base, Some(&avg_price), fee_amount.as_ref(), &currency);
            let currency = if fee_usdt.is_some() {
                currency
            } else {
                String::new()
            };
            let qty = net_quantity(buy, base, &gross, fee_amount.as_ref(), &currency)?;
            return Ok(TradeResult {
                order_id: order_id.to_string(),
                avg_price,
                qty,
                gross_qty: gross,
                fee_amount,
                fee_currency: (!currency.is_empty()).then_some(currency),
                fee_usdt,
            });
        }
        Err(error(format!(
            "OKX order not filled after {FILL_RETRIES} retries: ordId={order_id}"
        )))
    }
}

/// `Instant.truncatedTo(MILLIS).toString()`: no fraction when the milliseconds are zero.
fn java_instant(now: DateTime<Utc>) -> String {
    if now.timestamp_subsec_millis() == 0 {
        now.to_rfc3339_opts(SecondsFormat::Secs, true)
    } else {
        now.to_rfc3339_opts(SecondsFormat::Millis, true)
    }
}

fn client_field(client_order_id: Option<&str>) -> Result<String, BrokerError> {
    match client_order_id.filter(|id| !id.trim().is_empty()) {
        None => Ok(String::new()),
        Some(id) => {
            client_order_id_ok(id)?;
            Ok(format!(",\"clOrdId\":\"{id}\""))
        }
    }
}

/// `String.format("%.2f", double)` rounds the exact binary value half up.
fn two_decimals(value: f64) -> Result<String, BrokerError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(error("order amount must be positive"));
    }
    Dec::parse(&format!("{value:.20}"))
        .map(|exact| exact.set_scale(2, Rounding::HalfUp).to_plain_string())
        .ok_or_else(|| error("order amount cannot be formatted"))
}

impl Broker for OkxBroker {
    async fn market_buy(
        &self,
        symbol: &str,
        usdt_amount: f64,
        client_order_id: &str,
    ) -> Result<TradeResult, BrokerError> {
        let inst_id = instrument_id(symbol);
        let client = client_field(Some(client_order_id))?;
        let size = two_decimals(usdt_amount)?;
        let body = format!(
            "{{\"instId\":\"{inst_id}\",\"tdMode\":\"cash\",\"side\":\"buy\",\
             \"ordType\":\"market\",\"tgtCcy\":\"quote_ccy\",\"sz\":\"{size}\"{client}}}"
        );
        let ack = self.place(&body).await?;
        self.poll_fill(&inst_id, &as_text(&ack["ordId"]), true)
            .await
    }

    async fn market_sell(
        &self,
        symbol: &str,
        quantity: &Dec,
        client_order_id: Option<&str>,
    ) -> Result<TradeResult, BrokerError> {
        let inst_id = instrument_id(symbol);
        let client = client_field(client_order_id)?;
        let size = quantity.to_plain_string();
        let body = format!(
            "{{\"instId\":\"{inst_id}\",\"tdMode\":\"cash\",\"side\":\"sell\",\
             \"ordType\":\"market\",\"sz\":\"{size}\"{client}}}"
        );
        let ack = self.place(&body).await?;
        self.poll_fill(&inst_id, &as_text(&ack["ordId"]), false)
            .await
    }

    async fn ioc_sell(
        &self,
        symbol: &str,
        quantity: &Dec,
        minimum_price: &Dec,
        client_order_id: &str,
    ) -> Result<Snapshot, BrokerError> {
        let inst_id = instrument_id(symbol);
        client_order_id_ok(client_order_id)?;
        if inst_id != "BTC-USDT" || !quantity.is_positive() || !minimum_price.is_positive() {
            return Err(error("Invalid DRA protected sell request"));
        }
        let (size, price) = (quantity.to_plain_string(), minimum_price.to_plain_string());
        let body = format!(
            "{{\"instId\":\"{inst_id}\",\"tdMode\":\"cash\",\"side\":\"sell\",\
             \"ordType\":\"ioc\",\"sz\":\"{size}\",\"px\":\"{price}\",\
             \"clOrdId\":\"{client_order_id}\",\"pxAmendType\":\"0\"}}"
        );
        let ack = self.place(&body).await?;
        let order_id = as_text(&ack["ordId"]);
        if as_text(&ack["sCode"]) != "0" || order_id.trim().is_empty() {
            return Err(error("OKX protected sell acknowledgement incomplete"));
        }
        match self.lookup(symbol, client_order_id).await? {
            Lookup::Found(snapshot) if snapshot.provider_order_id == order_id => Ok(*snapshot),
            _ => Err(error("OKX protected sell receipt unresolved")),
        }
    }

    async fn lookup(&self, symbol: &str, client_order_id: &str) -> Result<Lookup, BrokerError> {
        client_order_id_ok(client_order_id)?;
        let inst_id = instrument_id(symbol);
        let path = format!("/api/v5/trade/order?instId={inst_id}&clOrdId={client_order_id}");
        let response = self.send("GET", &path, "").await?;
        parse_lookup(&response, client_order_id, &inst_id)
    }

    async fn order(&self, symbol: &str, order_id: &str) -> Result<Value, BrokerError> {
        self.query(&instrument_id(symbol), order_id).await
    }

    async fn last_price(&self, symbol: &str) -> Option<Dec> {
        self.reads.last_price(symbol).await
    }

    async fn instrument_rules(&self, symbol: &str) -> Result<InstrumentRules, BrokerError> {
        let inst_id = instrument_id(symbol);
        let data = self
            .reads
            .instruments(&inst_id)
            .await
            .map_err(|e| error(e.0))?;
        let row = data
            .get(0)
            .ok_or_else(|| error(format!("OKX instrument not found: {inst_id}")))?;
        let returned = as_text(&row["instId"]);
        Ok(InstrumentRules {
            inst_id: if returned.is_empty() {
                inst_id
            } else {
                returned
            },
            min_size: number(&row["minSz"]),
            lot_size: number(&row["lotSz"]),
            tick_size: number(&row["tickSz"]),
        })
    }

    async fn taker_fee_rate(&self, symbol: &str) -> Result<Dec, BrokerError> {
        self.reads
            .spot_taker_fee(symbol)
            .await
            .map_err(|e| error(e.0))
    }

    async fn spot_holdings(&self) -> Result<Vec<Holding>, BrokerError> {
        self.reads.trading_holdings().await.map_err(|e| error(e.0))
    }

    async fn usdt_balance(&self) -> Result<Dec, BrokerError> {
        let path = "/api/v5/account/balance?ccy=USDT";
        let response = self.send("GET", path, "").await?;
        check_code(&response)?;
        // Java parses the text it got, so a missing USDT row is an error, not zero.
        response["data"][0]["details"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["ccy"] == "USDT"))
            .and_then(|row| Dec::parse(&as_text(&row["availBal"])))
            .ok_or_else(|| error("OKX USDT balance is unavailable"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> OkxConfig {
        OkxConfig {
            enabled: true,
            api_key: "k".into(),
            secret_key: "s".into(),
            passphrase: "p".into(),
            base_url: "http://127.0.0.1:1".into(),
        }
    }

    #[test]
    fn only_live_execution_builds_a_broker() {
        assert!(OkxBroker::new(Execution::Off, config()).unwrap().is_none());
        assert!(OkxBroker::new(Execution::Live, config()).unwrap().is_some());
        let disabled = OkxConfig {
            enabled: false,
            ..config()
        };
        assert!(OkxBroker::new(Execution::Live, disabled).is_err());
    }

    #[test]
    fn request_text_follows_java() {
        assert_eq!(two_decimals(10.0).unwrap(), "10.00");
        assert_eq!(two_decimals(29.93).unwrap(), "29.93");
        // 1.005 is stored below the half, 0.125 exactly on it.
        assert_eq!(two_decimals(1.005).unwrap(), "1.00");
        assert_eq!(two_decimals(0.125).unwrap(), "0.13");
        let at = DateTime::from_timestamp_millis(1_700_000_000_000).unwrap();
        assert_eq!(java_instant(at), "2023-11-14T22:13:20Z");
        let at = DateTime::from_timestamp_millis(1_700_000_000_050).unwrap();
        assert_eq!(java_instant(at), "2023-11-14T22:13:20.050Z");
    }

    #[test]
    fn only_a_listed_rejection_without_an_order_proves_there_is_none() {
        let answer = |code: &str, sub: &str, order: &str| serde_json::json!({"code": code, "data": [{"sCode": sub, "ordId": order}]});
        assert_eq!(
            rejection(&answer("1", "51008", "")).as_deref(),
            Some("51008")
        );
        for unproven in [
            answer("1", "51016", ""),
            answer("1", "50004", ""),
            answer("1", "51008", "700001"),
            answer("50004", "", ""),
            answer("2", "51008", ""),
        ] {
            assert_eq!(rejection(&unproven), None, "{unproven}");
        }
    }
}
