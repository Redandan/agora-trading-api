//! Read-only OKX client. It can only send `GET`: there is no method here that could place,
//! amend or cancel an order, move funds or stop a bot.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use agora_core::dec::Dec;
use base64::Engine;
use chrono::{SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
pub struct OkxError(pub String);

impl std::fmt::Display for OkxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OkxError {}

pub type Result<T> = std::result::Result<T, OkxError>;

#[derive(Clone, Default)]
pub struct OkxConfig {
    pub enabled: bool,
    pub api_key: String,
    pub secret_key: String,
    pub passphrase: String,
    pub base_url: String,
}

impl OkxConfig {
    pub fn has_private_credentials(&self) -> bool {
        [&self.api_key, &self.secret_key, &self.passphrase]
            .iter()
            .all(|value| !value.trim().is_empty())
    }
}

/// `BTCUSDT` to the OKX spot instrument id `BTC-USDT`.
pub fn instrument_id(symbol: &str) -> String {
    if symbol.ends_with("-USDT") {
        return symbol.to_string();
    }
    match symbol.strip_suffix("USDT") {
        Some(base) if !base.is_empty() => format!("{base}-USDT"),
        _ => symbol.to_string(),
    }
}

/// Jackson `path(field).asText()`: missing and containers are empty.
pub fn as_text(node: &Value) -> String {
    match node {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => String::new(),
    }
}

fn digits(field: &str, value: &str) -> Result<()> {
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        Ok(())
    } else {
        Err(OkxError(format!("{field} must contain digits only")))
    }
}

/// One account balance line. `estimated_usd` is absent when it cannot be derived.
#[derive(Clone, Debug)]
pub struct Holding {
    pub ccy: String,
    pub available: Dec,
    pub cash: Dec,
    pub estimated_usd: Option<Dec>,
    pub equity: Dec,
    pub equity_usd: Dec,
    pub strategy_equity: Dec,
}

fn balance(row: &Value, key: &str) -> Result<Dec> {
    let text = as_text(&row[key]);
    if text.trim().is_empty() {
        return Err(OkxError(format!("Missing OKX balance field: {key}")));
    }
    Dec::parse(&text).ok_or_else(|| OkxError(format!("Invalid OKX balance field: {key}")))
}

fn trading_holding(row: &Value) -> Result<Holding> {
    let ccy = as_text(&row["ccy"]);
    if ccy.trim().is_empty() {
        return Err(OkxError("Missing OKX balance currency".into()));
    }
    let cash = balance(row, "cashBal")?;
    let available = balance(row, "availBal")?;
    let equity = balance(row, "eq")?;
    let equity_usd = balance(row, "eqUsd")?;
    let strategy_equity = balance(row, "stgyEq")?;
    let estimated_usd = if equity.signum() > 0 && cash.signum() >= 0 {
        equity_usd
            .mul(&cash)
            .div(&equity, 16, agora_core::dec::Rounding::HalfUp)
    } else if cash.signum() == 0 {
        Some(Dec::zero())
    } else {
        None
    };
    Ok(Holding {
        ccy,
        available,
        cash,
        estimated_usd,
        equity,
        equity_usd,
        strategy_equity,
    })
}

struct Cached<T> {
    value: T,
    at: Instant,
}

pub struct Okx {
    config: OkxConfig,
    http: reqwest::Client,
    prices: Mutex<HashMap<String, Cached<Dec>>>,
    algos: Mutex<HashMap<String, Cached<Value>>>,
    last_price_request: Mutex<Option<Instant>>,
}

const PRICE_TTL: Duration = Duration::from_secs(5);
const PRICE_RATE_LIMIT_TTL: Duration = Duration::from_secs(60);
const ALGO_TTL: Duration = Duration::from_secs(15);
const ALGO_RATE_LIMIT_TTL: Duration = Duration::from_secs(120);
const REQUEST_SPACING: Duration = Duration::from_millis(100);

fn rate_limited(error: &OkxError) -> bool {
    [
        "OKX HTTP 429",
        "Too Many Requests",
        "code=50011",
        "\"code\":\"50011\"",
    ]
    .iter()
    .any(|marker| error.0.contains(marker))
}

