//! Exchange kline streams. Closed bars are parsed and handed to the caller; storing them
//! in `md_kline` is a database write and belongs to a later phase.

use std::time::Duration;

use agora_core::dec::Dec;
use chrono::{DateTime, NaiveDateTime, TimeDelta};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::{mpsc::Sender, watch};
use tokio_tungstenite::tungstenite::Message;

use crate::okx::{as_text, instrument_id};

pub const BINANCE_SPOT_WS: &str = "wss://stream.binance.com:9443/ws/";
pub const OKX_BUSINESS_WS: &str = "wss://ws.okx.com:8443/ws/v5/business";

const BACKOFF: [u64; 5] = [5, 15, 30, 60, 60];
const OKX_PING: Duration = Duration::from_secs(25);
/// A connection that stays silent this long is treated as lost.
const SILENCE_LIMIT: Duration = Duration::from_secs(90);
/// Without a limit a stalled handshake would leave the stream dead and unnoticed.
const CONNECT_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq)]
pub struct ClosedBar {
    pub symbol: String,
    pub interval: String,
    pub source: &'static str,
    pub open_time: NaiveDateTime,
    pub close_time: NaiveDateTime,
    pub open: Dec,
    pub high: Dec,
    pub low: Dec,
    pub close: Dec,
    pub volume: Dec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Binance,
    Okx,
}

#[derive(Clone, Debug)]
pub struct Subscription {
    pub provider: Provider,
    pub symbol: String,
    pub interval: String,
    pub url: String,
}

fn utc_millis(value: &Value) -> Option<NaiveDateTime> {
    let millis: i64 = as_text(value).parse().ok()?;
    Some(DateTime::from_timestamp_millis(millis)?.naive_utc())
}

fn amount(value: &Value) -> Option<Dec> {
    Dec::parse(&as_text(value))
}

/// A Binance kline message, or `None` unless it closes a bar (`k.x`).
pub fn parse_binance(symbol: &str, interval: &str, text: &str) -> Option<ClosedBar> {
    let root: Value = serde_json::from_str(text).ok()?;
    let k = &root["k"];
    if k["x"].as_bool() != Some(true) {
        return None;
    }
    Some(ClosedBar {
        symbol: symbol.to_string(),
        interval: interval.to_string(),
        source: "binance",
        open_time: utc_millis(&k["t"])?,
        close_time: utc_millis(&k["T"])?,
        open: amount(&k["o"])?,
        high: amount(&k["h"])?,
        low: amount(&k["l"])?,
        close: amount(&k["c"])?,
        volume: amount(&k["v"])?,
    })
}

fn interval_minutes(interval: &str) -> Option<i64> {
    let (count, unit) = interval.split_at(interval.len().checked_sub(1)?);
    let count: i64 = count.parse().ok()?;
    match unit {
        "m" => Some(count),
        "h" | "H" => Some(count * 60),
        "d" | "D" => Some(count * 1440),
        _ => None,
    }
}

/// An OKX candle push: one bar per confirmed row (`confirm == "1"`).
pub fn parse_okx(symbol: &str, interval: &str, text: &str) -> Vec<ClosedBar> {
    let Ok(root) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let (Some(rows), Some(minutes)) = (root["data"].as_array(), interval_minutes(interval)) else {
        return Vec::new();
    };
    rows.iter()
        .filter(|row| as_text(&row[8]) == "1")
        .filter_map(|row| {
            let open_time = utc_millis(&row[0])?;
            Some(ClosedBar {
                symbol: symbol.to_string(),
                interval: interval.to_string(),
                source: "okx",
                open_time,
                close_time: open_time.checked_add_signed(TimeDelta::minutes(minutes))?,
                open: amount(&row[1])?,
                high: amount(&row[2])?,
                low: amount(&row[3])?,
                close: amount(&row[4])?,
                volume: amount(&row[5])?,
            })
        })
        .collect()
}

