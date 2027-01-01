//! Test support: a fake OKX on 127.0.0.1 with injectable faults, and a throwaway schema
//! copied from the local test database.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use agora_adapters::okx::OkxConfig;
use agora_core::dec::{Dec, Rounding};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use sqlx::Executor as _;

use crate::{Execution, OkxBroker, Store};

/// What happens to the next order POST. Faults are used in the order they are queued.
#[derive(Clone, Debug, PartialEq)]
pub enum Fault {
    /// Rejected with this `sCode`; no order exists.
    Reject(&'static str),
    /// HTTP 500 before the order is created.
    LostBeforeAccept,
    /// The order is created, then the connection closes without a response.
    LostAfterAccept,
    /// The order is created, then HTTP 502.
    GatewayErrorAfterAccept,
    /// Only this fraction fills; the rest is canceled.
    Partial(&'static str),
    /// Accepted and never fills: the state stays `live`.
    Unfilled,
}

#[derive(Clone, Debug)]
pub struct FakeOrder {
    pub inst_id: String,
    pub ord_id: String,
    pub cl_ord_id: String,
    pub side: String,
    pub ord_type: String,
    pub state: String,
    pub avg_px: String,
    pub acc_fill_sz: String,
    pub fee: String,
    pub fee_ccy: String,
}

/// Change these between calls to shape what OKX answers.
pub struct FakeState {
    pub price: Dec,
    pub usdt_available: Dec,
    pub btc_available: Dec,
    pub fee_rate: Dec,
    pub lot_size: Dec,
    pub min_size: Dec,
    pub tick_size: Dec,
    pub faults: VecDeque<Fault>,
    /// The fee is missing from this many order reads.
    pub fee_delay: u32,
    /// Orders are reported as not found this many times.
    pub hide_lookups: u32,
    /// Every GET fails while true.
    pub reads_down: bool,
    /// Contracts of `BTC-USDT-SWAP`, negative when short.
    pub swap_position: Dec,
    /// OKX `acctLv`.
    pub account_level: &'static str,
    pub orders: BTreeMap<String, FakeOrder>,
    /// Every order POST body, in arrival order.
    pub posts: Vec<Value>,
}

impl FakeState {
    /// The most times one client order id was ever posted.
    pub fn max_posts_per_client_id(&self) -> usize {
        let mut seen = BTreeMap::new();
        for post in &self.posts {
            *seen
                .entry(post["clOrdId"].as_str().unwrap_or("").to_string())
                .or_insert(0usize) += 1;
        }
        seen.into_values().max().unwrap_or(0)
    }
}

#[derive(Clone)]
pub struct FakeOkx {
    state: Arc<Mutex<FakeState>>,
    pub url: String,
}

fn text(value: &Dec) -> String {
    value.to_plain_string()
}

fn ok(data: Value) -> Response {
    json!({"code": "0", "msg": "", "data": data})
        .to_string()
        .into_response()
}

fn place(state: &mut FakeState, body: &Value) -> Response {
    let field = |name: &str| body[name].as_str().unwrap_or("").to_string();
    let fault = state.faults.pop_front();
    if fault == Some(Fault::LostBeforeAccept) {
        state.posts.push(body.clone());
        return (StatusCode::INTERNAL_SERVER_ERROR, "lost").into_response();
    }
    state.posts.push(body.clone());
    if let Some(Fault::Reject(code)) = fault {
        return json!({"code": "1", "msg": "All operations failed",
                      "data": [{"sCode": code, "sMsg": "rejected", "ordId": ""}]})
        .to_string()
        .into_response();
    }
    let cl_ord_id = field("clOrdId");
    if !cl_ord_id.is_empty() && state.orders.values().any(|o| o.cl_ord_id == cl_ord_id) {
        return json!({"code": "1", "msg": "All operations failed",
                      "data": [{"sCode": "51016", "sMsg": "Client order ID already exists", "ordId": ""}]})
        .to_string()
        .into_response();
    }
    let side = field("side");
    let ord_type = field("ordType");
    let size = Dec::parse(&field("sz")).unwrap_or_else(Dec::zero);
    let limit = Dec::parse(&field("px"));
    let price = state.price.clone();
    let mut filled = if field("tgtCcy") == "quote_ccy" {
        size.div(&price, 8, Rounding::Down)
            .unwrap_or_else(Dec::zero)
    } else {
        size.clone()
    };
    let mut status = "filled";
    if ord_type == "ioc" && limit.is_some_and(|limit| price.compare(&limit).is_lt()) {
        filled = Dec::zero();
        status = "canceled";
    }
    if let Some(Fault::Partial(fraction)) = &fault {
        filled = filled.mul(&Dec::lit(fraction)).set_scale(8, Rounding::Down);
        status = "canceled";
    }
    if fault == Some(Fault::Unfilled) {
        filled = Dec::zero();
        status = "live";
    }
    let buy = side == "buy";
    let inst_id = field("instId");
    let swap = inst_id.ends_with("-SWAP");
    let (fee, fee_ccy) = if swap {
        // One contract is 0.01 BTC.
        (
            filled
                .mul(&Dec::lit("0.01"))
                .mul(&price)
                .mul(&Dec::lit("0.0005")),
            "USDT",
        )
    } else if buy {
        (filled.mul(&state.fee_rate), "BTC")
    } else {
        (filled.mul(&price).mul(&state.fee_rate), "USDT")
    };
    let fee = fee.set_scale(8, Rounding::HalfUp);
    let value = filled.mul(&price).set_scale(8, Rounding::HalfUp);
    if swap {
        state.swap_position = if buy {
            state.swap_position.add(&filled)
        } else {
            state.swap_position.sub(&filled)
        };
    } else if buy {
        state.usdt_available = state.usdt_available.sub(&value);
        state.btc_available = state.btc_available.add(&filled).sub(&fee);
    } else {
        state.btc_available = state.btc_available.sub(&filled);
        state.usdt_available = state.usdt_available.add(&value).sub(&fee);
    }
    let ord_id = format!("{}", 700_000 + state.orders.len() + 1);
    let any = filled.signum() > 0;
    state.orders.insert(
        ord_id.clone(),
        FakeOrder {
            inst_id,
            ord_id: ord_id.clone(),
            cl_ord_id: cl_ord_id.clone(),
            side,
            ord_type,
            state: status.into(),
            avg_px: if any { text(&price) } else { String::new() },
            acc_fill_sz: text(&filled),
            fee: if any {
                format!("-{}", text(&fee))
            } else {
                "0".into()
            },
            fee_ccy: fee_ccy.into(),
        },
    );
    match fault {
        // A panic closes the connection without any response.
        Some(Fault::LostAfterAccept) => panic!("fake OKX drops the connection on purpose"),
        Some(Fault::GatewayErrorAfterAccept) => (StatusCode::BAD_GATEWAY, "lost").into_response(),
        _ => ok(json!([{"ordId": ord_id, "clOrdId": cl_ord_id, "sCode": "0", "sMsg": ""}])),
    }
}

fn read_order(state: &mut FakeState, query: &str) -> Response {
    let value = |name: &str| {
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.to_string())
    };
    let found = state
        .orders
        .values()
        .find(|o| {
            value("ordId").is_some_and(|id| id == o.ord_id)
                || value("clOrdId").is_some_and(|id| id == o.cl_ord_id)
        })
        .cloned();
    let hidden = state.hide_lookups > 0;
    if hidden {
        state.hide_lookups -= 1;
    }
    let Some(order) = found.filter(|_| !hidden) else {
        return json!({"code": "51603", "msg": "Order does not exist", "data": []})
            .to_string()
            .into_response();
    };
    let fee_missing = state.fee_delay > 0;
    if fee_missing {
        state.fee_delay -= 1;
    }
    ok(json!([{
        "instId": order.inst_id, "ordId": order.ord_id, "clOrdId": order.cl_ord_id,
        "side": order.side, "ordType": order.ord_type, "state": order.state,
        "avgPx": order.avg_px, "accFillSz": order.acc_fill_sz,
        "fee": if fee_missing { "" } else { order.fee.as_str() },
        "feeCcy": if fee_missing { "" } else { order.fee_ccy.as_str() },
        "uTime": "1700000000000",
    }]))
}

async fn serve(
    State(state): State<Arc<Mutex<FakeState>>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let path = uri.path().to_string();
    let query = uri.query().unwrap_or("").to_string();
    let mut state = lock(&state);
    if method == Method::POST {
        if path == "/api/v5/account/set-leverage" {
            return ok(json!([{}]));
        }
        if path != "/api/v5/trade/order" {
            return (StatusCode::NOT_FOUND, "no such path").into_response();
        }
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        return place(&mut state, &body);
    }
    if state.reads_down {
        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
    }
    match path.as_str() {
        "/api/v5/trade/order" => read_order(&mut state, &query),
        "/api/v5/market/ticker" => ok(json!([{
            "instId": "BTC-USDT", "last": text(&state.price),
            "askPx": text(&state.price), "bidPx": text(&state.price), "ts": "1700000000000",
        }])),
        "/api/v5/account/config" => ok(json!([{
            "acctLv": state.account_level, "posMode": "net_mode",
        }])),
        "/api/v5/account/positions" => ok(if state.swap_position.signum() == 0 {
            json!([])
        } else {
            json!([{"instId": "BTC-USDT-SWAP", "pos": text(&state.swap_position)}])
        }),
        "/api/v5/public/instruments" if query.contains("instType=SWAP") => ok(json!([{
            "instId": "BTC-USDT-SWAP", "ctVal": "0.01", "lotSz": "0.01", "minSz": "0.01",
        }])),
        "/api/v5/public/instruments" => ok(json!([{
            "instId": "BTC-USDT", "minSz": text(&state.min_size),
            "lotSz": text(&state.lot_size), "tickSz": text(&state.tick_size), "state": "live",
        }])),
        "/api/v5/account/trade-fee" => ok(json!([{
            "taker": format!("-{}", text(&state.fee_rate)), "takerU": "", "maker": "-0.0008",
            "instType": "SPOT",
        }])),
        "/api/v5/account/balance" => ok(json!([{ "details": [
            {"ccy": "USDT", "availBal": text(&state.usdt_available),
             "cashBal": text(&state.usdt_available), "eqUsd": text(&state.usdt_available),
             "eq": text(&state.usdt_available), "stgyEq": "0"},
            {"ccy": "BTC", "availBal": text(&state.btc_available),
             "cashBal": text(&state.btc_available),
             "eqUsd": text(&state.btc_available.mul(&state.price)),
             "eq": text(&state.btc_available), "stgyEq": "0"},
        ]}])),
        _ => (StatusCode::NOT_FOUND, "no such path").into_response(),
    }
}

fn lock(state: &Mutex<FakeState>) -> MutexGuard<'_, FakeState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl FakeOkx {
    /// Price 100000, 1000 USDT, no BTC, 0.1% taker fee.
    pub async fn start() -> FakeOkx {
        let state = Arc::new(Mutex::new(FakeState {
            price: Dec::lit("100000"),
            usdt_available: Dec::lit("1000"),
            btc_available: Dec::zero(),
            fee_rate: Dec::lit("0.001"),
            lot_size: Dec::lit("0.00000001"),
            min_size: Dec::lit("0.00001"),
            tick_size: Dec::lit("0.1"),
            faults: VecDeque::new(),
            fee_delay: 0,
            hide_lookups: 0,
            reads_down: false,
            swap_position: Dec::zero(),
            account_level: "2",
            orders: BTreeMap::new(),
            posts: Vec::new(),
        }));
        let app = axum::Router::new()
            .fallback(serve)
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake OKX");
        let url = format!(
            "http://{}",
            listener.local_addr().expect("fake OKX address")
        );
        tokio::spawn(async move { axum::serve(listener, app).await });
        FakeOkx { state, url }
    }