impl Okx {
    pub fn new(config: OkxConfig) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            // A redirect would replay the signed headers to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| OkxError(format!("OKX client setup failed: {error}")))?;
        Ok(Self {
            config,
            http,
            prices: Mutex::default(),
            algos: Mutex::default(),
            last_price_request: Mutex::default(),
        })
    }

    pub fn config(&self) -> &OkxConfig {
        &self.config
    }

    async fn request(&self, path: &str, signed: bool) -> Result<Value> {
        let mut request = self.http.get(format!("{}{path}", self.config.base_url));
        if signed {
            if !self.config.has_private_credentials() {
                return Err(OkxError(
                    "OKX private API credentials are not configured (trading.okx.api-key/secret-key/passphrase)"
                        .into(),
                ));
            }
            let timestamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
            let mut mac = Hmac::<Sha256>::new_from_slice(self.config.secret_key.as_bytes())
                .map_err(|_| OkxError("OKX signing failed".into()))?;
            mac.update(format!("{timestamp}GET{path}").as_bytes());
            let signature =
                base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
            request = request
                .header("OK-ACCESS-KEY", &self.config.api_key)
                .header("OK-ACCESS-SIGN", signature)
                .header("OK-ACCESS-TIMESTAMP", timestamp)
                .header("OK-ACCESS-PASSPHRASE", &self.config.passphrase)
                .header("Content-Type", "application/json");
        }
        let failed = |error: reqwest::Error| OkxError(format!("OKX call failed [{path}]: {error}"));
        let response = request.send().await.map_err(failed)?;
        let status = response.status();
        let body = response.text().await.map_err(failed)?;
        if !status.is_success() {
            return Err(OkxError(format!(
                "OKX HTTP {} [{path}]: {body}",
                status.as_u16()
            )));
        }
        serde_json::from_str(&body)
            .map_err(|error| OkxError(format!("OKX call failed [{path}]: {error}")))
    }

    async fn checked(&self, path: &str, signed: bool) -> Result<Value> {
        let response = self.request(path, signed).await?;
        let code = match response.get("code") {
            None => "0".to_string(),
            Some(node) => as_text(node),
        };
        if code == "0" {
            return Ok(response);
        }
        let first = &response["data"][0];
        let code_detail = as_text(&first["sCode"]);
        let detail = if code_detail.is_empty() {
            String::new()
        } else {
            format!(" [sCode={code_detail} sMsg={}]", as_text(&first["sMsg"]))
        };
        Err(OkxError(format!(
            "OKX API error [code={code}]: {}{detail}",
            as_text(&response["msg"])
        )))
    }

    async fn data(&self, path: &str, signed: bool) -> Result<Value> {
        Ok(self.checked(path, signed).await?["data"].take())
    }

    pub async fn grid_orders(&self, history: bool) -> Result<Value> {
        let endpoint = if history {
            "orders-algo-history"
        } else {
            "orders-algo-pending"
        };
        self.data(
            &format!("/api/v5/tradingBot/grid/{endpoint}?algoOrdType=grid"),
            true,
        )
        .await
    }

    pub async fn grid_details(&self, algo_id: &str) -> Result<Value> {
        digits("algoId", algo_id)?;
        self.data(
            &format!(
                "/api/v5/tradingBot/grid/orders-algo-details?algoOrdType=grid&algoId={algo_id}"
            ),
            true,
        )
        .await
    }

    pub async fn grid_sub_orders(
        &self,
        algo_id: &str,
        live: bool,
        after: Option<&str>,
    ) -> Result<Value> {
        digits("algoId", algo_id)?;
        let mut path = format!(
            "/api/v5/tradingBot/grid/sub-orders?algoOrdType=grid&algoId={algo_id}&type={}&limit=100",
            if live { "live" } else { "filled" }
        );
        if let Some(after) = after {
            digits("after", after)?;
            path.push_str(&format!("&after={after}"));
        }
        self.data(&path, true).await
    }

    /// The whole response, because the caller checks its shape itself.
    pub async fn fill_history_page(
        &self,
        instrument: &str,
        order_id: &str,
        limit: u32,
        after: Option<&str>,
    ) -> Result<Value> {
        digits("orderId", order_id)?;
        let mut path = format!(
            "/api/v5/trade/fills-history?instType=SPOT&instId={instrument}&ordId={order_id}&limit={limit}"
        );
        if let Some(after) = after {
            digits("after", after)?;
            path.push_str(&format!("&after={after}"));
        }
        self.checked(&path, true).await
    }

    /// The order row, or `Null` when OKX returns none.
    pub async fn order(&self, instrument: &str, order_id: &str) -> Result<Value> {
        let mut data = self
            .data(
                &format!("/api/v5/trade/order?instId={instrument}&ordId={order_id}"),
                true,
            )
            .await?;
        Ok(data.get_mut(0).map(Value::take).unwrap_or(Value::Null))
    }

    pub async fn ticker(&self, symbol: &str) -> Result<Value> {
        let instrument = instrument_id(symbol);
        let valid = instrument.split_once('-').is_some_and(|(base, quote)| {
            let part = |s: &str| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            };
            part(base) && part(quote)
        });
        if !valid {
            return Err(OkxError("A spot instrument ID is required".into()));
        }
        let mut data = self
            .data(&format!("/api/v5/market/ticker?instId={instrument}"), false)
            .await?;
        Ok(data.get_mut(0).map(Value::take).unwrap_or(Value::Null))
    }

    /// Last traded price, cached for a few seconds. `None` when it cannot be read.
    pub async fn last_price(&self, symbol: &str) -> Option<Dec> {
        let instrument = instrument_id(symbol);
        let cached = |ttl| {
            let instrument = instrument.clone();
            async move {
                self.prices
                    .lock()
                    .await
                    .get(&instrument)
                    .filter(|entry| entry.at.elapsed() <= ttl)
                    .map(|entry| entry.value.clone())
            }
        };
        if let Some(price) = cached(PRICE_TTL).await {
            return Some(price);
        }
        {
            let mut last = self.last_price_request.lock().await;
            if let Some(previous) = *last {
                tokio::time::sleep(REQUEST_SPACING.saturating_sub(previous.elapsed())).await;
            }
            *last = Some(Instant::now());
        }
        match self
            .checked(&format!("/api/v5/market/ticker?instId={instrument}"), false)
            .await
        {
            Ok(response) => {
                let price = Dec::parse(&as_text(&response["data"][0]["last"]))?;
                self.prices.lock().await.insert(
                    instrument,
                    Cached {
                        value: price.clone(),
                        at: Instant::now(),
                    },
                );
                Some(price)
            }
            Err(error) if rate_limited(&error) => cached(PRICE_RATE_LIMIT_TTL).await,
            Err(error) => {
                tracing::warn!("[OKX] ticker failed for {symbol}: {error}");
                None
            }
        }
    }

    /// A spot OCO parent order, cached briefly so status checks do not hit the rate limit.
    pub async fn algo_order(&self, symbol: &str, algo_id: i64) -> Result<Value> {
        let instrument = instrument_id(symbol);
        let key = format!("{instrument}|{algo_id}");
        if let Some(entry) = self.algos.lock().await.get(&key) {
            if entry.at.elapsed() <= ALGO_TTL {
                return Ok(entry.value.clone());
            }
        }
        let path =
            format!("/api/v5/trade/order-algo?ordType=oco&algoId={algo_id}&instId={instrument}");
        match self.data(&path, true).await {
            Ok(mut data) => {
                let algo = data.get_mut(0).map(Value::take).unwrap_or(Value::Null);
                if !algo.is_null() {
                    self.algos.lock().await.insert(
                        key,
                        Cached {
                            value: algo.clone(),
                            at: Instant::now(),
                        },
                    );
                }
                Ok(algo)
            }
            Err(error) if rate_limited(&error) => self
                .algos
                .lock()
                .await
                .get(&key)
                .filter(|entry| entry.at.elapsed() <= ALGO_RATE_LIMIT_TTL)
                .map(|entry| entry.value.clone())
                .ok_or(error),
            Err(error) => Err(error),
        }
    }

    /// The single public instrument row for a spot instrument.
    pub async fn instruments(&self, instrument: &str) -> Result<Value> {
        self.data(
            &format!("/api/v5/public/instruments?instType=SPOT&instId={instrument}"),
            false,
        )
        .await
    }

    /// Taker fee as a non-negative rate (OKX reports charges as negative numbers).
    pub async fn spot_taker_fee(&self, symbol: &str) -> Result<Dec> {
        let data = self
            .data(
                &format!(
                    "/api/v5/account/trade-fee?instType=SPOT&instId={}",
                    instrument_id(symbol)
                ),
                true,
            )
            .await?;
        let row = &data[0];
        let taker = as_text(&row["taker"]);
        let signed = (as_text(&row["instType"]) == "SPOT")
            .then(|| Dec::parse(&taker))
            .flatten()
            .ok_or_else(|| OkxError("OKX spot taker fee unavailable".into()))?;
        if signed.abs().compare(&Dec::int(1)).is_ge() {
            return Err(OkxError("Invalid OKX fee rate".into()));
        }
        let fee = Dec::zero().sub(&signed);
        Ok(if fee.signum() < 0 { Dec::zero() } else { fee })
    }

    async fn advice_read(&self, path: &str) -> Result<Vec<Value>> {
        match self.data(path, true).await? {
            Value::Array(rows) => Ok(rows),
            _ => Err(OkxError("Advice provider data missing".into())),
        }
    }

    pub async fn btc_balances(&self) -> Result<Vec<Value>> {
        self.advice_read("/api/v5/account/balance?ccy=BTC,USDT")
            .await
    }

    /// Resting BTC-USDT spot orders: ordinary ones, or one algo type.
    pub async fn btc_pending_orders(&self, algo_type: Option<&str>) -> Result<Vec<Value>> {
        match algo_type {
            None => {
                self.advice_read(
                    "/api/v5/trade/orders-pending?instType=SPOT&instId=BTC-USDT&limit=100",
                )
                .await
            }
            Some(kind @ ("oco" | "conditional" | "trigger" | "move_order_stop")) => {
                self.advice_read(&format!(
                    "/api/v5/trade/orders-algo-pending?ordType={kind}&instId=BTC-USDT&limit=100"
                ))
                .await
            }
            Some(_) => Err(OkxError("Unsupported BTC advice order type".into())),
        }
    }

    /// Trading account balances, always read fresh.
    pub async fn trading_holdings(&self) -> Result<Vec<Holding>> {
        let unavailable = |_| OkxError("Fresh OKX trading holdings unavailable".into());
        let data = self
            .data("/api/v5/account/balance", true)
            .await
            .map_err(unavailable)?;
        let details = data[0]["details"]
            .as_array()
            .ok_or_else(|| OkxError("Fresh OKX trading holdings unavailable".into()))?;
        let mut holdings = Vec::new();
        for row in details {
            let holding = trading_holding(row).map_err(unavailable)?;
            if [
                &holding.cash,
                &holding.equity,
                &holding.strategy_equity,
                &holding.available,
                &holding.equity_usd,
            ]
            .iter()
            .any(|value| value.signum() != 0)
            {
                holdings.push(holding);
            }
        }
        Ok(holdings)
    }

    /// Funding account balances, always read fresh and valued at the last price.
    pub async fn funding_holdings(&self) -> Result<Vec<Holding>> {
        let unavailable = || OkxError("Fresh OKX funding holdings unavailable".into());
        let data = self
            .data("/api/v5/asset/balances", true)
            .await
            .map_err(|_| unavailable())?;
        let rows = data.as_array().ok_or_else(unavailable)?;
        let mut holdings = Vec::new();
        for row in rows {
            let amount = |key| Dec::parse(&as_text(&row[key])).ok_or_else(unavailable);
            let available = amount("availBal")?;
            let cash = amount("bal")?;
            if cash.signum() == 0 && available.signum() == 0 {
                continue;
            }
            let ccy = as_text(&row["ccy"]);
            let usd = if ["USDT", "USDC", "USD"]
                .iter()
                .any(|stable| ccy.eq_ignore_ascii_case(stable))
            {
                cash.clone()
            } else {
                match self.last_price(&format!("{ccy}USDT")).await {
                    Some(price) => cash.mul(&price),
                    None => Dec::zero(),
                }
            };
            holdings.push(Holding {
                ccy,
                available,
                cash: cash.clone(),
                estimated_usd: Some(usd.clone()),
                equity: cash,
                equity_usd: usd,
                strategy_equity: Dec::zero(),
            });
        }
        Ok(holdings)
    }
}
