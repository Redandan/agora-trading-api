//! The built service as a process, with an environment that holds nothing but local fakes.

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agora_trade::testkit::{fresh_database, FakeOkx};
use agora_trade::Store;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

/// A WebSocket server that sends one closed bar to every connection and keeps it open.
/// Both exchanges point here; the message is in Binance's shape.
async fn stream(bar: String) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let connections = Arc::new(AtomicUsize::new(0));
    let count = connections.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            let bar = bar.clone();
            tokio::spawn(async move {
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                socket.send(Message::text(bar)).await.unwrap();
                while let Some(Ok(_)) = socket.next().await {}
            });
        }
    });
    (url, connections)
}

struct Env {
    store: Store,
    fake: FakeOkx,
    ws: String,
    connections: Arc<AtomicUsize>,
    vars: Vec<(&'static str, String)>,
}

async fn env(name: &str) -> Env {
    let name = format!("app_{name}");
    let store = fresh_database(&name).await;
    sqlx::query(
        "INSERT INTO bt_strategy (id, name, strategy_type, config_json, enabled, \
         ai_generated, kline_source, created_at, updated_at) VALUES (485, 'score', \
         'SCORE_BUY_V2', '{}', b'1', b'0', 'binance', NOW(6), NOW(6))",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let fake = FakeOkx::start().await;
    let open = 1_766_448_000_000i64;
    let bar = format!(
        r#"{{"e":"kline","k":{{"t":{open},"T":{},"o":"1","h":"2","l":"1","c":"2","v":"3","x":true}}}}"#,
        open + 86_399_999
    );
    let (ws, connections) = stream(bar).await;
    let server = std::env::var("AGORA_TEST_MYSQL").unwrap();
    let dir = std::env::temp_dir().join(&name);
    let vars = vec![
        ("PORT", "0".to_string()),
        ("SPRING_DATASOURCE_URL", format!("{server}/agora_t_{name}")),
        ("SPRING_DATASOURCE_USERNAME", "root".into()),
        ("TRADING_OKX_ENABLED", "true".into()),
        ("TRADING_OKX_API_KEY", "fake-key".into()),
        ("TRADING_OKX_SECRET_KEY", "fake-secret".into()),
        ("TRADING_OKX_PASSPHRASE", "fake-pass".into()),
        ("TRADING_OKX_BASE_URL", fake.url.clone()),
        ("TRADING_OKX_PUBLIC_BASE_URL", fake.url.clone()),
        ("TRADING_OKX_WS_URL", ws.clone()),
        ("MARKET_BINANCE_SPOT_WS_BASE_URL", ws.clone()),
        ("MARKET_WS_AUTO_SUBSCRIBE_ENABLED", "true".into()),
        ("MARKET_WS_AUTO_SUBSCRIBE_PROVIDERS", "binance,okx".into()),
        ("META_CONTROL_HOURLY_ORCHESTRATOR_ENABLED", "true".into()),
        ("TRADINGVIEW_LOCAL_ENABLED", "true".into()),
        ("TRADINGVIEW_LOCAL_EXECUTION_MODE", "BTC_BASE_LIVE".into()),
        ("TRADING_BTC_DRA_MODE", "LIVE".into()),
        ("TRADING_RUNTIME_EVIDENCE_ENABLED", "true".into()),
        ("TELEGRAM_API_BASE_URL", "http://127.0.0.1:9".into()),
        (
            "TRADING_NOTIFY_OUTBOX_FILE",
            dir.join("outbox.sqlite").display().to_string(),
        ),
        (
            "TRADING_BTC_ORDER_ADVICE_STATE_FILE",
            dir.join("advice.json").display().to_string(),
        ),
    ];
    Env {
        store,
        fake,
        ws,
        connections,
        vars,
    }
}

/// Killed when dropped, so a failed assertion leaves nothing running.
struct Service {
    child: Child,
    log: Arc<Mutex<String>>,
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn collect(source: impl Read + Send + 'static, log: Arc<Mutex<String>>) {
    std::thread::spawn(move || {
        for line in BufReader::new(source).lines().map_while(Result::ok) {
            let mut log = log.lock().unwrap();
            log.push_str(&line);
            log.push('\n');
        }
    });
}

impl Env {
    fn spawn(&self, changes: &[(&str, Option<&str>)]) -> Service {
        assert!(self.ws.starts_with("ws://127.0.0.1:"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_agora-trading-api"));
        command.env_clear();
        for name in ["SystemRoot", "TEMP", "TMP", "HOME", "USERPROFILE"] {
            if let Ok(value) = std::env::var(name) {
                command.env(name, value);
            }
        }
        command.env("NO_COLOR", "1");
        command.envs(self.vars.iter().map(|(name, value)| (*name, value)));
        for (name, value) in changes {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let log = Arc::new(Mutex::new(String::new()));
        collect(child.stdout.take().unwrap(), log.clone());
        collect(child.stderr.take().unwrap(), log.clone());
        Service { child, log }
    }

    async fn scalar(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.store.pool())
            .await
            .unwrap()
    }
}

impl Service {
    fn log(&self) -> String {
        self.log.lock().unwrap().clone()
    }

    async fn says(&self, text: &str) {
        for _ in 0..600 {
            if self.log().contains(text) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no `{text}` in:\n{}", self.log());
    }

    async fn url(&self) -> String {
        self.says("listening on ").await;
        let log = self.log();
        let address = log.split("listening on ").nth(1).unwrap();
        let port = address.split_whitespace().next().unwrap();
        let port = port.rsplit(':').next().unwrap();
        format!("http://127.0.0.1:{port}/api")
    }

    /// The exit of a process that refuses to start.
    async fn refusal(mut self) -> String {
        for _ in 0..600 {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(!status.success());
                tokio::time::sleep(Duration::from_millis(100)).await;
                return self.log();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("still running:\n{}", self.log());
    }
}

async fn status(url: String) -> u16 {
    reqwest::get(url).await.unwrap().status().as_u16()
}

const LOCKS: &str = "SELECT CAST(IS_USED_LOCK(CONCAT('agora-exec:', DATABASE())) IS NOT NULL \
                     AS SIGNED)";
const ROWS: &str = "SELECT (SELECT COUNT(*) FROM md_kline) + \
                    (SELECT COUNT(*) FROM bt_decision_audit)";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn with_execution_off_nothing_is_subscribed_locked_or_written() {
    let env = env("off").await;
    for value in [None, Some("off")] {
        let service = env.spawn(&[("TRADING_EXECUTION", value)]);
        let url = service.url().await;
        assert_eq!(status(format!("{url}/actuator/health")).await, 200);
        assert_eq!(
            status(format!("{url}/actuator/health/execution")).await,
            403
        );
        service.says("[Execution] off").await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(env.connections.load(Ordering::SeqCst), 0);
        assert_eq!(env.scalar(ROWS).await, 0);
        assert_eq!(env.scalar(LOCKS).await, 0);
        assert!(env.fake.state().posts.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_wrong_switch_or_a_missing_setting_stops_the_start() {
    let env = env("refuse").await;
    for value in ["on", "LIVE", ""] {
        let log = env
            .spawn(&[("TRADING_EXECUTION", Some(value))])
            .refusal()
            .await;
        assert!(
            log.contains("TRADING_EXECUTION must be off or live"),
            "{log}"
        );
    }
    for name in [
        "SPRING_DATASOURCE_USERNAME",
        "TRADING_OKX_ENABLED",
        "TRADING_OKX_API_KEY",
        "TRADING_OKX_SECRET_KEY",
        "TRADING_OKX_PASSPHRASE",
        "MARKET_WS_AUTO_SUBSCRIBE_ENABLED",
    ] {
        let service = env.spawn(&[("TRADING_EXECUTION", Some("live")), (name, None)]);
        let log = service.refusal().await;
        assert!(log.contains(&format!("requires {name}")), "{name}: {log}");
    }
    assert_eq!(env.connections.load(Ordering::SeqCst), 0);
    assert_eq!(env.scalar(ROWS).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_live_process_stores_the_bar_and_keeps_a_second_one_out() {
    let env = env("live").await;
    let live = [("TRADING_EXECUTION", Some("live"))];
    let set_type = |stored: &'static str| {
        let sql = format!("UPDATE bt_strategy SET strategy_type = '{stored}' WHERE id = 485");
        let pool = env.store.pool();
        async move { sqlx::query(&sql).execute(pool).await.unwrap() }
    };
    set_type("DONCHIAN").await;
    let refused = env.spawn(&live).refusal().await;
    assert!(
        refused.contains("owner 509 strategy check failed"),
        "{refused}"
    );
    set_type("SCORE_BUY_V2").await;
    let service = env.spawn(&live);
    let url = service.url().await;
    service
        .says("[KlineDispatch] closed bar binance:BTCUSDT@1d")
        .await;
    assert_eq!(
        status(format!("{url}/actuator/health/execution")).await,
        200
    );
    assert_eq!(env.scalar("SELECT COUNT(*) FROM md_kline").await, 1);
    assert_eq!(
        env.scalar(
            "SELECT COUNT(*) FROM md_kline WHERE CAST(created_at AS CHAR) NOT LIKE '0000%' \
             AND CAST(updated_at AS CHAR) NOT LIKE '0000%'"
        )
        .await,
        1
    );

    let second = env.spawn(&live).refusal().await;
    assert!(
        second.contains("another process holds the execution lock"),
        "{second}"
    );

    // The maintenance clock starts 15 s after the lanes.
    service
        .says("[DRA-Reconciliation] receipt maintenance")
        .await;
    assert!(env.fake.state().posts.is_empty());
    assert_eq!(
        service.log().matches("[KlineDispatch] closed bar").count(),
        1
    );
}
