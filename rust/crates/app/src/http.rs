//! Routes under `/api`: health, the internal reports and MCP. Anything else is refused,
//! as the Java security chain does.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use serde_json::{json, Value};

use crate::report::{catalog, grid, positions, situation};
use crate::text::compact;
use crate::{mcp, App};

const ACTUATOR: &str = "application/vnd.spring-boot.actuator.v3+json";
const MAX_BODY_BYTES: usize = 1_048_576;
const INTERNAL_KEY_HEADER: &str = "X-Internal-Api-Key";

pub fn router(app: Arc<App>) -> Router {
    Router::new().fallback(entry).with_state(app)
}

fn reply(status: StatusCode, content_type: &'static str, body: Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, content_type)],
        compact(&body),
    )
        .into_response()
}

/// `*` in a configured origin stands for any port.
fn origin_allowed(patterns: &[String], origin: &str) -> bool {
    patterns
        .iter()
        .any(|pattern| match pattern.split_once('*') {
            None => pattern == origin,
            Some((head, tail)) => {
                origin.len() >= head.len() + tail.len()
                    && origin.starts_with(head)
                    && origin.ends_with(tail)
                    && !origin[head.len()..origin.len() - tail.len()].contains('/')
            }
        })
}

fn same_origin(headers: &HeaderMap, origin: &str) -> bool {
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    origin
        .split_once("://")
        .is_some_and(|(_, authority)| Some(authority) == host)
}

async fn entry(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let origin = parts.headers.get(header::ORIGIN).cloned();
    let cross = origin
        .as_ref()
        .and_then(|v| v.to_str().ok())
        .filter(|origin| !same_origin(&parts.headers, origin));
    if let Some(value) = cross {
        if !origin_allowed(&app.config.cors_origins, value) {
            return (StatusCode::FORBIDDEN, "Invalid CORS request").into_response();
        }
    }
    let preflight = parts.method == Method::OPTIONS
        && parts
            .headers
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
    let mut response = if preflight {
        StatusCode::OK.into_response()
    } else {
        let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY_BYTES).await else {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        };
        route(
            &app,
            peer,
            &parts.method,
            parts.uri.path(),
            parts.uri.query(),
            &parts.headers,
            bytes,
        )
        .await
    };
    let is_cross = cross.is_some();
    let allowed = origin.clone().filter(|_| is_cross);
    if let Some(origin) = allowed {
        let headers = response.headers_mut();
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        if preflight {
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET,POST,PUT,DELETE,OPTIONS"),
            );
            if let Some(asked) = parts.headers.get(header::ACCESS_CONTROL_REQUEST_HEADERS) {
                headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, asked.clone());
            }
        }
    }
    response
}

async fn health(app: &App) -> Response {
    let up = app.db.ping().await.is_ok();
    let status = if up {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    reply(
        status,
        ACTUATOR,
        json!({"status": if up { "UP" } else { "DOWN" }, "groups": ["liveness", "readiness"]}),
    )
}

/// Only under live execution: down while this process does not hold the trading lock or
/// one of its market streams is out.
fn execution_health(up: bool) -> Response {
    let (status, state) = if up {
        (StatusCode::OK, "UP")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "DOWN")
    };
    reply(status, ACTUATOR, json!({"status": state}))
}

/// Separate from the overall health, so a Telegram outage never fails a deployment check.
fn notification_health(app: &App) -> Response {
    let up = app.notifier.as_ref().is_some_and(|n| n.healthy());
    let status = if up {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    reply(
        status,
        ACTUATOR,
        json!({"status": if up { "UP" } else { "DOWN" }}),
    )
}

async fn route(
    app: &App,
    peer: SocketAddr,
    method: &Method,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Bytes,
) -> Response {
    let Some(path) = path.strip_prefix("/api") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let get = method == Method::GET || method == Method::HEAD;
    if path == "/mcp" && method == Method::POST {
        return mcp::handle(app, headers, body).await;
    }
    if get {
        match path {
            "/actuator/health" => return health(app).await,
            "/actuator/health/liveness" | "/actuator/health/readiness" => {
                return reply(StatusCode::OK, ACTUATOR, json!({"status": "UP"}))
            }
            "/actuator/health/notifications" => return notification_health(app),
            "/actuator/health/execution" => {
                if let Some(health) = app.execution.get() {
                    return execution_health(health.is_up());
                }
            }
            "/actuator/info" => return reply(StatusCode::OK, ACTUATOR, json!({})),
            _ => {}
        }
        if let Some(report) = path.strip_prefix("/trading/internal/reports/") {
            return reports(app, report, query, headers).await;
        }
    }
    let guarded = path.starts_with("/actuator/prometheus") || path.starts_with("/actuator/metrics");
    if guarded && !peer.ip().is_loopback() && !mcp::dev_or_ops(app, mcp::bearer(headers)) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer realm=\"actuator\"")],
        )
            .into_response();
    }
    StatusCode::FORBIDDEN.into_response()
}

/// Decodes one `application/x-www-form-urlencoded` value.
fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| value.get(i + 1..i + 3))
            .flatten()
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parameter(query: Option<&str>, name: &str) -> Option<String> {
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| decode(value))
}

