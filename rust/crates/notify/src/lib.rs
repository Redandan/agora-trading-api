//! Notifications: business code hands over a [`Notice`]; the policy decides, the outbox
//! remembers, a [`Channel`] sends. Every notice ends with a recorded result.

mod channel;
mod outbox;
pub mod render;

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, Utc};

pub use channel::{Channel, FakeChannel, SendOutcome, Telegram};
pub use outbox::{Outbox, Record, Status};

/// Telegram refuses anything longer.
pub const MESSAGE_LIMIT: usize = 4096;
const DUPLICATE_MARK: &str = "（可能重複：上一次傳送沒有收到回覆）\n";
/// A warning or info notice gives up after this many tries; a critical one keeps going.
const MAX_ATTEMPTS: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Advice,
    Startup,
    DailySummary,
    MarketStale,
    HistoryIncomplete,
    StrategyError,
    DraStateRestoreFailed,
    DraOrderUnresolved,
    StreamStopped,
    GapBackfill,
    /// Owner 509 order messages, `Info` level in Java.
    TradeFill,
    /// Owner 509 order messages, `CRITICAL` level in Java.
    TradeAlert,
    ExecutionLockLost,
    /// A reservation no code can settle; a person has to check the exchange.
    OrderStuck,
    /// Owner 509 never received a daily bar.
    DailyBarMissed,
    /// An order or an exit that should have been tried was not, and a person can fix it.
    OrderBlocked,
    /// A buy stopped by the strategy's own exposure cap, which is how the cap works.
    LimitReached,
    /// Signed OKX reads keep failing, so no order could be sent either.
    OkxAccountUnavailable,
    /// The exchange holds less BTC than the open lots add up to.
    BtcBalanceShort,
    /// A large move in stablecoin supply, for reading only.
    StablecoinFlow,
}

