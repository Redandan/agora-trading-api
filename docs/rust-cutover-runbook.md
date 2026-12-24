# Rust 直接替換 Java：切換手冊

**現況：正式機已於 2026-12-23 16:33 UTC 切換到 Rust**（commit `c3818aed`，沿用 Java 的 OKX key），由 systemd 管理。使用者同意了這次切換，以及開機自動啟動、掛掉自動重啟與 Telegram 異常通知。

第 0–2 節是切換前的紀錄與重做時的檢查。之後的部署、重啟、回退仍各自需要使用者同意；這份手冊本身不是授權。

做法是「停舊、啟新」，不是 blue/green。Java 和 Rust 不可同時能下單。

## 0. 略過影子運行的風險

計畫原本要求影子模式連續 14 天無未解釋差異。直接替換等於接受以下事項：

| 風險 | 說明 |
|---|---|
| 正式資料只比對過一部分 | K 線重算、已存的 DRA 狀態、現有持倉的分類與出場下單已比對相同（2026-12-23，見 `rust-rewrite-plan.md`）。買進路徑和正式機的決策紀錄沒有用正式資料比對；第 2.3 節的重播可以再補一部分 |
| 沒在 ARM64 實機跑過 | 只在 QEMU 模擬器驗過編譯、不需資料庫的測試與 `Math.exp`。第 2.1 節在實機上再驗 |
| 真實 OKX 從沒打過 | 回應欄位、錯誤碼、逾時、WebSocket 斷線只用假服務測過。第一筆真實訂單就是第一次實證 |
| 下單流程沒有實盤樣本 | 509 一天最多一次，DRA 更少。問題可能幾週後才出現 |
| **沿用 Java 的 OKX key** | 2026-12-23 使用者決定的預設做法。OKX 那一側沒有任何東西能擋住 Java：切換後它若被啟動，可能和 Rust 重複下單。Java 不取 Rust 的交易鎖，Rust 也只在啟動時檢查 Java 是否在跑。兩者同時寫同一個資料庫從沒測過。第 3 節的步驟 3 是替代的防護，撤銷 key 的做法見第 1 節 |

金額上限照現有設定（509 單次 80、曝險 250 USDT；DRA 30 USDT），但 bug 造成的重複下單或漏賣不一定受這些上限保護。

降低風險的最小做法：第 2 節全部做完、切換後前幾天每天對一次 OKX 成交與 `bt_spot_execution_attempt`。

## 1. 只有使用者能做的事

| 項目 | 何時 |
|---|---|
| 書面同意 P6 | 開始前 |
| 授權把分支推上 GitHub（伺服器才拿得到程式） | 開始前 |
| 在伺服器安裝 Rust 1.94.1（rustup，會下載）與 `gcc`；同意伺服器下載 crates | 2.1 前 |
| 建唯讀 DB 帳號：只給 `SELECT ON agora_market.*` | 2.3 前 |
| 確認原 key 沒有提幣權限，IP 白名單只放伺服器 | 開始前 |
| 把密碼與 OKX key 填進 `/home/ubuntu/.env.trading.rust`（`chmod 600`） | 2.4 前 |
| 決定 Rust 要不要送 Telegram | 2.4 前 |

金鑰不要貼進對話、不要寫進 repo。

### 可選：改用新 key 並撤銷 Java 的

多一層保護：Java 即使被啟動也下不了單。代價是回退前要恢復或換新 key。要用這個做法：

- 2.4 前建新 key，先只開**讀取**，填進 `.env.trading.rust`。
- 第 3 節步驟 4：**使用者**撤銷 Java 那把 key 的交易權限（介面不能只改權限就刪除該 key），再給新 key 開**交易**權限（不開提幣，IP 白名單只放伺服器）。
- 步驟 6 改用 `JAVA_KEY_REVOKED=yes`。
- 回退時反過來做：先撤銷 Rust key 的交易權限，再恢復或重建 Java 的。

