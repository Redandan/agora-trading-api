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
| 前一版執行檔 | `/home/ubuntu/rust-rollback/` |

OKX key 寫在 env 檔。同一把 key 同時只能有一個會下單的程序。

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

- `curl -s http://127.0.0.1:8084/api/actuator/health/execution` 回 200（拿到交易鎖、行情串流正常）。服務只聽 `127.0.0.1`，對外只經反向代理。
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
- `run.sh stop live` 是正常結束，systemd 不會立刻重啟，但服務仍是 enabled：重開機或 `systemctl restart` 會讓它回來。要停用用 `sudo systemctl disable --now agora-trading-watch.timer agora-trading-rust.service`。
- 放棄重啟後，修好原因再 `sudo systemctl reset-failed agora-trading-rust.service && sudo systemctl start agora-trading-rust.service`。
- nginx 路由：`TRADING_PORT=8084 bash scripts/install_nginx_path.sh`（在 checkout 根目錄執行；只改 `/api/trading/` 與 MCP 路由，改壞會自己還原）。

下單與帳戶告警（經服務本身的 Telegram 通知，同一原因有冷卻）：

| 通知 | 情況 | 冷卻 |
| --- | --- | --- |
| `ORDER_BLOCKED` | 509 買進或出場被擋、DRA 出場前檢查失敗、取不到現價 | 6 小時（509 每根日線最多一則） |
| `LIMIT_REACHED` | 509 達到曝險上限 | 7 天 |
| `OKX_ACCOUNT_UNAVAILABLE` | OKX 私有唯讀查詢每 10 分鐘一次，連續 3 次失敗（緊急，`TRADING_NOTIFY_MUTE` 不會靜音） | 6 小時 |
| `BTC_BALANCE_SHORT` | OKX 交易帳戶的 BTC 少於帳上未平倉合計，連續 2 次（每 10 分鐘一次；緊急，`TRADING_NOTIFY_MUTE` 不會靜音） | 6 小時 |
| `STABLECOIN_FLOW` | USDT 流通量單日變化達 ±0.5% 或 7 日達 ±1.5%（僅供觀察，不影響下單；需 `TRADING_MARKET_SIGNALS_ENABLED=true`，每日摘要同時多五行：BTC 日線趨勢、USDT 昨日與 7 日增減金額、USDT 30 日規則、150 日均線規則與 50 日均線多空規則的紙上追蹤） | 7 天 |

USDT 30 日規則紙上追蹤（不下單）：流通量比 30 天前多就算持有 BTC，少就算空手，每次換邊扣 0.15%。每天摘要時把當時的部位與價格追加到通知資料庫旁的 `usdt30-paper.tsv`（正式環境 `~/.agora-state/`），之後來源改了歷史數字也不影響已記的結果。刪掉檔案就重新起算。

150 日均線規則紙上追蹤（不下單）：最新日線收盤高於含當天在內的 150 日平均就算持有 BTC，否則算空手，扣款方式相同，記在同一目錄的 `ma150-paper.tsv`。各規則從自己檔案的第一筆起算（前兩個是 2026-12-27）。

50 日均線多空規則紙上追蹤（不下單，與下面第 4 節的做空實單各自獨立）：收盤高於 50 日平均算 1 倍做多，否則算 1 倍做空；換邊扣兩次 0.15%，做空期間另扣一年 10% 的假設持有成本（不是實際資金費率）。記在同一目錄的 `ma50ls-paper.tsv`。

`health/execution` 不看 OKX 帳戶：金鑰失效時重啟沒有用，回 503 只會讓監看腳本報「服務可能停了」、讓部署驗證失敗。查詢只證明能讀，不證明有下單權限。

## 4. 授權的實盤設定

以下是使用者授權過的上限，不是預設值。改任何一項都要重新授權。

Owner 509（2026-07-25 授權；2026-12-30 起停止新買單）：

曝險上限由 250 改為 1 USDT，所以買訊一律被擋（`STRATEGY_EXPOSURE_CAP_1_USDT`，上限通知屬正常）；已持有的部位照舊在淨利 5% 時賣出。改回 250 要重新授權。

