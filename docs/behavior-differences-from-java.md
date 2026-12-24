# Rust 與 Java 的行為差異，以及照搬下來的限制

Java 原始碼最後存在於 commit `cc8141220c4ccdabcf1d8f3bb0714ba4b4700da5`。移植時以「行為不變」為原則；下面是後來刻意不同的地方、沒有移植的功能，以及仍照 Java 保留的限制。改寫過程的計畫與比對紀錄在 git 歷史（`docs/rust-rewrite-plan.md`、`docs/rust-rewrite-inventory.md`）。



## 沒有移植或介面不同

- Donchian SHADOW：兩個 MCP 工具保留名稱、回「已停用」。`TRADING_BTC_DONCHIAN_SHADOW_MODE=SHADOW` 只會讓行情訂閱繼續寫 `md_kline`。
- OCO poller、OKX private WebSocket、orphan reconciler 未移植（`TRADING_OCO_POLLER_ENABLED` 只會印警告）。DRA 對帳時鐘有照搬。
- AgoraMarket 匯率 client 未移植（沒有呼叫者）。
- 通知層重新設計：本機 SQLite outbox，預設不送（`TRADING_NOTIFY_CHANNEL=TELEGRAM` 才送）；不寫 `tg_notification_log`；沒有互動按鈕與第二通道。
- 服務不做資料庫 migration。
- 缺資料庫、OKX 三項憑證、`TRADING_OKX_ENABLED=true` 或 `MARKET_WS_AUTO_SUBSCRIBE_ENABLED=true` 時 `live` 不啟動；另用 MySQL `GET_LOCK` 擋第二個 Rust 程序（擋不住 Java）。
- `/api` 以外的 404 內容、資料庫錯誤訊息裡的類別名稱、策略清單的列出順序和 Java 不同。

## 仍照 Java 保留的限制

- 509 買單送出前沒有查詢也沒有 claim。
- `bt_live_signal` 整筆覆寫、沒有版本欄位。
- 509 的對帳只在收到新的日線時執行。
- 掛在 `live` 狀態的訂單不會被取消。
- Binance 日線沒有回補路徑；啟動不補評估；509 失敗當天不重試。
- 時間標籤寫 `+08:00`，實際是 UTC（DRA 狀態雜湊依賴這個格式，不可單獨改）。
- 中斷超過 30 天後 DRA 停住，只告警（待決定）。
- 漏掉的 509 日線只告警、不補做（待決定）。

## `agora-shadow`

`rust/crates/shadow` 是切換前用來和 Java 比對決策的唯讀工具。`compare` 讀的是 Java 寫下的 `bt_decision_audit`，Java 停用後沒有新資料可比；`replay` 仍可用。是否刪除尚未決定。
