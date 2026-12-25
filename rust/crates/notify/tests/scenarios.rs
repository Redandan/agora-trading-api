//! The P3 scenarios. Every channel here is a fake: scripted, or a server on 127.0.0.1.

use std::future::Future;
use std::time::Duration as Wait;

use agora_notify::{
    render, Channel, FakeChannel, Kind, Notice, Notifier, Outbox, Policy, SendOutcome, Status,
    Telegram,
};
use chrono::{DateTime, Duration, Utc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn start() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-23T01:00:00Z")
        .unwrap()
        .to_utc()
}

fn on() -> Policy {
    Policy {
        channel_on: true,
        ..Policy::default()
    }
}

fn notifier(script: Vec<SendOutcome>, policy: Policy) -> Notifier<FakeChannel> {
    let channel = FakeChannel::answering(script);
    Notifier::new(Outbox::in_memory().unwrap(), channel, policy, start()).unwrap()
}

fn notice(kind: Kind, key: &str, at: DateTime<Utc>) -> Notice {
    Notice::new(kind, key, format!("{} {key}", kind.name()), at)
}

fn transient() -> SendOutcome {
    SendOutcome::Transient("HTTP 502".into())
}

fn seconds(n: i64) -> Duration {
    Duration::seconds(n)
}

#[tokio::test]
async fn a_sent_notice_keeps_its_message_id() {
    let n = notifier(vec![SendOutcome::Sent(77)], on());
    let queued = n.submit(&notice(Kind::Startup, "s", start())).unwrap();
    assert_eq!(queued.status, Status::Queued);
    let sent = n.dispatch_one(start()).await.unwrap().unwrap();
    assert_eq!((sent.status, sent.message_id), (Status::Sent, Some(77)));
    assert!(n.dispatch_one(start()).await.unwrap().is_none());
    assert!(n.healthy());
}

#[tokio::test]
async fn refusals_are_recorded_with_their_reason_and_nothing_is_sent() {
    let cases = [
        (Policy::default(), "NO_CHANNEL"),
        (
            Policy {
                disabled: [Kind::MarketStale].into(),
                ..on()
            },
            "DISABLED",
        ),
        (
            Policy {
                muted: true,
                ..on()
            },
            "MUTED",
        ),
    ];
    for (policy, reason) in cases {
        let n = notifier(vec![], policy);
        let first = n.submit(&notice(Kind::MarketStale, "m", start())).unwrap();
        assert_eq!(first.status, Status::Suppressed);
        assert_eq!(first.detail.as_deref(), Some(reason));
        // Asking again while it lasts adds no row.
        n.submit(&notice(Kind::MarketStale, "m", start() + seconds(300)))
            .unwrap();
        assert_eq!(n.outbox().all().unwrap().len(), 1);
        assert!(n.dispatch_one(start()).await.unwrap().is_none());
        assert!(n.channel().messages().is_empty());
    }
}

#[tokio::test]
async fn critical_notices_ignore_the_vacation_mute_and_go_first() {
    let n = notifier(
        vec![],
        Policy {
            muted: true,
            ..on()
        },
    );
    n.submit(&notice(Kind::DailySummary, "d", start())).unwrap();
    n.submit(&notice(Kind::DraOrderUnresolved, "o", start()))
        .unwrap();
    let sent = n.dispatch_one(start()).await.unwrap().unwrap();
    assert_eq!(sent.kind, Kind::DraOrderUnresolved);
    assert_eq!(n.channel().messages().len(), 1);

    let n = notifier(vec![], on());
    n.submit(&notice(Kind::Startup, "a", start())).unwrap();
    n.submit(&notice(Kind::DraStateRestoreFailed, "b", start()))
        .unwrap();
    let first = n.dispatch_one(start()).await.unwrap().unwrap();
    assert_eq!(first.kind, Kind::DraStateRestoreFailed);
}