## 2. 切換前檢查（不影響 Java）

放在**另一個目錄**，不動 Java 的 checkout，回退才簡單：

```bash
git clone <repo> /home/ubuntu/agora-trading-api-rust
cd /home/ubuntu/agora-trading-api-rust && git checkout <要上線的 commit>
```

先確認基準沒漂移：本分支從 `origin/main` 的 `2824d920` 分出。正式機 Java 的 `app.commit` 若不是它，`git diff 2824d920 <app.commit> -- src/` 必須是空的；不是空的就停，先把差異移植。

### 2.1 ARM64 編譯與數值驗證

在伺服器原生編譯，不做交叉編譯。編譯會吃 CPU 與記憶體，Java 還在跑，所以預設 `-j 2`，避開整點。

```bash
bash scripts/rust/build.sh
cd rust/fixtures/math && java ExpProbe.java exp-aarch64.txt
```

通過標準：`cargo test -p agora-core` 全過；`ExpProbe` 兩個 mismatch 都是 0（證明這顆 JVM 和 Rust 用的 `exp` 相同）。

### 2.2 唯讀檢查

```bash
ENV_FILE=/home/ubuntu/.env.trading.secrets bash scripts/rust/cutover_check.sh
```

只做 `SELECT` 和環境變數名稱比對，不印任何值。任何 `BLOCK` 都要先解決；`CHECK` 要逐行看過。

### 2.3 用正式資料唯讀重播

`agora-shadow` 不下單、不連 OKX，只對資料庫 `SELECT`。建一個 `/home/ubuntu/.env.trading.shadow`：複製 Java 的 env，改成唯讀 DB 帳號，三個 `TRADING_OKX_*` 金鑰填任意非空字串（只影響稽核欄位，不會拿去連線）。其他值必須和 Java 相同。

```bash
set -a; . scripts/rust/env.sh; load_env_file /home/ubuntu/.env.trading.shadow; set +a
rust/target/release/agora-shadow replay /home/ubuntu/shadow.jsonl 2026-11-01T00:00:00 2026-12-23T00:00:00
rust/target/release/agora-shadow compare /home/ubuntu/shadow.jsonl
```

日期換成最近約 30–60 天。通過標準：`differences=0`，或每一條差異都講得出原因。可接受的原因只有兩種：那段期間 Java 的設定和現在不同；Java 停機或重啟造成那根 bar 沒寫紀錄。`meets_p4` 在重播時沒有意義。結果檔含真實交易資料，不要帶出伺服器、不要提交。

任何一行 `shadow failed:` 都不算通過。2026-12-23 第一次重播就是 60 天全部 `unsupported strategy type`（正式機 485 是 `SCORE_BUY_V2`，當時只接受 `SCORE_BUY`；已修，需用新版重跑）。

`only Java has BTC_DRA_BLOCKED` 要先唯讀查該 bar 才能放行：同一根 bar 在 `BTC_DRA_BLOCKED` 之後另有 `BTC_DRA_RUNTIME`（Java 當下缺 K 線、之後補跑），屬於停機或中斷造成；其他情形不放行。

```sql
SELECT id, event_time, event_type, outcome, blocker FROM bt_decision_audit
WHERE symbol = 'BTCUSDT' AND interval_code = '1h' AND bar_open_time = '<該 bar>' ORDER BY id;
```

`run.sh start live` 在 509 開啟時會先檢查策略 485（存在、類型、`config_json` 是合法 JSON、`TRADINGVIEW_LOCAL_STRATEGY_ID=485`），不通過就不啟動。`off` 模式不檢查，所以 2.3 的重播是切換前唯一的驗證。

另外確認 Java 的 env 檔沒有用 Spring 的別名覆蓋設定（Rust 只讀手冊列的名稱）。下面只印名稱、不印值；正常應該沒有任何輸出：

```bash
grep -oE '^[[:space:]]*(export[[:space:]]+)?(TRADING_TRADINGVIEW_|trading\.)[A-Za-z0-9_.-]*' <Java 的 env 檔>
```

