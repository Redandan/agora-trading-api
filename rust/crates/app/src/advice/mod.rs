//! The advice service: refresh, revision rule, delivery through the notifier and the
//! durable state file (`BtcOrderAdviceService`).

mod codec;
mod reader;

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

use agora_adapters::db::Db;
use agora_adapters::okx::Okx;
use agora_core::advice::{self, Advice, Market, Policy};
use agora_notify::{Channel, Kind, Notice, Notifier, Status};
use chrono::{DateTime, Utc};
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

const GROUP: &str = "advice";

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

    /// Hands a pending revision to the notifier. Only the monitor calls this.
    pub async fn publish<C: Channel>(
        &self,
        notifier: &Notifier<C>,
        at: DateTime<Utc>,
    ) -> Result<(), String> {
        if !self.settings.monitor_enabled {
            return Ok(());
        }
        let _in_process = self.guard.lock().await;
        let _file = self.lock()?;
        let Some(state) = load(&self.path)? else {
            return Ok(());
        };
        if !state.pending_notification {
            return notifier.cancel(GROUP, at);
        }
        if at.naive_utc() >= state.advice.valid_until {
            return Ok(());
        }
        let text = advice::format(
            at.naive_utc(),
            state.revision,
            &state.change,
            &state.previous_plan,
            &state.advice,
            state.advice.market.as_ref(),
        );
        let mut notice = Notice::new(Kind::Advice, format!("advice:{}", state.revision), text, at);
        notice.group = Some(GROUP.into());
        notice.expires_at = Some(state.advice.valid_until.and_utc());
        notice.payload = Some(compact(
            &json!({"revision": state.revision, "advice": codec::advice(&state.advice)}),
        ));
        notifier.submit(&notice).map(|_| ())
    }

    /// Writes what happened to the latest delivery back into the state file.
    pub async fn settle<C: Channel>(&self, notifier: &Notifier<C>) -> Result<(), String> {
        let _in_process = self.guard.lock().await;
        let _file = self.lock()?;
        let Some(mut state) = load(&self.path)? else {
            return Ok(());
        };
        let outbox = notifier.outbox();
        if let Some(record) = outbox.last_delivered(GROUP)? {
            let sent: Option<(i64, Advice)> = record
                .payload
                .as_deref()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .and_then(|node| {
                    Some((
                        node["revision"].as_i64()?,
                        codec::read_advice(&node["advice"])?,
                    ))
                });
            let known = state.delivered_advice.as_ref().map(|a| a.as_of);
            if let Some((revision, shown)) = sent {
                if known.is_none_or(|as_of| shown.as_of > as_of)
                    && revision > state.delivered_revision
                    && revision <= state.revision
                {
                    let confirmed = record.status == Status::Sent;
                    // Without a receipt the reader may still have it, so it is not resent.
                    state.delivered_advice = Some(shown);
                    if confirmed {
                        state.delivered_revision = revision;
                    }
                    if revision == state.revision {
                        state.pending_notification = false;
                        state.delivery_status = if confirmed {
                            "TELEGRAM_ACCEPTED"
                        } else {
                            "DELIVERY_UNKNOWN"
                        }
                        .into();
                    }
                    return persist(&self.path, &state);
                }
            }
        }
        let latest = outbox.latest(&format!("advice:{}", state.revision))?;
        let waiting = latest.is_some_and(|r| matches!(r.status, Status::Retrying | Status::Failed));
        if waiting && state.pending_notification && state.delivery_status == "PENDING" {
            state.delivery_status = "DELIVERY_PENDING_RETRY".into();
            persist(&self.path, &state)?;
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    use agora_notify::{FakeChannel, Outbox, Policy as Delivery, SendOutcome};
    use chrono::Duration as Span;

    use super::*;

    fn policy() -> Policy {
        Policy {
            trade_fraction: agora_core::dec::Dec::lit("0.25"),
            cash_share: agora_core::dec::Dec::lit("0.5"),
            valid_minutes: 60,
        }
    }

    /// A service whose state file holds one pending revision.
    fn pending(name: &str) -> Service {
        // One folder per test: the temporary file name is per process.
        let folder =
            std::env::temp_dir().join(format!("agora-advice-{}-{name}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join(format!("{name}.json"));
        let _ = fs::remove_file(&file);
        let service = Service::new(Settings {
            policy: policy(),
            state_file: file.to_string_lossy().into_owned(),
            monitor_enabled: true,
            notifications_enabled: true,
        });
        let candidate = advice::unavailable(now(), &policy(), "測試");
        accept(&service.path, None, candidate).unwrap();
        service
    }

    fn notifier(script: Vec<SendOutcome>, channel_on: bool) -> Notifier<FakeChannel> {
        let delivery = Delivery {
            channel_on,
            ..Delivery::default()
        };
        let outbox = Outbox::in_memory().unwrap();
        Notifier::new(outbox, FakeChannel::answering(script), delivery, Utc::now()).unwrap()
    }

    async fn round(service: &Service, notifier: &Notifier<FakeChannel>, after: i64) -> State {
        let at = Utc::now() + Span::seconds(after);
        service.publish(notifier, at).await.unwrap();
        notifier.dispatch_one(at).await.unwrap();
        service.settle(notifier).await.unwrap();
        load(&service.path).unwrap().unwrap()
    }

    #[tokio::test]
    async fn delivery_is_recorded_only_after_a_receipt() {
        let service = pending("receipt");
        let n = notifier(vec![SendOutcome::Transient("HTTP 502".into())], true);
        let state = round(&service, &n, 0).await;
        assert_eq!(state.delivery_status, "DELIVERY_PENDING_RETRY");
        assert!(state.pending_notification && state.delivered_advice.is_none());
        let state = round(&service, &n, 10).await;
        assert_eq!(state.delivery_status, "TELEGRAM_ACCEPTED");
        assert_eq!(state.delivered_revision, 1);
        assert!(!state.pending_notification && state.delivered_advice.is_some());
        round(&service, &n, 20).await;
        assert_eq!(n.channel().messages().len(), 2);
    }

    #[tokio::test]
    async fn an_unanswered_advice_is_not_sent_again() {
        let service = pending("unanswered");
        let n = notifier(vec![SendOutcome::Unknown("timeout".into())], true);
        let state = round(&service, &n, 0).await;
        assert_eq!(state.delivery_status, "DELIVERY_UNKNOWN");
        assert_eq!(state.delivered_revision, 0);
        assert!(!state.pending_notification);
        round(&service, &n, 600).await;
        assert_eq!(n.channel().messages().len(), 1);
    }

    #[tokio::test]
    async fn a_muted_advice_stays_pending_and_says_why() {
        let service = pending("muted");
        let n = notifier(vec![], false);
        let state = round(&service, &n, 0).await;
        assert_eq!(state.delivery_status, "PENDING");
        assert!(state.pending_notification);
        let rows = n.outbox().all().unwrap();
        assert_eq!(rows[0].detail.as_deref(), Some("NO_CHANNEL"));
        assert!(n.channel().messages().is_empty());
    }

    #[tokio::test]
    async fn an_expired_advice_is_dropped() {
        let service = pending("expired");
        let n = notifier(vec![], true);
        round(&service, &n, 3601).await;
        assert!(n.channel().messages().is_empty());
    }
}
