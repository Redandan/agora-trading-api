//! `POST /api/mcp`: the Bearer filter (`McpApiKeyFilter`) and the JSON-RPC methods
//! (`McpStreamableHttpController`).

use axum::body::Bytes;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use agora_adapters::okx::as_text;

use crate::report::{account, catalog, grid, positions};
use crate::text::{compact, pretty};
use crate::App;

/// Build version of the service this replaces; part of the registry fingerprint.
pub const SERVER_VERSION: &str = "1.0-SNAPSHOT";
const PROTOCOL: &str = "2025-03-26";
const MAX_BODY_BYTES: usize = 1_048_576;

/// The tool definitions exactly as the Java service advertises them.
pub fn definitions() -> Vec<Value> {
    serde_json::from_str(include_str!("tools.json")).expect("tools.json is part of the build")
}

fn names() -> Vec<String> {
    let mut names: Vec<String> = definitions()
        .iter()
        .map(|tool| as_text(&tool["name"]))
        .collect();
    names.sort();
    names
}

fn names_hash() -> String {
    Sha256::digest(names().join("\n").as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn version_info(app: &App) -> Value {
    let count = names().len();
    let hash = names_hash();
    json!({
        "transportProtocolVersion": PROTOCOL,
        "serverVersion": SERVER_VERSION,
        "gitCommit": app.config.git_commit,
        "startedAt": app.started_at,
        "toolCount": count,
        "resourceCount": count + 1,
        "resourceNamesHash": hash,
        "registryVersion": format!("{SERVER_VERSION}:{count}:{}", &hash[..12]),
    })
}

fn registry_version_tool(app: &App) -> Value {
    let count = names().len();
    let hash = names_hash();
    let commit = &app.config.git_commit;
    json!({
        "boundary": "READ_ONLY; no trading/OCO/strategy/grid/fund/Earn behavior changed.",
        "transportProtocolVersion": PROTOCOL,
        "serverVersion": SERVER_VERSION,
        "gitCommit": commit,
        "gitCommitSource": if commit == "unknown" { "UNKNOWN" } else { "STARTUP_BUILD_OR_DEPLOYMENT_METADATA" },
        "startedAt": app.started_at,
        "toolCount": count,
        "resourceCount": count + 1,
        "resourceNamesHash": hash,
        "registryVersion": format!("{SERVER_VERSION}:{count}:{}", &hash[..12]),
        "versionResourceUri": "mcp://version",
        "callableToolName": "getMcpRegistryVersion",
    })
}

enum Failure {
    InvalidParams(String),
    Internal(String),
}

/// The two Donchian tools keep their names; the lane itself is not ported.
fn donchian_disabled(tool: &str) -> String {
    pretty(&json!({
        "tool": tool,
        "policyMode": "BTC_DONCHIAN_20D_10D_V1",
        "status": "DISABLED_NOT_PORTED",
        "message": "Donchian SHADOW 已停用，本服務不提供此報告",
        "orderSent": false,
    }))
}

/// The text of one tool result. Every tool except the registry one returns a Java `String`,
/// which the client receives JSON-encoded a second time.
async fn call_tool(app: &App, name: &str, arguments: &Value) -> Result<String, Failure> {
    let internal = |error: &dyn std::fmt::Display| Failure::Internal(error.to_string());
    let text = match name {
        "getMcpRegistryVersion" => return Ok(compact(&registry_version_tool(app))),
        "getOwner509RuntimeStatus" => catalog::owner_509(&app.config),
        "getStrategyRuntimeCatalog" => catalog::catalog(&app.db, &app.config).await,
        "getOpenSpotPositions" => positions::open_positions(&app.db, &app.okx)
            .await
            .map_err(|e| internal(&e))?,
        "getExecutionSafetyStatus" => positions::execution_safety(&app.db, &app.okx)
            .await
            .map_err(|e| internal(&e))?,
        "getExchangeAccountSafetySnapshot" => account::snapshot(&app.okx).await,
        "getOkxNativeSpotGridStatus" => {
            let history = match &arguments["includeHistory"] {
                Value::Null => true,
                Value::Bool(flag) => *flag,
                Value::String(text) if text == "true" || text == "false" => text == "true",
                _ => {
                    return Err(Failure::InvalidParams(
                        "includeHistory must be a boolean".into(),
                    ))
                }
            };
            grid::status(&app.okx, history)
                .await
                .map_err(|e| internal(&e))?
        }
        "getOkxNativeSpotGridAcceptanceEvidence" => {
            let algo_id = as_text(&arguments["algoId"]);
            if algo_id.is_empty() || !algo_id.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Failure::InvalidParams(
                    "algoId must contain digits only".into(),
                ));
            }
            grid::evidence(&app.okx, &algo_id)
                .await
                .map_err(|e| internal(&e))?
        }
        "analyzeBtcDonchianShadowGoldenParity" | "getBtcDonchianShadowReadiness" => {
            donchian_disabled(name)
        }
        other => return Err(Failure::InvalidParams(format!("Unknown tool: {other}"))),
    };
    Ok(Value::from(text).to_string())
}

fn resources() -> Vec<Value> {
    let mut resources = vec![json!({
        "uri": "mcp://version",
        "name": "mcpVersion",
        "description": "MCP server and callable resource registry version fingerprint",
        "mimeType": "application/json",
    })];
    resources.extend(definitions().iter().map(|tool| {
        let name = as_text(&tool["name"]);
        json!({
            "uri": format!("tool://{name}"),
            "name": name,
            "description": tool["description"],
            "mimeType": "application/json",
        })
    }));
    resources
}

