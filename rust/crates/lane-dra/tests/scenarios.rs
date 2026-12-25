//! The lane against the fake OKX and a throwaway MySQL. A bar is delivered the way the
//! candle feed would: stored, then handed to the lane just after it closed.

use std::sync::{Arc, Mutex};

use agora_adapters::db::Kline;
use agora_adapters::okx::Holding;
use agora_core::dec::Dec;
use agora_core::dra::{self, ClosePoint, DailyEmaPoint};
use agora_core::time::{at, NaiveDateTime, TimeDelta};
use agora_lane_dra::{plan_closed_bar, BarReport, Clock, Config, DraLane, Mode};
use agora_trade::testkit::{fresh_database, FakeOkx, Fault};
use agora_trade::{
    stamp, Broker, BrokerError, InstrumentRules, Lookup, OkxBroker, Snapshot, Store, TradeResult,
};
use sqlx::Row;

const HOUR: fn(i64) -> TimeDelta = TimeDelta::hours;

/// Opens the daily decision bar.
fn entry_bar() -> NaiveDateTime {
    at(2026, 3, 10, 23).unwrap()
}

fn live_config() -> Config {
    Config {
        mode: Mode::Live,
        runtime_evidence_enabled: true,
        okx_enabled: true,
        okx_private_credentials: true,
        ..Config::default()
    }
}

struct Env {
    store: Store,
    fake: FakeOkx,
    now: Arc<Mutex<NaiveDateTime>>,
    lane: DraLane<OkxBroker>,
}

impl Env {
    async fn new(name: &str) -> Env {
        let store = fresh_database(&format!("dra_{name}")).await;
        let fake = FakeOkx::start().await;
        let now = Arc::new(Mutex::new(entry_bar()));
        let lane = lane(&store, &fake, &now, live_config());
        seed_armed_state(&store, entry_bar() - HOUR(1)).await;
        Env {
            store,
            fake,
            now,
            lane,
        }
    }

    /// Another process (or this one after a restart) on the same database and account.
    fn process(&self) -> DraLane<OkxBroker> {
        lane(&self.store, &self.fake, &self.now, live_config())
    }

    async fn arrive(&self, open: NaiveDateTime) -> Kline {
        *self.now.lock().unwrap() = open + HOUR(1) + TimeDelta::seconds(30);
        insert_kline(&self.store, open).await
    }

    /// Delivers the bar that opens `hours` after the entry bar, to a fresh process: the
    /// broker caches prices for a few seconds, longer than a test's hour.
    async fn bar(&self, hours: i64) -> BarReport {
        let kline = self.arrive(entry_bar() + HOUR(hours)).await;
        self.process().on_closed_bar(&kline).await
    }

    /// [`Env::bar`] with the trailing exit switched on.
    async fn trailing_bar(&self, hours: i64) -> BarReport {
        let kline = self.arrive(entry_bar() + HOUR(hours)).await;
        let config = Config {
            trailing_exit: true,
            ..live_config()
        };
        lane(&self.store, &self.fake, &self.now, config)
            .on_closed_bar(&kline)
            .await
    }

    /// Rewrites the close of a stored bar.
    async fn close(&self, hours: i64, price: &str) {
        self.sql(&format!(
            "UPDATE md_kline SET close_price = {price} WHERE open_time = '{}'",
            stamp(entry_bar() + HOUR(hours))
        ))
        .await;
    }

    fn price(&self, price: &str) {
        self.fake.state().price = Dec::lit(price);
    }

    fn fault(&self, fault: Fault) {
        self.fake.state().faults.push_back(fault);
    }

