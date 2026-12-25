//! The one-page Chinese strategy overview (`TradingSituationFormatter`), built from the
//! texts of the other reports.

use std::collections::HashMap;

use agora_adapters::okx::as_text;
use agora_core::dec::{Dec, Rounding};
use agora_core::time;
use chrono::{DateTime, TimeDelta};
use serde_json::Value;

const DRA: &str = "BTC_DAILY_REVERSAL_ACCUMULATION_V1@v1";
const TV: &str = "TV_BTC_DAILY_SCORE_BUY_AUTO_EXIT_V2@v2";
const DONCHIAN: &str = "BTC_DONCHIAN_20D_10D_V1@v1";
const UNKNOWN: &str = "待確認";

type Fields = HashMap<String, String>;

fn java_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r')
}

/// Every `name=value` pair, as the Java pattern `([A-Za-z][A-Za-z0-9]*)=([^\s]+)` finds them.
fn fields(text: &str) -> Fields {
    let mut out = Fields::new();
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(offset) = text[from..].find('=') {
        let equals = from + offset;
        let mut start = equals;
        while start > from && bytes[start - 1].is_ascii_alphanumeric() {
            start -= 1;
        }
        while start < equals && !bytes[start].is_ascii_alphabetic() {
            start += 1;
        }
        let rest = &text[equals + 1..];
        let end = rest.find(java_space).unwrap_or(rest.len());
        if start < equals && end > 0 {
            out.insert(text[start..equals].to_string(), rest[..end].to_string());
            from = equals + 1 + end;
        } else {
            from = equals + 1;
        }
    }
    out
}

fn json_after(raw: &str, marker: &str) -> Value {
    raw.find(marker)
        .and_then(|at| {
            serde_json::Deserializer::from_str(&raw[at + marker.len()..])
                .into_iter::<Value>()
                .next()?
                .ok()
        })
        .map_or(Value::Null, crate::text::as_doubles)
}

fn parse(text: &str) -> Option<Dec> {
    Dec::parse(text)
}

fn field(row: &Fields, key: &str) -> Option<Dec> {
    row.get(key).and_then(|v| parse(v))
}

fn node_number(node: &Value) -> Option<Dec> {
    parse(&as_text(node))
}

/// `String.format(Locale.ROOT, "%,.Nf", n)`.
fn money(value: Option<&Dec>, scale: i64) -> String {
    let Some(value) = value else {
        return UNKNOWN.into();
    };
    let text = value.set_scale(scale, Rounding::HalfUp).to_plain_string();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text.as_str()),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let mut grouped = String::new();
    for (i, digit) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    if fraction.is_empty() {
        format!("{sign}{grouped}")
    } else {
        format!("{sign}{grouped}.{fraction}")
    }
}

fn signed(value: Option<&Dec>, scale: i64) -> String {
    match value {
        None => UNKNOWN.into(),
        Some(v) if v.signum() > 0 => format!("+{}", money(Some(v), scale)),
        Some(v) => money(Some(v), scale),
    }
}

fn plain(value: Option<&Dec>) -> String {
    value.map_or_else(
        || UNKNOWN.into(),
        |v| v.strip_trailing_zeros().to_plain_string(),
    )
}

/// A UTC timestamp shown in Taiwan time.
fn taipei(utc: Option<&str>) -> String {
    utc.filter(|t| !t.trim().is_empty())
        .and_then(|t| {
            if t.ends_with('Z') {
                Some(DateTime::parse_from_rfc3339(t).ok()?.naive_utc())
            } else {
                time::parse(t)
            }
        })
        .and_then(|at| at.checked_add_signed(TimeDelta::hours(8)))
        .map_or_else(|| UNKNOWN.into(), |at| at.format("%m-%d %H:%M").to_string())
}

fn lane<'a>(observations: &'a Value, contract: &str) -> &'a Value {
    observations["strategies"]
        .as_array()
        .and_then(|lanes| lanes.iter().find(|l| as_text(&l["contract"]) == contract))
        .unwrap_or(&Value::Null)
}