#[tokio::test]
async fn one_event_is_told_once_per_cooldown() {
    let n = notifier(vec![], on());
    n.submit(&notice(Kind::MarketStale, "m", start())).unwrap();
    n.submit(&notice(Kind::MarketStale, "m", start())).unwrap();
    n.dispatch_one(start()).await.unwrap();
    n.submit(&notice(Kind::MarketStale, "m", start() + seconds(1800)))
        .unwrap();
    assert!(n
        .dispatch_one(start() + seconds(1800))
        .await
        .unwrap()
        .is_none());
    let later = start() + seconds(3601);
    n.submit(&notice(Kind::MarketStale, "m", later)).unwrap();
    n.dispatch_one(later).await.unwrap();
    assert_eq!(n.channel().messages().len(), 2);
}

#[tokio::test]
async fn a_critical_event_is_never_queued_twice_but_has_no_cooldown() {
    let n = notifier(vec![], on());
    let order = notice(Kind::DraOrderUnresolved, "o", start());
    let first = n.submit(&order).unwrap();
    assert_eq!(n.submit(&order).unwrap().id, first.id);
    n.dispatch_one(start()).await.unwrap();
    assert_ne!(n.submit(&order).unwrap().id, first.id);
}

#[tokio::test]
async fn rate_limit_waits_as_long_as_asked() {
    let n = notifier(vec![SendOutcome::RateLimited(30)], on());
    n.submit(&notice(Kind::Startup, "s", start())).unwrap();
    let record = n.dispatch_one(start()).await.unwrap().unwrap();
    assert_eq!(record.status, Status::Retrying);
    assert!(!n.healthy());
    assert!(n
        .dispatch_one(start() + seconds(29))
        .await
        .unwrap()
        .is_none());
    let sent = n
        .dispatch_one(start() + seconds(30))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((sent.status, sent.attempts), (Status::Sent, 2));
    assert!(n.healthy());
}

#[tokio::test]
async fn server_errors_back_off_exponentially() {
    let n = notifier(vec![transient(), transient()], on());
    n.submit(&notice(Kind::Startup, "s", start())).unwrap();
    n.dispatch_one(start()).await.unwrap();
    assert!(n
        .dispatch_one(start() + seconds(4))
        .await
        .unwrap()
        .is_none());
    n.dispatch_one(start() + seconds(5)).await.unwrap();
    assert!(n
        .dispatch_one(start() + seconds(14))
        .await
        .unwrap()
        .is_none());
    let sent = n
        .dispatch_one(start() + seconds(15))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sent.status, Status::Sent);
}

#[tokio::test]
async fn only_a_critical_notice_retries_without_end() {
    for (kind, expected) in [
        (Kind::StrategyError, Status::Failed),
        (Kind::DraOrderUnresolved, Status::Retrying),
    ] {
        let n = notifier(vec![transient(); 12], on());
        n.submit(&notice(kind, "k", start())).unwrap();
        let mut last = None;
        for hour in 0..10 {
            last = n
                .dispatch_one(start() + Duration::hours(hour))
                .await
                .unwrap();
        }
        assert_eq!(last.unwrap().status, expected);
    }
}

#[tokio::test]
async fn a_refused_message_fails_at_once() {
    let n = notifier(vec![SendOutcome::Rejected("HTTP 400".into())], on());
    n.submit(&notice(Kind::MarketStale, "m", start())).unwrap();
    let failed = n.dispatch_one(start()).await.unwrap().unwrap();
    assert_eq!(failed.status, Status::Failed);
    n.submit(&notice(Kind::MarketStale, "m", start() + seconds(60)))
        .unwrap();
    assert!(n
        .dispatch_one(start() + Duration::hours(1))
        .await
        .unwrap()
        .is_none());
    assert_eq!(n.outbox().recent_failures(5).unwrap().len(), 1);
    assert!(!n.healthy());

    let long = Notice::new(Kind::StrategyError, "long", "x".repeat(4097), start());
    assert_eq!(n.submit(&long).unwrap().status, Status::Failed);
}