### 2.4 下單關閉下的啟動檢查

正式機的 8090、8092 已被其他 uvicorn 服務占用，預設用 8093（`OFF_PORT` 可改）。

建 `/home/ubuntu/.env.trading.rust`：複製 Java 的 env（沿用原 key 就不改 OKX 三個值）。Java 照常運行。`off` 不下單；沿用原 key 時，這一步靠的是程式的開關，不是 key 的權限。

```bash
bash scripts/rust/run.sh start off      # port 8093；不下單、不訂閱、不寫 DB、不送訊息
curl -s http://127.0.0.1:8093/api/actuator/health
```

正式機沒有設 `TRADING_INTERNAL_API_KEY`，兩份內部報告在 Java 和 Rust 都回 401。改用 `/api/mcp` 的唯讀工具比對：同一個呼叫對 8084（Java）和 8093（Rust）各送一次，內容應一致（時間欄位除外）。需要授權的工具帶 `Authorization: Bearer <MCP key>`。

```bash
for port in 8084 8093; do
  curl -s -H "Authorization: Bearer $TRADING_MCP_KEY" -H 'Content-Type: application/json' \
    -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"getOpenSpotPositions","arguments":{}}}' \
    "http://127.0.0.1:$port/api/mcp"; echo
done
```

其他可比的唯讀工具：`getStrategyRuntimeCatalog`、`getExecutionSafetyStatus`。

已知差異：兩個 Donchian MCP 工具回「已停用」；`/api` 以外的 404 內容不同；策略清單的列出順序。看完停掉：

```bash
bash scripts/rust/run.sh stop off
```

## 3. 切換

時間：整點過後 10 分到 50 分之間開始並完成，避開 UTC 00:00（台北 08:00）的日線收盤。錯過收盤的那根 bar 不會被交易。

1. 再跑一次 2.2，必須沒有 `BLOCK`。記下 OKX 的 USDT、BTC 餘額和未平倉列。
2. 停 Java 的**兩個** port，並擋住舊部署：
   ```bash
   cd /home/ubuntu/agora-trading-api
   touch .rust-active                 # deploy.sh 看到就拒絕執行（需要含這個檢查的版本，否則改為不要執行任何部署）
   kill $(pgrep -f 'java.*agora-trading-api[^ ]*\.jar')
   sleep 60; pgrep -af 'java.*agora-trading-api' || echo "Java 已停"
   ```
   不要用 `kill -9`。Windows 端也不要再執行 `deploy_ssh.ps1`。
3. 降低 Java 之後被啟動的機會。先唯讀找出其他啟動方式，有找到就停用或先回報：
   ```bash
   systemctl list-units --all --type=service,timer | grep -i trading
   sudo grep -rIl 'agora-trading-api' /etc/systemd/system /etc/cron* /etc/rc.local 2>/dev/null
   crontab -l | grep -i trading; sudo crontab -l | grep -i trading
   ```
   再把 Java 的 env 檔和 jar 移開。舊版 `deploy.sh` 沒有 `.rust-active` 檢查時，缺 env 檔一樣會停住；手動 `java -jar` 也找不到原路徑的 jar。檔名保留，`run.sh` 才認得出 Java 程序。
   ```bash
   mv /home/ubuntu/.env.trading.secrets /home/ubuntu/.env.trading.secrets.disabled
   mkdir -p /home/ubuntu/java-rollback
   mv /home/ubuntu/agora-trading-api/target/agora-trading-api-1.0-SNAPSHOT.jar /home/ubuntu/java-rollback/
   ```
   這些只擋誤觸。有人把檔案移回去或重新編譯後，Java 仍能用同一把 key 下單。
