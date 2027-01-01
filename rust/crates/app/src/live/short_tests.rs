use std::time::Duration;

use agora_trade::testkit::{fresh_database, FakeOkx, Fault};

use super::*;

const DAYS: usize = 50;

/// The bar `ago` days before the one that just closed, with flat days before it.
async fn bar(store: &Store, ago: i64, price: i64) -> NaiveDateTime {
    let today = Utc::now().date_naive().and_hms_opt(0, 0, 0).unwrap();
    let open = today - TimeDelta::days(1 + ago);
    for day in 0..DAYS {
        let at = open - TimeDelta::days(i64::try_from(day).unwrap());
        let stored: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM md_kline WHERE symbol = 'BTCUSDT' AND open_time = ?",
        )
        .bind(stamp(at))
        .fetch_one(store.pool())
        .await
        .unwrap();
        if stored > 0 {
            continue;
        }
        let value = if day == 0 { price } else { 100_000 };
        sqlx::query(
            "INSERT INTO md_kline (symbol, interval_code, source, open_time, close_time, \
             open_price, high_price, low_price, close_price, volume, created_at, \
             updated_at) VALUES ('BTCUSDT','1d','binance',?,?,?,?,?,?,1,NOW(6),NOW(6))",
        )
        .bind(stamp(at))
        .bind(stamp(at + TimeDelta::days(1)))
        .bind(value)
        .bind(value)
        .bind(value)
        .bind(value)
        .execute(store.pool())
        .await
        .unwrap();
    }
    open
}

async fn lane(name: &str, enabled: bool) -> (Lane, FakeOkx, Store) {
    let store = fresh_database(name).await;
    let fake = FakeOkx::start().await;
    let config = Config {
        enabled,
        notional_usdt: Dec::int(100),
        days: DAYS,
        max_signal_age_minutes: 15,
    };
    let mut lane = Lane::new(store.clone(), fake.broker(), config);
    lane.look_wait = Duration::from_millis(5);
    (lane, fake, store)
}

/// Both steps, as the service runs them around the long lane.
async fn run(lane: &Lane, store: &Store, ago: i64, price: i64) -> Vec<Kind> {
    let open = bar(store, ago, price).await;
    let close = Utc::now().naive_utc() - TimeDelta::seconds(5);
    let mut messages = lane.on_daily_bar(open, close, Step::Close).await.unwrap();
    messages.extend(lane.on_daily_bar(open, close, Step::Open).await.unwrap());
    messages.iter().map(|m| m.kind).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn it_shorts_below_the_average_holds_and_covers_above() {
    let (lane, fake, store) = lane("short_round", true).await;
    assert_eq!(run(&lane, &store, 2, 90_000).await, [Kind::TradeFill]);
    assert!(run(&lane, &store, 1, 80_000).await.is_empty());
    fake.state().price = Dec::int(90_000);
    assert_eq!(run(&lane, &store, 0, 120_000).await, [Kind::TradeFill]);
    let posts = fake.state().posts.clone();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0]["instId"], "BTC-USDT-SWAP");
    assert_eq!(posts[0]["side"], "sell");
    assert_eq!(posts[0]["tdMode"], "isolated");
    assert_eq!(posts[0]["sz"], "0.1");
    assert_eq!(posts[1]["side"], "buy");
    assert_eq!(posts[1]["reduceOnly"], true);
    assert!(fake.state().swap_position.signum() == 0);
    assert!(lane.open_row().await.unwrap().is_none());
    // Sold 0.001 BTC at 100000 and bought it back at 90000: 10 USDT less two fees.
    let pnl: String = sqlx::query_scalar("SELECT CAST(realized_pnl AS CHAR) FROM bt_live_signal")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        Dec::parse(&pnl).unwrap().set_scale(3, Rounding::HalfUp),
        Dec::lit("9.905")
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn switched_off_it_opens_nothing_and_still_covers() {
    let (mut lane, fake, store) = lane("short_off", false).await;
    assert!(run(&lane, &store, 2, 90_000).await.is_empty());
    assert!(fake.state().posts.is_empty());
    lane.config.enabled = true;
    assert_eq!(run(&lane, &store, 1, 90_000).await, [Kind::TradeFill]);
    lane.config.enabled = false;
    assert_eq!(run(&lane, &store, 0, 120_000).await, [Kind::TradeFill]);
    assert_eq!(fake.state().posts.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_lost_answer_is_looked_up_and_never_sent_again() {
    let (lane, fake, store) = lane("short_lost", true).await;
    fake.state().faults.push_back(Fault::LostAfterAccept);
    assert_eq!(run(&lane, &store, 1, 90_000).await, [Kind::TradeFill]);
    fake.state().faults.push_back(Fault::LostBeforeAccept);
    assert_eq!(run(&lane, &store, 0, 120_000).await[0], Kind::TradeAlert);
    assert_eq!(fake.state().posts.len(), 2);
    assert_eq!(
        lane.open_row().await.unwrap().unwrap().state,
        "BUY_RESERVED"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn an_account_that_cannot_short_places_nothing() {
    let (lane, fake, store) = lane("short_refused", true).await;
    fake.state().account_level = "1";
    assert_eq!(run(&lane, &store, 3, 90_000).await, [Kind::OrderBlocked]);
    fake.state().account_level = "2";
    fake.state().usdt_available = Dec::int(50);
    assert_eq!(run(&lane, &store, 2, 90_000).await, [Kind::OrderBlocked]);
    fake.state().usdt_available = Dec::int(1000);
    fake.state().swap_position = Dec::int(1);
    assert_eq!(run(&lane, &store, 1, 90_000).await, [Kind::OrderBlocked]);
    assert!(fake.state().posts.is_empty());
    fake.state().swap_position = Dec::zero();
    fake.state().faults.push_back(Fault::Reject("51008"));
    assert_eq!(run(&lane, &store, 0, 90_000).await, [Kind::TradeAlert]);
    assert!(lane.open_row().await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_short_closed_elsewhere_ends_its_row_without_an_order() {
    let (lane, fake, store) = lane("short_gone", true).await;
    assert_eq!(run(&lane, &store, 0, 90_000).await, [Kind::TradeFill]);
    assert!(lane.reconcile().await.is_empty());
    fake.state().swap_position = Dec::zero();
    assert_eq!(lane.reconcile().await[0].kind, Kind::TradeAlert);
    assert!(lane.open_row().await.unwrap().is_none());
    assert_eq!(fake.state().posts.len(), 1);
}