#[tokio::test]
async fn no_answer_is_resent_only_when_critical_and_says_so() {
    let unknown = || SendOutcome::Unknown("timeout".into());
    let n = notifier(vec![unknown()], on());
    n.submit(&notice(Kind::Startup, "s", start())).unwrap();
    let record = n.dispatch_one(start()).await.unwrap().unwrap();
    assert_eq!(record.status, Status::Unknown);
    assert!(n
        .dispatch_one(start() + Duration::days(1))
        .await
        .unwrap()
        .is_none());

    let n = notifier(vec![unknown()], on());
    n.submit(&notice(Kind::DraOrderUnresolved, "o", start()))
        .unwrap();
    n.dispatch_one(start()).await.unwrap();
    n.dispatch_one(start() + seconds(10)).await.unwrap();
    let messages = n.channel().messages();
    assert_eq!(messages.len(), 2);
    assert!(!messages[0].contains("可能重複"));
    assert!(messages[1].contains("可能重複"));
}

/// Never answers, like a request cut off by a crash.
struct Silent;

impl Channel for Silent {
    fn send(&self, _: &str) -> impl Future<Output = SendOutcome> + Send {
        std::future::pending()
    }
}

#[tokio::test]
async fn a_restart_treats_a_half_sent_notice_as_unanswered() {
    let path = std::env::temp_dir().join(format!("agora-notify-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    {
        let first = Notifier::new(Outbox::open(&path).unwrap(), Silent, on(), start()).unwrap();
        first.submit(&notice(Kind::Startup, "s", start())).unwrap();
        first
            .submit(&notice(Kind::DraOrderUnresolved, "o", start()))
            .unwrap();
        for _ in 0..2 {
            let cut = tokio::time::timeout(Wait::from_millis(20), first.dispatch_one(start()));
            assert!(cut.await.is_err());
        }
    }
    let channel = FakeChannel::default();
    let second = Notifier::new(Outbox::open(&path).unwrap(), channel, on(), start()).unwrap();
    let rows = second.outbox().all().unwrap();
    assert_eq!(rows[0].status, Status::Unknown);
    assert_eq!(rows[1].status, Status::Retrying);
    second.dispatch_one(start() + seconds(60)).await.unwrap();
    assert_eq!(second.channel().messages().len(), 1);
    assert!(second.channel().messages()[0].contains("可能重複"));
    drop(second);
    std::fs::remove_file(&path).unwrap();
}

#[tokio::test]
async fn stale_and_replaced_notices_are_not_sent_late() {
    let n = notifier(vec![transient()], on());
    let mut old = notice(Kind::Advice, "advice:1", start());
    old.group = Some("advice".into());
    old.expires_at = Some(start() + seconds(3600));
    n.submit(&old).unwrap();
    n.dispatch_one(start()).await.unwrap();

    let mut newer = notice(Kind::Advice, "advice:2", start() + seconds(1));
    newer.group = Some("advice".into());
    newer.expires_at = Some(start() + seconds(600));
    n.submit(&newer).unwrap();
    assert!(n
        .dispatch_one(start() + seconds(601))
        .await
        .unwrap()
        .is_none());

    let reasons: Vec<_> = n
        .outbox()
        .all()
        .unwrap()
        .into_iter()
        .map(|r| r.detail.unwrap())
        .collect();
    assert_eq!(reasons, ["SUPERSEDED", "EXPIRED"]);
    assert_eq!(n.channel().messages().len(), 1);
}

#[tokio::test]
async fn retention_keeps_unfinished_rows() {
    let n = notifier(vec![], on());
    n.submit(&notice(Kind::Startup, "sent", start())).unwrap();
    n.dispatch_one(start()).await.unwrap();
    n.submit(&notice(Kind::Startup, "waiting", start()))
        .unwrap();
    let later = start() + Duration::days(366);
    n.outbox().prune(later, Duration::days(365)).unwrap();
    let rows = n.outbox().all().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].dedupe_key, "waiting");
    assert_eq!(
        n.outbox().counts(start()).unwrap(),
        [("QUEUED".to_string(), 1)]
    );
}