4. OKX 端不用做任何事。`.env.trading.rust` 裡需要 `TRADING_RUNTIME_EVIDENCE_ENABLED=true`（DRA 實盤必要）；要 Telegram 就加 `TRADING_NOTIFY_CHANNEL=TELEGRAM`。掛單建議推播在正式機目前是關閉的，維持 `TRADING_BTC_ORDER_ADVICE_NOTIFICATIONS_ENABLED=false`。
5. 再跑一次 2.2（Java 已停，確認停機過程沒留下半途狀態），env 檔改用 Rust 的：
   ```bash
   cd /home/ubuntu/agora-trading-api-rust
   ENV_FILE=/home/ubuntu/.env.trading.rust bash scripts/rust/cutover_check.sh
   ```
6. 使用者確認後，安裝 systemd 設定並開啟下單（port 8084）：
   ```bash
   bash scripts/rust/ops/install.sh
   sudo systemctl enable --now agora-trading-rust.service agora-trading-watch.timer
   ```
   服務執行的是 `run.sh start live`。`REUSE_JAVA_OKX_KEY=yes` 寫在 unit 的 `Environment=`（寫進 env 檔無效）；改用可選的撤銷做法時，要把它改成 `JAVA_KEY_REVOKED=yes`。`run.sh` 會比對兩個 env 檔的 OKX key：相同時要求這個變數和 `.rust-active`，並拒絕 `JAVA_KEY_REVOKED=yes`。

   若已經用 `run.sh start live` 手動啟動，先 `bash scripts/rust/run.sh stop live`；8084 有人在聽時服務不會啟動。
7. nginx 指到 8084（Java 原本可能在 8085）：
   ```bash
   cd /home/ubuntu/agora-trading-api && TRADING_PORT=8084 bash scripts/install_nginx_path.sh
   ```
   這支腳本只改 `/api/trading/` 與 MCP 路由，改壞會自己還原。
8. 驗證：
   - `curl -s http://127.0.0.1:8084/api/actuator/health/execution` 回 200（拿到交易鎖）。
   - 外部網址的 health 與 MCP 可用。
   - log 沒有連續的 WebSocket 重連或 OKX 簽章錯誤。
   - 下一個整點後 `md_kline` 多出一根 `okx` 1h，且沒有零日期；`bt_decision_audit` 多出 `BTC_DRA_RUNTIME`。
   - 下一個 00:00 UTC 後有 509 的 `SIGNAL_EVAL`。

`scripts/verify_server.sh` 是為 Java 寫的，切換後不要用它判定成敗。

### 切換後的日常操作

| 檔案（repo `scripts/rust/ops/`） | 正式機位置 | 作用 |
|---|---|---|
| `agora-trading-rust.service` | `/etc/systemd/system/` | 開機啟動；失敗後 30 秒重啟，15 分鐘內最多 5 次 |
| `agora-trading-failed.service` | 同上 | 放棄重啟時送 Telegram |
| `agora-trading-watch.timer`、`.service` | 同上 | 每 5 分鐘跑 `watch.sh` |
| `watch.sh`、`notify.sh` | `/home/ubuntu/agora-trading-ops/` | 查 `health/execution`（沒拿到交易鎖或行情串流中斷都是 503），連續 2 次失敗告警，每 6 小時重複，恢復時通知；Telegram 設定讀 `.env.trading.rust` |

- 看狀態：`systemctl status agora-trading-rust.service`、`journalctl -u agora-trading-rust.service`；程式 log 在 `run/live-*.log`。
- 更新版本（需使用者同意，避開 UTC 00:00）：
  ```bash
  cd /home/ubuntu/agora-trading-api-rust && git fetch && git checkout <要上線的 commit>
  bash scripts/rust/build.sh
  sudo systemctl restart agora-trading-rust.service
  ```
  不要用 `run.sh start live` 手動啟動，systemd 不會接管它。ops 檔有改時再跑一次 `install.sh`。