fn raw_mode(catalog: &str, contract: &str) -> String {
    let prefix = format!("- {contract} ");
    catalog
        .lines()
        .find(|line| line.starts_with(&prefix))
        .and_then(|line| fields(line).remove("mode"))
        .unwrap_or_default()
}

fn mode(catalog: &str, contract: &str) -> &'static str {
    match raw_mode(catalog, contract).as_str() {
        "LIVE" => "實盤",
        "SHADOW" => "模擬觀察",
        "PAPER" => "模擬交易",
        "OFF" => "已停用",
        "ARCHIVED" => "已封存",
        _ => "模式待確認",
    }
}

fn safety(raw: &str) -> &'static str {
    let f = fields(raw);
    let is = |key: &str, value: &str| f.get(key).is_some_and(|v| v == value);
    if is("status", "OK") && (is("issues", "0") || is("openPositions", "0")) {
        "執行檢查：未發現待處理異常（不代表沒有投資風險）"
    } else if is("status", "REVIEW") {
        "執行檢查：有待處理異常，請查看訂單／持倉明細"
    } else {
        "執行檢查：資料未取得"
    }
}

fn append_position(out: &mut String, rows: &[&Fields], complete: bool) {
    if !complete {
        out.push_str("\n持倉與浮盈虧：資料未完整取得");
        return;
    }
    out.push_str(&format!("\n持倉：{} 筆", rows.len()));
    if rows.is_empty() {
        return;
    }
    let sum = |key: &str| {
        rows.iter()
            .try_fold(Dec::zero(), |total, row| Some(total.add(&field(row, key)?)))
    };
    let unresolved = rows
        .iter()
        .any(|r| r.get("executionUnresolved").is_none_or(|v| v != "false"));
    let pnl = sum("grossUnrealizedPnl").filter(|_| !unresolved);
    let cost = sum("entryCost");
    out.push_str(&format!("｜浮盈虧：{} USDT", signed(pnl.as_ref(), 4)));
    if let Some((pnl, cost)) = pnl.zip(cost).filter(|(_, c)| c.signum() > 0) {
        let percent = pnl.mul(&Dec::int(100)).div(&cost, 4, Rounding::HalfUp);
        out.push_str(&format!("（{}%）", signed(percent.as_ref(), 2)));
    }
}

fn append_realized(out: &mut String, report: &str, owner: &str) {
    let range = report
        .find("\ncumulative:\n")
        .zip(report.find("\ncumulativeSummary "));
    let Some((start, end)) = range.filter(|(start, end)| end > start) else {
        out.push_str("\n已實現損益：資料不足");
        return;
    };
    let record = report[start..end]
        .lines()
        .filter(|line| line.starts_with("- owner="))
        .map(fields)
        .find(|row| row.get("owner").is_some_and(|v| v == owner));
    let Some(row) = record else {
        out.push_str("\n已實現損益：尚無平倉紀錄");
        return;
    };
    let closed = field(&row, "closedLots");
    let exact = field(&row, "exactNetLots");
    let all_exact = closed.as_ref().is_some_and(|c| c.signum() > 0)
        && closed == exact
        && field(&row, "exactNetRealizedPnl").is_some();
    let (label, key) = if all_exact {
        ("\n已核對淨利：", "exactNetRealizedPnl")
    } else {
        ("\n已記錄平倉損益：", "recordedRealizedPnl")
    };
    out.push_str(&format!(
        "{label}{} USDT",
        signed(field(&row, key).as_ref(), 4)
    ));
    if !all_exact {
        out.push_str("（費用或成交憑證未完整核對）");
    }
}

fn fresh_decision(lane: &Value) -> bool {
    as_text(&lane["observationStatus"]) == "AVAILABLE"
        && as_text(&lane["marketDataStatus"]) == "CURRENT"
        && as_text(&lane["decisionEvidenceStatus"]) == "OBSERVED"
        && lane["decisionMatchesLatestClosedBar"].as_bool() == Some(true)
}

