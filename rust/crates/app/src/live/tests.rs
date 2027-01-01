//! The live pipeline against local fakes only: a WebSocket server for both exchanges, the
//! fake OKX, a fake candle endpoint and a throwaway MySQL schema.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agora_core::dec::Dec;
use agora_lane_dra::{LaneEvent, MaintenanceReport};
use agora_notify::{Kind, Notice};
use agora_trade::testkit::{fresh_database, FakeOkx};
use agora_trade::Store;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use chrono::{DurationRound, NaiveDateTime, TimeDelta, Timelike, Utc};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;

use super::*;

/// One server per exchange: every connection gets whatever is published afterwards.
struct FakeStream {
    url: String,
    messages: broadcast::Sender<String>,
    /// What each client sent first, or an empty string for Binance.
    clients: Arc<Mutex<Vec<String>>>,
}

impl FakeStream {
    async fn start(okx: bool) -> FakeStream {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (messages, _) = broadcast::channel::<String>(16);
        let clients = Arc::new(Mutex::new(Vec::new()));
        let (publish, seen) = (messages.clone(), clients.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (mut feed, seen) = (publish.subscribe(), seen.clone());
                tokio::spawn(async move {
                    let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let request = if okx {
                        let text = socket.next().await.unwrap().unwrap().into_text().unwrap();
                        let ack = r#"{"event":"subscribe"}"#;
                        socket.send(Message::text(ack)).await.unwrap();
                        text.to_string()
                    } else {
                        String::new()
                    };
                    seen.lock().unwrap().push(request);
                    while let Ok(text) = feed.recv().await {
                        if socket.send(Message::text(text)).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        FakeStream {
            url,
            messages,
            clients,
        }
    }

    fn send(&self, text: &str) {
        self.messages.send(text.to_string()).expect("a subscriber");
    }
}

#[derive(Default)]
struct Candles {
    /// Rows answered by `history-candles`; `candles` answers with none.
    rows: Vec<serde_json::Value>,
    broken: bool,
    requests: Vec<String>,
}

async fn candle_server() -> (String, Arc<Mutex<Candles>>) {
    let state = Arc::new(Mutex::new(Candles::default()));
    async fn serve(State(state): State<Arc<Mutex<Candles>>>, uri: Uri) -> impl IntoResponse {
        let mut state = state.lock().unwrap();
        state.requests.push(uri.to_string());
        if state.broken {
            return (StatusCode::INTERNAL_SERVER_ERROR, String::new());
        }
        let data = if uri.path().ends_with("history-candles") {
            state.rows.clone()
        } else {
            Vec::new()
        };
        let body = serde_json::json!({"code": "0", "msg": "", "data": data});
        (StatusCode::OK, body.to_string())
    }
    let app = axum::Router::new()
        .fallback(serve)
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, state)
}

struct Env {
    store: Store,
    fake: FakeOkx,
    binance: FakeStream,
    okx: FakeStream,
    candles: Arc<Mutex<Candles>>,
    settings: Settings,
    notices: Arc<Mutex<Vec<Notice>>>,
}

impl Env {
    async fn new(name: &str) -> Env {
        let name = format!("app_{name}");
        let store = fresh_database(&name).await;
        // Live execution does not start without owner 509's strategy.
        sqlx::query(
            "INSERT INTO bt_strategy (id, name, strategy_type, config_json, enabled, \
             ai_generated, kline_source, created_at, updated_at) VALUES (485, 'score', \
             'SCORE_BUY_V2', '{}', b'1', b'0', 'binance', NOW(6), NOW(6))",
        )
        .execute(store.pool())
        .await
        .unwrap();
        let server = std::env::var("AGORA_TEST_MYSQL").unwrap();
        let fake = FakeOkx::start().await;
        let binance = FakeStream::start(false).await;
        let okx = FakeStream::start(true).await;
        let (candle_url, candles) = candle_server().await;
        let settings = Settings {
            database_url: format!("{server}/agora_t_{name}"),
            database_user: "root".into(),
            database_password: String::new(),
            database_connections: 8,
            okx: fake.config(),
            tv: agora_lane_509::Config {
                enabled: true,
                execution_mode: agora_lane_509::ExecutionMode::BtcBaseLive,
                okx_enabled: true,
                okx_has_private_credentials: true,
                ..Default::default()
            },
            dra: agora_lane_dra::Config {
                mode: agora_lane_dra::Mode::Shadow,
                runtime_evidence_enabled: true,
                okx_enabled: true,
                okx_private_credentials: true,
                ..Default::default()
            },
            ma: ma::Config {
                days: 150,
                enabled: false,
                notional_usdt: Dec::int(100),
                max_signal_age_minutes: 15,
            },
            short: short::Config {
                enabled: false,
                notional_usdt: Dec::int(100),
                days: 150,
                max_signal_age_minutes: 15,
            },
            providers: vec!["binance".into(), "okx".into()],
            donchian_feed: false,
            gap_detector: false,
            binance_ws_url: binance.url.clone(),
            okx_ws_url: okx.url.clone(),
            okx_public_url: candle_url,
        };
        Env {
            store,
            fake,
            binance,
            okx,
            candles,
            settings,
            notices: Arc::default(),
        }
    }

    async fn start(&self) -> Result<Live, String> {
        let notices = self.notices.clone();
        start(
            self.settings.clone(),
            Arc::new(move |notice| notices.lock().unwrap().push(notice)),
        )
        .await
    }

    /// Waits until both fake streams have their subscriber.
    async fn connected(&self) {
        eventually("subscriptions", || async {
            !self.binance.clients.lock().unwrap().is_empty()
                && !self.okx.clients.lock().unwrap().is_empty()
        })
        .await;
    }

    async fn sql(&self, statement: &str) {
        sqlx::query(statement)
            .execute(self.store.pool())
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    async fn count(&self, from: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {from}"))
            .fetch_one(self.store.pool())
            .await
            .unwrap_or_else(|error| panic!("{from}: {error}"))
    }

    async fn no_zero_dates(&self) {
        let zero = ["open_time", "close_time", "created_at", "updated_at"]
            .map(|column| format!("CAST({column} AS CHAR) LIKE '0000%'"))
            .join(" OR ");
        assert_eq!(self.count(&format!("md_kline WHERE {zero}")).await, 0);
    }

    fn kinds(&self) -> Vec<Kind> {
        self.notices
            .lock()
            .unwrap()
            .iter()
            .map(|n| n.kind)
            .collect()
    }

    /// Owner 509's strategy and seventy quiet days, so that the next low bar is a buy.
    async fn history_for_a_buy(&self, first: NaiveDateTime) {
        let anchor = first - TimeDelta::days(70);
        let config = format!(
            "{{\"tradingViewReplayStartTime\":\"{}\"}}",
            anchor.format("%Y-%m-%dT%H:%M:%S")
        );
        self.sql(&format!(
            "UPDATE bt_strategy SET config_json = '{config}' WHERE id = 485"
        ))
        .await;
        for day in 0..70 {
            let low = 90_000 + day * 10;
            let open = anchor + TimeDelta::days(day);
            let close = open + TimeDelta::hours(23);
            let (last, high) = (low + 1000, low + 1500);
            self.sql(&format!(
                "INSERT INTO md_kline (symbol, interval_code, source, open_time, close_time, \
                 open_price, high_price, low_price, close_price, volume, created_at, updated_at) \
                 VALUES ('BTCUSDT','1d','binance','{open}','{close}',{last},{high},{low},{last},10,\
                 NOW(6),NOW(6))"
            ))
            .await;
        }
    }
}

async fn eventually<F: Future<Output = bool>>(what: &str, mut check: impl FnMut() -> F) {
    for _ in 0..400 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(700)).await;
}

fn now() -> NaiveDateTime {
    Utc::now().naive_utc().with_nanosecond(0).unwrap()
}

fn millis(at: NaiveDateTime) -> i64 {
    at.and_utc().timestamp_millis()
}

fn binance_bar(open: NaiveDateTime, close: NaiveDateTime, closed: bool) -> String {
    format!(
        r#"{{"e":"kline","k":{{"t":{},"T":{},"o":"100000","h":"100500","l":"80000","c":"100000","v":"10","x":{closed}}}}}"#,
        millis(open),
        millis(close)
    )
}

fn okx_row(open: NaiveDateTime, confirm: &str) -> serde_json::Value {
    let t = millis(open).to_string();
    serde_json::json!([t, "100000", "100000", "100000", "100000", "1", "0", "0", confirm])
}

fn okx_bar(open: NaiveDateTime) -> String {
    serde_json::json!({"arg": {"channel": "candle1H"}, "data": [okx_row(open, "1")]}).to_string()
}

fn last_hour() -> NaiveDateTime {
    now().duration_trunc(TimeDelta::hours(1)).unwrap() - TimeDelta::hours(1)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_closed_bar_is_stored_once_and_runs_the_lanes_once() {
    let env = Env::new("once").await;
    let close = now() - TimeDelta::seconds(10);
    let open = close - TimeDelta::days(2);
    env.history_for_a_buy(open).await;
    let live = env.start().await.unwrap();
    env.connected().await;
    assert!(env.okx.clients.lock().unwrap()[0].contains("candle1H"));

    env.binance.send(&binance_bar(open, close, false));
    settle().await;
    assert_eq!(env.count("md_kline").await, 70);

    env.binance.send(&binance_bar(open, close, true));
    eventually("the buy", || async {
        env.notices
            .lock()
            .unwrap()
            .iter()
            .any(|n| n.kind == Kind::TradeFill)
    })
    .await;
    env.binance.send(&binance_bar(open, close, true));
    settle().await;
    assert_eq!(env.count("md_kline").await, 71);
    assert_eq!(env.fake.state().posts.len(), 1);
    assert_eq!(*live.core.dispatched.lock().unwrap(), [("binance", open)]);
    assert_eq!(env.kinds(), [Kind::TradeFill]);
    let fill = env.notices.lock().unwrap()[0].text.clone();
    // The buy message mentions 止損, which Java's classifier turns into these two lines.
    assert!(
        fill.ends_with("\n處置：需要檢查\n標籤：交易提醒 / 需檢查"),
        "{fill}"
    );

    // An hourly bar goes to the DRA lane, which finds no history to start from.
    let hour = last_hour();
    env.okx.send(&okx_bar(hour));
    env.okx.send(&okx_bar(hour));
    eventually("the DRA bar", || async {
        env.kinds().contains(&Kind::HistoryIncomplete)
    })
    .await;
    settle().await;
    assert_eq!(env.count("md_kline WHERE source = 'okx'").await, 1);
    assert_eq!(
        env.count("bt_decision_audit WHERE event_type = 'BTC_DRA_BLOCKED'")
            .await,
        1
    );
    assert_eq!(live.core.dispatched.lock().unwrap().len(), 2);
    assert_eq!(env.kinds(), [Kind::TradeFill, Kind::HistoryIncomplete]);
    assert_eq!(env.fake.state().posts.len(), 1);
    env.no_zero_dates().await;
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_unreadable_state_is_reported() {
    let env = Env::new("restore").await;
    let hour = last_hour();
    // Evidence of the current schema whose state does not match its hash.
    let snapshot = serde_json::json!({
        "evidenceSchemaVersion": "BTC_DRA_RUNTIME_EVIDENCE_V1",
        "stateAfterSha256": "00", "stateAfterCanonicalJson": "{}",
    });
    sqlx::query(
        "INSERT INTO bt_runtime_decision_evidence (decision_id, evidence_time, symbol, side, \
         interval_code, policy_mode, execution_mode, final_outcome, selected_action, \
         features_snapshot_json, order_sent, intent_created, oco_plan_created, created_at, \
         updated_at) VALUES (999999, NOW(6), 'BTCUSDT', 'LONG', '1h', \
         'BTC_DAILY_REVERSAL_ACCUMULATION_V1', 'x', 'x', 'x', ?, 0, 0, 0, NOW(6), NOW(6))",
    )
    .bind(snapshot.to_string())
    .execute(env.store.pool())
    .await
    .unwrap();
    let live = env.start().await.unwrap();
    env.connected().await;
    env.okx.send(&okx_bar(hour));
    eventually("the notice", || async {
        env.kinds().contains(&Kind::DraStateRestoreFailed)
    })
    .await;
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn the_gap_scan_fills_the_hole_and_queues_it_in_order() {
    let env = Env::new("gap").await;
    let hour = |h: u32| {
        chrono::NaiveDate::from_ymd_opt(2026, 3, 10)
            .unwrap()
            .and_hms_opt(h, 0, 0)
            .unwrap()
    };
    // Scanning at 20:01 covers the 25 hours up to 19:00.
    let now = hour(20) + TimeDelta::minutes(1);
    let first = hour(19) - TimeDelta::hours(25);
    let holes = [hour(3), hour(4), hour(11)];
    let all: Vec<NaiveDateTime> = (0..26).map(|h| first + TimeDelta::hours(h)).collect();
    for open in all.iter().filter(|open| !holes.contains(open)) {
        let close = *open + TimeDelta::hours(1);
        env.sql(&format!(
            "INSERT INTO md_kline (symbol, interval_code, source, open_time, close_time, \
             open_price, high_price, low_price, close_price, volume, created_at, updated_at) \
             VALUES ('BTCUSDT','1h','okx','{open}','{close}',1,1,1,1,1,NOW(6),NOW(6))"
        ))
        .await;
    }
    {
        let mut candles = env.candles.lock().unwrap();
        // Newest first, as OKX answers, with the running hour.
        candles.rows = all.iter().rev().map(|open| okx_row(*open, "1")).collect();
        candles.rows.insert(0, okx_row(hour(20), "0"));
        candles.broken = true;
    }
    let live = env.start().await.unwrap();
    let core = live.core.clone();

    // A failing exchange is swallowed; both endpoints were asked.
    assert_eq!(gap::detect_and_backfill(&core, now).await.unwrap(), 0);
    assert_eq!(
        env.candles.lock().unwrap().requests,
        [
            "/api/v5/market/candles?instId=BTC-USDT&bar=1H&limit=300",
            "/api/v5/market/history-candles?instId=BTC-USDT&bar=1H&limit=300",
        ]
    );
    assert!(env.kinds().is_empty());

    env.candles.lock().unwrap().broken = false;
    assert_eq!(gap::detect_and_backfill(&core, now).await.unwrap(), 3);
    assert_eq!(env.count("md_kline").await, 26);
    env.no_zero_dates().await;
    eventually("the three bars", || async {
        core.dispatched.lock().unwrap().len() == 3
    })
    .await;
    assert_eq!(
        *core.dispatched.lock().unwrap(),
        holes.map(|open| ("okx", open))
    );
    assert!(env.kinds().contains(&Kind::GapBackfill));

    let asked = env.candles.lock().unwrap().requests.len();
    assert_eq!(gap::detect_and_backfill(&core, now).await.unwrap(), 0);
    assert_eq!(env.candles.lock().unwrap().requests.len(), asked);
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn one_process_holds_the_lock_and_without_it_nothing_runs() {
    let env = Env::new("lock").await;
    let first = env.start().await.unwrap();
    let second = env.start().await;
    assert_eq!(
        second.err().as_deref(),
        Some("another process holds the execution lock")
    );
    env.connected().await;

    // Another session takes the lock over the moment ours is killed.
    let name = "'agora-exec:agora_t_app_lock'";
    let owner: u64 = sqlx::query_scalar(&format!("SELECT IS_USED_LOCK({name})"))
        .fetch_one(env.store.pool())
        .await
        .unwrap();
    let mut thief = env.store.pool().acquire().await.unwrap();
    let waiting = tokio::spawn(async move {
        let got: i64 = sqlx::query_scalar(&format!("SELECT GET_LOCK({name}, 15)"))
            .fetch_one(&mut *thief)
            .await
            .unwrap();
        assert_eq!(got, 1);
        thief
    });
    settle().await;
    env.sql(&format!("KILL {owner}")).await;
    let mut thief = waiting.await.unwrap();

    assert!(!first.core.lock.held().await);
    assert!(!first.lock().is_held());
    env.okx.send(&okx_bar(last_hour()));
    eventually("the lock notice", || async {
        env.kinds().contains(&Kind::ExecutionLockLost)
    })
    .await;
    assert_eq!(env.count("md_kline").await, 0);
    assert!(first.core.dispatched.lock().unwrap().is_empty());

    sqlx::query(&format!("SELECT RELEASE_LOCK({name})"))
        .execute(&mut *thief)
        .await
        .unwrap();
    eventually("the lock back", || async { first.lock().is_held() }).await;
    first.shutdown().await;
    let third = env.start().await.unwrap();
    third.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_fresh_hour_is_observed_once_per_owner() {
    let env = Env::new("observe").await;
    let open = last_hour();
    let close = open + TimeDelta::hours(1);
    let price = Dec::lit("100000");
    let bar = agora_adapters::db::Kline {
        symbol: "BTCUSDT".into(),
        interval_code: "1h".into(),
        source: "okx".into(),
        open_time: Some(open),
        close_time: Some(close),
        open: price.clone(),
        high: price.clone(),
        low: price.clone(),
        close: price,
    };
    env.sql(
        "INSERT INTO bt_live_signal (id, strategy_id, symbol, interval_code, bar_open_time, \
         entry_price, score, nn_output, notified_at, auto_traded, traded_qty, side, \
         filter_reason, created_at, trailing_state) VALUES (1, 485, 'BTCUSDT', '1d', NOW(6), \
         '90000', 0, 0, NOW(6), b'1', '0.001', 'LONG', \
         'LOCAL_TRADINGVIEW_BTC_BASE:TV509:OPEN:CL=A:ORDER=1', '2026-01-01 00:00:00', 'ENTERED')",
    )
    .await;
    let at = close + TimeDelta::seconds(30);
    for _ in 0..2 {
        performance::after_closed_bar(&env.store, &env.settings, &bar, at).await;
    }
    let events = "bt_decision_audit WHERE event_type = 'SPOT_PERFORMANCE_V1'";
    assert_eq!(env.count(events).await, 2);
    assert_eq!(
        env.count(&format!(
            "{events} AND strategy_id = 485 \
             AND JSON_UNQUOTE(context_json->'$.status') = 'OBSERVED' \
             AND context_json->'$.openLots' = 1 \
             AND context_json->'$.unrealizedBeforeExitCostsUsdt' = 10"
        ))
        .await,
        1
    );
    // A bar older than two minutes is not observed.
    env.sql("DELETE FROM bt_decision_audit").await;
    performance::after_closed_bar(&env.store, &env.settings, &bar, at + TimeDelta::minutes(5))
        .await;
    assert_eq!(env.count(events).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn unresolved_orders_are_reported() {
    let env = Env::new("unresolved").await;
    let live = env.start().await.unwrap();
    let event = |reason: &str| LaneEvent {
        event_type: "AUTOTRADE_FAIL".into(),
        outcome: "ERROR".into(),
        blocker: None,
        reason: Some(reason.into()),
        live_signal_id: None,
        context_json: Some(r#"{"clientOrderId":"DRAB1"}"#.into()),
    };
    let report = MaintenanceReport {
        events: vec![
            event("DRA_RECEIPT_MAINTENANCE_UNRESOLVED"),
            event("DRA_RECEIPT_RECONCILED"),
        ],
        errors: Vec::new(),
    };
    alerts::maintenance(&live.core, &report);
    {
        let notices = env.notices.lock().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].kind, Kind::DraOrderUnresolved);
        assert!(notices[0].text.contains("DRAB1"));
    }
    live.shutdown().await;
}

/// The production key, which the test schema does not have, makes the loser of a race
/// between two writers see no row of its own.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn insert_ignore_reports_only_the_row_it_wrote() {
    let env = Env::new("unique").await;
    env.sql(
        "ALTER TABLE md_kline ADD UNIQUE KEY uk_md_kline_symbol_interval_open_time_source \
         (symbol, interval_code, open_time, source)",
    )
    .await;
    let open = last_hour();
    let bar = agora_adapters::market::parse_okx("BTCUSDT", "1h", &okx_bar(open)).remove(0);
    assert!(insert_bar(&env.store, &bar).await.unwrap());
    assert!(!insert_bar(&env.store, &bar).await.unwrap());
    env.no_zero_dates().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_order_the_exchange_does_not_know_is_reported_and_not_sent_again() {
    let env = Env::new("notfound").await;
    env.sql(
        "INSERT INTO bt_spot_execution_attempt (live_signal_id, strategy_contract, side, \
         attempt_sequence, signal_bar_open_time, trigger_bar_open_time, client_order_id, state, \
         provider, fee_reconciliation_status, applied_fee_usdt, applied_fill_quantity, \
         applied_gross_quote_amount, version, created_at, updated_at) VALUES (1, \
         'BTC_DAILY_REVERSAL_ACCUMULATION_V1', 'BUY', 1, NOW(6), NOW(6), 'DRAB9', \
         'SUBMISSION_UNKNOWN', 'OKX', 'PENDING', 0, 0, 0, 0, NOW(6), NOW(6))",
    )
    .await;
    let live = env.start().await.unwrap();
    live.core.maintain().await;
    {
        let notices = env.notices.lock().unwrap();
        assert!(!notices.is_empty());
        assert!(notices.iter().all(|n| n.kind == Kind::OrderStuck));
        assert!(notices[0].text.contains("DRAB9"));
    }
    assert!(env.fake.state().posts.is_empty());
    live.shutdown().await;
}

/// A crash leaves only the rows, so the report has to come from them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn reservations_left_by_an_earlier_run_are_reported_once() {
    let env = Env::new("stuck").await;
    let prefix = "LOCAL_TRADINGVIEW_BTC_BASE:";
    for (id, strategy, marker) in [
        (
            1,
            485,
            "TV509:BUY_RESERVED:V=2:CL=TV509BSTUCK:WEIGHT=3:REASONS=X",
        ),
        (2, 485, "TV509:OPEN:CL=TV509BOPEN:ORDER=1"),
        (
            3,
            -10001,
            "DRA_V1:BUY_SUBMISSION_UNCONFIRMED:CL=DRA1BSTUCK:ERR=x",
        ),
    ] {
        env.sql(&format!(
            "INSERT INTO bt_live_signal (id, strategy_id, symbol, interval_code, bar_open_time, \
             entry_price, score, nn_output, notified_at, auto_traded, side, filter_reason, \
             created_at, trailing_state) VALUES ({id}, {strategy}, 'BTCUSDT', '1d', \
             TIMESTAMPADD(DAY, {id}, '2025-01-01 00:00:00'), 1, 0, 0, NOW(6), b'{}', 'LONG', \
             '{prefix}{marker}', NOW(6), 'ENTERED')",
            u8::from(id == 2)
        ))
        .await;
    }
    let live = env.start().await.unwrap();
    live.core.maintain().await;
    live.core.maintain().await;
    {
        let notices = env.notices.lock().unwrap();
        let mut stuck: Vec<&str> = notices
            .iter()
            .filter(|n| n.kind == Kind::OrderStuck)
            .map(|n| n.dedupe_key.as_str())
            .collect();
        stuck.sort_unstable();
        stuck.dedup();
        assert_eq!(stuck, ["order-stuck:1", "order-stuck:3"]);
        assert!(notices.iter().any(|n| n.text.contains("TV509BSTUCK")));
    }
    assert!(env.fake.state().posts.is_empty());
    live.shutdown().await;
}

/// The stored DRA state is days old and the hours since are not in `md_kline`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn the_gap_scan_reaches_back_to_where_the_dra_state_stopped() {
    use agora_core::dra;
    let env = Env::new("longgap").await;
    let now = now().duration_trunc(TimeDelta::hours(1)).unwrap() + TimeDelta::minutes(1);
    let end = now - TimeDelta::minutes(1) - TimeDelta::hours(1);
    let last = end - TimeDelta::hours(60);
    let mut state = dra::initial_state();
    state.last_processed_bar_open_time = Some(last);
    let canonical = dra::state_json(&state);
    let snapshot = serde_json::json!({
        "evidenceSchemaVersion": "BTC_DRA_RUNTIME_EVIDENCE_V1",
        "barOpenTime": last.format("%Y-%m-%dT%H:%M:%S").to_string(),
        "stateAfterCanonicalJson": canonical,
        "stateAfterSha256": dra::state_sha256(&canonical),
    })
    .to_string();
    sqlx::query(
        "INSERT INTO bt_runtime_decision_evidence (decision_id, evidence_time, symbol, side, \
         interval_code, signal_source, policy_mode, execution_mode, order_sent, \
         features_snapshot_json, final_outcome, selected_action, created_at, updated_at) VALUES (1, NOW(6), \
         'BTCUSDT', 'LONG', '1h', 'X', 'BTC_DAILY_REVERSAL_ACCUMULATION_V1', 'SHADOW_ONLY', 0, \
         ?, 'BLOCKED_DATA_QUALITY', 'X', NOW(6), NOW(6))",
    )
    .bind(snapshot)
    .execute(env.store.pool())
    .await
    .unwrap();
    env.candles.lock().unwrap().rows = (0..90)
        .map(|back| okx_row(end - TimeDelta::hours(back), "1"))
        .collect();
    let live = env.start().await.unwrap();
    // The 60 hours after `last`, not only the latest 26.
    let filled = gap::detect_and_backfill(&live.core, now).await.unwrap();
    assert_eq!(filled, 60);
    assert!(env.fake.state().posts.is_empty());
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_missed_daily_bar_and_a_missing_fee_are_reported() {
    let env = Env::new("missed").await;
    env.sql(
        "INSERT INTO bt_spot_execution_attempt (live_signal_id, strategy_contract, side, \
         attempt_sequence, signal_bar_open_time, trigger_bar_open_time, client_order_id, state, \
         provider, provider_order_id, fee_reconciliation_status, applied_fee_usdt, \
         applied_fill_quantity, applied_gross_quote_amount, version, created_at, updated_at) \
         VALUES (7, 'BTC_DAILY_REVERSAL_ACCUMULATION_V1', 'BUY', 1, NOW(6), NOW(6), 'DRAFEE', \
         'RECONCILED_FILLED', 'OKX', '1', 'PENDING', 0, 0, 0, 0, '2026-01-01', '2026-01-01')",
    )
    .await;
    let live = env.start().await.unwrap();
    let today = now().date().and_hms_opt(12, 0, 0).unwrap();
    // A series with no history is only starting.
    alerts::missed_daily_bar(&live.core, today).await;
    assert!(!env.kinds().contains(&Kind::DailyBarMissed));
    let old = today.date() - chrono::Days::new(5);
    env.sql(&format!(
        "INSERT INTO md_kline (symbol, interval_code, source, open_time, close_time, open_price, \
         high_price, low_price, close_price, volume, created_at, updated_at) VALUES ('BTCUSDT',\
         '1d','binance','{old}','{old}',1,1,1,1,1,NOW(6),NOW(6))"
    ))
    .await;
    alerts::missed_daily_bar(&live.core, today).await;
    assert!(env.kinds().contains(&Kind::DailyBarMissed));
    live.core.maintain().await;
    assert!(env
        .notices
        .lock()
        .unwrap()
        .iter()
        .any(|n| n.kind == Kind::OrderStuck && n.text.contains("DRAFEE")));
    live.shutdown().await;
}

/// `(kind, dedupe key)` of every notice so far.
fn keyed(env: &Env) -> Vec<(Kind, String)> {
    let notices = env.notices.lock().unwrap();
    notices
        .iter()
        .map(|n| (n.kind, n.dedupe_key.clone()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_buy_that_cannot_be_paid_for_is_reported() {
    let env = Env::new("nousdt").await;
    let close = now() - TimeDelta::seconds(10);
    let open = close - TimeDelta::days(2);
    env.history_for_a_buy(open).await;
    env.fake.state().usdt_available = Dec::zero();
    let live = env.start().await.unwrap();
    env.connected().await;
    env.binance.send(&binance_bar(open, close, true));
    eventually("the notice", || async {
        env.kinds().contains(&Kind::OrderBlocked)
    })
    .await;
    assert_eq!(
        keyed(&env),
        [(
            Kind::OrderBlocked,
            "blocked:509:INSUFFICIENT_AVAILABLE_USDT".to_string()
        )]
    );
    assert!(env.fake.state().posts.is_empty());
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn blocked_orders_are_grouped_by_owner_and_cause() {
    use agora_lane_509::{AuditRecord, Report};
    use agora_lane_dra::BarReport;
    let env = Env::new("blocked").await;
    let live = env.start().await.unwrap();
    let row = |event_type: &'static str, decision: &str, code: &str| {
        let record = AuditRecord {
            event_type,
            outcome: "BLOCKED",
            strategy_id: Some(485),
            symbol: "BTCUSDT".into(),
            interval_code: None,
            bar_open_time: None,
            blocker: (event_type == "ENTRY_SKIP").then(|| code.to_string()),
            reason: Some(code.to_string()),
            context: [("decision".to_string(), decision.into())]
                .into_iter()
                .collect(),
            live_signal_id: None,
        };
        (None, record)
    };
    let report = Report {
        audits: vec![
            row("ENTRY_SKIP", "BUY", "STRATEGY_EXPOSURE_CAP_300_USDT"),
            row("ENTRY_SKIP", "BUY", "OKX_PREFLIGHT_UNAVAILABLE:timed out"),
            row("ENTRY_SKIP", "SELL", "STRATEGY_BTC_NOT_FULLY_AVAILABLE"),
            row(
                "AUTOTRADE_FAIL",
                "SELL",
                "EXIT_INSTRUMENT_RULES_UNAVAILABLE",
            ),
            // Each of these has its own notice or is normal.
            row("ENTRY_SKIP", "BUY", "DUPLICATE_BAR_ALREADY_RESERVED"),
            row("ENTRY_SKIP", "BUY", "UNRESOLVED_509_ORDER_RESERVATION"),
            row("ENTRY_SKIP", "HOLD", "LIVE_SIGNAL_STALE_90_MINUTES"),
            row("AUTOTRADE_FAIL", "SELL", "SELL_SUBMISSION_UNCONFIRMED"),
        ],
        exit_skipped: Some("EXIT_PRICE_UNAVAILABLE"),
        ..Default::default()
    };
    alerts::owner_509(&live.core, &report);
    let blocked = |key: &str| (Kind::OrderBlocked, format!("blocked:{key}"));
    assert_eq!(
        keyed(&env),
        [
            (
                Kind::LimitReached,
                "blocked:509:STRATEGY_EXPOSURE_CAP_300_USDT".to_string()
            ),
            blocked("509:OKX_PREFLIGHT_UNAVAILABLE"),
            blocked("509:STRATEGY_BTC_NOT_FULLY_AVAILABLE"),
            blocked("509:EXIT_INSTRUMENT_RULES_UNAVAILABLE"),
            blocked("509:EXIT_PRICE_UNAVAILABLE"),
        ]
    );
    env.notices.lock().unwrap().clear();

    let event = |blocker: Option<&str>, reason: Option<&str>| LaneEvent {
        event_type: "ENTRY_SKIP".into(),
        outcome: "BLOCKED".into(),
        blocker: blocker.map(Into::into),
        reason: reason.map(Into::into),
        live_signal_id: None,
        context_json: None,
    };
    let report = BarReport {
        events: vec![
            event(Some("DRA_OWNED_BTC_NOT_FULLY_AVAILABLE"), None),
            event(None, Some("DRA_EXIT_PRICE_PROTECTION_UNAVAILABLE")),
            event(Some("DRA_SINGLE_LOT_ALREADY_OPEN"), None),
        ],
        exit_price_unavailable: true,
        ..Default::default()
    };
    let at = last_hour();
    let price = Dec::lit("100000");
    let kline = Kline {
        symbol: "BTCUSDT".into(),
        interval_code: "1h".into(),
        source: "okx".into(),
        open_time: Some(at),
        close_time: Some(at + TimeDelta::hours(1)),
        open: price.clone(),
        high: price.clone(),
        low: price.clone(),
        close: price,
    };
    alerts::dra(&live.core, &kline, &report).await;
    assert_eq!(
        keyed(&env),
        [
            blocked("DRA:DRA_OWNED_BTC_NOT_FULLY_AVAILABLE"),
            blocked("DRA:DRA_EXIT_PRICE_PROTECTION_UNAVAILABLE"),
            blocked("DRA:DRA_EXIT_PRICE_UNAVAILABLE"),
        ]
    );
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_account_that_cannot_be_read_is_reported_after_three_tries() {
    let env = Env::new("account").await;
    let live = env.start().await.unwrap();
    let count = || {
        let kinds = env.kinds();
        kinds
            .iter()
            .filter(|k| **k == Kind::OkxAccountUnavailable)
            .count()
    };
    env.fake.state().reads_down = true;
    live.core.maintain().await;
    live.core.maintain().await;
    assert_eq!(count(), 0);
    live.core.maintain().await;
    assert_eq!(count(), 1);
    // One good read starts the count again.
    env.fake.state().reads_down = false;
    live.core.maintain().await;
    env.fake.state().reads_down = true;
    live.core.maintain().await;
    live.core.maintain().await;
    assert_eq!(count(), 1);
    assert!(env.fake.state().posts.is_empty());
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn less_btc_than_the_open_lots_is_reported_the_second_time() {
    let env = Env::new("balance").await;
    let live = env.start().await.unwrap();
    let count = || {
        let kinds = env.kinds();
        kinds
            .iter()
            .filter(|k| **k == Kind::BtcBalanceShort)
            .count()
    };
    let lot = |day: u32, reason: &str, traded: u8, quantity: &str| {
        format!(
            "INSERT INTO bt_live_signal (strategy_id, symbol, interval_code, bar_open_time, \
             created_at, entry_price, score, nn_output, notified_at, auto_traded, traded_qty, \
             filter_reason) VALUES (485, 'BTCUSDT', '1d', '2026-01-{day:02}', NOW(6), 100000, 0, \
             0, NOW(6), {traded}, {quantity}, '{reason}')"
        )
    };
    let owned = "LOCAL_TRADINGVIEW_BTC_BASE:TV509:OPEN:CL=a";
    env.sql(&lot(1, owned, 1, "0.001")).await;
    // Neither of these is BTC the account should be holding yet, or at all.
    let pending = "LOCAL_TRADINGVIEW_BTC_BASE:TV509:SELL_PENDING:CL=x";
    env.sql(&lot(2, pending, 1, "0.5")).await;
    env.sql(&lot(3, "filtered", 0, "0.5")).await;
    // A short owes BTC rather than holding it.
    env.sql(&lot(4, "LOCAL_MA_SHORT:OPEN:CL=s", 1, "0.5")).await;
    env.sql("UPDATE bt_live_signal SET side = 'SHORT' WHERE bar_open_time = '2026-01-04'")
        .await;
    env.fake.state().btc_available = Dec::lit("0.001");
    live.core.maintain().await;
    live.core.maintain().await;
    assert_eq!(count(), 0);
    env.fake.state().btc_available = Dec::lit("0.0009");
    live.core.maintain().await;
    assert_eq!(count(), 0);
    live.core.maintain().await;
    assert_eq!(count(), 1);
    assert!(env.fake.state().posts.is_empty());
    live.shutdown().await;
}

#[test]
fn only_actionable_trade_messages_get_the_java_footer() {
    let sell = "【BTC 賣出成交｜509 策略】\n平台：OKX 現貨";
    assert_eq!(alerts::java_text(sell), sell);
    assert_eq!(
        alerts::java_text("熔斷"),
        "【交易保護】\n熔斷\n處置：需要檢查\n標籤：交易提醒 / 需檢查"
    );
    assert_eq!(
        alerts::java_text("熔斷，不是買賣指令"),
        "熔斷，不是買賣指令"
    );
}
