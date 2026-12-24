# Trading 部署與操作手冊

正式機自 2026-12-23 16:33 UTC 起執行 `rust/` 的服務，由 systemd 管理。Java 原始碼已從 repo 移除。

本手冊不授權任何動作：部署、重啟、改設定、下單、送 Telegram、改資料庫都要使用者另外同意。

## 1. 正式機配置

| 項目 | 位置 |
|---|---|
| 程式 checkout | `/home/ubuntu/agora-trading-api-rust` |
| 環境變數檔 | `/home/ubuntu/.env.trading.rust`（`chmod 600`；範本是 repo 的 `.env.trading.rust.example`） |
| 服務 | `agora-trading-rust.service`，port `8084`，`/api` 前綴 |
| 程式 log | checkout 的 `run/live-*.log` |
| 舊 Java checkout（回退用，不要 `git pull`） | `/home/ubuntu/agora-trading-api`，內有 `.rust-active` |
| 舊 Java env 與 jar（回退用） | `/home/ubuntu/.env.trading.secrets.disabled`、`/home/ubuntu/java-rollback/` |

Rust 沿用 Java 的 OKX key。所以 **Java 不可和 Rust 同時執行**。`run.sh start live` 會比對兩邊的 key：相同時要求 `REUSE_JAVA_OKX_KEY=yes`（寫在 unit 的 `Environment=`，寫進 env 檔無效）和舊 checkout 的 `.rust-active`，並要讀得到舊 env 檔。移除舊 env 檔或改用新 key 前，要先改 `scripts/rust/run.sh`。

## 2. 更新版本

需使用者同意。整點過後 10 到 50 分之間做，避開 UTC 00:00（台北 08:00）的日線收盤；錯過收盤的那根 bar 不會被交易。

```bash
cd /home/ubuntu/agora-trading-api-rust && git fetch && git checkout <要上線的 commit>
bash scripts/rust/build.sh
sudo systemctl restart agora-trading-rust.service
```

- `build.sh` 只接受 aarch64，先跑 `agora-core` 的數值測試再編譯，不改服務。
- 不要用 `run.sh start live` 手動啟動，systemd 不會接管它。
- `scripts/rust/ops/` 有改時再跑一次 `bash scripts/rust/ops/install.sh`（只複製檔案並檢查，不啟用、不啟動）。

重啟後驗證：

- `curl -s http://127.0.0.1:8084/api/actuator/health/execution` 回 200（拿到交易鎖、行情串流正常）。
- 外部網址的 health 與 MCP 可用。
- log 沒有連續的 WebSocket 重連或 OKX 簽章錯誤。
- 下一個整點後 `md_kline` 多出一根 `okx` 1h，`bt_decision_audit` 多出 `BTC_DRA_RUNTIME`。
- 下一個 00:00 UTC 後有 509 的 `SIGNAL_EVAL`。

要只讀不下單地試跑新版本：`bash scripts/rust/run.sh start off`（port `8093`，不下單、不訂閱、不寫 DB、不送訊息），看完 `bash scripts/rust/run.sh stop off`。

## 3. 日常操作

| repo `scripts/rust/ops/` | 正式機位置 | 作用 |
|---|---|---|
| `agora-trading-rust.service` | `/etc/systemd/system/` | 開機啟動；失敗後 30 秒重啟，15 分鐘內最多 5 次 |
| `agora-trading-failed.service` | 同上 | 放棄重啟時送 Telegram |
| `agora-trading-watch.timer`、`.service` | 同上 | 每 5 分鐘跑 `watch.sh` |
| `watch.sh`、`notify.sh` | `/home/ubuntu/agora-trading-ops/` | 查 `health/execution`，連續 2 次失敗告警，每 6 小時重複，恢復時通知 |