fn append_freshness(out: &mut String, lane: &Value) {
    let status = match as_text(&lane["marketDataStatus"]).as_str() {
        "CURRENT" => "已更新",
        "STALE" => "已過期，勿當作即時判斷",
        _ => "未確認",
    };
    let close = as_text(&lane["latestClosedBarUtc"]);
    out.push_str(&format!(
        "\n行情資料：{status}｜收盤 {}",
        taipei(Some(&close))
    ));
    if !fresh_decision(lane) {
        out.push_str("\n決策證據：不足或未對應最新收盤，不能判定本輪動作");
    }
}

struct Sources<'a> {
    rows: Vec<Fields>,
    inventory_complete: bool,
    positions: &'a str,
    catalog: &'a str,
    observations: Value,
}

fn append_lane(
    out: &mut String,
    s: &Sources,
    name: &str,
    contract: &str,
    state: &str,
    owner: &str,
) {
    let lane = lane(&s.observations, contract);
    out.push_str(&format!("\n\n{name}｜{}", mode(s.catalog, contract)));
    let key = if contract == DRA {
        "draExecutionArmed"
    } else {
        "owner509ExecutionArmed"
    };
    let armed = match fields(s.catalog).get(key).map(String::as_str) {
        Some("true") => "已啟用",
        Some("false") => "未啟用",
        _ => UNKNOWN,
    };
    out.push_str(&format!("\n新買入開關：{armed}"));
    let owned: Vec<&Fields> = s
        .rows
        .iter()
        .filter(|r| r.get("managementState").is_some_and(|v| v == state))
        .collect();
    append_position(out, &owned, s.inventory_complete);
    if as_text(&lane["observationStatus"]) == "AVAILABLE" {
        out.push_str(&format!(
            "\n記錄投入／額度：{} / {} USDT",
            money(node_number(&lane["recordedOpenCostUsdt"]).as_ref(), 2),
            money(node_number(&lane["configuredExposureCapUsdt"]).as_ref(), 2)
        ));
        if let Some(age) =
            node_number(&lane["oldestOpenRecordAgeHours"]).filter(|_| !owned.is_empty())
        {
            let days = age.div(&Dec::int(24), 1, Rounding::HalfUp);
            out.push_str(&format!("｜最久約 {} 天", money(days.as_ref(), 1)));
        }
    }
    append_realized(out, s.positions, owner);
    append_freshness(out, lane);
    if contract == DRA && fresh_decision(lane) {
        let candidate = lane["lastLiveEntryEvaluation"]["candidate"].as_bool();
        if as_text(&lane["entryDecision"]["stage"]) == "WAITING_FOR_UTC_DAILY_CLOSE" {
            out.push_str("\n最新評估：等待下一次日線收盤確認");
        } else if candidate == Some(false) {
            out.push_str("\n最新評估：本輪沒有新買入候選");
        }
    }
    if !owned.is_empty() {
        out.push_str(if contract == DRA {
            "\n出場規則：每小時評估，預估淨報酬達 +5% 時嘗試賣出"
        } else {
            "\n出場規則：每日收盤評估，預估淨報酬達 +5% 時嘗試賣出"
        });
        out.push_str("；無自動止損或持倉期限");
    }
}

