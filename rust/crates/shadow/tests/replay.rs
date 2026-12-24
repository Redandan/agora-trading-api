//! The rows the Rust lanes themselves store stand in for Java's: replaying the same bars
//! afterwards must find no difference. This checks the replay and compare plumbing, not
//! that Rust equals Java.

use std::sync::Arc;

use agora_adapters::db::{self, Db, Kline};
use agora_core::dec::Dec;
use agora_core::dra::{self, ClosePoint, DailyEmaPoint};
use agora_core::time::{at, NaiveDateTime, TimeDelta};
use agora_lane_dra::{Clock, DraLane, Mode};
use agora_shadow::compare::{differences, summarize};
use agora_shadow::config::Settings;
use agora_shadow::run::{self, Series, Streamed};
use agora_trade::testkit::fresh_database;
use agora_trade::{stamp, OkxBroker, Store};

const HOUR: fn(i64) -> TimeDelta = TimeDelta::hours;

fn settings(name: &str) -> Settings {
    let server = std::env::var("AGORA_TEST_MYSQL").expect("AGORA_TEST_MYSQL");
    let options = db::options(&format!("{server}/agora_t_{name}"), "root", "").expect("options");
    Settings {
        db: Db::connect(options, 2),
        tv: agora_lane_509::Config {
            enabled: true,
            execution_mode: agora_lane_509::ExecutionMode::BtcBaseLive,
            ..agora_lane_509::Config::default()
        },
        dra: agora_lane_dra::Config {
            mode: Mode::Shadow,
            runtime_evidence_enabled: true,
            ..agora_lane_dra::Config::default()
        },
    }
}

async fn compare_series(settings: &Settings, series: Series, expected: usize) {
    let from = at(2000, 1, 1, 0).unwrap();
    let to = at(2100, 1, 1, 0).unwrap();
    let stored = run::stored_bars(settings, series, from, to).await.unwrap();
    let mut pairs = Vec::new();
    for bar in &stored {
        let open = bar.bar.open_time.unwrap();
        let (java, _) = run::java_bar(settings, series, open).await.unwrap();
        if java.rows.is_empty() {
            continue;
        }
        for record in run::shadow_bar(settings, series, bar, &Streamed::new()).await {
            assert_eq!(differences(&record, &java), Vec::<String>::new(), "{open}");
            pairs.push((record, java.clone()));
        }
    }
    assert_eq!(summarize(&pairs).bars, expected);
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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn dra_bars_already_written_are_replayed_from_the_state_before_them() {
    let store = fresh_database("shadow_dra").await;
    let first = at(2026, 3, 10, 23).unwrap();
    seed_armed_state(&store, first - HOUR(1)).await;
    let settings = settings("shadow_dra");
    for hour in 0..3 {
        let open = first + HOUR(hour);
        let kline = insert_kline(&store, open).await;
        let clock: Clock = Arc::new(move || open + HOUR(1) + TimeDelta::seconds(5));
        let lane: DraLane<OkxBroker> =
            DraLane::with_clock(store.clone(), None, settings.dra.clone(), clock);
        let report = lane.on_closed_bar(&kline).await;
        assert!(report.error.is_none(), "{:?}", report.error);
    }
    compare_series(&settings, Series::Hourly, 3).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn daily_signal_rows_are_replayed_and_a_change_is_reported() {
    let store = fresh_database("shadow_509").await;
    let settings = settings("shadow_509");
    let anchor = at(2026, 1, 1, 0).unwrap();
    sqlx::query(&format!(
        "INSERT INTO bt_strategy (id, name, strategy_type, config_json, enabled, ai_generated, \
         kline_source, created_at, updated_at) VALUES (485, 'score', 'SCORE_BUY_V2', \
         '{{\"tradingViewReplayStartTime\":\"{}\"}}', b'1', b'0', 'binance', NOW(6), NOW(6))",
        anchor.format("%Y-%m-%dT%H:%M:%S")
    ))
    .execute(store.pool())
    .await
    .unwrap();
    let mut event = None;
    for day in 0..71 {
        let open = anchor + TimeDelta::days(day);
        let low = 90_000 + day * 10;
        sqlx::query(
            "INSERT INTO md_kline (symbol, interval_code, source, open_time, close_time, \
             open_price, high_price, low_price, close_price, volume, created_at, updated_at) \
             VALUES ('BTCUSDT','1d','binance',?,?,?,?,?,?,10,NOW(6),NOW(6))",
        )
        .bind(stamp(open))
        .bind(stamp(open + HOUR(23)))
        .bind(low + 1000)
        .bind(low + 1500)
        .bind(low)
        .bind(low + 1000)
        .execute(store.pool())
        .await
        .unwrap();
        event = Some(agora_lane_509::Bar {
            symbol: "BTCUSDT".into(),
            interval_code: "1d".into(),
            source: "binance".into(),
            open_time: open,
            close_time: open + HOUR(23),
            high: Dec::int(low + 1500),
            low: Dec::int(low),
            close: Dec::int(low + 1000),
            volume: Dec::int(10),
        });
    }
    let event = event.unwrap();
    let decision = agora_lane_509::decide(settings.db.pool(), &settings.tv, &event)
        .await
        .unwrap();
    assert!(decision.live.is_some_and(|live| live.intents.is_empty()));
    let row = decision
        .audits
        .iter()
        .find(|audit| audit.record.bar_open_time == Some(event.open_time))
        .unwrap()
        .record
        .clone();
    sqlx::query(
        "INSERT INTO bt_decision_audit (event_time, strategy_id, symbol, interval_code, \
         bar_open_time, event_type, outcome, blocker, reason, context_json) \
         VALUES (NOW(6), 485, 'BTCUSDT', '1d', ?, ?, ?, ?, ?, ?)",
    )
    .bind(stamp(event.open_time))
    .bind(row.event_type)
    .bind(row.outcome)
    .bind(&row.blocker)
    .bind(row.stored_reason())
    .bind(row.context_json())
    .execute(store.pool())
    .await
    .unwrap();
    compare_series(&settings, Series::Daily, 1).await;

    sqlx::query("UPDATE bt_decision_audit SET outcome = 'BUY'")
        .execute(store.pool())
        .await
        .unwrap();
    let stored = run::stored_bars(&settings, Series::Daily, event.open_time, event.open_time)
        .await
        .unwrap();
    let (java, _) = run::java_bar(&settings, Series::Daily, event.open_time)
        .await
        .unwrap();
    let records = run::shadow_bar(&settings, Series::Daily, &stored[0], &Streamed::new()).await;
    assert_eq!(differences(&records[0], &java).len(), 1);
}
