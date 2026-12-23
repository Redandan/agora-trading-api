# Rust 改寫：現況盤點

日期：2026-12-23。基準：`origin/main` `2824d920`。正式機跑 `a94a5417`，兩者差異只有部署腳本的 Java TLS 檢查。

方法：靜態閱讀原始碼，沒有編譯、沒跑測試、沒改正式機。正式機實際環境變數沒有讀取，下表「啟用」以 `deploy.sh`、`.env.trading.secrets.example` 與部署文件為準。
路徑省略前綴 `src/main/java/com/agora/`。「推論」表示由程式推得、沒有實測。

## 1. 實際在用的功能

| 功能 | 狀態 | 主要位置 | 搬移 |
|---|---|---|---|
| 行情 WS：Binance `BTCUSDT@1d`、OKX `candle1H BTC-USDT` | LIVE | `service/market/{Binance,Okx}WsKlineService` | 搬 |
| 收盤事件派發與策略 registry | LIVE | `service/backtest/KlineClosedEventListener`、`service/strategy/*` | 搬 |
| 策略 509（含指標與 online NN） | LIVE | `service/tradingview/LocalTradingViewSignalEvaluator`、`TradingViewScoreBuyModel`、`service/backtest/{ScoreBuyStrategy,ScoreBuyV2Strategy,IndicatorUtils}` | 搬 |
| 509 下單、持倉帳本、對帳 | LIVE | `TradingViewScoreBuyAutoExitLiveService`、`TradingViewLivePositionStore` | 搬（最後） |
| DRA 訊號與狀態 | LIVE | `service/trading/BtcDraShadowEngine`、`BtcDraRuntimeLaneService` | 搬 |
| DRA 下單、attempt 狀態機、對帳 | LIVE | `BtcDraLiveExecutionService`、`BtcDraExecutionAttemptService`、`BtcDraOrderReconciliationService` | 搬（最後） |
| DRA 對帳的 10 分鐘時鐘 | LIVE | 寄生在 `scheduler/trading/OcoPositionPollerScheduler:79-83`，在 OCO 開關檢查之前 | 搬（不可跟 OCO 一起丟） |
| Spot performance observation | LIVE（只寫 audit） | `service/trading/SpotPerformanceObservationService` | 搬 |
| OKX native grid 唯讀查詢 | LIVE（僅 MCP 按需，無背景監控） | `mcp/OkxNativeGridMcpTools` | 搬 |
| BTC 掛單建議 | monitor 依環境變數；正式機推播自 2026-10-07 關閉 | `service/advice/*` | 搬 |
| Telegram | 只送出，不接收任何 update | `service/impl/TelegramServiceImpl` | 重新設計 |
| MCP `/api/mcp` | LIVE，10 個工具全部唯讀、OPS 等級 | `mcp/McpStreamableHttpController`、`mcp/auth/McpApiKeyFilter` | 搬 |
| 內部報告 API `/api/trading/internal/reports/*` | LIVE，AgoraMarketAPI 呼叫 4 個端點 | `infra/bot/InternalTradingReportController` | 搬 |
| `/api/actuator/health` | LIVE，部署腳本依賴 | | 搬 |

## 2. 可以不搬

**死碼（沒有任何 production 呼叫者）**
- `service/indicator/**` 全部指標類、`market_indicator_history`、`indicator_alert_state`。
- AgoraMarket 匯率 client（整條沒有呼叫者；但 `AGENTS.md`、部署腳本仍要求它，需確認）。
- `BacktestEngine` 除 `buildIndicators` 以外的回測主體（約 980 行）。
- OKX SWAP／funding／OI 讀寫、`placeMarketSell`、`SpotPositionCloseService.closeAtMarket`、`OcoManagementService.modifyOco`。
- 509 PAPER service／engine（catalog 為 LIVE 時休眠）。
- `BtStrategyService` 的 CRUD、`DecisionAuditCleanupScheduler`、`MarketSignalCache`、CLI 工具。
- 約 28 張只有 entity 或完全沒被引用的資料表。資料表一律不刪（共用 DB）。

**有接線但關閉（需要你決定，見計畫第 7 節）**
- OCO poller、OKX private WS、未追蹤持倉告警、orphan reconciler（`TRADING_OCO_POLLER_ENABLED=false`）。
- `KlineGapDetector`（orchestrator 預設關）。
- Donchian SHADOW（正式設定 `OFF`）。
- ETF 指標排程（預設關，結果沒人讀）。

死碼估計約 6,000／37,382 行，來自名稱比對分析，搬移前要逐項確認。

## 3. 交易寫入路徑

全部是 `POST /api/v5/trade/order`。沒有任何 MCP 工具或 REST 端點能下單。

| 路徑 | 訂單 | `clOrdId`（時間為 UTC `yyyyMMddHHmmss`） |
|---|---|---|
| 509 買 | market，`tgtCcy=quote_ccy`，`sz` 兩位小數 | `TV509B<訊號日線 openTime>` |
| 509 賣 | market，base 數量，**沒有價格下限** | `TV509S<觸發出場的日線 openTime>` |
| DRA 買 | market，`quote_ccy`，30 或 15 USDT | `DRA1B<訊號 1h openTime>` |
| DRA 賣 | IOC limit，含利潤下限價 | `DRA1S<原買入 bar>`，第 n≥2 次加 `A%03d` |