/// A one-request HTTP server on 127.0.0.1. `None` reads the request and never answers.
async fn server(reply: Option<(u16, &'static str)>) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = String::new();
        let mut buffer = [0u8; 4096];
        while !request.ends_with('}') {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            request.push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
        match reply {
            Some((status, body)) => {
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            None => tokio::time::sleep(Wait::from_secs(2)).await,
        }
        request
    });
    (url, handle)
}

fn telegram(url: &str) -> Telegram {
    Telegram::new(url, "secret-token", "-100", Wait::from_millis(300)).unwrap()
}

#[tokio::test]
async fn telegram_answers_map_to_outcomes_without_leaking_the_token() {
    let cases = [
        (200, r#"{"ok":true,"result":{"message_id":9}}"#),
        (429, r#"{"ok":false,"parameters":{"retry_after":17}}"#),
        (500, r#"{"ok":false,"description":"boom"}"#),
        (400, r#"{"ok":false,"description":"chat not found"}"#),
        (200, "<html>"),
    ];
    let mut outcomes = Vec::new();
    for case in cases {
        let (url, handle) = server(Some(case)).await;
        outcomes.push(telegram(&url).send("hello").await);
        let request = handle.await.unwrap();
        assert!(request.starts_with("POST /botsecret-token/sendMessage "));
        assert!(request.ends_with(r#"{"chat_id":"-100","text":"hello"}"#));
    }
    assert_eq!(outcomes[0], SendOutcome::Sent(9));
    assert_eq!(outcomes[1], SendOutcome::RateLimited(17));
    assert_eq!(outcomes[2], SendOutcome::Transient("HTTP 500: boom".into()));
    assert_eq!(
        outcomes[3],
        SendOutcome::Rejected("HTTP 400: chat not found".into())
    );
    assert!(matches!(outcomes[4], SendOutcome::Unknown(_)));

    let (url, _handle) = server(None).await;
    let silent = telegram(&url).send("hello").await;
    let refused = telegram("http://127.0.0.1:1").send("hello").await;
    assert!(matches!(silent, SendOutcome::Unknown(_)), "{silent:?}");
    assert!(matches!(refused, SendOutcome::Transient(_)), "{refused:?}");
    for outcome in [silent, refused] {
        assert!(!format!("{outcome:?}").contains("secret-token"));
    }
}

#[test]
fn layouts_name_the_time_zone_and_mark_severity() {
    let at = start();
    assert_eq!(
        render::dra_order_unresolved("abc", "送出後逾時", at),
        "【緊急】DRA 訂單結果未確認\n• clOrdId：abc\n• 狀態：送出後逾時\n\
         • 處置：先到 OKX 查清楚，不要重送\n更新：2026-12-23 09:00（台灣時間）"
    );
    assert!(render::market_stale("OKX", None, at).starts_with("【注意】行情停滯"));
    assert_eq!(
        render::startup("0123456789", &[Kind::Advice].into(), false, at),
        "交易服務已啟動（01234567）\n更新：2026-12-23 09:00（台灣時間）"
    );
    assert!(
        render::startup("abc", &[Kind::OrderStuck].into(), false, at)
            .contains("已關閉：ORDER_STUCK")
    );
    assert_eq!(
        render::daily_summary(&["網格：-1.00 USDT".into()], &[("SENT".into(), 3)], at),
        "12/23 摘要\n網格：-1.00 USDT"
    );
    let failing = render::daily_summary(&["長".repeat(5000)], &[("FAILED".into(), 2)], at);
    assert!(failing.chars().count() <= agora_notify::MESSAGE_LIMIT);
    assert!(failing.contains("通知失敗 2、結果不明 0"));
    assert!(render::history_incomplete("1d", "缺 2 根", at).contains("缺漏：缺 2 根"));
    assert!(render::strategy_error("509", "x", at).contains("策略：509"));
    assert!(render::dra_state_restore_failed("x", at).starts_with("【緊急】"));
}