- 看狀態：`systemctl status agora-trading-rust.service`、`journalctl -u agora-trading-rust.service`。
- `run.sh stop live` 是正常結束，systemd 不會立刻重啟，但服務仍是 enabled：重開機或 `systemctl restart` 會讓它回來。要停用見第 6 節步驟 1。
- 放棄重啟後，修好原因再 `sudo systemctl reset-failed agora-trading-rust.service && sudo systemctl start agora-trading-rust.service`。
- nginx 路由：`TRADING_PORT=8084 bash scripts/install_nginx_path.sh`（在 checkout 根目錄執行；只改 `/api/trading/` 與 MCP 路由，改壞會自己還原）。

## 4. 授權的實盤設定

以下是使用者授權過的上限，不是預設值。改任何一項都要重新授權。

Owner 509（2026-07-25 授權）：

```bash
TRADINGVIEW_LOCAL_ENABLED=true
TRADINGVIEW_LOCAL_STRATEGY_ID=485
TRADINGVIEW_LOCAL_ALLOWED_SYMBOLS=BTCUSDT
TRADINGVIEW_LOCAL_ALLOWED_INTERVALS=1d
TRADINGVIEW_LOCAL_ALLOWED_SOURCES=binance
TRADINGVIEW_LOCAL_DEFAULT_NOTIONAL_USDT=10.0
TRADINGVIEW_LOCAL_MAX_NOTIONAL_USDT=80.0
TRADINGVIEW_LOCAL_EXECUTION_MODE=BTC_BASE_LIVE
TRADINGVIEW_LOCAL_BTC_BASE_MAX_EXPOSURE_USDT=250.0
TRADINGVIEW_LOCAL_LIVE_MAX_SIGNAL_AGE_MINUTES=15
TRADING_OKX_ENABLED=true
```

每根日線最多一筆合併買單，不補做歷史訊號；每次送單都先寫持久化保留與 OKX `clOrdId`。OKX 原生現貨網格另外設定，它的 BTC 不屬於 509。

DRA（2026-07-26 授權的單筆 canary）：

```bash
TRADING_BTC_DRA_MODE=LIVE
TRADING_BTC_DRA_RISK_MODE=AGGRESSIVE
TRADING_BTC_DRA_LIVE_NOTIONAL_USDT=30.00
TRADING_BTC_DRA_MAX_LIVE_EXPOSURE_USDT=30.00
TRADING_BTC_DRA_LIVE_MAX_SIGNAL_AGE_MINUTES=15
TRADING_RUNTIME_EVIDENCE_ENABLED=true
```

`AGGRESSIVE` 新買 30 USDT，`CONSERVATIVE` 新買 15 USDT；切換不改既有部位、冷卻或只停利出場的規則。`TRADING_RUNTIME_EVIDENCE_ENABLED` 不是 `true` 時 DRA 什麼都不做。不授權第二筆、250 USDT 曝險、測試單、OCO、網格、資金移動。

行情與通知：

- `MARKET_WS_AUTO_SUBSCRIBE_ENABLED=true`、`MARKET_WS_AUTO_SUBSCRIBE_PROVIDERS=binance,okx`。
- `META_CONTROL_HOURLY_ORCHESTRATOR_ENABLED=true` 才會補小時線缺口。
- Telegram 要明確設 `TRADING_NOTIFY_CHANNEL=TELEGRAM`。掛單建議推播另受 `TRADING_BTC_ORDER_ADVICE_NOTIFICATIONS_ENABLED` 控制（正式機 2026-10-07 起關閉）。

## 5. 從空機器安裝

1. 安裝 Rust 1.94.1、`gcc`。
2. `git clone` 到 `/home/ubuntu/agora-trading-api-rust`，建立 env 檔。
3. `bash scripts/rust/build.sh`。
4. `bash scripts/rust/ops/install.sh`，使用者確認後 `sudo systemctl enable --now agora-trading-rust.service agora-trading-watch.timer`。

注意：`run.sh start live` 假設舊 Java env 檔還在（第 1 節），全新機器要先改它。

資料庫結構：服務不做 migration。`rust/schema/agora_market.sql` 是由 Java 時代建出的資料表結構，只給測試用；日後要改表，需另外授權，並同步更新這個檔案。