fn params(body: &Value) -> Result<&Value, Failure> {
    match &body["params"] {
        Value::Null => Err(Failure::InvalidParams("Missing params".into())),
        node @ Value::Object(_) => Ok(node),
        _ => Err(Failure::Internal("params must be an object".into())),
    }
}

fn read_resource(app: &App, body: &Value) -> Result<Value, Failure> {
    let uri = params(body)?
        .get("uri")
        .map_or_else(String::new, |v| match v {
            Value::Null => "null".to_string(),
            other => as_text(other),
        });
    let not_found = || Failure::InvalidParams(format!("Resource not found: {uri}"));
    let text = if uri == "mcp://version" {
        version_info(app).to_string()
    } else {
        let name = uri.strip_prefix("tool://").ok_or_else(not_found)?;
        definitions()
            .into_iter()
            .find(|tool| tool["name"] == name)
            .ok_or_else(not_found)?
            .to_string()
    };
    Ok(json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": text}]}))
}

async fn dispatch(app: &App, method: &str, body: &Value) -> Result<Option<Value>, Failure> {
    let result = match method {
        "initialize" => json!({
            "protocolVersion": PROTOCOL,
            "serverInfo": {"name": "agora-trading", "version": SERVER_VERSION},
            "mcpVersion": version_info(app),
            "capabilities": {
                "tools": {},
                "auth": {
                    "mode": "BEARER_API_KEY",
                    "scheme": "Bearer",
                    "requiresPlan": false,
                    "unannotatedToolPolicy": "DENY",
                    "nonToolMethodPolicy": "DEV_OR_OPS_KEY_REQUIRED",
                    "supportedLevels": ["OPS", "DEV", "LOCAL_ONLY"],
                },
            },
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": definitions()}),
        "resources/list" => json!({"resources": resources()}),
        "resources/read" => read_resource(app, body)?,
        "tools/call" => {
            let params = params(body)?;
            let name = match &params["name"] {
                Value::String(name) if !name.trim().is_empty() => name,
                Value::String(_) | Value::Null => {
                    return Err(Failure::InvalidParams("Missing tool name".into()))
                }
                _ => return Err(Failure::Internal("name must be a string".into())),
            };
            let arguments = match &params["arguments"] {
                node @ (Value::Null | Value::Object(_)) => node,
                _ => {
                    return Err(Failure::InvalidParams(
                        "Tool arguments must be an object".into(),
                    ))
                }
            };
            let text = call_tool(app, name, arguments).await?;
            json!({"content": [{"type": "text", "text": text}], "isError": false})
        }
        _ => return Ok(None),
    };
    Ok(Some(result))
}

fn json_response(status: StatusCode, content_type: &'static str, body: &Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, content_type)],
        compact(body),
    )
        .into_response()
}

fn refused(message: String) -> Response {
    json_response(
        StatusCode::FORBIDDEN,
        "application/json;charset=UTF-8",
        &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32001, "message": message}}),
    )
}

/// The token of an `Authorization: Bearer` header.
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ")?.trim();
    (!token.is_empty()).then_some(token)
}

/// Compares without leaking the position of the first difference.
pub fn same_secret(expected: &str, actual: &str) -> bool {
    expected.len() == actual.len()
        && expected
            .bytes()
            .zip(actual.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            == 0
}

pub fn dev_or_ops(app: &App, token: Option<&str>) -> bool {
    token.is_some_and(|token| {
        [&app.config.mcp_dev_key, &app.config.mcp_ops_key]
            .iter()
            .any(|key| !key.trim().is_empty() && same_secret(key, token))
    })
}

/// Every advertised tool requires OPS, which a DEV key also satisfies.
fn authorize(app: &App, headers: &HeaderMap, body: &Value) -> Option<Response> {
    let token = bearer(headers);
    let tool = (body["method"] == "tools/call")
        .then(|| &body["params"]["name"])
        .filter(|name| !name.is_null());
    if let Some(name) = tool {
        let name = as_text(name);
        if !names().contains(&name) {
            return Some(refused(format!(
                "Unauthorized: DENY_UNANNOTATED Bearer authorization required for tool '{name}'"
            )));
        }
        if !dev_or_ops(app, token) {
            return Some(refused(format!(
                "Unauthorized: OPS Bearer authorization required for tool '{name}'"
            )));
        }
    } else if !dev_or_ops(app, token) {
        let method = match as_text(&body["method"]) {
            method if method.trim().is_empty() => "unknown".to_string(),
            method => method,
        };
        return Some(refused(format!(
            "Unauthorized: DEV or OPS Bearer authorization required for MCP method '{method}'"
        )));
    }
    None
}

pub async fn handle(app: &App, headers: &HeaderMap, bytes: Bytes) -> Response {
    if bytes.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if let Some(response) = authorize(app, headers, &body) {
        return response;
    }
    // A body Spring cannot bind ends in the denied error page: 403 without content.
    let json_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
        });
    let method = match &body["method"] {
        Value::String(method) => Some(method.as_str()),
        Value::Null => Some(""),
        _ => None,
    };
    let (Some(method), true) = (method, json_type && body.is_object()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let id = body["id"].clone();
    let ok = |value: Value| json_response(StatusCode::OK, "application/json", &value);
    if method == "notifications/initialized" || method == "notifications/cancelled" {
        return ok(json!({}));
    }
    let error = |code: i64, message: String| {
        ok(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
    };
    match dispatch(app, method, &body).await {
        Ok(Some(result)) => ok(json!({"jsonrpc": "2.0", "id": id, "result": result})),
        Ok(None) => error(-32601, format!("Method not found: {method}")),
        Err(Failure::InvalidParams(message)) => error(-32602, message),
        Err(Failure::Internal(message)) => {
            tracing::error!("[McpHttp] method={method}: {message}");
            error(-32603, format!("Internal error: {message}"))
        }
    }
}