impl Subscription {
    pub fn binance(base: &str, symbol: &str, interval: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            provider: Provider::Binance,
            symbol: symbol.to_ascii_uppercase(),
            interval: interval.to_string(),
            url: format!("{base}/{}@kline_{interval}", symbol.to_ascii_lowercase()),
        }
    }

    pub fn okx(url: &str, symbol: &str, interval: &str) -> Self {
        Self {
            provider: Provider::Okx,
            symbol: symbol.to_ascii_uppercase(),
            interval: interval.to_string(),
            url: url.to_string(),
        }
    }

    fn okx_request(&self) -> String {
        let code = self.interval.to_ascii_lowercase();
        let bar = if code.ends_with('h') || code.ends_with('d') {
            code.to_ascii_uppercase()
        } else {
            code
        };
        serde_json::json!({
            "op": "subscribe",
            "args": [{"channel": format!("candle{bar}"), "instId": instrument_id(&self.symbol)}],
        })
        .to_string()
    }

    fn parse(&self, text: &str) -> Vec<ClosedBar> {
        match self.provider {
            Provider::Binance => parse_binance(&self.symbol, &self.interval, text)
                .into_iter()
                .collect(),
            Provider::Okx => parse_okx(&self.symbol, &self.interval, text),
        }
    }
}

/// The REST candles of `KlineGapDetector`: one GET of the latest 300 bars, keeping the
/// confirmed ones that open within `[start, end]`. A row that cannot be read loses the
/// whole answer, as the Java exception does.
pub async fn okx_candles(
    client: &reqwest::Client,
    base_url: &str,
    endpoint: &str,
    symbol: &str,
    interval: &str,
    start: NaiveDateTime,
    end: NaiveDateTime,
) -> Result<Vec<ClosedBar>, String> {
    let code = interval.to_ascii_lowercase();
    let bar = if code.ends_with('h') || code.ends_with('d') {
        code.to_ascii_uppercase()
    } else {
        code
    };
    let url = format!(
        "{}/api/v5/market/{endpoint}?instId={}&bar={bar}&limit=300",
        base_url.trim_end_matches('/'),
        instrument_id(symbol),
    );
    let response = client.get(url).send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    let body = response.text().await.map_err(|e| e.to_string())?;
    let root: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    if as_text(&root["code"]) != "0" {
        return Err(as_text(&root["msg"]));
    }
    let minutes = interval_minutes(interval).ok_or("unsupported interval")?;
    let mut bars = Vec::new();
    for row in root["data"].as_array().map_or(&[][..], Vec::as_slice) {
        if row.as_array().map_or(0, Vec::len) < 9 || as_text(&row[8]) != "1" {
            continue;
        }
        let Some(open_time) = utc_millis(&row[0]).filter(|t| (start..=end).contains(t)) else {
            continue;
        };
        let number = |index: usize| amount(&row[index]).ok_or("candle value is not a number");
        bars.push(ClosedBar {
            symbol: symbol.to_string(),
            interval: interval.to_string(),
            source: "okx",
            open_time,
            close_time: open_time
                .checked_add_signed(TimeDelta::minutes(minutes))
                .ok_or("candle time out of range")?,
            open: number(1)?,
            high: number(2)?,
            low: number(3)?,
            close: number(4)?,
            volume: number(5)?,
        });
    }
    Ok(bars)
}

