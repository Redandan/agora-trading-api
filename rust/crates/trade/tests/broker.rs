use agora_trade::testkit::{fresh_database, FakeOkx, Fault};
use agora_trade::{Broker, Lookup};

#[tokio::test]
async fn fills_and_lost_responses() {
    let okx = FakeOkx::start().await;
    let broker = okx.broker();
    let fill = broker.market_buy("BTCUSDT", 30.0, "a1").await.unwrap();
    assert_eq!(fill.gross_qty.to_plain_string(), "0.00030000");
    assert_eq!(fill.qty.to_plain_string(), "0.00029970");

    okx.state().faults.push_back(Fault::LostAfterAccept);
    assert!(broker.market_buy("BTCUSDT", 30.0, "a2").await.is_err());
    let found = broker.lookup("BTCUSDT", "a2").await.unwrap();
    assert!(matches!(found, Lookup::Found(_)));
    okx.state().faults.push_back(Fault::LostBeforeAccept);
    assert!(broker.market_buy("BTCUSDT", 30.0, "a3").await.is_err());
    let missing = broker.lookup("BTCUSDT", "a3").await.unwrap();
    assert!(matches!(missing, Lookup::NotFound));
    // Never resent by the client.
    assert_eq!(okx.state().posts.len(), 3);
}

#[tokio::test]
#[ignore = "needs AGORA_TEST_MYSQL"]
async fn a_fresh_database_has_the_tables() {
    let store = fresh_database("trade_smoke").await;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM bt_spot_execution_attempt")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
}