**防重複機制**
- `bt_live_signal` unique `(strategy_id,symbol,interval_code,bar_open_time)`。
- `bt_spot_execution_attempt` 三組 unique、claim CAS（`RESERVED→SUBMITTING`、`version+1`）、`FOR UPDATE` 鎖順序。
- 509 賣出靠 strategy row 鎖與 `filter_reason` 的 `SELL_RESERVED:V=2` 標記。**509 買沒有送單前查詢，也沒有 claim**。
- `md_kline` 的 `INSERT IGNORE`：只有寫入成功的那個程序會發事件，等於跨程序選出「誰評估這根 bar」。
- 其餘 `synchronized`、記憶體 map 只在單一 JVM 有效。

**`clOrdId` 不能當防重複的保障。** OKX 文件只要求 `clOrdId` 在未完成訂單之間唯一；本服務的市價單與 IOC 會立即成交，重送同一 ID 可能再成交一次（依官方文件描述，未實測）。

**結果不明時**：保留狀態、永不重送。OKX 只有 code `51603` 視為查無；查無會一直擋住新單，需要人工處理。

## 4. 改寫時必須照抄的行為

| 項目 | 內容 |
|---|---|
| DRA 狀態雜湊 | 還原時重新序列化後比對 SHA-256。欄位順序、`BigDecimal` 表示法、null 都要逐位元組一致；`LocalDateTime` 是 UTC 值卻標 `+08:00`（`config/JacksonConfig.java:39`）。不一致就 `STATE_RESTORE_FAILED`，DRA 停擺，不會重新 bootstrap |
| 509 NN | 從 2017-08-17 起全歷史路徑相依，`double`、乘法更新權重。任一根資料或運算順序不同，之後全部不同 |
| 三種 EMA seed | 509 指標用 SMA；DRA 用第一個日收盤；掛單建議用窗口第一個 close |
| 兩套出場公式 | 509 不含滑價、沒有 1% 實現下限；DRA 有 |
| 淨數量 | 買單手續費未知時 DRA 路徑扣 0.002；509 不入帳、保持 pending |
| 進場價 | DRA 用未 floor 的淨量，509 用 floor 到 8 位的淨量 |
| 數值輸出 | 送 OKX 的字串保留 scale（`toPlainString`）；`%.2f` 買單金額 |
| 狀態機 | 不可照 `SpotExecutionAttemptPolicy.canTransition` 強制，它沒被使用且與實際轉移不符 |
| 觸發模型 | 只有新寫入的 bar 觸發；啟動與重連不補評估；509 失敗當天不重試；WS 重連 5 次後永久停止 |
| `TradeResult` 兩種 JSON 形狀 | `provider_receipt_json` 可能是內部結構或 OKX 原始 order JSON |

## 5. 資料庫

MySQL `agora_market`，與市集服務共用。策略路徑常用 8 張：`bt_live_signal`、`bt_spot_execution_attempt`、`md_kline`、`bt_decision_audit`、`bt_runtime_decision_evidence`、`bt_strategy`（只讀加鎖）、`tg_notification_log`、`server_startup_log`。

- 4 個 Flyway migration 沒有任何 trigger；「append-only」只是註解。
- 時間欄位多為 UTC wall-clock；`server_startup_log` 例外寫 Asia/Taipei。`md_kline` 的 `created_at` 用 `NOW(6)`，時區跟 MySQL session（未驗證）。
- `bt_live_signal` 沒有版本欄位，Java 用整筆覆寫，對帳與評估並行時可能互相覆蓋（推論）。
- `md_kline` 查詢帶 HeatWave hint（`use_secondary_engine=OFF`），Rust 要保留。
- `bt_strategy` id 485 的 `config_json` 是 509 參數來源，內容不在 repo。

## 6. 環境變數

沿用名稱即可，清單見 `application.yml` 與 `.env.trading.secrets.example`。要注意：

- `TRADING_RUNTIME_EVIDENCE_ENABLED` 預設 `false`，**不在任何範本**，但 DRA 在它為 false 時什麼都不做。
- 有讀但範本沒列：`MCP_API_KEY`、`MCP_OPS_KEY`、`TRADING_OKX_BASE_URL`、advice state 路徑等。
- 範本有但沒人讀：`MARKET_BINANCE_SPOT_REST_BASE_URL`；`AGORA_MARKET_*` 只剩作為內部 API key 的備援。
- Spring 特有的 `SPRING_*` 需要換成 Rust 版自己的資料庫設定。

## 7. 已查證的資料狀態

- 日線缺口：舊文件記載 2026-07 缺 2,519 根。2026-12-23 正式庫唯讀查詢（由另一工作階段執行）顯示 BTCUSDT 1d binance 自 2017-08-17 到 2026-12-22 共 3415 根，無缺；2026-12-06 起 23 筆 `SIGNAL_EVAL` 全為 `history_complete: true`。
- 2026-12-23 唯讀檢查：12 筆未平倉部位，安全檢查 `status=OK`（由發起本任務的工作階段提供）。

## 8. 尚未驗證

- 正式機實際環境變數（尤其上面的 evidence 開關、OCO、DRA/Donchian 模式、`JAVA_OPTS`）。
- 12 筆部位中是否有掛著 OCO 的、是否有 pending 或非 V2 標記的列。
- 哪些 MCP 客戶端連著 `/api/mcp`。
- MCP `tools/list` 的實際 schema（建議抓一份當基準）。
- Binance `closeTime` 的 `.999` 寫進無小數秒欄位是否進位到次日（推論）。
- `AGENTS.md` 說測試樹已移除，實際 `src/test` 仍有約 40 個測試檔；本次沒有執行。

## 附：順手發現（不屬改寫範圍）

`/api/mcp/message` 落在 `permitAll`，且不經 `McpApiKeyFilter`（`config/SecurityPaths.java:21`）。這是 Spring AI starter 預設開的第二套端點，因 `/api/sse` 被擋、拿不到 sessionId，推論目前無法利用。未實機確認。Rust 版不實作它。