fn append_grid(out: &mut String, grid: &Value) {
    out.push_str("\n\nOKX 現貨網格｜實盤");
    let active = grid["active"].as_array();
    let Some(active) = active.filter(|a| grid["activeCount"].as_u64() == Some(a.len() as u64))
    else {
        out.push_str("\n資料未取得，無法判定運行狀態或損益");
        return;
    };
    if active.is_empty() {
        out.push_str("\n目前沒有運行中的網格");
        return;
    }
    for (shown, bot) in active.iter().enumerate() {
        if shown == 3 {
            out.push_str("\n另有網格未展開，請查看明細");
            break;
        }
        let range = grid["rangeObservations"]
            .as_array()
            .and_then(|list| {
                list.iter()
                    .find(|r| as_text(&r["algoId"]) == as_text(&bot["algoId"]))
            })
            .unwrap_or(&Value::Null);
        let state = if as_text(&bot["state"]) == "running" {
            "運行中"
        } else {
            "狀態待確認"
        };
        let range_status = match as_text(&range["rangeStatus"]).as_str() {
            "WITHIN_RANGE" => "價格在區間內",
            "BELOW_RANGE" => "價格低於下界，需檢視",
            "ABOVE_RANGE" => "價格高於上界，需檢視",
            _ => "區間狀態待確認",
        };
        let or_unknown = |node: &Value, fallback: &str| {
            if node.is_null() {
                fallback.to_string()
            } else {
                as_text(node)
            }
        };
        let number = |key: &str| node_number(&bot[key]);
        out.push_str(&format!(
            "\n{}｜{state}，{range_status}\n投入：{} USDT｜配對次數：{}\n區間：{}–{}｜{} 格\n總損益：{} USDT\n配對收益：{}｜浮動損益：{} USDT\n網格編號：{}",
            or_unknown(&bot["instId"], "交易對待確認"),
            money(number("investment").as_ref(), 2),
            plain(number("arbitrageNum").as_ref()),
            money(number("minPx").as_ref(), 0),
            money(number("maxPx").as_ref(), 0),
            plain(number("gridNum").as_ref()),
            signed(number("totalPnl").as_ref(), 4),
            signed(number("gridProfit").as_ref(), 4),
            signed(number("floatProfit").as_ref(), 4),
            or_unknown(&bot["algoId"], UNKNOWN),
        ));
    }
}

/// The inventory header and the rows and texts the sections are built from.
fn read<'a>(positions: &'a str, catalog: &'a str) -> (Fields, Sources<'a>) {
    let inventory = positions.split("\n\n").next().unwrap_or("");
    let header = fields(inventory);
    let rows: Vec<Fields> = inventory
        .lines()
        .filter(|line| line.starts_with("- id="))
        .map(fields)
        .collect();
    let sources = Sources {
        inventory_complete: field(&header, "count")
            .is_some_and(|count| count.compare(&Dec::int(rows.len() as i64)).is_eq()),
        rows,
        positions,
        catalog,
        observations: json_after(catalog, "STRATEGY_RUNTIME_OBSERVATIONS\n"),
    };
    (header, sources)
}

/// `N 筆 pnl USDT（percent%）` for the lots in one management state.
fn brief_position(rows: &[&Fields]) -> String {
    if rows.is_empty() {
        return "無持倉".into();
    }
    let sum = |key: &str| {
        rows.iter()
            .try_fold(Dec::zero(), |total, row| Some(total.add(&field(row, key)?)))
    };
    let unresolved = rows
        .iter()
        .any(|r| r.get("executionUnresolved").is_none_or(|v| v != "false"));
    let Some(pnl) = sum("grossUnrealizedPnl").filter(|_| !unresolved) else {
        return format!("{} 筆，浮盈虧待確認", rows.len());
    };
    let percent = sum("entryCost")
        .filter(|cost| cost.signum() > 0)
        .and_then(|cost| pnl.mul(&Dec::int(100)).div(&cost, 4, Rounding::HalfUp))
        .map_or_else(String::new, |p| format!("（{}%）", signed(Some(&p), 1)));
    format!("{} 筆 {} USDT{percent}", rows.len(), signed(Some(&pnl), 2))
}