impl Kind {
    pub const ALL: [Kind; 20] = [
        Kind::Advice,
        Kind::Startup,
        Kind::DailySummary,
        Kind::MarketStale,
        Kind::HistoryIncomplete,
        Kind::StrategyError,
        Kind::DraStateRestoreFailed,
        Kind::DraOrderUnresolved,
        Kind::StreamStopped,
        Kind::GapBackfill,
        Kind::TradeFill,
        Kind::TradeAlert,
        Kind::ExecutionLockLost,
        Kind::OrderStuck,
        Kind::DailyBarMissed,
        Kind::OrderBlocked,
        Kind::LimitReached,
        Kind::OkxAccountUnavailable,
        Kind::BtcBalanceShort,
        Kind::StablecoinFlow,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Advice => "ADVICE",
            Kind::Startup => "STARTUP",
            Kind::DailySummary => "DAILY_SUMMARY",
            Kind::MarketStale => "MARKET_STALE",
            Kind::HistoryIncomplete => "HISTORY_INCOMPLETE",
            Kind::StrategyError => "STRATEGY_ERROR",
            Kind::DraStateRestoreFailed => "DRA_STATE_RESTORE_FAILED",
            Kind::DraOrderUnresolved => "DRA_ORDER_UNRESOLVED",
            Kind::StreamStopped => "STREAM_STOPPED",
            Kind::GapBackfill => "GAP_BACKFILL",
            Kind::TradeFill => "TRADE_FILL",
            Kind::TradeAlert => "TRADE_ALERT",
            Kind::ExecutionLockLost => "EXECUTION_LOCK_LOST",
            Kind::OrderStuck => "ORDER_STUCK",
            Kind::DailyBarMissed => "DAILY_BAR_MISSED",
            Kind::OrderBlocked => "ORDER_BLOCKED",
            Kind::LimitReached => "LIMIT_REACHED",
            Kind::OkxAccountUnavailable => "OKX_ACCOUNT_UNAVAILABLE",
            Kind::BtcBalanceShort => "BTC_BALANCE_SHORT",
            Kind::StablecoinFlow => "STABLECOIN_FLOW",
        }
    }

    pub fn parse(value: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.name() == value)
    }

    pub fn severity(self) -> Severity {
        match self {
            Kind::Advice
            | Kind::Startup
            | Kind::DailySummary
            | Kind::TradeFill
            | Kind::LimitReached
            | Kind::StablecoinFlow => Severity::Info,
            Kind::MarketStale
            | Kind::HistoryIncomplete
            | Kind::StrategyError
            | Kind::StreamStopped
            | Kind::GapBackfill
            | Kind::DailyBarMissed
            | Kind::OrderBlocked => Severity::Warning,
            Kind::DraStateRestoreFailed
            | Kind::DraOrderUnresolved
            | Kind::TradeAlert
            | Kind::ExecutionLockLost
            | Kind::OrderStuck
            | Kind::OkxAccountUnavailable
            | Kind::BtcBalanceShort => Severity::Critical,
        }
    }

    /// How long a delivered notice keeps the same key quiet.
    fn cooldown(self) -> Duration {
        match self {
            Kind::MarketStale => Duration::hours(1),
            Kind::HistoryIncomplete | Kind::StrategyError => Duration::hours(4),
            // The key already names the day or the revision.
            Kind::Advice | Kind::DailySummary | Kind::DailyBarMissed | Kind::StablecoinFlow => {
                Duration::days(7)
            }
            // Checked every ten minutes while the row stays stuck.
            Kind::OrderStuck => Duration::hours(6),
            // The hourly lane would otherwise repeat one cause every hour.
            Kind::OrderBlocked | Kind::OkxAccountUnavailable | Kind::BtcBalanceShort => {
                Duration::hours(6)
            }
            Kind::LimitReached => Duration::days(7),
            Kind::Startup
            | Kind::DraStateRestoreFailed
            | Kind::DraOrderUnresolved
            | Kind::StreamStopped
            | Kind::GapBackfill
            | Kind::TradeFill
            | Kind::TradeAlert
            | Kind::ExecutionLockLost => Duration::zero(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

#[derive(Clone, Debug)]
pub struct Notice {
    pub kind: Kind,
    /// Two notices with one key are the same event.
    pub dedupe_key: String,
    pub text: String,
    pub created_at: DateTime<Utc>,
    /// A notice that is still unsent after this is dropped, not sent late.
    pub expires_at: Option<DateTime<Utc>>,
    /// A newer notice of the same group replaces the unsent older ones.
    pub group: Option<String>,
    /// Whatever the sender needs back once the notice is delivered.
    pub payload: Option<String>,
}

impl Notice {
    pub fn new(kind: Kind, key: impl Into<String>, text: String, now: DateTime<Utc>) -> Self {
        Notice {
            kind,
            dedupe_key: key.into(),
            text,
            created_at: now,
            expires_at: None,
            group: None,
            payload: None,
        }
    }
}

/// Which notices are let through.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    /// `false` when no channel is configured.
    pub channel_on: bool,
    pub disabled: BTreeSet<Kind>,
    /// Vacation mute: everything except critical.
    pub muted: bool,
}

impl Policy {
    fn refusal(&self, kind: Kind) -> Option<&'static str> {
        if !self.channel_on {
            Some("NO_CHANNEL")
        } else if self.disabled.contains(&kind) {
            Some("DISABLED")
        } else if self.muted && kind.severity() != Severity::Critical {
            Some("MUTED")
        } else {
            None
        }
    }
}

pub struct Notifier<C> {
    outbox: Outbox,
    channel: C,
    policy: Policy,
}

impl<C: Channel> Notifier<C> {
    /// Rows left in `SENDING` by a crash may or may not have arrived.
    pub fn new(
        outbox: Outbox,
        channel: C,
        policy: Policy,
        now: DateTime<Utc>,
    ) -> Result<Self, String> {
        let notifier = Notifier {
            outbox,
            channel,
            policy,
        };
        for record in notifier.outbox.in_status("SENDING")? {
            notifier.unanswered(&record, "stopped while sending", now)?;
        }
        Ok(notifier)
    }

    pub fn outbox(&self) -> &Outbox {
        &self.outbox
    }

    pub fn channel(&self) -> &C {
        &self.channel
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Records the notice and, if the policy allows, queues it. Returns the row that now
    /// stands for this event, which is an older one when the notice repeats it.
    pub fn submit(&self, notice: &Notice) -> Result<Record, String> {
        let now = notice.created_at;
        let previous = self.outbox.latest(&notice.dedupe_key)?;
        if let Some(record) = &previous {
            let repeated = match &record.status {
                Status::Queued | Status::Sending | Status::Retrying => true,
                // A refused message would be refused again, so it waits out the cooldown too.
                Status::Sent | Status::Unknown | Status::Failed => {
                    record.updated_at + notice.kind.cooldown() > now
                }
                Status::Suppressed => false,
            };
            if repeated {
                return Ok(record.clone());
            }
        }
        let refusal = self
            .policy
            .refusal(notice.kind)
            .or_else(|| (notice.text.chars().count() > MESSAGE_LIMIT).then_some("TOO_LONG"));
        if let Some(reason) = refusal {
            // One row per event and reason while the event keeps being submitted.
            if let Some(record) = previous {
                let quiet = notice.kind.cooldown().max(Duration::hours(1));
                if record.detail.as_deref() == Some(reason) && record.created_at + quiet > now {
                    return Ok(record);
                }
            }
            let status = if reason == "TOO_LONG" {
                Status::Failed
            } else {
                Status::Suppressed
            };
            return self.outbox.insert(notice, status, Some(reason));
        }
        if let Some(group) = &notice.group {
            self.outbox.supersede(group, now)?;
        }
        self.outbox.insert(notice, Status::Queued, None)
    }

    /// Drops the unsent notices of a group that no longer says anything true.
    pub fn cancel(&self, group: &str, now: DateTime<Utc>) -> Result<(), String> {
        self.outbox.supersede(group, now)
    }

    /// Sends the oldest due notice, critical ones first. `None` when nothing is due.
    pub async fn dispatch_one(&self, now: DateTime<Utc>) -> Result<Option<Record>, String> {
        loop {
            let Some(record) = self.outbox.due(now)? else {
                return Ok(None);
            };
            if record.expires_at.is_some_and(|at| at <= now) {
                self.outbox
                    .finish(record.id, Status::Suppressed, Some("EXPIRED"), None, now)?;
                continue;
            }
            self.outbox.sending(record.id, now)?;
            let attempts = record.attempts + 1;
            let text = if record.possibly_duplicate {
                format!("{DUPLICATE_MARK}{}", record.text)
            } else {
                record.text.clone()
            };
            match self.channel.send(&text).await {
                SendOutcome::Sent(message_id) => {
                    self.outbox
                        .finish(record.id, Status::Sent, None, Some(message_id), now)?
                }
                SendOutcome::RateLimited(seconds) => {
                    let next = now + Duration::seconds(seconds.max(1));
                    self.outbox.retry(record.id, "rate limited", next, now)?
                }
                SendOutcome::Transient(error) => {
                    if attempts >= MAX_ATTEMPTS && record.kind.severity() != Severity::Critical {
                        self.outbox
                            .finish(record.id, Status::Failed, Some(&error), None, now)?
                    } else {
                        self.outbox
                            .retry(record.id, &error, now + backoff(attempts), now)?
                    }
                }
                SendOutcome::Rejected(error) => {
                    self.outbox
                        .finish(record.id, Status::Failed, Some(&error), None, now)?
                }
                SendOutcome::Unknown(error) => self.unanswered(&record, &error, now)?,
            }
            return self.outbox.get(record.id).map(Some);
        }
    }

    /// The channel has no idempotency key: only a critical notice is worth sending twice.
    fn unanswered(&self, record: &Record, error: &str, now: DateTime<Utc>) -> Result<(), String> {
        if record.kind.severity() == Severity::Critical {
            self.outbox.retry_as_duplicate(
                record.id,
                error,
                now + backoff(record.attempts + 1),
                now,
            )
        } else {
            self.outbox
                .finish(record.id, Status::Unknown, Some(error), None, now)
        }
    }

    /// `false` while the channel is on and its latest delivery did not succeed.
    pub fn healthy(&self) -> bool {
        !self.policy.channel_on || self.outbox.last_delivery_ok().unwrap_or(false)
    }
}

/// 5 s, 10 s, 20 s … capped at 15 minutes.
fn backoff(attempts: u32) -> Duration {
    Duration::seconds((5i64 << attempts.saturating_sub(1).min(8)).min(900))
}