    pub fn state(&self) -> MutexGuard<'_, FakeState> {
        lock(&self.state)
    }

    pub fn config(&self) -> OkxConfig {
        OkxConfig {
            enabled: true,
            api_key: "fake-key".into(),
            secret_key: "fake-secret".into(),
            passphrase: "fake-pass".into(),
            base_url: self.url.clone(),
        }
    }

    /// A live broker pointed at this fake, with short fill polls.
    pub fn broker(&self) -> OkxBroker {
        OkxBroker::new(Execution::Live, self.config())
            .expect("fake broker")
            .expect("live broker")
            .with_fill_wait(Duration::from_millis(5))
    }
}

/// Table structure only, dumped from the database the retired Java service generated.
/// A new table or column must be added to this file by hand.
const SCHEMA: &str = include_str!("../../../schema/agora_market.sql");

/// The local MySQL the database tests run against.
fn server() -> String {
    std::env::var("AGORA_TEST_MYSQL").expect(
        "set AGORA_TEST_MYSQL to the local test server, for example mysql://root@127.0.0.1:33917",
    )
}

/// Every table, empty, in its own database. `name` must be unique per test.
pub async fn fresh_database(name: &str) -> Store {
    let server = server();
    assert!(
        server.contains("127.0.0.1") || server.contains("localhost"),
        "tests only run against a local MySQL"
    );
    let database = format!("agora_t_{name}");
    assert!(
        database.len() <= 64
            && database
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "test name must be a short identifier"
    );
    let user = "root";
    let admin = Store::connect(&format!("{server}/mysql"), user, "", 1).expect("admin");
    let mut connection = admin.pool().acquire().await.expect("test MySQL");
    connection
        .execute(sqlx::raw_sql(&format!(
            "DROP DATABASE IF EXISTS {database}; CREATE DATABASE {database}"
        )))
        .await
        .expect("create test database");
    connection
        .execute(sqlx::raw_sql(&format!("USE {database}")))
        .await
        .expect("use test database");
    connection
        .execute(sqlx::raw_sql(SCHEMA))
        .await
        .expect("create tables");
    drop(connection.detach());
    Store::connect(&format!("{server}/{database}"), user, "", 8).expect("test store")
}
