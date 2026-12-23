# Rust 直接替換 Java：切換手冊

這份手冊**不是授權**。P6 仍需要使用者書面同意；在那之前只准備，不執行第 3 節以後的步驟。寫這份手冊時沒有連過正式機。

做法是「停舊、啟新」，不是 blue/green。Java 和 Rust 不可同時能下單。

## 0. 略過影子運行的風險

計畫原本要求影子模式連續 14 天無未解釋差異。直接替換等於接受以下事項：

| 風險 | 說明 |
|---|---|
| 正式資料只比對過一部分 | K 線重算、已存的 DRA 狀態、現有持倉的分類與出場下單已比對相同（2026-12-23，見 `rust-rewrite-plan.md`）。買進路徑和正式機的決策紀錄沒有用正式資料比對；第 2.3 節的重播可以再補一部分 |
| **DRA 並行缺陷未修** | 兩個寫入者同時評估同一根 K 線會讓 DRA 永久停在 `AUDIT_STATE_DIVERGENCE`。修好前不要切換，見改寫計畫「ARM64 資料庫情境測試」 |
| 沒在 ARM64 實機跑過 | 只在 QEMU 模擬器驗過編譯、不需資料庫的測試與 `Math.exp`。第 2.1 節在實機上再驗 |
| 真實 OKX 從沒打過 | 回應欄位、錯誤碼、逾時、WebSocket 斷線只用假服務測過。第一筆真實訂單就是第一次實證 |
| 下單流程沒有實盤樣本 | 509 一天最多一次，DRA 更少。問題可能幾週後才出現 |
| 回退要重建 key | 撤銷 Java key 的交易權限後，回退前要先恢復或換新 key |

金額上限照現有設定（509 單次 80、曝險 250 USDT；DRA 30 USDT），但 bug 造成的重複下單或漏賣不一定受這些上限保護。

降低風險的最小做法：第 2 節全部做完、切換後前幾天每天對一次 OKX 成交與 `bt_spot_execution_attempt`。

## 1. 只有使用者能做的事

| 項目 | 何時 |
|---|---|
| 書面同意 P6 | 開始前 |
| 授權把分支推上 GitHub（伺服器才拿得到程式） | 開始前 |
| 在伺服器安裝 Rust 1.94.1（rustup，會下載）與 `gcc`；同意伺服器下載 crates | 2.1 前 |
| 建唯讀 DB 帳號：只給 `SELECT ON agora_market.*` | 2.3 前 |
| 建新的 OKX key，先只開**讀取** | 2.4 前 |
| 給新 key 開**交易**權限（不開提幣），IP 白名單只放伺服器 | 3 的步驟 4 |
| 撤銷 Java 那把 key 的交易權限（介面不能只改權限就刪除該 key） | 3 的步驟 3 |
| 把 key、密碼填進 `/home/ubuntu/.env.trading.rust`（`chmod 600`） | 2.4 前 |
| 決定 Rust 要不要送 Telegram | 2.4 前 |

金鑰不要貼進對話、不要寫進 repo。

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

### 2.4 下單關閉下的啟動檢查

建 `/home/ubuntu/.env.trading.rust`：複製 Java 的 env，OKX 換成**新的唯讀** key。Java 照常運行。

```bash
bash scripts/rust/run.sh start off      # port 8090；不下單、不訂閱、不寫 DB、不送訊息
curl -s http://127.0.0.1:8090/api/actuator/health
```

用同一把 `TRADING_INTERNAL_API_KEY` 對 8084（Java）和 8090（Rust）各取一次，內容應一致（時間欄位除外）：

```bash
curl -s -H "X-Internal-Api-Key: $KEY" http://127.0.0.1:8090/api/trading/internal/reports/current
curl -s -H "X-Internal-Api-Key: $KEY" http://127.0.0.1:8090/api/trading/internal/reports/analysis
```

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
3. **使用者**撤銷 Java 那把 key 的交易權限。
4. **使用者**給 Rust 的 key 開交易權限。`.env.trading.rust` 裡需要 `TRADING_RUNTIME_EVIDENCE_ENABLED=true`（DRA 實盤必要）；要 Telegram 就加 `TRADING_NOTIFY_CHANNEL=TELEGRAM`。掛單建議推播在正式機目前是關閉的，維持 `TRADING_BTC_ORDER_ADVICE_NOTIFICATIONS_ENABLED=false`。
5. 再跑一次 2.2（Java 已停，確認停機過程沒留下半途狀態）。
6. 使用者確認後開啟下單：
   ```bash
   cd /home/ubuntu/agora-trading-api-rust
   JAVA_KEY_REVOKED=yes bash scripts/rust/run.sh start live      # port 8084
   ```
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

注意：Rust 用 `nohup` 啟動，和現在的 Java 一樣，**主機重開機不會自動起來**。

## 4. 回退

觸發條件（任一）：重複下單、成交沒有入帳、DRA 狀態還原失敗、行情停止超過兩根 bar、任何解釋不了的下單行為。

1. `bash scripts/rust/run.sh stop live`。
2. **使用者**撤銷 Rust key 的交易權限。
3. 跑 2.2。有未完成訂單時，先到 OKX 用 client order id 查清楚並處理完，**不可**直接啟 Java。
4. **使用者**恢復 Java key 的交易權限；若之前刪掉了，建新的填進 `.env.trading.secrets`。
5. 啟 Java 並切回：
   ```bash
   cd /home/ubuntu/agora-trading-api && rm .rust-active && bash deploy.sh
   ```
   `deploy.sh` 會拉最新的 `main` 重新編譯。只想原樣啟動舊 jar，就用 `deploy.sh` 裡那行 `nohup java` 指令搭配原本的 env。
6. 確認 `bt_decision_audit` 恢復寫入。

回退的前提是 Java 讀得懂 Rust 寫的資料。本機已驗過（見 `rust-rewrite-plan.md` 的 P5 結果），正式資料上沒驗過。