## 6. 回退到 Java

觸發條件（任一）：重複下單、成交沒有入帳、DRA 狀態還原失敗、行情停止超過兩根 bar、任何解釋不了的下單行為。

repo 已沒有 Java。回退用正式機保留的 jar；要重新編譯時，最後一個含 Java 原始碼的 commit 是 `cc8141220c4ccdabcf1d8f3bb0714ba4b4700da5`。Java 沒有 2026-12-24 之後在 Rust 做的修正，見 [behavior-differences-from-java.md](behavior-differences-from-java.md)。

1. 停掉並停用 Rust，再確認：
   ```bash
   sudo systemctl disable --now agora-trading-watch.timer agora-trading-rust.service
   systemctl is-active agora-trading-rust.service agora-trading-watch.timer     # 都不可是 active
   systemctl is-enabled agora-trading-rust.service agora-trading-watch.timer    # 都要是 disabled
   cd /home/ubuntu/agora-trading-api-rust && bash scripts/rust/run.sh status    # live not running
   ```
   只跑 `run.sh stop live` 不夠。`status` 仍顯示 live running（手動啟動的）時，再跑 `run.sh stop live`。**沒確認停掉前不可啟 Java**。停不掉時，**使用者**在 OKX 停用這把 key，兩邊都會無法下單。
2. 唯讀檢查未完成訂單：`ENV_FILE=/home/ubuntu/.env.trading.rust bash scripts/rust/cutover_check.sh`。有未完成訂單時，先照第 7 節到 OKX 查清楚並處理完，**不可**直接啟 Java。
3. 把 Java 的 env 檔和 jar 移回：
   ```bash
   mv /home/ubuntu/.env.trading.secrets.disabled /home/ubuntu/.env.trading.secrets
   mkdir -p /home/ubuntu/agora-trading-api/target
   mv /home/ubuntu/java-rollback/agora-trading-api-1.0-SNAPSHOT.jar /home/ubuntu/agora-trading-api/target/
   ```
4. 若步驟 1 停用過 key：**使用者**先讓它恢復能交易。
5. 啟動舊 jar：
   ```bash
   cd /home/ubuntu/agora-trading-api && rm .rust-active
   . /home/ubuntu/agora-trading-api-rust/scripts/rust/env.sh
   load_env_file /home/ubuntu/.env.trading.secrets
   mkdir -p logs/runs
   PORT=8084 nohup java -Xms512m -Xmx2g -Duser.timezone=UTC -Dapp.git.commit="$(cat app.commit)" \
     -jar target/agora-trading-api-1.0-SNAPSHOT.jar > "logs/runs/java-rollback-$(date -u +%Y%m%dT%H%M%SZ).log" 2>&1 &
   ```
6. 確認 health 與 `bt_decision_audit` 恢復寫入。nginx 已指向 8084。

回退的前提是 Java 讀得懂 Rust 寫的資料。本機驗過，正式資料上沒驗過；上面的手動啟動指令沒有在正式機實跑過。

## 7. 卡住的訂單（`訂單結果未確認，需人工處理`）

觸發：部位列停在 `BUY_RESERVED`、`SELL_RESERVED`、`BUY_SUBMISSION_UNCONFIRMED`，或 DRA 的嘗試停在 `SUBMITTING`、`SUBMISSION_UNKNOWN`、`PROVIDER_ACCEPTED`。啟動 15 秒後和之後每 10 分鐘檢查一次，同一列每 6 小時提醒一次。那個策略在解除前不會下新單。**不要重送訂單。**

1. 記下告警裡的部位列 id 和 `clOrdId`。
2. 到 OKX 用 `clOrdId` 查訂單歷史、成交明細（fills）和帳單，並核對 BTC、USDT 餘額。
   OKX 文件寫明：未成交就撤銷的訂單在訂單歷史裡只保留 2 小時。所以「查不到」**不能**單獨證明沒有成交；要成交明細、帳單和餘額都沒有變動才算。