/// What needs a look, then one line of figures per holding. Nothing that reads the same
/// every day.
pub fn brief(positions: &str, safety_report: &str, catalog: &str, grid: &str) -> Vec<String> {
    let (_, sources) = read(positions, catalog);
    let mut notes = Vec::new();
    let mut figures = Vec::new();
    let safety = safety(safety_report);
    if safety.contains("有待處理異常") {
        notes.push("有待處理的訂單或持倉異常".to_string());
    } else if safety.contains("資料未取得") {
        notes.push("執行檢查資料未取得".to_string());
    }
    if !sources.inventory_complete {
        notes.push("持倉資料未完整取得".to_string());
    }
    let state = |row: &Fields| row.get("managementState").cloned().unwrap_or_default();
    let owned = |states: &[&str]| -> Vec<&Fields> {
        sources
            .rows
            .iter()
            .filter(|r| states.contains(&state(r).as_str()))
            .collect()
    };
    let switches = fields(catalog);
    for (name, contract, held, armed) in [
        ("509", TV, "TV509_OWNED", "owner509ExecutionArmed"),
        ("DRA", DRA, "DRA_V1_OWNED", "draExecutionArmed"),
    ] {
        let running = mode(catalog, contract);
        if running != "實盤" {
            notes.push(format!("{name} 目前是{running}"));
        }
        if switches.get(armed).is_none_or(|v| v != "true") {
            notes.push(format!("{name} 新買入未啟用"));
        }
        if as_text(&lane(&sources.observations, contract)["marketDataStatus"]) != "CURRENT" {
            notes.push(format!("{name} 行情未更新"));
        }
        if sources.inventory_complete {
            figures.push(format!("{name}：{}", brief_position(&owned(&[held]))));
        }
    }
    let legacy = owned(&["ADOPTED_FROM_OCO", "NATIVE_BTC_BASE"]);
    if sources.inventory_complete && !legacy.is_empty() {
        figures.push(format!("舊持倉：{}", brief_position(&legacy)));
    }
    let known = [
        "TV509_OWNED",
        "DRA_V1_OWNED",
        "ADOPTED_FROM_OCO",
        "NATIVE_BTC_BASE",
    ];
    let other = sources.rows.len() - owned(&known).len();
    if other > 0 {
        notes.push(format!("另有 {other} 筆待核對持倉"));
    }
    brief_grid(&json_after(grid, ""), &mut notes, &mut figures);
    notes
        .into_iter()
        .map(|note| format!("注意：{note}"))
        .chain(figures)
        .collect()
}

fn brief_grid(grid: &Value, notes: &mut Vec<String>, figures: &mut Vec<String>) {
    let active = grid["active"].as_array();
    let Some(active) = active.filter(|a| grid["activeCount"].as_u64() == Some(a.len() as u64))
    else {
        notes.push("網格資料未取得".into());
        return;
    };
    if active.is_empty() {
        figures.push("網格：沒有運行中".into());
        return;
    }
    for bot in active.iter().take(3) {
        let range = grid["rangeObservations"]
            .as_array()
            .and_then(|list| {
                list.iter()
                    .find(|r| as_text(&r["algoId"]) == as_text(&bot["algoId"]))
            })
            .unwrap_or(&Value::Null);
        let bound = |key: &str| money(node_number(&bot[key]).as_ref(), 0);
        if as_text(&bot["state"]) != "running" {
            notes.push("網格狀態待確認".into());
        }
        match as_text(&range["rangeStatus"]).as_str() {
            "WITHIN_RANGE" => {}
            "BELOW_RANGE" => notes.push(format!("網格價格低於下界 {}", bound("minPx"))),
            "ABOVE_RANGE" => notes.push(format!("網格價格高於上界 {}", bound("maxPx"))),
            _ => notes.push("網格區間狀態待確認".into()),
        }
        figures.push(format!(
            "網格：{} USDT",
            signed(node_number(&bot["totalPnl"]).as_ref(), 2)
        ));
    }
    if active.len() > 3 {
        figures.push("另有網格未展開".into());
    }
}

