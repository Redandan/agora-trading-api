//! Fault scenarios against the in-process fake OKX and a throwaway local MySQL.
//! Every scenario ends by checking that no client order id was ever posted twice.

use std::future::{pending, Future};
use std::sync::{Arc, Mutex};

use agora_adapters::okx::Holding;
use agora_core::dec::Dec;
use agora_lane_509::{
    check_strategy, decide, Bar, Config, ExecutionMode, Lane, Level, Report, Store,
};
use agora_trade::testkit::{fresh_database, FakeOkx, Fault};
use agora_trade::{Broker, BrokerError, InstrumentRules, Lookup, OkxBroker, Snapshot, TradeResult};
use chrono::{NaiveDateTime, TimeDelta, Timelike, Utc};
use serde_json::Value;
use tokio::sync::{Barrier, Notify};

/// Where the wrapper interferes with an order.
#[derive(Clone, Copy, PartialEq)]
enum Hang {
    /// The process dies before the request leaves.
    BeforePost,
    /// The process dies after OKX has the order and before the answer is used.
    AfterPost,
}

/// Holds the caller after its POST until released.
#[derive(Default)]
struct Pause {
    posted: Notify,
    resume: Notify,
}

#[derive(Default, Clone)]
struct Hooks {
    hang: Option<Hang>,
    pause: Option<Arc<Pause>>,
    before_usdt: Option<Arc<Barrier>>,
    before_rules: Option<Arc<Barrier>>,
    reached: Arc<Notify>,
    holdings_down: bool,
}

struct TestBroker {
    okx: OkxBroker,
    hooks: Mutex<Hooks>,
}

impl TestBroker {
    fn hooks(&self) -> Hooks {
        self.hooks.lock().unwrap().clone()
    }

    async fn order_through<T>(
        &self,
        send: impl Future<Output = Result<T, BrokerError>>,
    ) -> Result<T, BrokerError> {
        let hooks = self.hooks();
        if hooks.hang == Some(Hang::BeforePost) {
            hooks.reached.notify_one();
            return pending().await;
        }
        let result = send.await;
        if hooks.hang == Some(Hang::AfterPost) {
            hooks.reached.notify_one();
            return pending().await;
        }
        if let Some(pause) = hooks.pause {
            pause.posted.notify_one();
            pause.resume.notified().await;
        }
        result
    }
}

impl Broker for TestBroker {
    async fn market_buy(&self, s: &str, usdt: f64, id: &str) -> Result<TradeResult, BrokerError> {
        self.order_through(self.okx.market_buy(s, usdt, id)).await
    }

    async fn market_sell(
        &self,
        s: &str,
        quantity: &Dec,
        id: Option<&str>,
    ) -> Result<TradeResult, BrokerError> {
        self.order_through(self.okx.market_sell(s, quantity, id))
            .await
    }

    async fn ioc_sell(
        &self,
        s: &str,
        quantity: &Dec,
        price: &Dec,
        id: &str,
    ) -> Result<Snapshot, BrokerError> {
        self.okx.ioc_sell(s, quantity, price, id).await
    }

    async fn lookup(&self, s: &str, id: &str) -> Result<Lookup, BrokerError> {
        self.okx.lookup(s, id).await
    }

    async fn order(&self, s: &str, id: &str) -> Result<Value, BrokerError> {
        self.okx.order(s, id).await
    }

    async fn last_price(&self, s: &str) -> Option<Dec> {
        self.okx.last_price(s).await
    }

    async fn instrument_rules(&self, s: &str) -> Result<InstrumentRules, BrokerError> {
        if let Some(barrier) = self.hooks().before_rules {
            barrier.wait().await;
        }
        self.okx.instrument_rules(s).await
    }

    async fn taker_fee_rate(&self, s: &str) -> Result<Dec, BrokerError> {
        self.okx.taker_fee_rate(s).await
    }

    async fn spot_holdings(&self) -> Result<Vec<Holding>, BrokerError> {
        if self.hooks().holdings_down {
            return Err(BrokerError(
                "Fresh OKX trading holdings unavailable".into(),
                None,
            ));
        }
        self.okx.spot_holdings().await
    }

    async fn usdt_balance(&self) -> Result<Dec, BrokerError> {
        if let Some(barrier) = self.hooks().before_usdt {
            barrier.wait().await;
        }
        self.okx.usdt_balance().await
    }
}

#[derive(Clone, Copy)]
enum Shape {
    /// A new low that closes above the old ones: relative and potential low, 30 USDT.
    Buy,
    Quiet,
}

struct Fixture {
    name: String,
    store: Store,
    fake: FakeOkx,
    /// Open time of the first event bar.
    first: NaiveDateTime,
    closed: NaiveDateTime,
}

fn now() -> NaiveDateTime {
    Utc::now().naive_utc().with_nanosecond(0).unwrap()
}

const HISTORY: i64 = 70;

impl Fixture {
    async fn new(name: &str) -> Fixture {
        let name = format!("t509_{name}");
        let store = fresh_database(&name).await;
        let fake = FakeOkx::start().await;
        let closed = now() - TimeDelta::seconds(10);
        // Room for one more event bar a day later.
        let first = closed - TimeDelta::days(2);
        let anchor = first - TimeDelta::days(HISTORY);
        let fixture = Fixture {
            name,
            store,
            fake,
            first,
            closed,
        };
        let config = format!(
            "{{\"tradingViewReplayStartTime\":\"{}\"}}",
            anchor.format("%Y-%m-%dT%H:%M:%S")
        );
        fixture
            .sql(&format!(
                "INSERT INTO bt_strategy (id, name, strategy_type, config_json, enabled, \
                 ai_generated, kline_source, created_at, updated_at) VALUES (485, 'score', \
                 'SCORE_BUY_V2', '{config}', b'1', b'0', 'binance', NOW(6), NOW(6))"
            ))
            .await;
        for day in 0..HISTORY {
            let low = 90_000 + day * 10;
            let open = anchor + TimeDelta::days(day);
            fixture
                .insert_bar(open, open + TimeDelta::hours(23), low, low + 1000)
                .await;
        }
        fixture
    }

    async fn insert_bar(&self, open: NaiveDateTime, close: NaiveDateTime, low: i64, last: i64) {
        self.sql(&format!(
            "INSERT INTO md_kline (symbol, interval_code, source, open_time, close_time, \
             open_price, high_price, low_price, close_price, volume, created_at, updated_at) \
             VALUES ('BTCUSDT','1d','binance','{open}','{close}',{last},{},{low},{last},10,\
             NOW(6),NOW(6))",
            last + 500
        ))
        .await;
    }

