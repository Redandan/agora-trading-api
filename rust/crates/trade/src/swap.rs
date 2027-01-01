//! The one perpetual contract the short lane trades, `BTC-USDT-SWAP`, on isolated margin
//! at 1x. As with spot, an order is posted once and then looked up by its client order id.

use agora_adapters::okx::as_text;
use agora_core::dec::Dec;
use serde_json::{json, Value};

use crate::broker::{check_code, error, rejection, BrokerError, OkxBroker};

pub const SWAP: &str = "BTC-USDT-SWAP";

/// Sizes are in contracts; one contract is `contract_value` BTC.
#[derive(Clone, Debug)]
pub struct SwapRules {
    pub contract_value: Dec,
    pub lot_size: Dec,
    pub min_size: Dec,
}

#[derive(Clone, Debug)]
pub struct SwapOrder {
    pub order_id: String,
    pub state: String,
    pub average_price: Option<Dec>,
    /// Contracts filled.
    pub filled: Dec,
    /// A charge as a positive amount, when OKX reports it in USDT.
    pub fee_usdt: Option<Dec>,
}

fn number(node: &Value) -> Option<Dec> {
    Dec::parse(as_text(node).trim())
}

impl OkxBroker {
    async fn swap_get(&self, path: &str) -> Result<Value, BrokerError> {
        let response = self.send("GET", path, "").await?;
        check_code(&response)?;
        Ok(response["data"].clone())
    }

    pub async fn swap_rules(&self) -> Result<SwapRules, BrokerError> {
        let data = self
            .swap_get(&format!(
                "/api/v5/public/instruments?instType=SWAP&instId={SWAP}"
            ))
            .await?;
        let field = |name: &str| {
            number(&data[0][name])
                .filter(Dec::is_positive)
                .ok_or_else(|| error(format!("OKX swap rule {name} unavailable")))
        };
        Ok(SwapRules {
            contract_value: field("ctVal")?,
            lot_size: field("lotSz")?,
            min_size: field("minSz")?,
        })
    }

    /// Why this account cannot hold the short, or `None` when it can: it needs a mode with
    /// derivatives and net positions.
    pub async fn swap_account_refusal(&self) -> Result<Option<&'static str>, BrokerError> {
        let data = self.swap_get("/api/v5/account/config").await?;
        let level = as_text(&data[0]["acctLv"]);
        Ok(if level.is_empty() || level == "1" {
            Some("OKX_ACCOUNT_MODE_WITHOUT_SWAP")
        } else if as_text(&data[0]["posMode"]) != "net_mode" {
            Some("OKX_POSITION_MODE_NOT_NET")
        } else {
            None
        })
    }

    /// The net position in contracts: negative is short, zero is none.
    pub async fn swap_position(&self) -> Result<Dec, BrokerError> {
        let data = self
            .swap_get(&format!(
                "/api/v5/account/positions?instType=SWAP&instId={SWAP}"
            ))
            .await?;
        let rows = data
            .as_array()
            .ok_or_else(|| error("OKX positions unavailable"))?;
        let mut total = Dec::zero();
        for row in rows {
            let size = number(&row["pos"]).ok_or_else(|| error("OKX position unreadable"))?;
            total = total.add(&size);
        }
        Ok(total)
    }

    /// Isolated 1x, so that no more than the order's own margin can be lost.
    pub async fn swap_set_leverage(&self) -> Result<(), BrokerError> {
        let body = json!({"instId": SWAP, "lever": "1", "mgnMode": "isolated"}).to_string();
        let response = self
            .send("POST", "/api/v5/account/set-leverage", &body)
            .await?;
        check_code(&response)
    }

    /// Posts one market order. `reduce_only` orders can close a short but never open a long.
    pub async fn swap_market(
        &self,
        buy: bool,
        contracts: &Dec,
        reduce_only: bool,
        client_order_id: &str,
    ) -> Result<(), BrokerError> {
        let body = json!({
            "instId": SWAP,
            "tdMode": "isolated",
            "side": if buy { "buy" } else { "sell" },
            "ordType": "market",
            "sz": contracts.to_plain_string(),
            "reduceOnly": reduce_only,
            "clOrdId": client_order_id,
        })
        .to_string();
        let response = self.send("POST", "/api/v5/trade/order", &body).await?;
        check_code(&response).map_err(|failed| BrokerError(failed.0, rejection(&response)))
    }

    /// `None` when OKX knows no such order.
    pub async fn swap_order(
        &self,
        client_order_id: &str,
    ) -> Result<Option<SwapOrder>, BrokerError> {
        let path = format!("/api/v5/trade/order?instId={SWAP}&clOrdId={client_order_id}");
        let response = self.send("GET", &path, "").await?;
        if as_text(&response["code"]) == "51603" {
            return Ok(None);
        }
        check_code(&response)?;
        let order = &response["data"][0];
        if as_text(&order["clOrdId"]) != client_order_id || as_text(&order["instId"]) != SWAP {
            return Err(error("OKX order lookup mismatch"));
        }
        let fee_usdt = number(&order["fee"])
            .filter(|fee| fee.signum() <= 0 && as_text(&order["feeCcy"]) == "USDT")
            .map(|fee| fee.abs());
        Ok(Some(SwapOrder {
            order_id: as_text(&order["ordId"]),
            state: as_text(&order["state"]),
            average_price: number(&order["avgPx"]).filter(Dec::is_positive),
            filled: number(&order["accFillSz"]).unwrap_or_else(Dec::zero),
            fee_usdt,
        }))
    }
}