/// The detail types that only differ in which tool they read.
fn detail_type(value: Option<&str>) -> &'static str {
    let value = value.unwrap_or("").trim().to_lowercase().replace('-', "_");
    match value.as_str() {
        "position" | "positions" | "current_position" | "current_positions" => "current_position",
        "oco" | "oco_status" | "oco_health" | "trailing" | "trailing_status" | "trailing_stop" => {
            "safety"
        }
        _ => "full_summary",
    }
}

async fn safety_text(app: &App) -> Option<String> {
    positions::execution_safety(&app.db, &app.okx)
        .await
        .map_err(|error| tracing::warn!("[TradingReport] executionSafety unavailable: {error}"))
        .ok()
}

/// Positions, execution safety, catalog and grid; a source that fails is left empty.
async fn situation_sources(app: &App) -> [String; 4] {
    let inventory = positions::open_positions(&app.db, &app.okx)
        .await
        .unwrap_or_default();
    let safety = safety_text(app).await.unwrap_or_default();
    let strategies = catalog::catalog(&app.db, &app.config).await;
    let grids = grid::status(&app.okx, false).await.unwrap_or_default();
    [inventory, safety, strategies, grids]
}

/// The overview keeps going when one of its sources fails.
pub async fn current_situation(app: &App) -> String {
    let [inventory, safety, strategies, grids] = situation_sources(app).await;
    situation::format(&inventory, &safety, &strategies, &grids)
}

/// The same facts as a few lines for the daily notification.
pub async fn brief_situation(app: &App) -> Vec<String> {
    let [inventory, safety, strategies, grids] = situation_sources(app).await;
    situation::brief(&inventory, &safety, &strategies, &grids)
}

async fn reports(app: &App, report: &str, query: Option<&str>, headers: &HeaderMap) -> Response {
    let known = [
        "btc-order-advice",
        "current",
        "analysis",
        "weekly",
        "market-signal-risk/drilldown",
        "notifications",
    ];
    if !known.contains(&report) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let expected = &app.config.internal_api_key;
    let presented = headers.get(INTERNAL_KEY_HEADER).map(HeaderValue::as_bytes);
    let authorized = !expected.trim().is_empty()
        && presented
            .and_then(|key| std::str::from_utf8(key).ok())
            .is_some_and(|key| !key.trim().is_empty() && mcp::same_secret(expected, key));
    if !authorized {
        return reply(
            StatusCode::UNAUTHORIZED,
            "application/json",
            json!({"error": {"code": "INVALID_INTERNAL_API_KEY", "message": "Valid internal API key is required"}}),
        );
    }
    let ok = |body: Value| reply(StatusCode::OK, "application/json", body);
    let content = |kind: &str, text: String| ok(json!({"type": kind, "content": text}));
    // A failure inside a report ends in the denied error page, as in Java.
    let refused = |error: String| {
        tracing::error!("[TradingReport] {report}: {error}");
        StatusCode::FORBIDDEN.into_response()
    };
    match report {
        "btc-order-advice" => match app.advice.current(&app.db, &app.okx).await {
            Ok(view) => ok(view.json()),
            Err(error) => refused(error),
        },
        "analysis" => match app.advice.current(&app.db, &app.okx).await {
            Ok(view) => content("analysis", view.message()),
            Err(error) => refused(error),
        },
        "notifications" => match crate::notify::status(app.notifier.as_ref()) {
            Ok(status) => ok(status),
            Err(error) => refused(error),
        },
        "current" => content("current", current_situation(app).await),
        "weekly" => content(
            "weekly",
            format!(
                "Legacy AI/ML weekly trading report retired.\n{}",
                catalog::catalog(&app.db, &app.config).await
            ),
        ),
        _ => {
            if parameter(query, "hours").is_some_and(|v| !v.is_empty() && v.parse::<i32>().is_err())
                || parameter(query, "limit")
                    .is_some_and(|v| !v.is_empty() && v.parse::<i32>().is_err())
            {
                return StatusCode::FORBIDDEN.into_response();
            }
            let text = match detail_type(parameter(query, "detailType").as_deref()) {
                "current_position" => positions::open_positions(&app.db, &app.okx)
                    .await
                    .map_err(|e| e.to_string()),
                kind => match safety_text(app).await {
                    None => Err("executionSafety unavailable".to_string()),
                    Some(safety) if kind == "safety" => Ok(safety),
                    Some(safety) => Ok(format!("{safety}\n\n{}", catalog::owner_509(&app.config))),
                },
            };
            match text {
                Ok(text) => content("market_signal_risk_drilldown", text),
                Err(error) => refused(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_configured_origins_pass() {
        let patterns = [
            "http://localhost:*".to_string(),
            "https://app.example".to_string(),
        ];
        assert!(origin_allowed(&patterns, "http://localhost:3000"));
        assert!(origin_allowed(&patterns, "https://app.example"));
        assert!(!origin_allowed(&patterns, "http://localhost.evil:1"));
        assert!(!origin_allowed(&patterns, "https://app.example.evil"));
    }
}
