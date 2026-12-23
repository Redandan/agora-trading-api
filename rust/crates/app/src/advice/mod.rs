//! The advice service: refresh, revision rule and the durable state file
//! (`BtcOrderAdviceService`). Telegram delivery is not ported; a pending notification
//! stays pending in the state and is never reported as delivered.

mod codec;
mod reader;

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

use agora_adapters::db::Db;
use agora_adapters::okx::Okx;
use agora_core::advice::{self, Advice, Market, Policy};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::text::{compact, instant, now};

#[derive(Clone, Debug)]
pub struct State {
    pub schema: String,
    pub revision: i64,
    pub advice: Advice,
    pub change: String,
    pub previous_plan: String,
    pub delivered_revision: i64,
    pub pending_notification: bool,
    pub delivery_status: String,
    pub delivered_advice: Option<Advice>,
}

pub struct View {
    checked_at: chrono::NaiveDateTime,
    state: State,
    monitor_enabled: bool,
    notifications_enabled: bool,
    latest_market: Option<Market>,
}

impl View {
    pub fn json(&self) -> Value {
        json!({
            "checkedAt": instant(self.checked_at.and_utc()),
            "state": codec::state(&self.state),
            "monitorEnabled": self.monitor_enabled,
            "notificationsEnabled": self.notifications_enabled,
            "latestMarket": self.latest_market.as_ref().map(codec::market),
        })
    }

    pub fn message(&self) -> String {
        advice::format(
            self.checked_at,
            self.state.revision,
            &self.state.change,
            &self.state.previous_plan,
            &self.state.advice,
            self.latest_market.as_ref(),
        )
    }
}

pub struct Settings {
    pub policy: Policy,
    pub state_file: String,
    pub monitor_enabled: bool,
    pub notifications_enabled: bool,
}

pub struct Service {
    settings: Settings,
    path: PathBuf,
    guard: Mutex<()>,
}

fn unavailable_state() -> String {
    "BTC advice state is unavailable or locked".into()
}

fn load(path: &Path) -> Result<Option<State>, String> {
    if !path.exists() {
        return Ok(None);
    }
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|node| codec::read_state(&node))
        .map(Some)
        .ok_or_else(|| "BTC advice state cannot be read; inspect before replacing it".into())
}

/// Writes through a temporary file so a reader never sees a partial state.
fn persist(path: &Path, state: &State) -> Result<(), String> {
    let failed = |_| "BTC advice state could not be saved atomically".to_string();
    let temporary = path.with_file_name(format!("btc-advice-{}.tmp", std::process::id()));
    let written = fs::write(&temporary, compact(&codec::state(state)))
        .and_then(|()| fs::rename(&temporary, path));
    let _ = fs::remove_file(&temporary);
    written.map_err(failed)
}

impl Service {
    pub fn new(settings: Settings) -> Self {
        let path = std::path::absolute(&settings.state_file)
            .unwrap_or_else(|_| PathBuf::from(&settings.state_file));
        Self {
            settings,
            path,
            guard: Mutex::new(()),
        }
    }

    /// Excludes another instance of this program. On Linux this `flock` does not exclude
    /// the Java service (it uses `fcntl` locks), so the two must not share one state file.
    fn lock(&self) -> Result<File, String> {
        let parent = self.path.parent().ok_or_else(unavailable_state)?;
        fs::create_dir_all(parent).map_err(|_| unavailable_state())?;
        let mut name = self
            .path
            .file_name()
            .ok_or_else(unavailable_state)?
            .to_owned();
        name.push(".lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.path.with_file_name(name))
            .map_err(|_| unavailable_state())?;
        file.try_lock()
            .map_err(|_| "BTC advice is being refreshed by another process".to_string())?;
        Ok(file)
    }

    pub async fn current(&self, db: &Db, okx: &Okx) -> Result<View, String> {
        let _in_process = self.guard.lock().await;
        let _file = self.lock()?;
        // Read again under the lock: another instance may have advanced the revision.
        let previous = load(&self.path)?;
        let policy = &self.settings.policy;
        let fallback = |reason: &str| {
            tracing::warn!("[BtcOrderAdvice] fresh input unavailable: {reason}");
            advice::unavailable(
                now(),
                policy,
                "最新行情、持倉或掛單資料不完整；舊建議暫停使用",
            )
        };
        let input = tokio::time::timeout(Duration::from_secs(120), reader::read(db, okx)).await;
        let candidate = match input {
            Ok(Ok(input)) => advice::evaluate(&input, policy).unwrap_or_else(|| fallback("engine")),
            Ok(Err(reason)) => fallback(&reason),
            Err(_) => fallback("timed out"),
        };
        let latest_market = candidate.market.clone();
        let state = accept(&self.path, previous, candidate)?;
        Ok(View {
            checked_at: now(),
            state,
            monitor_enabled: self.settings.monitor_enabled,
            notifications_enabled: self.settings.notifications_enabled,
            latest_market,
        })
    }
}

fn accept(path: &Path, previous: Option<State>, candidate: Advice) -> Result<State, String> {
    let old = previous.as_ref();
    let mut change = advice::change_reason(old.map(|s| &s.advice), &candidate);
    let delivered = old.and_then(|s| s.delivered_advice.clone());
    let baseline = delivered.as_ref().or(old.map(|s| &s.advice));
    let delivered_change = advice::change_reason(baseline, &candidate);
    let material = delivered_change.is_some_and(|c| c != "VALIDITY_REFRESH");
    let Some(mut reason) = change.or(delivered_change.filter(|_| material)) else {
        return previous.ok_or_else(unavailable_state);
    };
    if change.is_none_or(|c| c == "VALIDITY_REFRESH") && material {
        change = delivered_change;
        reason = change.unwrap_or(reason);
    }
    let notify = material || old.is_some_and(|s| s.pending_notification);
    let shown = delivered
        .as_ref()
        .filter(|_| notify)
        .or(old.map(|s| &s.advice));
    let updated = State {
        schema: advice::VERSION.into(),
        revision: old.map_or(1, |s| s.revision + 1),
        change: reason.into(),
        previous_plan: shown.map_or_else(|| "無".into(), advice::order_summary),
        delivered_revision: old.map_or(0, |s| s.delivered_revision),
        pending_notification: notify,
        delivery_status: if notify {
            "PENDING"
        } else {
            "NO_MATERIAL_CHANGE"
        }
        .into(),
        advice: candidate,
        delivered_advice: delivered,
    };
    persist(path, &updated)?;
    Ok(updated)
}