```bash
TRADINGVIEW_LOCAL_ENABLED=true
TRADINGVIEW_LOCAL_STRATEGY_ID=485
TRADINGVIEW_LOCAL_ALLOWED_SYMBOLS=BTCUSDT
TRADINGVIEW_LOCAL_ALLOWED_INTERVALS=1d
TRADINGVIEW_LOCAL_ALLOWED_SOURCES=binance
TRADINGVIEW_LOCAL_DEFAULT_NOTIONAL_USDT=10.0
TRADINGVIEW_LOCAL_MAX_NOTIONAL_USDT=80.0
TRADINGVIEW_LOCAL_EXECUTION_MODE=BTC_BASE_LIVE
TRADINGVIEW_LOCAL_BTC_BASE_MAX_EXPOSURE_USDT=1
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

均線策略（2026-12-30 授權開啟；2026-12-31 授權改為 50 日、每筆 500 USDT，同日再調為 270 USDT；程式預設關閉、150 日）：

```bash
TRADING_BTC_MA_ENABLED=true
TRADING_BTC_MA_DAYS=50
TRADING_BTC_MA_NOTIONAL_USDT=270
```

最新 Binance 日線收盤高於最近 `TRADING_BTC_MA_DAYS`（20–150，預設 150）根收盤（含當天）的平均就持有 BTC，否則空手；最多一個部位，金額限 10–500 USDT。下單走同一個 OKX 帳戶，收盤超過 `TRADINGVIEW_LOCAL_LIVE_MAX_SIGNAL_AGE_MINUTES` 的日線不處理。買進只用交易帳戶的可用 USDT，不會從活期理財贖回；不足時不下單並通知。日線不足設定天數時不下單並通知。訊息顯示實際天數（例如 `MA50`），資料列標記、`clOrdId` 與原因代碼仍用 `MA150`，改天數不影響已持有部位的辨識。部位記在 `bt_live_signal`，`strategy_id=-10002`。送出結果不明時，開關開著會通知；照第 7 節查，`clOrdId` 是 `MA150B`／`MA150S` 加日期。

均線做空（2027-01-01 授權開啟，每筆 100 USDT；程式預設關閉）：

```bash
TRADING_BTC_MA_SHORT_ENABLED=true
TRADING_BTC_MA_SHORT_NOTIONAL_USDT=100
```

開啟後，收盤沒有高於 `TRADING_BTC_MA_DAYS` 平均（與均線策略同一條）時，用市價單放空 OKX `BTC-USDT-SWAP`，逐倉 1 倍，名目金額 10–500 USDT，也就是占用的保證金；收盤回到平均之上就用 reduce-only 市價單平倉。平倉排在均線買進之前、開倉排在均線賣出之後，所以兩邊可以用同一筆 USDT。

開啟前要先在 OKX 確認三件事，否則只會收到擋單通知、不會下單：帳戶模式是可做合約的模式（不是「現貨模式」）、持倉模式是買賣模式（net）、API key 有交易權限。另外合約帳戶上不能已有其他 `BTC-USDT-SWAP` 部位；開倉後也不要在這個合約上手動下單。

- 關掉開關只停止開新空單；已開的空單仍會在收盤回到平均之上時平倉，要立刻平倉請在 OKX 手動平。
- 手動平倉或被強平後，服務最多 10 分鐘內發現並結束該筆紀錄，損益要看 OKX 帳單。
- 沒有停損。逐倉 1 倍下，價格漲約一倍才會強平。
- `realized_pnl` 不含資金費。
- 部位記在 `bt_live_signal`，`strategy_id=-10003`、`side=SHORT`，`clOrdId` 是 `MASHORTO`／`MASHORTC` 加日期。送出結果不明時不重送；若 OKX 查不到該訂單，要照第 7 節人工確認後處理那一列。

**關閉開關不會賣出**：已持有的部位會留著，也不再自動出場。回到沒有這條策略的舊版執行檔也一樣。

行情與通知：

- `MARKET_WS_AUTO_SUBSCRIBE_ENABLED=true`、`MARKET_WS_AUTO_SUBSCRIBE_PROVIDERS=binance,okx`。
- `META_CONTROL_HOURLY_ORCHESTRATOR_ENABLED=true` 才會補小時線缺口。
- Telegram 要明確設 `TRADING_NOTIFY_CHANNEL=TELEGRAM`。掛單建議推播另受 `TRADING_BTC_ORDER_ADVICE_NOTIFICATIONS_ENABLED` 控制（正式機 2026-10-07 起關閉）。

## 5. 從空機器安裝

1. 安裝 Rust 1.94.1、`gcc`。
2. `git clone` 到 `/home/ubuntu/agora-trading-api-rust`，建立 env 檔。
3. `bash scripts/rust/build.sh`。
4. `bash scripts/rust/ops/install.sh`，使用者確認後 `sudo systemctl enable --now agora-trading-rust.service agora-trading-watch.timer`。

資料庫結構：服務不做 migration。`rust/schema/agora_market.sql` 是由 Java 時代建出的資料表結構，只給測試用；日後要改表，需另外授權，並同步更新這個檔案。

## 6. 回到前一版

觸發條件（任一）：重複下單、成交沒有入帳、DRA 狀態還原失敗、行情停止超過兩根 bar、任何解釋不了的下單行為。

1. 先停掉並停用服務，再確認：
   ```bash
   sudo systemctl disable --now agora-trading-watch.timer agora-trading-rust.service
   cd /home/ubuntu/agora-trading-api-rust && bash scripts/rust/run.sh status    # live not running
   ```
   停不掉時，**使用者**在 OKX 停用這把 key。
2. 唯讀檢查未完成訂單：`bash scripts/rust/check_orders.sh`。有未完成訂單時，先照第 7 節到 OKX 查清楚並處理完。
3. 換回上一版執行檔，**checkout 和腳本保持現在的版本**：`cp /home/ubuntu/rust-rollback/agora-trading-api.<commit> rust/target/release/agora-trading-api`。要重新編譯舊版時，另開目錄 clone、checkout 該 commit 後 `bash scripts/rust/build.sh`，只把執行檔複製過來。啟動訊息裡的 commit 會是 checkout 的，不是執行檔的。
4. `sudo systemctl enable --now agora-trading-rust.service agora-trading-watch.timer`，確認 health 與 `bt_decision_audit` 恢復寫入。

不要在服務目錄 checkout 舊 commit：2026-12-24 之前的啟動腳本需要已經刪除的 Java 檔案，會啟動失敗。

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