/// One connection until it drops. `Ok` means the receiver went away.
async fn session(
    subscription: &Subscription,
    bars: &Sender<ClosedBar>,
    attempts: &mut usize,
    outage: &watch::Sender<Option<String>>,
) -> Result<(), String> {
    let connect = tokio_tungstenite::connect_async(&subscription.url);
    let (mut socket, _) = tokio::time::timeout(CONNECT_LIMIT, connect)
        .await
        .map_err(|_| "connect timed out".to_string())?
        .map_err(|error| error.to_string())?;
    if subscription.provider == Provider::Okx {
        socket
            .send(Message::text(subscription.okx_request()))
            .await
            .map_err(|error| error.to_string())?;
    } else {
        *attempts = 0;
    }
    let mut ping = tokio::time::interval(OKX_PING);
    ping.tick().await;
    let mut heard = tokio::time::Instant::now();
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(heard + SILENCE_LIMIT) => return Err("silent connection".into()),
            _ = ping.tick(), if subscription.provider == Provider::Okx => {
                socket.send(Message::text("ping")).await.map_err(|error| error.to_string())?;
            }
            message = socket.next() => {
                let message = message.ok_or("connection closed")?.map_err(|error| error.to_string())?;
                heard = tokio::time::Instant::now();
                match message {
                    Message::Close(_) => return Err("connection closed".into()),
                    Message::Text(text) if text.as_str() != "pong" => {
                        // An open socket proves nothing; data or the acknowledgement does.
                        let acknowledged = subscription.provider == Provider::Binance
                            || !subscription.parse(&text).is_empty()
                            || serde_json::from_str::<Value>(&text).is_ok_and(|v| v["event"] == "subscribe");
                        if acknowledged {
                            outage.send_if_modified(|reason| reason.take().is_some());
                        }
                        // OKX is ready only once it acknowledges the subscription.
                        if serde_json::from_str::<Value>(&text).is_ok_and(|v| v["event"] == "subscribe") {
                            *attempts = 0;
                        }
                        for bar in subscription.parse(&text) {
                            if bars.send(bar).await.is_err() {
                                return Ok(());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Streams closed bars, reconnecting with the Java back-off until the receiver goes away.
/// Java gives up after five failed attempts in a row; here `outage` then holds the reason
/// and the attempts go on at the last delay until data arrives again.
pub async fn run(
    subscription: Subscription,
    bars: Sender<ClosedBar>,
    outage: watch::Sender<Option<String>>,
) {
    let mut attempts = 0;
    loop {
        let Err(reason) = session(&subscription, &bars, &mut attempts, &outage).await else {
            return;
        };
        let delay = BACKOFF[attempts.min(BACKOFF.len() - 1)];
        if attempts >= BACKOFF.len() {
            outage.send_if_modified(|current| {
                let first = current.is_none();
                if first {
                    *current = Some(reason.clone());
                }
                first
            });
        }
        tracing::warn!(
            "[kline] reconnecting {:?} {}@{} in {delay}s: {reason}",
            subscription.provider,
            subscription.symbol,
            subscription.interval
        );
        attempts = attempts.saturating_add(1);
        tokio::time::sleep(Duration::from_secs(delay)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::pending;
    use tokio::net::TcpListener;

    const BINANCE: &str = r#"{"e":"kline","k":{"t":1766448000000,"T":1766534399999,"o":"84000.10","h":"85000","l":"83000","c":"84500.5","v":"12.34500000","x":true}}"#;
    const OKX: &str = r#"{"arg":{"channel":"candle1H"},"data":[["1766448000000","1","2","0.5","1.5","7","0","0","1"],["1766451600000","1","2","0.5","1.5","7","0","0","0"]]}"#;

    #[test]
    fn only_closed_bars_are_reported() {
        let bar = parse_binance("BTCUSDT", "1d", BINANCE).unwrap();
        assert_eq!(bar.source, "binance");
        assert_eq!(bar.close_time.to_string(), "2025-12-23 23:59:59.999");
        assert_eq!(bar.close.to_string(), "84500.5");
        assert!(parse_binance("BTCUSDT", "1d", &BINANCE.replace("true", "false")).is_none());
        let bars = parse_okx("BTCUSDT", "1h", OKX);
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].close_time - bars[0].open_time, TimeDelta::hours(1));
    }

    /// A local server stands in for the exchange; no outside connection is made.
    #[tokio::test]
    async fn subscribes_and_delivers_over_a_local_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let request = socket.next().await.unwrap().unwrap().into_text().unwrap();
            socket.send(Message::text(OKX)).await.unwrap();
            request.to_string()
        });
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let (outage, _) = watch::channel(None);
        let client = tokio::spawn(run(
            Subscription::okx(&url, "BTCUSDT", "1h"),
            sender,
            outage,
        ));
        let bar = receiver.recv().await.unwrap();
        assert_eq!(bar.symbol, "BTCUSDT");
        assert_eq!(
            server.await.unwrap(),
            r#"{"op":"subscribe","args":[{"channel":"candle1H","instId":"BTC-USDT"}]}"#
        );
        client.abort();
    }

    /// The clock is paused, so the back-off passes at once.
    #[tokio::test(start_paused = true)]
    async fn a_long_outage_is_reported_once_and_the_stream_comes_back() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let (outage, mut state) = watch::channel(None);
        let subscription = Subscription::okx(&format!("ws://{address}"), "BTCUSDT", "1h");
        let client = tokio::spawn(run(subscription, sender, outage));
        state.changed().await.unwrap();
        assert!(state.borrow_and_update().is_some());
        let listener = TcpListener::bind(address).await.unwrap();
        // The paused clock can run ahead of a real socket, so take every attempt.
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    socket.next().await;
                    let _ = socket.send(Message::text(OKX)).await;
                    pending::<()>().await;
                });
            }
        });
        assert_eq!(receiver.recv().await.unwrap().symbol, "BTCUSDT");
        state.changed().await.unwrap();
        assert!(state.borrow().is_none());
        assert!(!client.is_finished());
        client.abort();
        server.abort();
    }
}