    /// `(client order id posted, side)` in arrival order; never the same id twice.
    fn posts(&self) -> Vec<(String, String)> {
        let state = self.fake.state();
        assert!(state.max_posts_per_client_id() <= 1, "{:?}", state.posts);
        state
            .posts
            .iter()
            .map(|p| {
                (
                    p["clOrdId"].as_str().unwrap().to_string(),
                    p["side"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    async fn scalar(&self, query: &str) -> Option<String> {
        sqlx::query(query)
            .fetch_optional(self.store.pool())
            .await
            .unwrap()
            .and_then(|row| row.try_get_unchecked::<Option<Vec<u8>>, _>(0).unwrap())
            .map(|bytes| String::from_utf8(bytes).unwrap())
    }

    async fn rows(&self, query: &str) -> Vec<String> {
        sqlx::query(query)
            .fetch_all(self.store.pool())
            .await
            .unwrap()
            .iter()
            .map(|row| {
                let bytes: Vec<u8> = row.try_get_unchecked(0).unwrap();
                String::from_utf8(bytes).unwrap()
            })
            .collect()
    }

    /// `side/sequence state fee` of every attempt.
    async fn attempts(&self) -> Vec<String> {
        self.rows(
            "SELECT CONCAT(side,'/',attempt_sequence,' ',state,' ',fee_reconciliation_status) \
             FROM bt_spot_execution_attempt ORDER BY id",
        )
        .await
    }

    /// `auto_traded traded_qty exit_reason filter_reason` of every lot.
    async fn lots(&self) -> Vec<String> {
        self.rows(
            "SELECT CONCAT_WS(' ', auto_traded+0, IFNULL(traded_qty,'-'), IFNULL(exit_reason,'-'), \
             filter_reason) FROM bt_live_signal ORDER BY id",
        )
        .await
    }

    async fn sql(&self, statement: &str) {
        sqlx::query(statement)
            .execute(self.store.pool())
            .await
            .unwrap();
    }

    /// Buys on the entry bar and returns with the lot open.
    async fn open_lot(&self) {
        let report = self.bar(0).await;
        assert_eq!(report.disposition.as_deref(), Some("BUY_PATH_HANDLED"));
        assert_eq!(self.attempts().await, [BUY_DONE]);
    }
}

const BUY_DONE: &str = "BUY/1 RECONCILED_FILLED RECONCILED";
const SELL_DONE: &str = "SELL/1 RECONCILED_FILLED RECONCILED";
const BUY_ID: &str = "DRA1B20260310230000";
const SELL_ID: &str = "DRA1S20260310230000";
const PREFIX: &str = "LOCAL_TRADINGVIEW_BTC_BASE:DRA_V1:";
const NET: &str = "0.00029970";

fn lane(
    store: &Store,
    fake: &FakeOkx,
    now: &Arc<Mutex<NaiveDateTime>>,
    config: Config,
) -> DraLane<OkxBroker> {
    let now = now.clone();
    let clock: Clock = Arc::new(move || *now.lock().unwrap());
    DraLane::with_clock(store.clone(), Some(fake.broker()), config, clock)
}

async fn insert_kline(store: &Store, open: NaiveDateTime) -> Kline {
    let price = Dec::lit("100000");
    sqlx::query(
        "INSERT IGNORE INTO md_kline (symbol, interval_code, source, open_time, close_time, \
         open_price, high_price, low_price, close_price, volume, created_at) \
         VALUES ('BTCUSDT', '1h', 'okx', ?, ?, 100000, 100000, 100000, 100000, 1, ?)",
    )
    .bind(stamp(open))
    .bind(stamp(open + HOUR(1)))
    .bind(stamp(open))
    .execute(store.pool())
    .await
    .unwrap();
    Kline {
        symbol: "BTCUSDT".into(),
        interval_code: "1h".into(),
        source: "okx".into(),
        open_time: Some(open),
        close_time: Some(open + HOUR(1)),
        open: price.clone(),
        high: price.clone(),
        low: price.clone(),
        close: price,
    }
}

/// An evidence row like Java's, with a state whose next daily bar queues an entry.
async fn seed_armed_state(store: &Store, last: NaiveDateTime) {
    let mut state = dra::initial_state();
    state.last_processed_bar_open_time = Some(last);
    state.close_history = (0..25)
        .rev()
        .map(|back| ClosePoint {
            open_time: last - HOUR(back),
            close_price: Dec::lit("95000"),
        })
        .collect();
    state.daily_ema_history = (1..=6)
        .rev()
        .map(|back| DailyEmaPoint {
            close_bar_open_time: last + HOUR(1) - TimeDelta::days(back),
            ema20: Dec::lit("90000").sub(&Dec::int(back * 100)),
        })
        .collect();
    state.daily_ema20 = Some(state.daily_ema_history[5].ema20.clone());
    state.armed_at = Some(last - TimeDelta::days(1));
    state.arm_expires_at = Some(last + TimeDelta::days(29));
    state.arm_count = 1;
    let json = dra::state_json(&state);
    let snapshot = serde_json::json!({
        "evidenceSchemaVersion": "BTC_DRA_RUNTIME_EVIDENCE_V1",
        "barOpenTime": last.format("%Y-%m-%dT%H:%M:%S").to_string(),
        "stateAfterSha256": dra::state_sha256(&json),
        "stateAfterCanonicalJson": json,
    });
    sqlx::query(
        "INSERT INTO bt_runtime_decision_evidence (decision_id, evidence_time, symbol, side, \
         interval_code, policy_mode, execution_mode, final_outcome, selected_action, \
         features_snapshot_json, order_sent, intent_created, oco_plan_created, created_at, \
         updated_at) VALUES (999999, ?, 'BTCUSDT', 'LONG', '1h', \
         'BTC_DAILY_REVERSAL_ACCUMULATION_V1', 'OKX_SPOT_LIVE_CANARY', \
         'DRA_LIVE_OBSERVED_NO_ORDER', 'DRA_STATE_ADVANCE', ?, 0, 0, 0, ?, ?)",
    )
    .bind(stamp(last))
    .bind(snapshot.to_string())
    .bind(stamp(last))
    .bind(stamp(last))
    .execute(store.pool())
    .await
    .unwrap();
}

// ---------------------------------------------------------------- decision and writes

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn planning_writes_nothing_and_matches_the_commit() {
    let env = Env::new("plan").await;
    let kline = env.arrive(entry_bar()).await;
    let now = *env.now.lock().unwrap();
    let plan = plan_closed_bar(env.store.pool(), &live_config(), &kline, now)
        .await
        .unwrap();
    assert_eq!(plan.records.len(), 1);
    let count = "SELECT CAST(COUNT(*) AS CHAR) FROM bt_decision_audit";
    assert_eq!(env.scalar(count).await.as_deref(), Some("0"));

    let mut config = live_config();
    config.mode = Mode::Shadow;
    let shadow = lane(&env.store, &env.fake, &env.now, config);
    let report = shadow.on_closed_bar(&kline).await;
    assert!(report.disposition.is_none() && report.error.is_none());
    assert!(env.posts().is_empty() && env.attempts().await.is_empty());
    let stored = env
        .scalar(
            "SELECT JSON_UNQUOTE(JSON_EXTRACT(features_snapshot_json,'$.stateAfterCanonicalJson')) \
             FROM bt_runtime_decision_evidence ORDER BY id DESC LIMIT 1",
        )
        .await;
    assert_eq!(stored, plan.records[0].state_json);
    assert_eq!(plan.records[0].selected_action, "DRA_ENTRY_SIGNAL");
    assert_eq!(plan.records[0].execution_mode, "OKX_SPOT_LIVE_CANARY");
    // A redelivered bar is a duplicate.
    assert!(shadow.on_closed_bar(&kline).await.observation.is_none());
    assert_eq!(env.scalar(count).await.as_deref(), Some("1"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_gap_is_caught_up_without_trading_and_missing_bars_block() {
    let env = Env::new("catch_up").await;
    env.arrive(entry_bar()).await;
    let report = env.bar(1).await;
    assert!(report.observation.as_ref().unwrap().batch_bars == 2);
    assert_eq!(
        report.disposition.as_deref(),
        Some("SCOPE_BLOCKED:DRA_LIVE_REQUIRES_EXACT_FRESH_SINGLE_BAR")
    );
    let report = env.bar(4).await;
    assert!(report.observation.is_none() && report.error.is_none());
    assert_eq!(
        env.rows("SELECT blocker FROM bt_decision_audit WHERE event_type='BTC_DRA_BLOCKED'")
            .await,
        ["CATCH_UP_HISTORY_INCOMPLETE"]
    );
    assert!(env.posts().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn bootstrap_needs_the_whole_history() {
    let env = Env::new("bootstrap").await;
    env.sql("DELETE FROM bt_runtime_decision_evidence").await;
    assert!(env.bar(0).await.observation.is_none());
    assert_eq!(
        env.rows("SELECT blocker FROM bt_decision_audit").await,
        ["BOOTSTRAP_HISTORY_INCOMPLETE"]
    );
    env.sql("DELETE FROM bt_runtime_decision_evidence").await;
    // The table has no unique key on a bar; start from nothing.
    env.sql("DELETE FROM md_kline").await;
    for back in (1..2160).rev() {
        insert_kline(&env.store, entry_bar() + HOUR(1) - HOUR(back)).await;
    }
    let report = env.bar(1).await;
    let observation = report.observation.unwrap();
    assert!(observation.bootstrap && observation.batch_bars == 2160);
    assert!(env.posts().is_empty());
}

// ---------------------------------------------------------------- buy and sell

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_open_lot_without_a_price_is_reported_and_kept() {
    let env = Env::new("exit_noprice").await;
    env.open_lot().await;
    env.price("0");
    let report = env.bar(1).await;
    assert!(report.exit_price_unavailable);
    assert_eq!(env.attempts().await, [BUY_DONE]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn the_trailing_exit_sells_on_the_fall_from_a_stored_peak() {
    let env = Env::new("trailing_fall").await;
    env.open_lot().await;
    env.price("130000");
    env.trailing_bar(1).await;
    env.close(1, "130000").await;
    env.price("120000");
    env.trailing_bar(2).await;
    assert_eq!(env.attempts().await, [BUY_DONE]);
    env.price("116000");
    env.trailing_bar(3).await;
    assert_eq!(env.attempts().await, [BUY_DONE, SELL_DONE]);
    assert!(env.lots().await[0].contains("DRA_AUTO_NET_PROFIT"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn the_trailing_exit_holds_below_its_floor_and_sells_above_it() {
    let env = Env::new("trailing_floor").await;
    env.open_lot().await;
    env.price("106000");
    env.trailing_bar(1).await;
    env.close(1, "106000").await;
    // Gapped under the least profit: kept, never sold at a loss.
    env.price("99000");
    env.trailing_bar(2).await;
    assert_eq!(env.attempts().await, [BUY_DONE]);
    env.price("102000");
    env.trailing_bar(3).await;
    assert_eq!(env.attempts().await, [BUY_DONE, SELL_DONE]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn buy_then_profit_exit_closes_the_lot() {
    let env = Env::new("round_trip").await;
    env.open_lot().await;
    assert_eq!(
        env.lots().await,
        [format!("1 {NET} - {PREFIX}OPEN:CL={BUY_ID}:ORDER=700001")]
    );
    // Below the trigger nothing is sold.
    env.price("104000");
    assert_eq!(
        env.bar(1).await.disposition.as_deref(),
        Some("NO_QUEUED_ENTRY")
    );
    env.price("110000");
    let report = env.bar(2).await;
    assert!(report.error.is_none());
    assert!(
        report.events.iter().any(|e| e.event_type == "EXIT"),
        "{report:?}"
    );
    assert_eq!(env.attempts().await, [BUY_DONE, SELL_DONE]);
    assert_eq!(
        env.lots().await,
        [format!(
            "1 {NET} DRA_AUTO_NET_PROFIT {PREFIX}CLOSED:CL={SELL_ID}:ORDER=700002"
        )]
    );
    assert_eq!(
        env.posts(),
        [
            (BUY_ID.into(), "buy".into()),
            (SELL_ID.into(), "sell".into())
        ]
    );
    assert_eq!(
        env.scalar("SELECT CAST(exit_price AS CHAR) FROM bt_live_signal")
            .await
            .as_deref(),
        Some("110000.00000000")
    );
    // The live outcome replaces the observation on that bar's evidence.
    assert_eq!(
        env.scalar(
            "SELECT CONCAT(selected_action,' ',final_outcome,' ',decision,' ',order_sent+0) \
             FROM bt_runtime_decision_evidence WHERE signal_source='OKX_CLOSED_1H_DRA' \
             AND live_signal_id IS NOT NULL ORDER BY id DESC LIMIT 1"
        )
        .await
        .as_deref(),
        Some("DRA_LIVE_SELL_PROVIDER_RESPONSE RECONCILED_FILLED SELL 1")
    );
    // The sidecar mirrors each live audit.
    assert_eq!(
        env.rows(
            "SELECT CONCAT(signal_source,' ',selected_action) FROM bt_runtime_decision_evidence \
             WHERE policy_mode='READ_ONLY' ORDER BY id"
        )
        .await,
        [
            "AUTOTRADE_OK EXECUTED_EXISTING_AUTOTRADE",
            "EXIT EXIT_RECORDED"
        ]
    );
    env.lane.maintain().await;
    env.bar(3).await;
    assert_eq!(env.posts().len(), 2);
}

/// Faults that leave no order: the attempt stays unknown, nothing is ever resent.
async fn buy_that_never_reached_the_book(name: &str, fault: Fault) {
    let env = Env::new(name).await;
    env.fault(fault);
    let report = env.bar(0).await;
    assert_eq!(
        report.disposition.as_deref(),
        Some("UNCONFIRMED_PROVIDER_SUBMISSION")
    );
    let unknown = "BUY/1 SUBMISSION_UNKNOWN PENDING";
    assert_eq!(env.attempts().await, [unknown]);
    assert!(env.lots().await[0].starts_with(&format!(
        "0 - - {PREFIX}BUY_SUBMISSION_UNCONFIRMED:CL={BUY_ID}:ERR="
    )));
    for hours in 1..4 {
        env.lane.maintain().await;
        env.process().maintain().await;
        env.bar(hours).await;
    }
    assert_eq!(env.attempts().await, [unknown]);
    assert_eq!(
        env.scalar("SELECT last_reconciliation_error FROM bt_spot_execution_attempt")
            .await
            .as_deref(),
        Some("PROVIDER_ORDER_NOT_FOUND_NO_RETRY")
    );
    assert_eq!(env.posts(), [(BUY_ID.into(), "buy".into())]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn buy_lost_before_accept_is_never_resent() {
    buy_that_never_reached_the_book("buy_lost_before", Fault::LostBeforeAccept).await;
}

/// Java leaves this attempt unknown for good.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_rejected_buy_is_released_and_not_sent_again_for_that_bar() {
    let env = Env::new("buy_reject").await;
    env.fault(Fault::Reject("51008"));
    let report = env.bar(0).await;
    assert_eq!(
        report.disposition.as_deref(),
        Some("BUY_SUBMISSION_REJECTED")
    );
    let rejected = "BUY/1 REJECTED NOT_APPLICABLE";
    assert_eq!(env.attempts().await, [rejected]);
    assert!(env.lots().await[0].contains("DRA_BUY_REJECTED"));
    env.lane.maintain().await;
    env.process().maintain().await;
    env.bar(0).await;
    assert_eq!(env.attempts().await, [rejected]);
    assert_eq!(env.posts(), [(BUY_ID.into(), "buy".into())]);
}

/// A code that does not prove there is no order releases nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_unlisted_rejection_code_stays_unknown() {
    buy_that_never_reached_the_book("buy_reject_other", Fault::Reject("50004")).await;
}

/// Faults after the order exists: maintenance recovers the fill from the receipt.
async fn buy_accepted_without_answer(name: &str, fault: Fault) {
    let env = Env::new(name).await;
    env.fault(fault);
    env.fake.state().hide_lookups = 0;
    let report = env.bar(0).await;
    assert_eq!(
        report.disposition.as_deref(),
        Some("UNCONFIRMED_PROVIDER_SUBMISSION")
    );
    assert_eq!(env.attempts().await, ["BUY/1 SUBMISSION_UNKNOWN PENDING"]);
    // First the exchange does not know the order yet.
    env.fake.state().hide_lookups = 1;
    env.lane.maintain().await;
    assert_eq!(env.attempts().await, ["BUY/1 SUBMISSION_UNKNOWN PENDING"]);
    // Then a restarted process finds it.
    let report = env.process().maintain().await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(env.attempts().await, [BUY_DONE]);
    assert_eq!(
        env.lots().await,
        [format!("1 {NET} - {PREFIX}OPEN:CL={BUY_ID}:ORDER=700001")]
    );
    assert_eq!(env.posts(), [(BUY_ID.into(), "buy".into())]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn dropped_buy_response_is_recovered_from_the_receipt() {
    buy_accepted_without_answer("buy_dropped", Fault::LostAfterAccept).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn buy_behind_a_gateway_error_is_recovered_from_the_receipt() {
    buy_accepted_without_answer("buy_502", Fault::GatewayErrorAfterAccept).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn partial_buy_opens_the_filled_part() {
    let env = Env::new("buy_partial").await;
    env.fault(Fault::Partial("0.5"));
    env.bar(0).await;
    // The next bar reconciles before it looks for an exit.
    env.bar(1).await;
    assert_eq!(
        env.attempts().await,
        ["BUY/1 RECONCILED_PARTIAL RECONCILED"]
    );
    assert_eq!(
        env.lots().await,
        [format!(
            "1 0.00014985 - {PREFIX}OPEN:CL={BUY_ID}:ORDER=700001"
        )]
    );
    env.price("110000");
    env.bar(2).await;
    assert_eq!(env.attempts().await[1], SELL_DONE);
    assert_eq!(env.posts().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn delayed_fee_blocks_selling_until_the_receipt_has_it() {
    let env = Env::new("fee_delay").await;
    env.fake.state().fee_delay = 1000;
    let report = env.bar(0).await;
    assert!(report.error.is_none());
    env.price("110000");
    env.bar(1).await;
    env.lane.maintain().await;
    assert_eq!(env.posts().len(), 1, "no sell before the fee is known");
    let pending = env.attempts().await;
    assert!(pending[0].ends_with("PENDING"), "{pending:?}");
    env.fake.state().fee_delay = 0;
    env.lane.maintain().await;
    assert_eq!(env.attempts().await, [BUY_DONE]);
    env.bar(2).await;
    assert_eq!(env.attempts().await, [BUY_DONE, SELL_DONE]);
    assert_eq!(env.posts().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_accepted_order_that_never_fills_stays_outstanding() {
    let env = Env::new("unfilled").await;
    env.fault(Fault::Unfilled);
    env.bar(0).await;
    for hours in 1..3 {
        env.lane.maintain().await;
        env.bar(hours).await;
    }
    // No fill, so no fee currency yet.
    assert_eq!(env.attempts().await, ["BUY/1 PROVIDER_ACCEPTED PENDING"]);
    assert_eq!(env.posts().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_unreadable_exchange_posts_nothing() {
    let env = Env::new("reads_down").await;
    env.fake.state().reads_down = true;
    let report = env.bar(0).await;
    assert_eq!(
        report.disposition.as_deref(),
        Some("BLOCKED:DRA_OKX_USDT_BALANCE_UNAVAILABLE")
    );
    assert!(env.posts().is_empty() && env.lots().await.is_empty());
}

/// A crash between the lot row and the attempt row. No order can have been sent.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_reservation_without_an_attempt_is_released() {
    let env = Env::new("orphan").await;
    env.sql(&format!(
        "INSERT INTO bt_live_signal (strategy_id, symbol, interval_code, bar_open_time, \
         entry_price, score, nn_output, notified_at, auto_traded, side, filter_reason, \
         created_at, trailing_state) VALUES (-10001, 'BTCUSDT', '1h', '2026-01-01 00:00:00', \
         1, 1, 0, NOW(6), 0, 'LONG', '{PREFIX}BUY_RESERVED:CL=DRA1BORPHAN:REASON=x', NOW(6), \
         'ENTERED')"
    ))
    .await;
    let report = env.bar(0).await;
    assert_eq!(report.disposition.as_deref(), Some("BUY_PATH_HANDLED"));
    let lots = env.lots().await;
    assert!(lots[0].contains("DRA_BUY_RESERVATION_EXPIRED"), "{lots:?}");
    assert_eq!(env.posts(), [(BUY_ID.into(), "buy".into())]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_lot_below_the_minimum_size_is_reported() {
    let env = Env::new("stranded").await;
    env.open_lot().await;
    assert_eq!(env.lane.stranded_lot().await, None);
    env.sql("UPDATE bt_live_signal SET traded_qty = 0.00000001")
        .await;
    let (_, quantity) = env.lane.stranded_lot().await.expect("too small to sell");
    assert!(quantity.starts_with("0.00000001"), "{quantity}");
}

/// Bars filled in after an outage arrive late; they must not order anything.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_backfilled_bar_orders_nothing() {
    let env = Env::new("late_bar").await;
    let kline = env.arrive(entry_bar()).await;
    *env.now.lock().unwrap() += HOUR(3);
    let report = env.process().on_closed_bar(&kline).await;
    let disposition = report.disposition.expect("evaluated");
    assert!(
        disposition.starts_with("SCOPE_BLOCKED:DRA_LIVE_SIGNAL_STALE_"),
        "{disposition}"
    );
    assert!(env.posts().is_empty());
}

// ---------------------------------------------------------------- sell faults

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_lost_sell_is_never_resent() {
    let env = Env::new("sell_lost_before").await;
    env.open_lot().await;
    env.price("110000");
    env.fault(Fault::LostBeforeAccept);
    env.bar(1).await;
    for hours in 2..4 {
        env.lane.maintain().await;
        env.bar(hours).await;
    }
    assert_eq!(
        env.attempts().await,
        [BUY_DONE, "SELL/1 SUBMISSION_UNKNOWN PENDING"]
    );
    assert!(env.lots().await[0].contains(":OPEN:"));
    assert_eq!(env.posts().len(), 2);
}

/// Java leaves this attempt unknown for good and never sells the lot again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_rejected_sell_is_released_and_tried_on_a_later_bar() {
    let env = Env::new("sell_reject").await;
    env.open_lot().await;
    env.price("110000");
    env.fault(Fault::Reject("51008"));
    env.fault(Fault::Reject("51008"));
    env.bar(1).await;
    assert_eq!(
        env.attempts().await,
        [BUY_DONE, "SELL/1 REJECTED NOT_APPLICABLE"]
    );
    assert!(env.lots().await[0].contains(":OPEN:"));
    env.bar(2).await;
    env.bar(3).await;
    assert_eq!(
        env.attempts().await,
        [
            BUY_DONE,
            "SELL/1 REJECTED NOT_APPLICABLE",
            "SELL/2 REJECTED NOT_APPLICABLE",
            "SELL/3 RECONCILED_FILLED RECONCILED"
        ]
    );
    assert_eq!(env.posts().len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn sell_accepted_without_answer_is_recovered() {
    for (name, fault) in [
        ("sell_dropped", Fault::LostAfterAccept),
        ("sell_502", Fault::GatewayErrorAfterAccept),
    ] {
        let env = Env::new(name).await;
        env.open_lot().await;
        env.price("110000");
        env.fault(fault);
        env.bar(1).await;
        env.process().maintain().await;
        env.bar(2).await;
        assert_eq!(env.attempts().await, [BUY_DONE, SELL_DONE], "{name}");
        assert!(env.lots().await[0].contains("DRA_AUTO_NET_PROFIT"));
        assert_eq!(env.posts().len(), 2, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn partial_sell_keeps_the_rest_and_the_next_order_gets_a_new_id() {
    let env = Env::new("sell_partial").await;
    env.open_lot().await;
    env.price("110000");
    env.fault(Fault::Partial("0.5"));
    env.bar(1).await;
    assert_eq!(
        env.lots().await,
        [format!(
            "1 0.00014985 - {PREFIX}OPEN_PARTIAL:CL={SELL_ID}:ORDER=700002"
        )]
    );
    env.bar(2).await;
    assert_eq!(
        env.attempts().await,
        [
            BUY_DONE,
            "SELL/1 RECONCILED_PARTIAL RECONCILED",
            "SELL/2 RECONCILED_FILLED RECONCILED"
        ]
    );
    assert!(env.lots().await[0].contains("DRA_AUTO_NET_PROFIT"));
    assert_eq!(env.posts()[2].0, format!("{SELL_ID}A002"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_ioc_that_fills_nothing_is_rejected_then_tried_on_a_later_bar() {
    let env = Env::new("sell_nothing").await;
    env.open_lot().await;
    env.price("110000");
    env.fault(Fault::Partial("0"));
    env.bar(1).await;
    assert_eq!(env.attempts().await[1], "SELL/1 REJECTED NOT_APPLICABLE");
    env.bar(2).await;
    assert_eq!(
        env.attempts().await[2],
        "SELL/2 RECONCILED_FILLED RECONCILED"
    );
    assert_eq!(env.posts().len(), 3);
}

// ---------------------------------------------------------------- restarts and races

/// Java died between the claim and the answer: the row says `SUBMITTING`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn takes_over_a_submitting_buy() {
    for (name, order_exists) in [("submitting_found", true), ("submitting_lost", false)] {
        let env = Env::new(name).await;
        env.fault(if order_exists {
            Fault::LostAfterAccept
        } else {
            Fault::LostBeforeAccept
        });
        env.bar(0).await;
        env.sql(
            "UPDATE bt_spot_execution_attempt SET state='SUBMITTING', \
             last_reconciliation_error=NULL",
        )
        .await;
        env.sql(&format!(
            "UPDATE bt_live_signal SET filter_reason='{PREFIX}BUY_RESERVED:CL={BUY_ID}:REASON=x'"
        ))
        .await;
        env.bar(1).await;
        env.process().maintain().await;
        let expected = if order_exists {
            BUY_DONE
        } else {
            "BUY/1 SUBMITTING PENDING"
        };
        assert_eq!(env.attempts().await, [expected], "{name}");
        assert_eq!(env.posts().len(), 1, "{name}");
    }
}

/// Java died after reserving and before claiming: the next bar expires the reservation.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn expires_a_reservation_that_was_never_submitted() {
    let env = Env::new("stale_reserved").await;
    env.fault(Fault::LostBeforeAccept);
    env.bar(0).await;
    env.fake.state().posts.clear();
    env.sql("UPDATE bt_spot_execution_attempt SET state='RESERVED'")
        .await;
    env.lane.maintain().await;
    assert_eq!(env.attempts().await, ["BUY/1 RESERVED PENDING"]);
    let report = env.bar(1).await;
    assert_eq!(
        report.disposition.as_deref(),
        Some("DEFERRED_BUY_RECONCILIATION")
    );
    assert_eq!(env.attempts().await, ["BUY/1 REJECTED NOT_APPLICABLE"]);
    assert_eq!(
        env.lots().await,
        [format!(
            "0 - DRA_BUY_RESERVATION_EXPIRED {PREFIX}BUY_RESERVATION_EXPIRED:CL={BUY_ID}"
        )]
    );
    assert!(env.posts().is_empty());
}

/// A sell reserved by a process that died is submitted once by its successor.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn takes_over_a_reserved_sell() {
    let env = Env::new("reserved_sell").await;
    env.open_lot().await;
    env.price("110000");
    env.fault(Fault::LostBeforeAccept);
    env.bar(1).await;
    env.fake.state().posts.pop();
    env.sql("UPDATE bt_spot_execution_attempt SET state='RESERVED' WHERE side='SELL'")
        .await;
    env.bar(2).await;
    assert_eq!(env.attempts().await, [BUY_DONE, SELL_DONE]);
    assert_eq!(env.posts().len(), 2);
}

/// Another writer commits the bar while this process is still planning it. The planner must
/// keep its own view, as the Java transaction does; separate reads would record a divergence
/// that blocks the lane for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_bar_committed_by_another_writer_while_planning_does_not_block_the_lane() {
    let env = Env::new("mid_plan").await;
    let kline = env.arrive(entry_bar()).await;

    // Holds the planner at its history read, after it has restored the state.
    let mut holder = env.store.pool().acquire().await.unwrap();
    sqlx::raw_sql("LOCK TABLES md_kline WRITE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let other_writer = async {
        for attempt in 0.. {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM information_schema.processlist WHERE db = DATABASE() \
                 AND state = 'Waiting for table metadata lock'",
            )
            .fetch_one(env.store.pool())
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            assert!(attempt < 1000, "the planner never reached the history read");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        sqlx::query(
            "INSERT INTO bt_decision_audit (event_time, symbol, interval_code, bar_open_time, \
             event_type, outcome) VALUES (NOW(), 'BTCUSDT', '1h', ?, 'BTC_DRA_RUNTIME', 'PASS')",
        )
        .bind(stamp(entry_bar()))
        .execute(env.store.pool())
        .await
        .unwrap();
        sqlx::raw_sql("UNLOCK TABLES")
            .execute(&mut *holder)
            .await
            .unwrap();
    };
    tokio::join!(env.lane.on_closed_bar(&kline), other_writer);

    let blocked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM bt_decision_audit WHERE event_type = 'BTC_DRA_BLOCKED'",
    )
    .fetch_one(env.store.pool())
    .await
    .unwrap();
    assert_eq!(blocked, 0);
    assert!(env.bar(1).await.observation.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn two_processes_buy_and_sell_at_most_once() {
    for round in 0..8 {
        let env = Env::new(&format!("race_{round}")).await;
        let other = env.process();
        let kline = env.arrive(entry_bar()).await;
        let _ = tokio::join!(env.lane.on_closed_bar(&kline), other.on_closed_bar(&kline));
        env.lane.maintain().await;
        assert_eq!(env.posts(), [(BUY_ID.into(), "buy".into())]);
        assert_eq!(env.attempts().await, [BUY_DONE]);
        assert_eq!(env.lots().await.len(), 1);

        env.price("110000");
        let kline = env.arrive(entry_bar() + HOUR(1)).await;
        let (first, other) = (env.process(), env.process());
        let _ = tokio::join!(first.on_closed_bar(&kline), other.on_closed_bar(&kline));
        env.lane.maintain().await;
        other.maintain().await;
        assert_eq!(env.posts().len(), 2);
        assert_eq!(env.attempts().await, [BUY_DONE, SELL_DONE]);
        assert!(env.lots().await[0].contains("DRA_AUTO_NET_PROFIT"));
    }
}

// ---------------------------------------------------------------- maintenance

/// The fake exchange with a buy that delivers more than eight decimals, as OKX can.
struct Fine(OkxBroker);

const FINE_NET: &str = "0.000299699995";

impl Broker for Fine {
    async fn market_buy(&self, s: &str, usdt: f64, id: &str) -> Result<TradeResult, BrokerError> {
        let mut result = self.0.market_buy(s, usdt, id).await?;
        result.qty = Dec::lit(FINE_NET);
        Ok(result)
    }
    async fn market_sell(
        &self,
        s: &str,
        q: &Dec,
        id: Option<&str>,
    ) -> Result<TradeResult, BrokerError> {
        self.0.market_sell(s, q, id).await
    }
    async fn ioc_sell(&self, s: &str, q: &Dec, p: &Dec, id: &str) -> Result<Snapshot, BrokerError> {
        self.0.ioc_sell(s, q, p, id).await
    }
    async fn lookup(&self, s: &str, id: &str) -> Result<Lookup, BrokerError> {
        Ok(match self.0.lookup(s, id).await? {
            Lookup::Found(mut snapshot) => {
                snapshot.net_quantity = Dec::lit(FINE_NET);
                Lookup::Found(snapshot)
            }
            other => other,
        })
    }
    async fn order(&self, s: &str, id: &str) -> Result<serde_json::Value, BrokerError> {
        self.0.order(s, id).await
    }
    async fn last_price(&self, s: &str) -> Option<Dec> {
        self.0.last_price(s).await
    }
    async fn instrument_rules(&self, s: &str) -> Result<InstrumentRules, BrokerError> {
        self.0.instrument_rules(s).await
    }
    async fn taker_fee_rate(&self, s: &str) -> Result<Dec, BrokerError> {
        self.0.taker_fee_rate(s).await
    }
    async fn spot_holdings(&self) -> Result<Vec<Holding>, BrokerError> {
        self.0.spot_holdings().await
    }
    async fn usdt_balance(&self) -> Result<Dec, BrokerError> {
        self.0.usdt_balance().await
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn maintenance_repairs_only_a_quantity_rounded_up() {
    let env = Env::new("rounding").await;
    let now = env.now.clone();
    let clock: Clock = Arc::new(move || *now.lock().unwrap());
    let lane = DraLane::with_clock(
        env.store.clone(),
        Some(Fine(env.fake.broker())),
        live_config(),
        clock,
    );
    let kline = env.arrive(entry_bar()).await;
    lane.on_closed_bar(&kline).await;
    assert!(env.lots().await[0].starts_with("1 0.00029969 "));
    // Already right: nothing to do.
    assert!(lane.maintain().await.events.is_empty());
    // What the database rounding of an unfloored quantity leaves behind.
    env.sql("UPDATE bt_live_signal SET traded_qty=0.00029970, oco_qty=0.00029970")
        .await;
    let report = lane.maintain().await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.events[0].event_type, "SPOT_QUANTITY_RECONCILED");
    assert!(env.lots().await[0].starts_with("1 0.00029969 "));
    // Any other difference is left for a person.
    env.sql("UPDATE bt_live_signal SET traded_qty=0.00029980, oco_qty=0.00029980")
        .await;
    let report = lane.maintain().await;
    assert_eq!(
        report.errors[0].message,
        "DRA_QUANTITY_REPAIR_NOT_ROUNDING_ONLY"
    );
    assert!(env.lots().await[0].starts_with("1 0.00029980 "));
    assert_eq!(env.posts().len(), 1);
}

/// The app spawns these, so they must be able to cross threads. Checked by the compiler.
#[allow(dead_code)]
fn lane_futures_are_send(lane: &DraLane<OkxBroker>, kline: &Kline) {
    fn send<T: Send>(_: T) {}
    send(lane.on_closed_bar(kline));
    send(lane.maintain());
}