    /// Event bar number `day` (0 or 1), stored as closed a few seconds ago.
    async fn bar(&self, day: i64, shape: Shape) -> Bar {
        let open = self.first + TimeDelta::days(day);
        let (low, last) = match shape {
            Shape::Buy => (80_000 - day * 1000, 100_000),
            Shape::Quiet => (95_000, 96_000),
        };
        self.insert_bar(open, self.closed, low, last).await;
        Bar {
            symbol: "BTCUSDT".into(),
            interval_code: "1d".into(),
            source: "binance".into(),
            open_time: open,
            close_time: self.closed,
            high: Dec::int(last + 500),
            low: Dec::int(low),
            close: Dec::int(last),
            volume: Dec::int(10),
        }
    }

    fn config(&self) -> Config {
        Config {
            enabled: true,
            execution_mode: ExecutionMode::BtcBaseLive,
            okx_enabled: true,
            okx_has_private_credentials: true,
            ..Config::default()
        }
    }

    fn second_store(&self) -> Store {
        let server = std::env::var("AGORA_TEST_MYSQL").unwrap();
        Store::connect(&format!("{server}/agora_t_{}", self.name), "root", "", 4).unwrap()
    }

    /// A lane on its own connection pool, as a freshly started process has.
    fn lane_with(&self, config: Config, hooks: Hooks) -> Lane<TestBroker> {
        let broker = TestBroker {
            okx: self.fake.broker(),
            hooks: Mutex::new(hooks),
        };
        Lane::new(self.second_store(), broker, config)
    }

    fn lane(&self) -> Lane<TestBroker> {
        self.lane_with(self.config(), Hooks::default())
    }

