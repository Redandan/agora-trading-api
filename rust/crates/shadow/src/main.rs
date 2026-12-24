//! `agora-shadow watch <file>`, `replay <file> <from> <to>` or `compare <file>`.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::ExitCode;
use std::time::Duration;

use agora_adapters::market::{self, Subscription};
use agora_shadow::compare;
use agora_shadow::config::Settings;
use agora_shadow::record::Record;
use agora_shadow::run::{self, Series, Streamed};
use chrono::{NaiveDateTime, TimeDelta, Utc};

const USAGE: &str = "usage: agora-shadow watch <file> | replay <file> <from> <to> | compare <file>
times are UTC, like 2027-01-01T00:00:00";
const POLL: Duration = Duration::from_secs(30);

/// The newest record of each lane and bar.
fn read(path: &str) -> Result<BTreeMap<(String, NaiveDateTime), Record>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("{path}: {error}")),
    };
    let mut records = BTreeMap::new();
    for (number, line) in text.lines().enumerate() {
        let record = Record::from_line(line)
            .ok_or_else(|| format!("{path} line {} is unreadable", number + 1))?;
        records.insert((record.lane.clone(), record.bar_open_time), record);
    }
    Ok(records)
}

fn append(path: &str, records: &[Record]) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("{path}: {error}"))?;
    for record in records {
        writeln!(file, "{}", record.to_line()).map_err(|error| format!("{path}: {error}"))?;
    }
    Ok(())
}

fn time(text: &str) -> Result<NaiveDateTime, String> {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S").map_err(|_| USAGE.to_string())
}

async fn replay(
    settings: &Settings,
    path: &str,
    from: NaiveDateTime,
    to: NaiveDateTime,
    streamed: &Streamed,
    done: &mut BTreeMap<(String, NaiveDateTime), Record>,
) -> Result<(), String> {
    for series in Series::ALL {
        for stored in run::stored_bars(settings, series, from, to).await? {
            let Some(open_time) = stored.bar.open_time else {
                continue;
            };
            if done.contains_key(&(series.lane().to_string(), open_time)) {
                continue;
            }
            let records = run::shadow_bar(settings, series, &stored, streamed).await;
            append(path, &records)?;
            for record in records {
                done.insert((record.lane.clone(), record.bar_open_time), record);
            }
            done.entry((series.lane().to_string(), open_time))
                .or_insert_with(|| Record {
                    lane: series.lane().into(),
                    strategy_id: None,
                    symbol: String::new(),
                    interval: String::new(),
                    bar_open_time: open_time,
                    recorded_at: open_time,
                    skipped: None,
                    error: None,
                    input_notes: Vec::new(),
                    rows: Vec::new(),
                    state_sha256: None,
                });
        }
    }
    Ok(())
}

/// Follows the bars Java stores, and checks them against our own subscription.
async fn watch(settings: &Settings, path: &str) -> Result<(), String> {
    let (sender, mut bars) = tokio::sync::mpsc::channel(64);
    let url = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
    for subscription in [
        Subscription::binance(
            &url("SHADOW_BINANCE_WS_URL", market::BINANCE_SPOT_WS),
            "BTCUSDT",
            "1d",
        ),
        Subscription::okx(
            &url("SHADOW_OKX_WS_URL", market::OKX_BUSINESS_WS),
            "BTCUSDT",
            "1h",
        ),
    ] {
        let sender = sender.clone();
        tokio::spawn(async move {
            // The table is the input; the stream is only a cross-check, so keep trying.
            loop {
                if let Err(reason) = market::run(subscription.clone(), sender.clone()).await {
                    tracing::warn!("[shadow] stream stopped, retrying in 10 minutes: {reason}");
                    tokio::time::sleep(Duration::from_secs(600)).await;
                } else {
                    return;
                }
            }
        });
    }
    let mut done = read(path)?;
    // A restart picks up where the file ends; a new file starts with yesterday.
    let start = done
        .keys()
        .map(|(_, open_time)| *open_time)
        .max()
        .unwrap_or_else(|| Utc::now().naive_utc())
        - TimeDelta::days(2);
    let mut streamed = Streamed::new();
    loop {
        while let Ok(bar) = bars.try_recv() {
            let lane = if bar.source == "binance" {
                "509"
            } else {
                "dra"
            };
            streamed.insert((lane, bar.open_time), bar);
        }
        let now = Utc::now().naive_utc();
        // Give Java a minute to finish writing before a bar is judged.
        let to = now - TimeDelta::minutes(1);
        if let Err(error) = replay(settings, path, start, to, &streamed, &mut done).await {
            tracing::warn!("[shadow] {error}");
        }
        streamed.retain(|(_, open_time), _| *open_time > now - TimeDelta::days(3));
        tokio::time::sleep(POLL).await;
    }
}

async fn report(settings: &Settings, path: &str) -> Result<bool, String> {
    let mut bars = Vec::new();
    for ((lane, open_time), record) in read(path)? {
        let series = if lane == "509" {
            Series::Daily
        } else {
            Series::Hourly
        };
        let (java, _) = run::java_bar(settings, series, open_time).await?;
        bars.push((record, java));
    }
    let summary = compare::summarize(&bars);
    for difference in &summary.differences {
        println!(
            "{} {}: {}",
            difference.lane, difference.bar, difference.what
        );
    }
    println!(
        "bars={} differences={} longest_clean_days={} dra_state_crossed_a_day={} meets_p4={}",
        summary.bars,
        summary.differences.len(),
        summary.clean_days,
        summary.dra_crossed_a_day,
        summary.meets_p4()
    );
    Ok(summary.differences.is_empty())
}

async fn execute(arguments: &[String]) -> Result<bool, String> {
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["watch", path] => {
            watch(&Settings::from_env()?, path).await?;
            Ok(true)
        }
        ["replay", path, from, to] => {
            let (from, to) = (time(from)?, time(to)?);
            let mut done = read(path)?;
            replay(
                &Settings::from_env()?,
                path,
                from,
                to,
                &Streamed::new(),
                &mut done,
            )
            .await?;
            Ok(true)
        }
        ["compare", path] => report(&Settings::from_env()?, path).await,
        _ => Err(USAGE.into()),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match execute(&arguments).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}
