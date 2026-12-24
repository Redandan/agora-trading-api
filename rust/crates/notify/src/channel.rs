//! Where a message goes. Telegram has no idempotency key, so the outcome says whether
//! the message certainly did not arrive or may have.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    /// The message id the channel returned.
    Sent(i64),
    /// Try again after this many seconds.
    RateLimited(i64),
    /// Not delivered; worth another try.
    Transient(String),
    /// Not delivered and never will be as it is.
    Rejected(String),
    /// The request left and no usable answer came back.
    Unknown(String),
}

pub trait Channel {
    fn send(&self, text: &str) -> impl Future<Output = SendOutcome> + Send;
}

/// Answers from a script and keeps what it was asked to send. It opens no connection.
#[derive(Default)]
pub struct FakeChannel {
    script: Mutex<VecDeque<SendOutcome>>,
    sent: Mutex<Vec<String>>,
}

impl FakeChannel {
    /// Once the script runs out every send succeeds.
    pub fn answering(script: impl IntoIterator<Item = SendOutcome>) -> Self {
        FakeChannel {
            script: Mutex::new(script.into_iter().collect()),
            sent: Mutex::default(),
        }
    }

    pub fn messages(&self) -> Vec<String> {
        self.sent.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl Channel for FakeChannel {
    async fn send(&self, text: &str) -> SendOutcome {
        let number = self.sent.lock().map_or(0, |mut sent| {
            sent.push(text.to_string());
            sent.len()
        });
        self.script
            .lock()
            .ok()
            .and_then(|mut script| script.pop_front())
            .unwrap_or(SendOutcome::Sent(number as i64))
    }
}

/// `sendMessage` of the Bot API. The token is part of the URL, so no error keeps the URL.
pub struct Telegram {
    client: reqwest::Client,
    url: String,
    chat_id: String,
}

impl Telegram {
    pub fn new(
        base_url: &str,
        token: &str,
        chat_id: &str,
        timeout: Duration,
    ) -> Result<Self, String> {
        if token.trim().is_empty() || chat_id.trim().is_empty() {
            return Err("Telegram token and channel id are required".into());
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            // Shorter than the whole request, so a connection that never opens is known
            // not to have delivered anything.
            .connect_timeout(timeout * 2 / 3)
            .build()
            .map_err(|e| e.without_url().to_string())?;
        Ok(Telegram {
            client,
            url: format!("{}/bot{token}/sendMessage", base_url.trim_end_matches('/')),
            chat_id: chat_id.to_string(),
        })
    }
}

fn failure(error: reqwest::Error) -> SendOutcome {
    let connected = !error.is_connect() && !error.is_builder();
    let text = error.without_url().to_string();
    if connected {
        SendOutcome::Unknown(text)
    } else {
        SendOutcome::Transient(text)
    }
}

fn outcome(status: u16, body: &str) -> SendOutcome {
    let node: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let description = node["description"].as_str().unwrap_or("no description");
    match status {
        200..=299 => match node["result"]["message_id"].as_i64() {
            Some(id) if node["ok"] == true => SendOutcome::Sent(id),
            _ => SendOutcome::Unknown(format!("HTTP {status} without a receipt")),
        },
        429 => SendOutcome::RateLimited(node["parameters"]["retry_after"].as_i64().unwrap_or(30)),
        500..=599 => SendOutcome::Transient(format!("HTTP {status}: {description}")),
        _ => SendOutcome::Rejected(format!("HTTP {status}: {description}")),
    }
}

impl Channel for Telegram {
    async fn send(&self, text: &str) -> SendOutcome {
        let request = self
            .client
            .post(&self.url)
            .header("Content-Type", "application/json")
            .body(json!({"chat_id": self.chat_id, "text": text}).to_string());
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => return failure(error),
        };
        let status = response.status().as_u16();
        match response.text().await {
            Ok(body) => outcome(status, &body),
            Err(error) => SendOutcome::Unknown(error.without_url().to_string()),
        }
    }
}