    async fn sql(&self, statement: &str) {
        sqlx::query(statement)
            .execute(self.store.pool())
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    /// One text value per row.
    async fn column(&self, query: &str) -> Vec<String> {
        let rows: Vec<(Option<Vec<u8>>,)> = sqlx::query_as(query)
            .fetch_all(self.store.pool())
            .await
            .unwrap_or_else(|error| panic!("{query}: {error}"));
        rows.into_iter()
            .map(|(value,)| value.map_or("NULL".into(), |v| String::from_utf8(v).unwrap()))
            .collect()
    }

    async fn value(&self, query: &str) -> String {
        let values = self.column(query).await;
        assert_eq!(values.len(), 1, "{query}: {values:?}");
        values.into_iter().next().unwrap()
    }

    /// The columns of a position the lane owns, `|` separated.
    async fn lot(&self, id: i64, columns: &str) -> String {
        let list = columns
            .split(',')
            .map(|c| format!("IFNULL(CAST({c} AS CHAR),'NULL')"))
            .collect::<Vec<_>>()
            .join(",");
        self.value(&format!(
            "SELECT CAST(CONCAT_WS('|',{list}) AS BINARY) FROM bt_live_signal WHERE id = {id}"
        ))
        .await
    }

    async fn marker(&self, id: i64) -> String {
        self.lot(id, "filter_reason").await
    }

    async fn count(&self, event_type: &str) -> usize {
        self.value(&format!(
            "SELECT CAST(COUNT(*) AS CHAR) FROM bt_decision_audit \
             WHERE event_type = '{event_type}'"
        ))
        .await
        .parse()
        .unwrap()
    }

    /// An open lot exactly as Java's `applyBuy` leaves it.
    async fn java_lot(&self, id: i64, entry: &str, quantity: &str) {
        let marker =
            format!("LOCAL_TRADINGVIEW_BTC_BASE:TV509:OPEN:CL=TV509B202601{id:08}:ORDER=1{id}");
        self.java_row(id, entry, Some(quantity), true, &marker)
            .await;
    }

    async fn java_row(
        &self,
        id: i64,
        entry: &str,
        quantity: Option<&str>,
        traded: bool,
        marker: &str,
    ) {
        let quantity = quantity.map_or("NULL".into(), |q| format!("'{q}'"));
        self.sql(&format!(
            "INSERT INTO bt_live_signal (id, strategy_id, symbol, interval_code, bar_open_time, \
             entry_price, score, nn_output, notified_at, auto_traded, traded_qty, oco_qty, side, \
             filter_reason, created_at, trailing_state) VALUES ({id}, 485, 'BTCUSDT', '1d', \
             TIMESTAMPADD(DAY, {id}, '2025-01-01 00:00:00'), '{entry}', 0, 0, NOW(6), \
             b'{}', {quantity}, {quantity}, 'LONG', '{marker}', NOW(6), 'ENTERED')",
            u8::from(traded)
        ))
        .await;
    }

    fn posts(&self) -> usize {
        self.fake.state().posts.len()
    }

    fn assert_single_posts(&self) {
        assert!(self.fake.state().max_posts_per_client_id() <= 1);
    }

    fn fault(&self, fault: Fault) {
        self.fake.state().faults.push_back(fault);
    }
}

fn buy_id(bar: &Bar) -> String {
    format!("TV509B{}", bar.open_time.format("%Y%m%d%H%M%S"))
}

fn sell_id(bar: &Bar) -> String {
    format!("TV509S{}", bar.open_time.format("%Y%m%d%H%M%S"))
}

fn disposition(report: &Report) -> &str {
    report.disposition.as_deref().unwrap_or("NONE")
}

/// Blockers and final outcomes of the live rows of one report.
fn outcomes(report: &Report) -> Vec<String> {
    report
        .audits
        .iter()
        .filter_map(|(_, record)| {
            record
                .context
                .get("finalOutcome")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

const PREFIX: &str = "LOCAL_TRADINGVIEW_BTC_BASE:TV509:";

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_buy_writes_what_java_writes_and_a_redelivery_orders_nothing() {
    let f = Fixture::new("buy").await;
    let bar = f.bar(0, Shape::Buy).await;
    let lane = f.lane();
    let report = lane.on_closed_bar(&bar).await;
    assert_eq!(report.error, None);
    assert_eq!(disposition(&report), "BUY_PATH_HANDLED");
    let client = buy_id(&bar);
    {
        let state = f.fake.state();
        assert_eq!(state.posts.len(), 1);
        assert_eq!(
            state.posts[0],
            serde_json::json!({"instId":"BTC-USDT","tdMode":"cash","side":"buy",
                "ordType":"market","tgtCcy":"quote_ccy","sz":"30.00","clOrdId":client})
        );
    }
    // 0.0003 BTC less 0.1% in BTC; 30 USDT over what arrived.
    assert_eq!(
        f.lot(
            1,
            "entry_price,actual_entry_price,suggested_tp,traded_qty,oco_qty,score"
        )
        .await,
        "100100.10010010|100000.00000000|105210.31542053|0.00029970|0.00029970|0.0000"
    );
    assert_eq!(
        f.lot(
            1,
            "auto_traded+0,exchange_order_id,side,trailing_state,exit_time,suggested_sl"
        )
        .await,
        "1|OKX:700001|LONG|ENTERED|NULL|NULL"
    );
    assert_eq!(
        f.marker(1).await,
        format!("{PREFIX}OPEN:CL={client}:ORDER=700001")
    );
    assert_eq!(f.count("SPOT_FILL_V1").await, 1);
    assert_eq!(f.count("AUTOTRADE_OK").await, 1);
    assert_eq!(f.count("SPOT_ENTRY_EVAL_V1").await, 1);
    // Two catch-up bars hold, the event bar has two intents.
    assert_eq!(f.count("SIGNAL_EVAL").await, 4);
    assert_eq!(
        f.value(
            "SELECT CAST(context_json AS CHAR) FROM bt_decision_audit \
             WHERE event_type = 'SPOT_FILL_V1'"
        )
        .await
        .parse::<Value>()
        .unwrap()["grossQuantity"]
            .to_string(),
        "0.0003"
    );
    let ok: Value = serde_json::from_str(
        &f.value(
            "SELECT CAST(context_json AS CHAR) FROM bt_decision_audit \
             WHERE event_type = 'AUTOTRADE_OK'",
        )
        .await,
    )
    .unwrap();
    assert_eq!(ok["aggregateWeight"].to_string(), "3");
    assert_eq!(ok["requestedNotionalUsdt"].to_string(), "30.0");
    assert_eq!(ok["strategy.tradingview_order_qtys"], "1000.0,2000.0");
    assert!(ok["barOpenTime"].as_str().unwrap().ends_with("+08:00"));
    assert_eq!(report.alerts.len(), 1);
    assert_eq!(report.alerts[0].level, Level::Info);
    let message = &report.alerts[0].message;
    assert!(
        message.contains("買入預算：30.00 USDT（權重 3）"),
        "{message}"
    );
    assert!(message.contains("實收數量：0.0002997 BTC"), "{message}");
    assert!(message.contains("（約 0.0300 USDT）"), "{message}");

    // Same process: the bar is reserved and the signal rows are not repeated.
    let again = lane.on_closed_bar(&bar).await;
    assert_eq!(
        disposition(&again),
        "BLOCKED:DUPLICATE_BAR_ALREADY_RESERVED"
    );
    assert_eq!(f.count("SIGNAL_EVAL").await, 4);
    // A restarted process writes them again, as Java does, and still orders nothing.
    let restarted = f.lane().on_closed_bar(&bar).await;
    assert_eq!(
        disposition(&restarted),
        "BLOCKED:DUPLICATE_BAR_ALREADY_RESERVED"
    );
    assert_eq!(f.count("SIGNAL_EVAL").await, 8);
    assert_eq!(f.posts(), 1);
    f.assert_single_posts();
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn deciding_reads_only_and_matches_what_the_live_run_writes() {
    let f = Fixture::new("decide").await;
    let bar = f.bar(0, Shape::Buy).await;
    let decision = decide(f.store.pool(), &f.config(), &bar).await.unwrap();
    assert_eq!(
        f.value("SELECT CAST(COUNT(*) AS CHAR) FROM bt_decision_audit")
            .await,
        "0"
    );
    assert_eq!(
        f.value("SELECT CAST(COUNT(*) AS CHAR) FROM bt_live_signal")
            .await,
        "0"
    );
    assert_eq!(f.posts(), 0);
    assert_eq!(decision.bars.len(), 3);
    let live = decision.live.as_ref().unwrap();
    assert_eq!(live.intents.len(), 2);
    assert_eq!(live.details["tradingview_history_complete"], true);
    assert_eq!(live.details["tradingview_is_relative_low"], true);
    assert_eq!(decision.audits.len(), 4);

    let report = f.lane().on_closed_bar(&bar).await;
    for (expected, (_, written)) in decision.audits.iter().zip(
        report
            .audits
            .iter()
            .filter(|(_, r)| r.event_type == "SIGNAL_EVAL"),
    ) {
        assert_eq!(expected.record.context, written.context);
    }

    // History with a hole: signals are recorded, nothing may be bought.
    f.sql("DELETE FROM md_kline ORDER BY open_time LIMIT 1")
        .await;
    let decision = decide(f.store.pool(), &f.config(), &bar).await.unwrap();
    assert!(decision.live.unwrap().intents.is_empty());
    let first_intent = &decision.audits[2].record.context;
    assert_eq!(
        first_intent["executionSelection"],
        "SHADOW_ONLY_INCOMPLETE_REPLAY_HISTORY"
    );
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn disabled_and_stale_bars_do_not_trade() {
    let f = Fixture::new("scope").await;
    let bar = f.bar(0, Shape::Buy).await;
    for mode in [ExecutionMode::Off, ExecutionMode::BtcBasePaper] {
        let config = Config {
            execution_mode: mode,
            ..f.config()
        };
        let report = f
            .lane_with(config, Hooks::default())
            .on_closed_bar(&bar)
            .await;
        assert_eq!(report.decision.skipped, Some("LANE_DISABLED"));
        assert!(report.audits.is_empty());
    }
    let stale = Utc::now().naive_utc() - TimeDelta::minutes(40);
    f.sql(&format!(
        "UPDATE md_kline SET close_time = '{stale}' WHERE open_time = '{}'",
        bar.open_time
    ))
    .await;
    let report = f.lane().on_closed_bar(&bar).await;
    // No SPOT_ENTRY_EVAL row for a bar older than two minutes.
    assert!(disposition(&report).starts_with("SCOPE_BLOCKED:LIVE_SIGNAL_STALE_4"));
    assert!(outcomes(&report)[0].starts_with("LIVE_SIGNAL_STALE_4"));
    assert_eq!(f.count("ENTRY_SKIP").await, 1);
    assert_eq!(f.count("SPOT_ENTRY_EVAL_V1").await, 0);
    assert_eq!(f.posts(), 0);
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn preflight_blockers_leave_no_reservation() {
    let f = Fixture::new("preflight").await;
    let bar = f.bar(0, Shape::Buy).await;
    f.fake.state().usdt_available = Dec::int(29);
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(disposition(&report), "BLOCKED:INSUFFICIENT_AVAILABLE_USDT");

    f.fake.state().reads_down = true;
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(disposition(&report), "BLOCKED:OKX_USDT_BALANCE_UNAVAILABLE");
    f.fake.state().reads_down = false;

    let config = Config {
        max_notional_usdt: Dec::lit("20.0"),
        ..f.config()
    };
    let report = f
        .lane_with(config, Hooks::default())
        .on_closed_bar(&bar)
        .await;
    assert_eq!(
        disposition(&report),
        "BLOCKED:AGGREGATE_NOTIONAL_EXCEEDS_20_USDT"
    );

    // An open lot costing 230 leaves no room for 30 under the cap of 250.
    f.fake.state().usdt_available = Dec::int(1000);
    f.java_lot(1, "115000", "0.002").await;
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(
        disposition(&report),
        "BLOCKED:STRATEGY_EXPOSURE_CAP_250_USDT"
    );
    assert_eq!(f.posts(), 0);
    assert_eq!(
        f.value("SELECT CAST(COUNT(*) AS CHAR) FROM bt_live_signal")
            .await,
        "1"
    );
}

/// A buy whose POST went wrong: nothing is applied and the reservation is looked up later.
async fn unconfirmed_buy(f: &Fixture, fault: Fault) -> Bar {
    let bar = f.bar(0, Shape::Buy).await;
    f.fault(fault);
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(disposition(&report), "BUY_PATH_BLOCKED_OR_UNCONFIRMED");
    assert_eq!(outcomes(&report), ["BUY_SUBMISSION_UNCONFIRMED"]);
    assert_eq!(report.alerts[0].level, Level::Critical);
    assert!(f.marker(1).await.starts_with(&format!(
        "{PREFIX}BUY_RESERVED:V=2:CL={}:WEIGHT=3:REASONS=TRADINGVIEW_RELATIVE_LOW,",
        buy_id(&bar)
    )));
    assert_eq!(f.lot(1, "auto_traded+0,traded_qty").await, "0|NULL");
    assert_eq!(f.posts(), 1);
    bar
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_lost_answer_after_accept_is_reconciled_without_a_second_order() {
    for (name, fault) in [
        ("dropped", Fault::LostAfterAccept),
        ("gateway", Fault::GatewayErrorAfterAccept),
    ] {
        let f = Fixture::new(name).await;
        let bar = unconfirmed_buy(&f, fault).await;
        let report = f.lane().on_closed_bar(&bar).await;
        assert_eq!(disposition(&report), "RECONCILIATION_ONLY_NO_NEW_ORDER");
        assert_eq!(f.lot(1, "auto_traded+0,traded_qty").await, "1|0.00029970");
        assert_eq!(f.count("SPOT_FILL_V1").await, 1);
        assert_eq!(f.posts(), 1);
        f.assert_single_posts();
    }
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_order_that_never_arrived_stays_reserved_and_blocks_the_lane() {
    for (name, fault) in [
        ("lost", Fault::LostBeforeAccept),
        ("unlisted", Fault::Reject("50004")),
    ] {
        let f = Fixture::new(name).await;
        let bar = unconfirmed_buy(&f, fault).await;
        let reserved = f.marker(1).await;
        let next = f.bar(1, Shape::Buy).await;
        for event in [&bar, &next] {
            let report = f.lane().on_closed_bar(event).await;
            assert_eq!(disposition(&report), "RECONCILIATION_ONLY_NO_NEW_ORDER");
        }
        assert_eq!(f.marker(1).await, reserved);
        assert_eq!(f.posts(), 1);
    }
}

/// Java keeps it reserved, which stops the lane for good.
#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_rejected_buy_is_released_and_not_sent_again_for_that_bar() {
    let f = Fixture::new("rejected").await;
    let bar = f.bar(0, Shape::Buy).await;
    f.fault(Fault::Reject("51008"));
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(outcomes(&report), ["BUY_SUBMISSION_REJECTED"]);
    assert_eq!(report.alerts[0].level, Level::Critical);
    assert!(f.marker(1).await.starts_with(&format!(
        "{PREFIX}BUY_REJECTED:CL={}:ORDER=NOT_PLACED-51008",
        buy_id(&bar)
    )));
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(f.posts(), 1);
    // The lane trades again.
    let next = f.bar(1, Shape::Buy).await;
    f.lane().on_closed_bar(&next).await;
    assert_eq!(f.posts(), 2);
    f.assert_single_posts();
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_rejected_sell_releases_every_lot() {
    let f = Fixture::new("sell_rejected").await;
    let bar = lots_to_sell(&f).await;
    f.fault(Fault::Reject("51008"));
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(outcomes(&report), ["SELL_SUBMISSION_REJECTED"]);
    for lot in [1, 2] {
        assert!(f.marker(lot).await.starts_with(&format!("{PREFIX}OPEN:")));
    }
    let next = f.bar(1, Shape::Buy).await;
    f.lane().on_closed_bar(&next).await;
    assert_eq!(f.lot(1, "realized_pnl").await, "2.97000000");
    // The refused sell, then the next bar's sell and its buy.
    assert_eq!(f.posts(), 3);
    f.assert_single_posts();
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_partial_fill_is_taken_over_at_its_filled_size() {
    let f = Fixture::new("partial").await;
    let bar = unconfirmed_buy(&f, Fault::Partial("0.5")).await;
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(
        f.lot(1, "traded_qty,entry_price,auto_traded+0").await,
        "0.00014985|100100.10010010|1"
    );
    assert_eq!(f.posts(), 1);
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_canceled_buy_without_a_fill_closes_the_reservation() {
    let f = Fixture::new("unfilled_cancel").await;
    let bar = unconfirmed_buy(&f, Fault::Partial("0")).await;
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(f.lot(1, "exit_reason").await, "TV509_BUY_CANCELED_UNFILLED");
    assert!(f
        .marker(1)
        .await
        .starts_with(&format!("{PREFIX}BUY_REJECTED:CL=")));
    assert_eq!(f.count("SPOT_FILL_V1").await, 0);
    // The bar stays used up; the next one may buy.
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(
        disposition(&report),
        "BLOCKED:DUPLICATE_BAR_ALREADY_RESERVED"
    );
    let next = f.bar(1, Shape::Buy).await;
    let report = f.lane().on_closed_bar(&next).await;
    assert_eq!(disposition(&report), "BUY_PATH_HANDLED");
    assert_eq!(f.posts(), 2);
    f.assert_single_posts();
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn live_hidden_and_unpriced_orders_stay_reserved_until_proven() {
    let f = Fixture::new("pending").await;
    let bar = unconfirmed_buy(&f, Fault::Unfilled).await;
    let lane = f.lane();
    lane.on_closed_bar(&bar).await;
    assert_eq!(f.lot(1, "auto_traded+0").await, "0");
    // The order fills, but OKX does not find it, then has no fee yet, then answers.
    for order in f.fake.state().orders.values_mut() {
        order.state = "filled".into();
        order.acc_fill_sz = "0.0003".into();
        order.avg_px = "100000".into();
        order.fee = "-0.0000003".into();
    }
    f.fake.state().hide_lookups = 1;
    lane.on_closed_bar(&bar).await;
    assert_eq!(f.lot(1, "auto_traded+0").await, "0");
    f.fake.state().fee_delay = 1;
    lane.on_closed_bar(&bar).await;
    assert_eq!(f.lot(1, "auto_traded+0").await, "0");
    lane.on_closed_bar(&bar).await;
    assert_eq!(f.lot(1, "auto_traded+0,traded_qty").await, "1|0.00029970");
    assert_eq!(f.posts(), 1);
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_delayed_fee_leaves_the_buy_pending_until_it_is_known() {
    let f = Fixture::new("fee_delay").await;
    let bar = f.bar(0, Shape::Buy).await;
    f.fake.state().fee_delay = 6;
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(outcomes(&report), ["BUY_FILL_RECONCILIATION_PENDING"]);
    assert_eq!(
        report.audits[0].1.live_signal_id, None,
        "AUTOTRADE_FAIL drops it"
    );
    assert_eq!(
        report.audits[0].1.context["error"],
        "FEE_RECONCILIATION_INCOMPLETE"
    );
    assert_eq!(f.lot(1, "auto_traded+0").await, "0");
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(f.lot(1, "auto_traded+0,traded_qty").await, "1|0.00029970");
    assert_eq!(f.posts(), 1);
}

/// Runs the lane until the broker hook is reached, then drops it as a killed process would.
async fn crash(f: &Fixture, bar: &Bar, hang: Hang) {
    let hooks = Hooks {
        hang: Some(hang),
        ..Hooks::default()
    };
    let reached = hooks.reached.clone();
    let lane = f.lane_with(f.config(), hooks);
    tokio::select! {
        _ = lane.on_closed_bar(bar) => panic!("the lane finished"),
        () = reached.notified() => {}
    }
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_restart_in_the_middle_of_a_buy_never_posts_again() {
    let f = Fixture::new("crash_before").await;
    let bar = f.bar(0, Shape::Buy).await;
    crash(&f, &bar, Hang::BeforePost).await;
    for _ in 0..2 {
        let report = f.lane().on_closed_bar(&bar).await;
        assert_eq!(disposition(&report), "RECONCILIATION_ONLY_NO_NEW_ORDER");
    }
    assert_eq!(f.posts(), 0);

    let f = Fixture::new("crash_after").await;
    let bar = f.bar(0, Shape::Buy).await;
    crash(&f, &bar, Hang::AfterPost).await;
    assert_eq!(f.lot(1, "auto_traded+0").await, "0");
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(f.lot(1, "auto_traded+0,traded_qty").await, "1|0.00029970");
    assert_eq!(f.posts(), 1);
}

/// Two lots in profit, one not, and the BTC to sell them.
async fn lots_to_sell(f: &Fixture) -> Bar {
    f.java_lot(1, "90000", "0.0003").await;
    f.java_lot(2, "90000", "0.0003").await;
    f.java_lot(3, "99000", "0.0003").await;
    f.fake.state().btc_available = Dec::int(1);
    f.bar(0, Shape::Quiet).await
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn profitable_lots_are_sold_together_and_booked_as_java_books_them() {
    let f = Fixture::new("sell").await;
    let bar = lots_to_sell(&f).await;
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(disposition(&report), "NO_BUY_INTENT");
    assert_eq!(f.posts(), 1);
    assert_eq!(
        f.fake.state().posts[0],
        serde_json::json!({"instId":"BTC-USDT","tdMode":"cash","side":"sell",
            "ordType":"market","sz":"0.0006","clOrdId":sell_id(&bar)})
    );
    for id in [1, 2] {
        // Half of 60 USDT less 0.06 fee, against a cost of 27.
        assert_eq!(
            f.lot(id, "realized_pnl,exit_price,exit_reason,traded_qty")
                .await,
            "2.97000000|100000.00000000|TV509_AUTO_NET_PROFIT|0.00030000"
        );
        assert_eq!(
            f.marker(id).await,
            format!("{PREFIX}CLOSED:CL={}:ORDER=700001", sell_id(&bar))
        );
        assert_ne!(f.lot(id, "exit_time").await, "NULL");
    }
    assert_eq!(f.lot(3, "exit_time,realized_pnl").await, "NULL|NULL");
    assert_eq!(f.count("SPOT_FILL_V1").await, 2);
    assert_eq!(f.count("EXIT").await, 1);
    let message = &report.alerts[0].message;
    assert!(
        message.contains("本次已記錄損益：+5.9400 USDT"),
        "{message}"
    );
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(f.posts(), 1);
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_exit_without_a_price_is_reported_and_sells_nothing() {
    let f = Fixture::new("sell_noprice").await;
    let bar = lots_to_sell(&f).await;
    f.fake.state().price = Dec::zero();
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(report.exit_skipped, Some("EXIT_PRICE_UNAVAILABLE"));
    assert_eq!(f.posts(), 0);
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn too_little_btc_sells_nothing() {
    let f = Fixture::new("sell_short").await;
    let bar = lots_to_sell(&f).await;
    f.fake.state().btc_available = Dec::lit("0.0005");
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(outcomes(&report), ["STRATEGY_BTC_NOT_FULLY_AVAILABLE"]);
    assert_eq!(f.posts(), 0);
    assert!(f.marker(1).await.starts_with(&format!("{PREFIX}OPEN:")));
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_unconfirmed_sell_keeps_every_lot_reserved() {
    for (name, fault, accepted) in [
        ("sell_lost", Fault::LostBeforeAccept, false),
        ("sell_dropped", Fault::LostAfterAccept, true),
        ("sell_gateway", Fault::GatewayErrorAfterAccept, true),
    ] {
        let f = Fixture::new(name).await;
        let bar = lots_to_sell(&f).await;
        f.fault(fault);
        let report = f.lane().on_closed_bar(&bar).await;
        assert_eq!(outcomes(&report), ["SELL_SUBMISSION_UNCONFIRMED"]);
        let marker = format!(
            "{PREFIX}SELL_RESERVED:V=2:CL={}:N=2:Q=0.0006",
            sell_id(&bar)
        );
        assert_eq!(f.marker(1).await, marker);
        assert_eq!(f.marker(2).await, marker);
        // The next bar buys nothing while the sell is unknown.
        let next = f.bar(1, Shape::Buy).await;
        let report = f.lane().on_closed_bar(&next).await;
        assert_eq!(disposition(&report), "RECONCILIATION_ONLY_NO_NEW_ORDER");
        if accepted {
            assert_eq!(f.lot(1, "realized_pnl").await, "2.97000000");
            assert_eq!(f.lot(2, "realized_pnl").await, "2.97000000");
            assert_eq!(f.count("SPOT_FILL_V1").await, 2);
        } else {
            assert_eq!(f.marker(1).await, marker);
        }
        assert_eq!(f.posts(), 1, "{name}");
        f.assert_single_posts();
    }
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_partly_filled_sell_is_spread_over_the_lots_in_id_order() {
    let f = Fixture::new("sell_partial").await;
    let bar = lots_to_sell(&f).await;
    f.fault(Fault::Partial("0.75"));
    f.lane().on_closed_bar(&bar).await;
    f.lane().on_closed_bar(&bar).await;
    let client = sell_id(&bar);
    assert!(f
        .marker(1)
        .await
        .starts_with(&format!("{PREFIX}CLOSED:CL={client}")));
    assert!(f
        .marker(2)
        .await
        .starts_with(&format!("{PREFIX}OPEN_PARTIAL:CL={client}")));
    assert_eq!(
        f.lot(2, "traded_qty,oco_qty,realized_pnl,exit_time").await,
        "0.00015000|0.00015000|1.48500000|NULL"
    );
    // The same bar never sells twice.
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(f.posts(), 1);
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_sell_that_filled_nothing_is_retried_only_by_a_later_bar() {
    let f = Fixture::new("sell_zero").await;
    let bar = lots_to_sell(&f).await;
    f.fault(Fault::Partial("0"));
    f.lane().on_closed_bar(&bar).await;
    f.lane().on_closed_bar(&bar).await;
    assert!(f
        .marker(1)
        .await
        .starts_with(&format!("{PREFIX}OPEN:CL={}", sell_id(&bar))));
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(f.posts(), 1);
    let next = f.bar(1, Shape::Quiet).await;
    f.lane().on_closed_bar(&next).await;
    assert_eq!(f.posts(), 2);
    assert_eq!(f.lot(1, "realized_pnl").await, "2.97000000");
    f.assert_single_posts();
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_delayed_sell_fee_and_a_restart_end_in_the_same_ledger() {
    let f = Fixture::new("sell_fee").await;
    let bar = lots_to_sell(&f).await;
    f.fake.state().fee_delay = 6;
    let report = f.lane().on_closed_bar(&bar).await;
    assert_eq!(outcomes(&report), ["SELL_FILL_RECONCILIATION_PENDING"]);
    assert_eq!(f.lot(1, "realized_pnl").await, "NULL");
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(f.lot(1, "realized_pnl").await, "2.97000000");

    let f = Fixture::new("sell_crash_before").await;
    let bar = lots_to_sell(&f).await;
    crash(&f, &bar, Hang::BeforePost).await;
    f.lane().on_closed_bar(&bar).await;
    assert!(f.marker(1).await.contains("SELL_RESERVED"));
    assert_eq!(f.posts(), 0);

    let f = Fixture::new("sell_crash_after").await;
    let bar = lots_to_sell(&f).await;
    crash(&f, &bar, Hang::AfterPost).await;
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(f.lot(2, "realized_pnl").await, "2.97000000");
    assert_eq!(f.posts(), 1);
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn reservations_left_by_java_are_finished_from_the_exchange() {
    let f = Fixture::new("takeover_sell").await;
    let bar = lots_to_sell(&f).await;
    let marker = format!("{PREFIX}SELL_RESERVED:V=2:CL=TV509S20250101000000:N=2:Q=0.0006");
    f.sql(&format!(
        "UPDATE bt_live_signal SET filter_reason = '{marker}' WHERE id IN (1,2)"
    ))
    .await;
    // Java's order reached OKX before Java stopped.
    f.fake
        .broker()
        .market_sell("BTCUSDT", &Dec::lit("0.0006"), Some("TV509S20250101000000"))
        .await
        .unwrap();
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(f.lot(1, "realized_pnl").await, "2.97000000");
    assert_eq!(f.lot(2, "realized_pnl").await, "2.97000000");
    assert_eq!(f.posts(), 1, "only Java's order");

    let f = Fixture::new("takeover_buy").await;
    let bar = f.bar(0, Shape::Quiet).await;
    let marker = format!("{PREFIX}BUY_RESERVED:V=2:CL=TV509B20250101000000:WEIGHT=1:REASONS=X");
    f.java_row(1, "96000", None, false, &marker).await;
    f.fake
        .broker()
        .market_buy("BTCUSDT", 10.0, "TV509B20250101000000")
        .await
        .unwrap();
    f.lane().on_closed_bar(&bar).await;
    assert_eq!(
        f.lot(1, "auto_traded+0,traded_qty,exchange_order_id").await,
        "1|0.00009990|OKX:700001"
    );
    assert_eq!(f.posts(), 1);
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn states_that_prove_too_little_are_left_alone() {
    // A reservation from before V=2, and a group missing a member.
    for (name, marker) in [
        (
            "takeover_old",
            "BUY_SUBMISSION_UNCONFIRMED:CL=TV509B20250101000000:ERR=x",
        ),
        (
            "takeover_group",
            "SELL_RESERVED:V=2:CL=TV509S20250101000000:N=3:Q=0.0006",
        ),
    ] {
        let f = Fixture::new(name).await;
        let bar = f.bar(0, Shape::Buy).await;
        f.java_row(
            1,
            "90000",
            Some("0.0006"),
            true,
            &format!("{PREFIX}{marker}"),
        )
        .await;
        f.fake.state().btc_available = Dec::int(1);
        f.fake
            .broker()
            .market_sell("BTCUSDT", &Dec::lit("0.0006"), Some("TV509S20250101000000"))
            .await
            .unwrap();
        let report = f.lane().on_closed_bar(&bar).await;
        assert_eq!(disposition(&report), "RECONCILIATION_ONLY_NO_NEW_ORDER");
        assert_eq!(f.marker(1).await, format!("{PREFIX}{marker}"));
        assert_eq!(f.lot(1, "exit_time").await, "NULL");
        assert_eq!(f.posts(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn two_processes_buying_the_same_bar_post_once() {
    let f = Fixture::new("race_buy").await;
    let bar = f.bar(0, Shape::Buy).await;
    // Both pass every database check before either reserves.
    let hooks = Hooks {
        before_usdt: Some(Arc::new(Barrier::new(2))),
        ..Hooks::default()
    };
    let a = f.lane_with(f.config(), hooks.clone());
    let b = f.lane_with(f.config(), hooks);
    let (a, b) = tokio::join!(a.on_closed_bar(&bar), b.on_closed_bar(&bar));
    let mut all = [outcomes(&a), outcomes(&b)].concat();
    all.sort();
    assert_eq!(all, ["BUY_FILLED", "DUPLICATE_BAR_RESERVATION"]);
    assert_eq!(f.posts(), 1);
    assert_eq!(f.count("SPOT_FILL_V1").await, 1);
    assert_eq!(f.lot(1, "traded_qty").await, "0.00029970");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn two_processes_selling_the_same_lots_post_once() {
    let f = Fixture::new("race_sell").await;
    let bar = lots_to_sell(&f).await;
    // Both have chosen the lots before either reserves them.
    let hooks = Hooks {
        before_rules: Some(Arc::new(Barrier::new(2))),
        ..Hooks::default()
    };
    let a = f.lane_with(f.config(), hooks.clone());
    let b = f.lane_with(f.config(), hooks);
    let (a, b) = tokio::join!(a.on_closed_bar(&bar), b.on_closed_bar(&bar));
    let mut all = [outcomes(&a), outcomes(&b)].concat();
    all.sort();
    assert_eq!(all, ["SELL_FILLED", "SELL_RESERVATION_FAILED"]);
    assert_eq!(f.posts(), 1);
    assert_eq!(f.lot(1, "realized_pnl").await, "2.97000000");
    assert_eq!(f.lot(2, "realized_pnl").await, "2.97000000");
    assert_eq!(f.count("SPOT_FILL_V1").await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn unsynchronised_processes_post_each_order_once() {
    for round in 0..5 {
        let f = Fixture::new(&format!("race_free{round}")).await;
        f.java_lot(5, "90000", "0.0003").await;
        f.fake.state().btc_available = Dec::int(1);
        let bar = f.bar(0, Shape::Buy).await;
        let (a, b) = (f.lane(), f.lane());
        let (a, b) = tokio::join!(a.on_closed_bar(&bar), b.on_closed_bar(&bar));
        f.lane().on_closed_bar(&bar).await;
        f.assert_single_posts();
        assert!(f.posts() <= 2, "{:?} {:?}", outcomes(&a), outcomes(&b));
        assert!(
            f.column("SELECT CAST(filter_reason AS BINARY) FROM bt_live_signal")
                .await
                .iter()
                .all(|marker| !marker.contains("_RESERVED")),
            "everything submitted was accepted, so everything ends applied"
        );
        assert_eq!(f.count("SPOT_FILL_V1").await, f.posts());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_second_process_may_apply_a_fill_first_and_it_is_applied_once() {
    for sell in [false, true] {
        let f = Fixture::new(if sell {
            "overtake_sell"
        } else {
            "overtake_buy"
        })
        .await;
        let bar = if sell {
            lots_to_sell(&f).await
        } else {
            f.bar(0, Shape::Buy).await
        };
        let pause = Arc::new(Pause::default());
        let hooks = Hooks {
            pause: Some(pause.clone()),
            ..Hooks::default()
        };
        let slow = f.lane_with(f.config(), hooks);
        let event = bar.clone();
        let slow = tokio::spawn(async move { slow.on_closed_bar(&event).await });
        pause.posted.notified().await;
        let other = f.lane().on_closed_bar(&bar).await;
        assert_eq!(disposition(&other), "RECONCILIATION_ONLY_NO_NEW_ORDER");
        pause.resume.notify_one();
        let report = slow.await.unwrap();
        // Java still reports the fill; the ledger and evidence are written once.
        assert!(outcomes(&report)[0].ends_with("_FILLED"));
        assert_eq!(f.posts(), 1);
        assert_eq!(f.count("SPOT_FILL_V1").await, if sell { 2 } else { 1 });
        if sell {
            assert_eq!(f.lot(1, "realized_pnl").await, "2.97000000");
            assert_eq!(
                report.audits[0].1.context["realizedPnlUsdt"].to_string(),
                "0"
            );
        }
    }
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_unreadable_balance_ends_the_evaluation_as_the_java_exception_does() {
    let f = Fixture::new("holdings_down").await;
    lots_to_sell(&f).await;
    let bar = f.bar(1, Shape::Buy).await;
    let hooks = Hooks {
        holdings_down: true,
        ..Hooks::default()
    };
    let report = f.lane_with(f.config(), hooks).on_closed_bar(&bar).await;
    assert_eq!(
        report.error.as_deref(),
        Some("Fresh OKX trading holdings unavailable")
    );
    assert_eq!(report.disposition, None);
    // No buy, and no signal rows: only the entry evaluation records the failure.
    assert_eq!(f.posts(), 0);
    assert_eq!(f.count("SIGNAL_EVAL").await, 0);
    assert_eq!(
        report.audits[0].1.context["disposition"],
        "UNCONFIRMED_EXCEPTION"
    );
}

fn evidence_config(f: &Fixture) -> Config {
    Config {
        runtime_evidence_enabled: true,
        ..f.config()
    }
}

/// One line per sidecar row, joined to its audit row, in audit order.
async fn evidence(f: &Fixture, columns: &str) -> Vec<String> {
    let list = columns
        .split(',')
        .map(|c| format!("IFNULL(CAST({c} AS CHAR),'NULL')"))
        .collect::<Vec<_>>()
        .join(",");
    f.column(&format!(
        "SELECT CAST(CONCAT_WS('|',a.event_type,{list}) AS BINARY) \
         FROM bt_runtime_decision_evidence e JOIN bt_decision_audit a ON a.id = e.decision_id \
         ORDER BY a.id"
    ))
    .await
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn each_saved_audit_gets_the_sidecar_java_writes() {
    let f = Fixture::new("evidence").await;
    let bar = f.bar(0, Shape::Buy).await;
    let report = f
        .lane_with(evidence_config(&f), Hooks::default())
        .on_closed_bar(&bar)
        .await;
    assert_eq!(disposition(&report), "BUY_PATH_HANDLED");

    let hold = "SIGNAL_EVAL|HOLD|WAIT|LOCAL_TRADINGVIEW_NO_BUY|PENDING|LOCAL_TV_PARITY_EVAL|\
                0|0|READ_ONLY|NULL|LOCAL_TRADINGVIEW_NO_BUY";
    let rows = evidence(
        &f,
        "e.side,e.selected_action,e.decision,e.final_outcome,e.execution_mode,e.order_sent+0,\
         e.intent_created+0,e.policy_mode,e.terminal_blocker,e.suppression_reason",
    )
    .await;
    // Every row but the two the repository saves directly.
    assert_eq!(
        rows.len(),
        f.count("SIGNAL_EVAL").await + f.count("AUTOTRADE_OK").await,
        "{rows:?}"
    );
    assert_eq!(rows.len(), 5);
    assert_eq!(
        rows.iter().filter(|row| *row == hold).count(),
        2,
        "{rows:?}"
    );
    let ok = rows
        .iter()
        .find(|row| row.starts_with("AUTOTRADE_OK"))
        .unwrap();
    assert_eq!(
        ok,
        "AUTOTRADE_OK|NULL|EXECUTED_EXISTING_AUTOTRADE|BUY|BUY_FILLED|OKX_SPOT_LIVE|1|0|\
         READ_ONLY|NULL|NULL"
    );

    let json = |column: &str, event: &str| {
        format!(
            "SELECT CAST(e.{column} AS CHAR) FROM bt_runtime_decision_evidence e \
             JOIN bt_decision_audit a ON a.id = e.decision_id \
             WHERE a.event_type = '{event}' ORDER BY a.id LIMIT 1"
        )
    };
    let parsed = |text: String| serde_json::from_str::<Value>(&text).unwrap();
    let tqs = parsed(f.value(&json("tqs_json", "SIGNAL_EVAL")).await);
    assert_eq!(tqs["qualityScore"].to_string(), "35");
    assert_eq!(tqs["tqsBand"], "PROBE_DRY_RUN");
    assert_eq!(
        tqs,
        parsed(f.value(&json("tqs_result_json", "SIGNAL_EVAL")).await)
    );
    let inputs = parsed(f.value(&json("policy_inputs_json", "SIGNAL_EVAL")).await);
    assert_eq!(inputs["ocoHealthy"], true);
    assert_eq!(inputs["terminalBlocker"], Value::Null);
    assert_eq!(inputs["tqs"], tqs);
    let preview = parsed(
        f.value(&json("execution_preview_json", "SIGNAL_EVAL"))
            .await,
    );
    assert_eq!(preview["status"], "SUPPRESSED");
    assert_eq!(preview["side"], "HOLD");
    assert_eq!(preview["strategyId"].to_string(), "485");
    assert_eq!(
        preview["executionSuppressionReason"],
        "OCO-capable path is not proven"
    );
    // Jackson reads a decimal back as a double.
    let features = parsed(
        f.value(&json("features_snapshot_json", "AUTOTRADE_OK"))
            .await,
    );
    assert_eq!(features["requestedNotionalUsdt"].to_string(), "30.0");
    assert_eq!(features["aggregateWeight"].to_string(), "3");
    // The sidecar shares the audit row's time.
    assert_eq!(
        f.value(
            "SELECT CAST(COUNT(*) AS CHAR) FROM bt_runtime_decision_evidence e \
             JOIN bt_decision_audit a ON a.id = e.decision_id \
             WHERE e.evidence_time = a.event_time AND e.created_at IS NOT NULL"
        )
        .await,
        "5"
    );
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn blocked_failed_and_exit_audits_are_classified_as_java_does() {
    let columns = "e.selected_action,e.final_outcome,e.order_sent+0,e.terminal_blocker,\
                   e.suppression_reason";
    let f = Fixture::new("evidence_skip").await;
    let bar = f.bar(0, Shape::Buy).await;
    f.fake.state().usdt_available = Dec::int(29);
    f.lane_with(evidence_config(&f), Hooks::default())
        .on_closed_bar(&bar)
        .await;
    let skip = evidence(&f, columns).await;
    assert!(
        skip.contains(
            &"ENTRY_SKIP|BLOCK|INSUFFICIENT_AVAILABLE_USDT|0|INSUFFICIENT_AVAILABLE_USDT|\
              INSUFFICIENT_AVAILABLE_USDT"
                .to_string()
        ),
        "{skip:?}"
    );

    let f = Fixture::new("evidence_sell").await;
    let bar = lots_to_sell(&f).await;
    f.lane_with(evidence_config(&f), Hooks::default())
        .on_closed_bar(&bar)
        .await;
    let rows = evidence(&f, "e.selected_action,e.live_signal_id").await;
    assert!(
        rows.contains(&"EXIT|EXIT_RECORDED|1".to_string()),
        "{rows:?}"
    );

    let f = Fixture::new("evidence_fail").await;
    let bar = lots_to_sell(&f).await;
    f.fault(Fault::LostBeforeAccept);
    f.lane_with(evidence_config(&f), Hooks::default())
        .on_closed_bar(&bar)
        .await;
    let rows = evidence(&f, "e.selected_action,e.final_outcome").await;
    assert!(
        rows.contains(&"AUTOTRADE_FAIL|ERROR|SELL_SUBMISSION_UNCONFIRMED".to_string()),
        "{rows:?}"
    );
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_failing_sidecar_changes_nothing_and_the_flag_is_off_by_default() {
    let f = Fixture::new("evidence_off").await;
    let bar = f.bar(0, Shape::Buy).await;
    f.lane().on_closed_bar(&bar).await;
    assert!(!Config::default().runtime_evidence_enabled);
    assert_eq!(evidence(&f, "e.id").await, Vec::<String>::new());

    let f = Fixture::new("evidence_down").await;
    let bar = f.bar(0, Shape::Buy).await;
    f.sql("DROP TABLE bt_runtime_decision_evidence").await;
    let report = f
        .lane_with(evidence_config(&f), Hooks::default())
        .on_closed_bar(&bar)
        .await;
    assert_eq!(report.error, None);
    assert_eq!(disposition(&report), "BUY_PATH_HANDLED");
    assert_eq!(f.count("SIGNAL_EVAL").await, 4);
    assert_eq!(f.count("AUTOTRADE_OK").await, 1);
    assert!(f.marker(1).await.starts_with(&format!("{PREFIX}OPEN:")));
    assert_eq!(f.posts(), 1);
    f.assert_single_posts();
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn the_strategy_types_java_runs_are_accepted_and_anything_else_is_refused() {
    let f = Fixture::new("types").await;
    let pool = f.store.pool();
    let bar = f.bar(0, Shape::Buy).await;
    for stored in ["SCORE_BUY_V2", "SCORE_BUY", "score_buy_v2"] {
        f.sql(&format!(
            "UPDATE bt_strategy SET strategy_type = '{stored}' WHERE id = 485"
        ))
        .await;
        check_strategy(pool, &f.config()).await.unwrap();
        let decision = decide(pool, &f.config(), &bar).await.unwrap();
        assert!(!decision.audits.is_empty());
        for audit in &decision.audits {
            assert_eq!(audit.record.context["strategyType"], stored);
        }
    }

    let refused = |config: Config| async move {
        check_strategy(pool, &config)
            .await
            .expect_err("refused")
            .to_string()
    };
    f.sql("UPDATE bt_strategy SET strategy_type = 'DONCHIAN' WHERE id = 485")
        .await;
    assert!(refused(f.config()).await.contains("DONCHIAN"));
    // A lane that does not run needs no strategy.
    let off = Config {
        enabled: false,
        ..f.config()
    };
    check_strategy(pool, &off).await.unwrap();
    let elsewhere = Config {
        strategy_id: 1,
        ..f.config()
    };
    assert!(refused(elsewhere).await.contains("485"));
    f.sql(
        "UPDATE bt_strategy SET strategy_type = 'SCORE_BUY_V2', config_json = '[' \
         WHERE id = 485",
    )
    .await;
    refused(f.config()).await;
    f.sql("DELETE FROM bt_strategy WHERE id = 485").await;
    refused(f.config()).await;
}