- `run.sh stop live` 是正常結束，systemd 不會立刻重啟，但服務仍是 enabled：重開機或 `systemctl restart` 會讓它回來，watch 也會告警。要停用就用第 4 節步驟 1 的指令。
- 放棄重啟後，修好原因再 `sudo systemctl reset-failed agora-trading-rust.service && sudo systemctl start agora-trading-rust.service`。

沿用原 key 時，前幾天每天對 OKX 成交的同時，也跑一次 `bash scripts/rust/run.sh status`，`java trading pids` 必須是空的。Java 若出現過，立刻停掉它，再依第 4 節的觸發條件判斷。

### 卡住的訂單（`訂單結果未確認，需人工處理`）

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

### 賣不掉的零頭（`DRA 零頭部位，需人工處理`）

DRA 部位剩下的數量低於 OKX 最小下單量時，不會賣出，也會擋住之後的買進。程式不會自己關掉它。

`DRA 手續費未確認` 的告警是另一種：訂單已成交但手續費超過 30 分鐘沒有回條，出場會被擋住。維護每 10 分鐘會重查；一直沒有回來就帶著成交明細另外處理，不要套用上面的 SQL。

確定要放棄這筆零頭時（BTC 留在帳戶，不再由 DRA 管理）：停服務，執行下面這條，必須剛好 1 列，再啟動。

```sql
UPDATE bt_live_signal SET exit_time = UTC_TIMESTAMP(6), exit_reason = 'DRA_DUST_CLOSED_MANUAL',
  filter_reason = REPLACE(REPLACE(filter_reason, ':OPEN_PARTIAL:', ':CLOSED:'), ':OPEN:', ':CLOSED:')
 WHERE id = <LOT> AND exit_time IS NULL AND strategy_id = -10001;
```

## 4. 回退

觸發條件（任一）：重複下單、成交沒有入帳、DRA 狀態還原失敗、行情停止超過兩根 bar、任何解釋不了的下單行為。

1. 停掉並停用 Rust，再確認：
   ```bash
   sudo systemctl disable --now agora-trading-watch.timer agora-trading-rust.service
   systemctl is-active agora-trading-rust.service agora-trading-watch.timer     # 都不可是 active
   systemctl is-enabled agora-trading-rust.service agora-trading-watch.timer    # 都要是 disabled
   cd /home/ubuntu/agora-trading-api-rust && bash scripts/rust/run.sh status    # live not running
   ```
   只跑 `run.sh stop live` 不夠，重開機或 restart 會讓 Rust 回來。`status` 仍顯示 live running（手動啟動的）時，再跑 `run.sh stop live`。**沒確認停掉前不可啟 Java**，兩邊用的是同一把 key。停不掉時，**使用者**在 OKX 停用這把 key，兩邊都會無法下單。
2. 跑 2.2（`ENV_FILE=/home/ubuntu/.env.trading.rust`）。有未完成訂單時，先到 OKX 用 client order id 查清楚並處理完，**不可**直接啟 Java。
3. 把 Java 的 env 檔和 jar 移回：
   ```bash
   mv /home/ubuntu/.env.trading.secrets.disabled /home/ubuntu/.env.trading.secrets
   mkdir -p /home/ubuntu/agora-trading-api/target
   mv /home/ubuntu/java-rollback/agora-trading-api-1.0-SNAPSHOT.jar /home/ubuntu/agora-trading-api/target/
   ```
4. 若步驟 1 停用過 key，或用的是可選的撤銷做法：**使用者**先讓 Java 的 key 能交易。
5. 啟 Java 並切回：
   ```bash
   cd /home/ubuntu/agora-trading-api && rm .rust-active && bash deploy.sh
   ```
   `deploy.sh` 會拉最新的 `main` 重新編譯。只想原樣啟動舊 jar，就用 `deploy.sh` 裡那行 `nohup java` 指令搭配原本的 env。
6. 確認 `bt_decision_audit` 恢復寫入。

回退的前提是 Java 讀得懂 Rust 寫的資料。本機已驗過（見 `rust-rewrite-plan.md` 的 P5 結果），正式資料上沒驗過。