/// A section that could not be read is passed as an empty string.
pub fn format(positions: &str, safety_report: &str, catalog: &str, grid: &str) -> String {
    let (header, sources) = read(positions, catalog);
    let mut out = format!(
        "【BTC 策略運行總覽】\n持倉資料：{}（台灣時間）\n{}",
        taipei(header.get("asOf").map(String::as_str)),
        safety(safety_report)
    );
    append_lane(
        &mut out,
        &sources,
        "509 日線買入",
        TV,
        "TV509_OWNED",
        "TV509",
    );
    append_lane(
        &mut out,
        &sources,
        "DRA 日線反轉",
        DRA,
        "DRA_V1_OWNED",
        "DRA_V1",
    );
    append_grid(&mut out, &json_after(grid, ""));
    let donchian = lane(&sources.observations, DONCHIAN);
    out.push_str(&format!("\n\nDonchian 突破｜{}", mode(catalog, DONCHIAN)));
    if raw_mode(catalog, DONCHIAN) == "SHADOW" {
        out.push_str("\n只做模擬觀察，不會實際下單");
    }
    append_freshness(&mut out, donchian);
    if fresh_decision(donchian)
        && as_text(&donchian["lastDecisionReason"]) == "NO_SIGNAL_STATE_ADVANCED"
    {
        out.push_str("\n最新評估：本輪沒有新模擬訊號");
    } else {
        out.push_str("\n最新評估：未確認；模擬績效另行檢視");
    }
    let state = |row: &Fields| row.get("managementState").cloned().unwrap_or_default();
    let legacy: Vec<&Fields> = sources
        .rows
        .iter()
        .filter(|r| ["ADOPTED_FROM_OCO", "NATIVE_BTC_BASE"].contains(&state(r).as_str()))
        .collect();
    if !legacy.is_empty() {
        out.push_str("\n\n舊 BTC 持倉｜非現行策略績效");
        append_position(&mut out, &legacy, sources.inventory_complete);
        out.push_str("\n自動出場：未設定");
    }
    let other = sources
        .rows
        .iter()
        .filter(|r| {
            ![
                "TV509_OWNED",
                "DRA_V1_OWNED",
                "ADOPTED_FROM_OCO",
                "NATIVE_BTC_BASE",
            ]
            .contains(&state(r).as_str())
        })
        .count();
    if other > 0 {
        out.push_str(&format!("\n\n另有 {other} 筆其他或待核對持倉，請查看明細"));
    }
    out.push_str("\n\n口徑：現貨浮盈虧未含完整買賣費用；網格為交易所估算，仍會變動。");
    out.push_str("\n各項不合併為全帳戶淨利；模擬結果不計入實盤收益。");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brief_names_what_needs_a_look_and_one_line_per_holding() {
        let positions = "count=2\n\
            - id=1 managementState=TV509_OWNED executionUnresolved=false entryCost=20 grossUnrealizedPnl=-6\n\
            - id=2 managementState=TV509_OWNED executionUnresolved=false entryCost=20 grossUnrealizedPnl=-4";
        let catalog = format!(
            "owner509ExecutionArmed=true draExecutionArmed=true\n- {TV} mode=LIVE\n- {DRA} mode=LIVE\n\
             STRATEGY_RUNTIME_OBSERVATIONS\n{{\"strategies\":[\
             {{\"contract\":\"{TV}\",\"marketDataStatus\":\"CURRENT\"}},\
             {{\"contract\":\"{DRA}\",\"marketDataStatus\":\"CURRENT\"}}]}}"
        );
        let grid = r#"{"activeCount":1,"active":[{"algoId":"1","state":"running","minPx":"73200","totalPnl":"-4.9328"}],"rangeObservations":[{"algoId":"1","rangeStatus":"BELOW_RANGE"}]}"#;
        assert_eq!(
            brief(positions, "status=OK issues=0", &catalog, grid),
            [
                "注意：網格價格低於下界 73,200",
                "509：2 筆 -10.00 USDT（-25.0%）",
                "DRA：無持倉",
                "網格：-4.93 USDT",
            ]
        );
    }

    #[test]
    fn missing_sources_are_named_rather_than_shown_as_zero() {
        let lines = brief("", "", "", "");
        assert!(
            lines.iter().all(|line| line.starts_with("注意：")),
            "{lines:?}"
        );
        for expected in ["持倉資料未完整取得", "執行檢查資料未取得", "網格資料未取得"]
        {
            assert!(
                lines.iter().any(|line| line.contains(expected)),
                "{expected}"
            );
        }
    }
}