3. 有任何成交（含部分成交）：不要用下面的 SQL。只要 OKX 還查得到這張單，下一根 K 線或下一次維護會自己入帳；查不到時保留現狀，帶著成交明細另外處理入帳。
4. 確定沒有成交時才解除。先停服務，改完再啟動；每條 `UPDATE` 都必須剛好影響預期的列數，否則 `ROLLBACK`。下面的 `<CL>` 換成 `clOrdId`，`<LOT>` 換成部位列 id。

```sql
-- 509 買單：關掉這筆保留（1 列）
UPDATE bt_live_signal SET exit_time = UTC_TIMESTAMP(6), exit_reason = 'TV509_BUY_CANCELED_UNFILLED',
  filter_reason = 'LOCAL_TRADINGVIEW_BTC_BASE:TV509:BUY_REJECTED:CL=<CL>:ORDER=MANUAL'
 WHERE exit_time IS NULL AND filter_reason LIKE 'LOCAL_TRADINGVIEW_BTC_BASE:TV509:BUY_RESERVED:V=2:CL=<CL>:%';

-- 509 賣單：同一張賣單的所有部位還原成持倉（列數 = 標記裡的 N=）
UPDATE bt_live_signal SET filter_reason = 'LOCAL_TRADINGVIEW_BTC_BASE:TV509:OPEN:CL=<CL>:ORDER=MANUAL'
 WHERE exit_time IS NULL AND filter_reason LIKE 'LOCAL_TRADINGVIEW_BTC_BASE:TV509:SELL_RESERVED:V=2:CL=<CL>:%';

-- DRA 買單或賣單：嘗試改成拒絕（1 列）
UPDATE bt_spot_execution_attempt SET state = 'REJECTED', fee_reconciliation_status = 'NOT_APPLICABLE',
  reconciled_at = UTC_TIMESTAMP(6), last_reconciliation_error = 'MANUAL_NOT_PLACED',
  version = version + 1, updated_at = UTC_TIMESTAMP(6)
 WHERE client_order_id = '<CL>' AND state IN ('SUBMITTING', 'SUBMISSION_UNKNOWN');

-- 只有 DRA 買單才需要再關掉部位列（1 列）；DRA 賣單的部位列維持持倉，不要改
UPDATE bt_live_signal SET exit_time = UTC_TIMESTAMP(6), exit_reason = 'DRA_BUY_REJECTED',
  filter_reason = 'LOCAL_TRADINGVIEW_BTC_BASE:DRA_V1:BUY_REJECTED:CL=<CL>'
 WHERE id = <LOT> AND exit_time IS NULL;
```

DRA 嘗試停在 `RESERVED` 表示還沒送出，下一根日線會自己過期，不用處理。`PROVIDER_ACCEPTED` 表示交易所收過這張單，不適用上面的 SQL，保留現狀另外處理。

## 8. 賣不掉的零頭（`DRA 零頭部位，需人工處理`）

DRA 部位剩下的數量低於 OKX 最小下單量時，不會賣出，也會擋住之後的買進。程式不會自己關掉它。

`DRA 手續費未確認` 的告警是另一種：訂單已成交但手續費超過 30 分鐘沒有回條，出場會被擋住。維護每 10 分鐘會重查；一直沒有回來就帶著成交明細另外處理，不要套用上面的 SQL。

確定要放棄這筆零頭時（BTC 留在帳戶，不再由 DRA 管理）：停服務，執行下面這條，必須剛好 1 列，再啟動。

```sql
UPDATE bt_live_signal SET exit_time = UTC_TIMESTAMP(6), exit_reason = 'DRA_DUST_CLOSED_MANUAL',
  filter_reason = REPLACE(REPLACE(filter_reason, ':OPEN_PARTIAL:', ':CLOSED:'), ':OPEN:', ':CLOSED:')
 WHERE id = <LOT> AND exit_time IS NULL AND strategy_id = -10001;
```
