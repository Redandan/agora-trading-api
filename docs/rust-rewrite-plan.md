# Rust 改寫：遷移計畫

狀態：使用者於 2026-12-23 回覆「照建議」，第 7 節依建議辦理；P0 已完成（見 [rust/fixtures/README.md](../rust/fixtures/README.md)）。正式切換仍需另外同意。現況盤點見 [rust-rewrite-inventory.md](rust-rewrite-inventory.md)。

## 1. 原則

1. **行為不變。** 策略訊號、金額與數量、下單條件與 Java 一致。看起來像缺陷的行為也先照抄，修正另案處理。
2. **任何時刻只有一邊能下單。** 由 OKX API key 權限保證，不只靠程序紀律。
3. **新舊不重疊。** 現行 blue/green 會讓兩個實例同時跑；Java→Rust 切換不可用這個方式。
4. **接手既有狀態，不重新開始。** `bt_live_signal`、attempt、DRA evidence 原樣沿用。
5. **不改 schema、不刪表。** 需要新表時另外徵求同意。
6. 正式切換一定要使用者另外明確同意。

## 2. 技術選型

| 用途 | 選擇 | 理由 |
|---|---|---|
| 非同步 | `tokio` | |
| HTTP server | `axum` | |
| HTTP client／WS | `reqwest`（rustls）、`tokio-tungstenite` | POST 下單明確關閉任何重送 |
| 資料庫 | `sqlx`（MySQL），手寫 SQL | 要精確控制 `INSERT IGNORE`、`FOR UPDATE`、CAS、hint |
| 金額 | `core::dec`（`num-bigint` 上的薄層） | 任意精度；`decimal(30,12)` 相乘超過 `rust_decimal` 的位數。只實作用到的 Java `BigDecimal` 行為（scale、RoundingMode、`toString`／`toPlainString`） |
| 指標與 NN | `f64`，照 Java 的運算順序 | Java `Math.exp` 依 CPU 架構而不同，`core::jmath::JavaExp` 明確選擇要重現的平台；正式機是 aarch64（見 P1 狀態） |
| JSON | `serde`，DRA state 用專用序列化器 | 逐位元組重現 Jackson 輸出 |
| 日誌 | `tracing` | 格式重新定義，同步改 log 檢查腳本 |
| TLS 根憑證 | `webpki-roots` 或系統憑證庫 | 取代 Java TLS preflight；切換前在伺服器實測連線 |

版本在實作時鎖定於 `Cargo.lock`。

## 3. 模組切分

放在本 repo 的 `rust/`（建議，見第 7 節）。binary 名稱沿用 `agora-trading-api`，部署腳本靠它辨識程序。

```
rust/
  crates/core/     純邏輯，無 IO：money、時間、指標、509、DRA 引擎、
                   出場與風控政策、clOrdId、attempt 狀態轉移、狀態序列化
  crates/adapters/ OKX、Binance、MySQL、通知通道；每個都有 trait 與假實作
  crates/app/      組裝、排程、策略 registry、HTTP、MCP、advice
```

- 「能不能下單」做成型別：下單 client 只有在 `execution=live` 時才會被建立；其他模式拿到的實作一律回錯，且不載入交易權限的 key。
- 「能不能寫 DB」同樣分開：影子模式只有唯讀實作。

## 4. 分段

| 段 | 內容 | 完成條件 | 會下單 | 寫正式 DB |
|---|---|---|---|---|
| P0 | 凍結基準：跑現有 Java 測試；加匯出工具（只讀匯出的資料），產出 fixtures | fixtures 進 repo，含每根 bar 的指標、NN、訊號、DRA state | 否 | 否 |
| P1 | `core`：money、指標、509、DRA 引擎、政策、clOrdId、序列化；移植純邏輯測試 | 第 5 節 A–E 全部零差異 | 否 | 否 |
| P2 | 行情、唯讀 OKX、DB 讀取、health、MCP 10 工具、內部報告、advice | 端點輸出與 Java 對照一致 | 否 | 否 |
| P3 | 通知層（第 8 節） | 假通道下的情境測試通過 | 否 | 否 |
| P4 | 影子模式：對同樣輸入跑決策，結果寫本機檔案 | 連續 14 天無未解釋差異，且涵蓋至少一次 DRA 狀態的跨日更新 | 否 | 否 |
| P5 | 下單與對帳：509、DRA、attempt、帳本 | 故障注入情境全通過（第 5 節 F） | 否（假 OKX；demo 帳戶視第 7 節決定） | 否（本機測試 DB） |
| P6 | 切換（第 6 節） | 使用者書面同意 | 是 | 是 |

每段一個 PR，Java 程式在 P6 穩定前不刪。期間 Java 若改動策略或下單邏輯，必須同步更新 fixtures，建議改寫期間凍結 Java 功能變更。

### P1 狀態（2026-12-23）

`rust/crates/core` 完成，合成資料的 Java fixtures 全部零差異：509 指標／NN／intent 3415 根逐位元、兩條 DRA 狀態鏈各 6001 步（含每步重啟還原）、下單前算式、兩種平台的 `Math.exp` 各 6000 筆（另各一次性比對 200 萬筆）。

**P1 完成條件尚未全部達成**：A–E 都還沒用正式資料驗過（匯出方式見 `rust/fixtures/README.md`）。另外：

#### 公開日線比對（2026-12-23）

使用者同意下載 Binance 公開 API 的 BTCUSDT 1d（2017-08-17 至 2026-12-22，3415 根，無缺口，632 KB，不入庫）。**這是公開資料，不是正式庫的 `md_kline`；比對在 x86_64 上執行**，aarch64 模式是關掉 `exp` intrinsic 的模擬。

- A：Java 與 Rust 的指標、NN、訊號逐位元相同，x86_64 與 aarch64 模式各一次。
- B：`docs/tradingview/` 的 42 筆 golden intent 完全相同（不缺不多）。365 天的 NN 匯出有 4 天誤差超過 `1e-6`（最大 `2.39e-5`），日期與大小和 Java 原有的驗證紀錄一致。
- 兩種平台模式之間：`nnOutput` 最大差 `3.3e-16`，訊號相同。全部資料中最接近 0.8 門檻的 `nnOutput` 距離 `6.2e-4`。
- 未解釋：到 2026-07-10 為止本比對算出 208 筆 intent（relative 143、potential 65、AI 0），TradingView 報告記的是 203 筆（141／62／0）。完整清單沒有存檔，無法逐筆對照。這是 Java 與 TradingView 之間的差異，Rust 與 Java 相同。



#### 正式機是 aarch64 的影響（2026-12-23）

正式機是 Ubuntu 24.04 aarch64，JVM 為 `java-21-openjdk-arm64`（唯讀查得，非本工作查詢）。開發機與原本的合成基準是 x86_64。

- **只有 509 受影響。** 正式路徑唯一用到的平台相依函式是 `TradingViewScoreBuyModel` 的 `Math.exp`。指標是一般 `f64` 四則與 `sqrt`，Java 各平台結果相同；DRA 與下單算式用 `BigDecimal`。重新匯出後 `dra/`、`dra-capacity/`、`execution/` 一個位元都沒變。
- **差多少。** 合成日線 3415 根中，NN 欄位有 2464 根不同，`nnOutput` 最多差 4 ulp，訊號與 intent 相同。只有 NN 輸出剛好落在 0.8 門檻的數個 ulp 內，AI 買點才會不同。
- **依據。** JDK 21u 原始碼：aarch64 沒有 `exp` stub，直譯器呼叫 `SharedRuntime::dexp`（fdlibm，以 `-ffp-contract=off` 編譯）；C1／C2 預期相同，但沒有讀到原始碼確認。
- **做法（已完成）。** `JavaExp::PRODUCTION` 是 aarch64（`libm::exp`）。在 x86_64 JVM 加 `-XX:DisableIntrinsic=_dexp` 即走同一套 fdlibm（200 萬筆與 `StrictMath` 零差異，`libm::exp` 與它也零差異），據此產生 `*-aarch64` 基準。x86_64 版本保留作對照。
- **尚未證明。** 以上是在 x86_64 上模擬。ARM64 模擬器測試見下方「ARM64 模擬器測試」；還沒在 ARM64 實機上執行過。

要拿到實證，需使用者同意下列其中一項：

1. 在正式機跑 `rust/fixtures/math/ExpProbe.java`（複製兩個檔案到暫存目錄，啟動一個短暫的 JVM，只讀檔與輸出；會占用正式機一點 CPU 與記憶體）。最直接，驗的是實際那顆 JVM。
2. 在開發機以 ARM64 模擬（下載 arm64 映像與 OpenJDK）跑探測與 Rust 測試。不碰正式機，但 JVM 版本未必相同。

P4 影子模式必須在 aarch64 上建置與執行；切換前的比對也以 aarch64 為準。
- TV509 的 `clOrdId` 在 Java 是私有方法，沒有 fixtures，只照格式移植。
- Java service 裡的純判斷（交易所狀態對應、自有數量、進位修正、賣出損益、風險模式）已抽到 `core::lifecycle` 與 `core::risk`。多數在 Java 是私有方法，沒有 fixtures，只以移植的測試值與讀碼比對，P5 的故障注入要再覆蓋一次。
- 延後：下單流程寫入的 marker 與資料列操作 → P5；帳戶風險觀察、帳本證據判定、績效統計、DRA 合約描述 → P2。OCO 收養的 marker 寫入依第 7 節不移植，僅保留判讀。

## 5. 一致性怎麼驗證

| 項目 | 方法 | 通過標準 |
|---|---|---|
| A. 509 指標與 NN | 同一份 2017-08-17 起的日線，Java 匯出每根 `rsi/BB/MACD/volMA/nn`，Rust 重算 | `f64` 逐 bit 相同；若 `exp` 有 ulp 差，改用相同實作再比，不接受「誤差很小」 |
| B. 509 訊號 | 既有 42 筆 golden intent（`docs/tradingview/`）加 A 的全序列 | intent 的日期、種類、權重完全相同 |
| C. DRA 狀態 | 匯出 `bt_runtime_decision_evidence` 與 `md_kline`；每一小時用 Java 的前一狀態加該根 bar 算下一狀態 | canonical JSON 與 SHA-256 逐位元組相同；另驗 Rust 能還原每一筆 Java 狀態 |
| D. 金額與數量進位 | 表格測試涵蓋每個 scale／RoundingMode；用歷史成交收據重算淨量、進場價、PnL；隨機輸入跑 Java/Rust 差分 | 字串完全相同 |
| E. `clOrdId`、marker、enum | 用歷史 `bt_live_signal`、attempt 列反推並重建 | 字串完全相同 |
| F. 下單冪等與對帳 | 假 OKX + 本機 MySQL：逾時、斷線、回應遺失、部分成交、手續費延遲、查無、送單中重啟、兩個程序同時跑、接手 Java 寫下的半途狀態 | 任何情境下同一意圖最多送出一次；帳本與 Java 相同 |
| G. OKX 請求 | 比對簽章字串與 request body（固定時間與假 key） | 逐字相同（含毫秒為 0 時的時間格式） |
| H. MCP／報告 | 同一資料下對照回應，抓 Java 的 `tools/list` 當基準 | 欄位與部署驗證腳本要求的子字串相同；`/analysis` 內容對 Telegram HTML 安全 |

現有 Java 測試可直接當案例來源，優先：`SpotExecutionAttemptPolicyTest`、`TradingViewLiveRecoveryTest`、`BtcDra*Test`、`SpotFillReceiptEvidenceTest`。

歷史資料不完整時，Rust 版要明確告警，不可只呈現「沒有訊號」。這是通知行為的新增，不改交易決策。

### 影子模式的限制

影子程序**不可寫任何共用表**：
- 寫 `md_kline` 會搶走 bar，Java 那次就不評估，可能漏買或漏賣。
- 寫 `bt_decision_audit` 或 evidence 會污染 Java 的去重與狀態。

所以影子程序自己訂閱行情、結果寫本機檔，DB 只用 `SELECT` 權限帳號。分兩步：先在本機對匯出資料重播；再視第 7 節決定是否在伺服器旁路執行。OKX 只用唯讀 key。

### 正式資料唯讀比對（2026-12-23，使用者同意匯出）

匯出檔在 repo 之外。正式機部署版本 `a94a5417`，`src/main` 與移植基準相同。

| 項目 | 筆數 | 結果 |
|---|---|---|
| 509：正式日線，Java 與 Rust 重算（含 aarch64 `exp` 模擬） | 3415 根 | 逐位元相同 |
| DRA：正式小時線，Java 與 Rust 重算狀態鏈 | 69920 根 | 相同 |
| DRA：正式機實際存下的狀態 | 3595 筆 | 雜湊與還原全部正確 |
| DRA：相鄰狀態逐小時接續 | 3592 段 | Rust 全部算出和 Java 相同的下一筆 |
| DRA：兩筆重新初始化的狀態 | 2 筆 | 依 `900d651e` 之前的舊規則重算相同（寫入時間早於該修正） |

#### 持倉與委託（同一批匯出，2026-12-23）

持倉 54 列（未平倉 12：509 8、舊 508 移交 3、DRA 1）與委託 2 列載入本機測試庫。

- 報表與 MCP：54 個回應中 51 個相同；3 個是已知差異（兩個停用的 Donchian 工具、根路徑 404）。分類為 8 筆 TV509、1 筆 DRA 依單筆淨利目標自動出場，3 筆移交部位不自動出場，沒有未確認的預留。
- 出場下單：Java 與 Rust 的實盤服務各跑 20 個價格情境，接假 OKX。下單內容、持倉列、委託列、DRA 狀態與決策紀錄全部相同（`SIGNAL_EVAL` 除外，Java 端直接呼叫實盤服務，不經評估器）。最高價情境 9 筆全部賣出，3 筆移交部位保持未平倉。

沒有涵蓋：買進路徑（情境裡沒有買訊）；部分成交與逾時（只有先前的合成情境）；正式機的策略 485 設定（未匯出，用預設值）；通知；`bt_decision_audit`（不在匯出範圍，手冊 2.3 的重播仍未做）；ARM64 實機。

#### ARM64 模擬器測試（2026-12-23）

本機用完即刪的 Docker 容器（`ubuntu:24.04`）交叉編譯 `aarch64-unknown-linux-gnu`（Rust 1.94.1），用 `qemu-aarch64-static` 執行。Java 是 `openjdk-21-jre-headless 21.0.13.1+2-1~24.04.1` 的 arm64 套件。沒有連正式機，匯出資料唯讀掛載。**這是模擬器，不是實機驗證。**

| 項目 | 結果 |
|---|---|
| 編譯服務與影子程式 | 成功 |
| workspace 中不需資料庫的測試（含合成基準） | 全數通過 |
| ARM64 Java 跑 `ExpProbe`：`exp-aarch64.txt` | 6000 筆零差異（直譯與 JIT 後） |
| 同上，`exp.txt`（x86 的值，對照用） | 有差異，表示探測分得出兩個平台 |
| ARM64 Java 由合成輸入產生基準，比對入庫檔案 | 4 個檔案相同 |
| ARM64 Java 由匯出 K 線產生輸出，比對先前 x86_64 模擬的輸出 | 4 個檔案相同 |
| ARM64 Rust 比對 ARM64 Java（匯出 K 線，509 與 DRA） | 通過 |
| ARM64 Rust 對匯出的 DRA 狀態（`real_data`） | 計數與 x86_64 相同 |
| 服務程式啟動 | 可執行；沒給資料庫位址，讀設定時退出 |

沒有涵蓋（這一輪）：需要資料庫的測試（見下一節）、真實網路、效能與記憶體、實機 CPU 與核心行為。`build.sh` 沒有在這次執行。

#### ARM64 資料庫情境測試（2026-12-23）

同樣是模擬器。容器內另裝 x86_64 的 MySQL 8.0.46 當臨時測試庫（正式機與先前本機測試用的版本不在此比較），表結構取自本機用 Java 產生的空表，交易所是假的。

62 個需要資料庫的測試，61 個通過。失敗的是 `lane-dra` 的 `two_processes_buy_and_sell_at_most_once`：

| 執行方式 | 失敗次數 |
|---|---|
| ARM64（QEMU） | 19／20 |
| x86_64，同一容器，不限 CPU | 0／40 |
| x86_64，限 1 顆或 2 顆 CPU | 20／20、20／20 |

所以和 ARM64 無關，是時序造成的。先前在開發機上通過是因為時序剛好沒有撞上。

**缺陷（已修，見下）：** 修正前兩個程序同時評估同一根 K 線時，Rust 版的 DRA 會永久停住。

1. `evaluate_runtime` 的查詢是各自獨立的：先查「這根 K 線是否寫過」，再還原狀態。另一個程序在中間提交，就會寫入一筆 `AUDIT_STATE_DIVERGENCE` 阻擋紀錄。
2. 這筆阻擋紀錄帶著舊狀態，又是最新一筆，之後的還原一直採用它。
3. 之後每根 K 線都被同一原因擋下（實測連續 5 根），不買也不停利，不會自己恢復。

沒有觀察到重複下單。Java 版的還原邏輯相同，但整個評估在一個 `@Transactional` 裡，讀到同一份快照，依此推斷不會走到第 1 步（沒有用 Java 實測並行）。

正式機上只有單一 Rust 程序持有執行鎖時不會觸發；Java 與 Rust 同時寫入（Java 不取這把鎖）時可能觸發。

**修正（2026-12-23）：** 正式路徑改用 `runtime::evaluate`：所有查詢與寫入在同一個 `REPEATABLE READ` 交易裡，和 Java 的 `@Transactional` 一致。兩個寫入者若在彼此提交前讀取，會各寫一組相同的紀錄（Java 也是如此），下單仍由 `bt_spot_execution_attempt` 的預約擋重。

| 驗證（x86_64，Windows，MySQL 8.4） | 修正前 | 修正後 |
|---|---|---|
| 新增測試：另一寫入者在評估途中提交 | 失敗 | 通過 |
| 原並行測試，限 1 顆 CPU，10 次 | 6 次失敗 | 0 次失敗 |
| workspace 測試（不含需匯出資料的 `real_data`） | | 127 通過、0 失敗 |

修正後的版本沒有在 ARM64 模擬器重跑。還原邏輯沒有改：已經寫入的 `AUDIT_STATE_DIVERGENCE` 紀錄仍會擋住後續 K 線（與 Java 相同）。Java 不取 Rust 的執行鎖，切換時仍要照手冊先停 Java。

## 6. 切換與回退

使用者的目標改為直接替換（不等 14 天影子運行），步驟、回退與風險見 `docs/rust-cutover-runbook.md`。該手冊不是 P6 授權。

### 防止兩邊同時下單

1. **API key 隔離（主要防線）**：Rust 用新的 OKX key。影子階段是唯讀權限。切換時撤銷 Java 那把 key 的交易權限，誤啟動的 Java 就下不了單。（2026-12-23 使用者改為預設沿用原金鑰，這項保護改為可選，見切換手冊。）
2. **不重疊**：先停所有 Java 實例（8084 與 8085），確認程序不存在，再啟 Rust。
3. **阻止舊部署**：切換的 commit 讓 `deploy.sh` 不再啟動 Java。
4. Rust 自身啟動時取 MySQL advisory lock，避免兩個 Rust 實例。這不能擋 Java，所以不是主要防線。

因此部署方式要從 blue/green 改成「停舊、啟新」，會有短暫停機。停機應避開 UTC 整點與 00:00（日線與小時線收盤），否則該根 bar 不會被評估。Rust 版之後的日常部署同樣不重疊。

### 切換前檢查

- 沒有 `RESERVED`／`SUBMITTING`／`SUBMISSION_UNKNOWN`／`PROVIDER_ACCEPTED` 的 attempt，沒有手續費 `PENDING`。
- 沒有未解決的 509 `BUY_RESERVED`／`SELL_RESERVED` 列。
- 沒有還掛著 OCO 的部位（若決定不搬 OCO）。
- DB 中最新 DRA 狀態能被 Rust 還原且雜湊相符。
- 正式環境變數逐一對照，特別是 `TRADING_RUNTIME_EVIDENCE_ENABLED`。
- OKX 餘額與帳本對帳一致，記下 12 筆（屆時實際筆數）部位快照。

### 切換當下

先以 `execution=off` 啟動 Rust，確認 health、行情、狀態還原、對帳讀取正常，使用者確認後才改成 `live`。

### 回退

1. 停 Rust，撤銷 Rust key 的交易權限。（2026-12-23 使用者改為預設沿用原金鑰，這項保護改為可選，見切換手冊。）
2. 檢查上面的未完成清單。有未完成訂單時先在 OKX 查清楚，不可直接啟 Java。
3. 恢復 Java key 交易權限，部署切換前的 commit。

回退成立的前提：Rust 寫下的每一列 Java 都讀得懂。P5 要有「Rust 寫、Java 讀」的反向測試（含 DRA 狀態雜湊）。

### P2 結果（2026-12-23）

做法：同一個本機 MySQL（合成資料）加假 OKX，Java 與 Rust 背靠背打同一組 54 個請求比對。比對前只去掉每次執行都會變的時間、行情年齡、JSON 鍵順序與 CRLF。

`unresolved` 與 `clean` 兩組資料、以及 OKX 餘額／行情／Grid 三種失敗，各為 51/54 相同。其中三種失敗情境是兩邊同樣回錯或 `MISSING_PROOF`。假 OKX 沒有收到任何 POST。

仍不同或沒做到：

- `analyzeBtcDonchianShadowGoldenParity`、`getBtcDonchianShadowReadiness` 回固定的已停用內容（依第 2 項決定）。
- `/api` 以外的路徑：兩邊都是 404，Java 附 Tomcat HTML，Rust 是空內容。
- 資料庫錯誤訊息裡的類別名稱不同（沒有 Java 例外名稱）。
- 行情 WebSocket client 已寫好、只對本機測試伺服器測過，服務啟動時**不訂閱**：Java 收到 K 線會寫 `md_kline`，寫入留到 P4。
- advice 監控只更新本機狀態檔，Telegram 通知沒有移植（P3）。Rust 與 Java 不可共用狀態檔（兩邊的檔案鎖互不相擋）。
- 尚未驗證：正式資料、真實 OKX 私有 API、ARM64、資料庫斷線時的各端點行為。

### P4 結果（2026-12-23）

`rust/crates/shadow`（執行檔 `agora-shadow`）：唯讀連線、不建立下單 client。

- `watch <檔>`：讀 Java 已寫入 `md_kline` 的收盤 K 線，算出 Rust 會寫的決策列並附加到本機檔；同時自己訂閱行情，串流值與表內不同就記下。
- `replay <檔> <起> <迄>`：重播一段歷史（UTC，例如 `2027-01-01T00:00:00`）。
- `compare <檔>`：和 Java 的 `bt_decision_audit`（DRA 另比狀態雜湊）比對，列出差異、最長無差異連續天數、是否涵蓋 DRA 狀態跨日更新。

環境變數和 Java 相同（資料庫帳號與 OKX key 用唯讀的）。DRA 的決策以「該根 K 線之前」的狀態重算，所以 Java 寫過之後仍可比對。JSON 內的數字按浮點值比對（MySQL 的 JSON 欄位會把 `91700.00000000` 存成 `91700.0`）。

**完成條件未達成：14 天連續運行沒有做**，需要 aarch64 的執行位置與正式資料。本機測試只用 Rust 自己寫的列當「Java 側」，驗的是重播與比對流程，不是兩邊一致。

### P5 結果（2026-12-23）

- `rust/crates/trade`：唯一能下單的 crate。只有 `TRADING_EXECUTION=live` 會建立下單 client；POST 不重送、不跟隨重導。
- `rust/crates/lane-509`、`lane-dra`：決策與寫入分開，下單流程、attempt、持倉標記、佐證列照 Java 移植。
- 故障注入（假 OKX＋本機 MySQL）：回應遺失（下單前、下單後）、502、拒單、部分成交、手續費延遲、查無、送單中重啟、兩個實例同時跑、接手半途狀態，買賣兩邊。任何情境下同一 client order id 最多送出一次。
- 反向測試（Rust 寫、Java 讀）：Java 的引擎還原 Rust 寫下的全部 94 個 DRA 狀態，canonical JSON 與 SHA-256 相同；Java 服務讀四組 Rust 寫的訂單／持倉資料庫產生報告，差異只有兩個停用的 Donchian 工具、404 頁面，以及策略清單的列出順序（Java 每次啟動順序不同）。

主程式接線（`TRADING_EXECUTION=off|live`，預設 `off`）：

- `off`：和原本一樣，唯讀，不訂閱行情、不寫資料庫、不建立下單 client。
- `live`：取得 MySQL `GET_LOCK` 後訂閱行情、寫 `md_kline`、依 509→DRA 順序跑下單流程、每小時補缺口、DRA 每 10 分鐘對帳。缺資料庫、OKX 三項憑證、`TRADING_OKX_ENABLED=true` 或 `MARKET_WS_AUTO_SUBSCRIBE_ENABLED=true` 就不啟動。
- 新增環境變數：`TRADING_EXECUTION`、`TRADING_OKX_WS_URL`、`TRADING_OKX_PUBLIC_BASE_URL`。其餘沿用 Java 的名稱。
- 那把鎖只擋第二個 Rust 程序，擋不住 Java（Java 不取鎖）。切換仍要靠撤銷 Java 的交易 key。（2026-12-23 使用者改為預設沿用原金鑰，這項保護改為可選，見切換手冊。）
- 缺口補齊和 Java 一樣只在 `META_CONTROL_HOURLY_ORCHESTRATOR_ENABLED=true` 時執行；範例設定是 `false`，切換前要核對正式值。
- DRA 訂單不明時每 10 分鐘告警一次直到解決（通知開啟時）。Java 這條線沒有 Telegram 通知。

沒驗證：真實交易所 WebSocket／REST、Linux `SIGTERM` 收尾、重連次數用盡後的告警、Java 與 Rust 寫入時間欄位的時區是否一致。

照 Java 保留、但切換前值得決定要不要改的行為：

1. 沒送到 OKX 或被拒絕的訂單會永遠保持預留／`SUBMISSION_UNKNOWN`。509 因此停止所有買賣；DRA 的買單擋住之後的買入、賣單擋住出場，直到有人手動改資料。
2. DRA 送單失敗時 Java 用舊的實體覆寫整列持倉；若維護工作恰好在兩次寫入之間套用成交，持倉會退回未成交而 attempt 顯示已成交（讀程式得知，沒有測試能強制這個交錯）。
3. 509 的對帳只在收到新的日線時執行。
4. 掛在 `live` 狀態的訂單不會被取消。

沒驗證：真實 OKX（含真的 15 秒逾時）、正式資料、aarch64、兩個獨立作業系統程序（測試用同一程序內的兩個實例模擬）。

## 7. 決定事項

2026-12-23 使用者回覆「照建議」，下表建議欄即為決定。例外：

- 第 8 項：P0–P3 完成後再問一次。
- 第 9 項：demo key 由使用者自己建立，P5 開始前提供步驟。
- 第 12 項：**尚未回答**。repo 文件沒有列出任何客戶端，改寫期間使用的 Claude Code 工作階段沒有掛載本服務的 MCP。在得到答案前，MCP 協定與回傳編碼一律比照 Java。
- 第 2 項決定不搬 Donchian，兩個相關 MCP 工具的處理方式（回覆已停用或移除）在 P2 決定；預設保留工具名並回覆已停用。

| # | 問題 | 建議 |
|---|---|---|
| 1 | 同一個 repo 還是新 repo？ | 同 repo 的 `rust/`：fixtures、文件、部署腳本在一起，回退容易 |
| 2 | Donchian SHADOW（目前 OFF）要搬嗎？ | 不搬。兩個相關 MCP 工具回覆「已停用」或移除（移除會改工具數） |
| 3 | OCO poller、private WS、orphan reconciler（關閉中）要搬嗎？ | 不搬，前提是確認沒有掛 OCO 的部位。DRA 對帳時鐘照搬 |
| 4 | AgoraMarket 匯率 client（沒人呼叫）要拿掉嗎？ | 拿掉，同步改 `AGENTS.md`、`SERVICE_BOUNDARY.md`、部署腳本 |
| 5 | DRA 既有狀態：逐位元組相容，還是寫一次性轉換？ | 相容。轉換要改正式資料，回退也更難 |
| 6 | 已知的疑似缺陷（下列）要順便修嗎？ | 切換前不修；切換穩定後逐項另案 |
| 7 | P0／P4 需要正式資料：給唯讀 DB 帳號，或由你匯出檔案？ | 先匯出檔案 |
| 8 | P4 影子程序要在伺服器上跑嗎？（等於一次部署） | P0–P3 完成後再決定 |
| 9 | P5 要用 OKX demo 帳戶驗證真實 API 行為嗎？（需要你建立 demo key） | 要。假 OKX 測不出欄位格式錯誤 |
| 10 | 通知：只換掉程式，還是連 Telegram 這個管道也換掉？ | 保留 Telegram，重寫通知層 |
| 11 | 要能在聊天裡下指令／按按鈕嗎？ | 第一版只送出；見第 8 節 |
| 12 | 哪些 MCP 客戶端在用 `/api/mcp`？ | 請告知；決定回傳編碼能否整理 |
| 13 | 改寫期間凍結 Java 版功能變更？ | 凍結，緊急修復除外 |

第 6 項的清單：
- 509 買單送出前沒有查詢也沒有 claim。
- `bt_live_signal` 整筆覆寫、沒有版本欄位。
- DRA 沒有任何 Telegram 告警（新通知層可加，不影響交易，建議做）。
- WS 重連 5 次後永久停止、沒有停滯偵測。
- Binance 日線沒有回補路徑；啟動不補評估；509 失敗當天不重試。
- 時間標籤 `+08:00` 與實際 UTC 不符。
- `/api/mcp/message` 未受保護（Rust 版天然不存在）。

## 8. 通知層設計（P3 已實作，只用假通道測過）

### 現況問題

- 掛單建議直接呼叫 Telegram，不寫 `tg_notification_log`。
- 正式機 `TRADING_BTC_ORDER_ADVICE_NOTIFICATIONS_ENABLED=false`（2026-10-07 起），但驗收文件仍寫已啟用；狀態停在待發送，外面分不出是靜音還是故障。
- `tg_notification_log` 只保留約一個月且與其他服務共用；`INFO` 紀錄只代表已入佇列，不代表送達。
- 佇列在記憶體，失敗不重送，重啟即遺失。
- 多層靜音（vacation、市場類、分桶冷卻）各自判斷。
- `TELEGRAM_HTTP_PROXY` 實際無效。

### 設計

**單一出口。** 業務程式只能發出 `Notice`，不能直接碰 Telegram。

```
Notice { kind, severity, dedupe_key, title, body, facts, created_at }
      → policy（啟用？靜音？冷卻？重複？）
      → outbox（持久化）
      → sender（通道 trait：Telegram、假通道、日後其他）
```

**每則都有結果。** 狀態：`QUEUED → SENT(message_id)`，或 `SUPPRESSED(原因)`、`RETRYING(次數, 下次時間)`、`FAILED(錯誤)`、`UNKNOWN`。被關閉或靜音的也要寫紀錄與原因。

**儲存。** 本機 SQLite 檔（單一實例，不需改共用 DB）。保留期間自訂，建議 1 年。為了相容，送出的訊息仍照舊寫一筆 `tg_notification_log`。

**重試。** 429 照 `retry_after`；5xx 與連線失敗指數退避；4xx 直接 `FAILED`。Telegram 沒有冪等鍵，請求送出後逾時記 `UNKNOWN`：`CRITICAL` 重送並標「可能重複」，其他不重送。

**去重與合併。** `dedupe_key` 加冷卻時間，規則集中一處。`CRITICAL` 不受冷卻與假期靜音影響。

**看得到狀態。**
- 啟動時送一則摘要：版本、各通知類別開或關。
- 每日摘要：策略狀態、部位、昨日送出／抑制／失敗各幾則、最後一次行情時間。沒收到摘要就代表系統有問題。
- 報告端點與 MCP 安全狀態列出通道健康與最近失敗（新增欄位需確認不影響驗證腳本）。
- Telegram 本身故障時從 Telegram 收不到告警，所以 health 端點也要反映；是否加第二通道併入第 10 題。

**通知失敗不影響交易。** 寫 outbox 失敗只記 log，不阻擋下單流程。

**新增告警**（現在沒有）：DRA 送單不明／對帳卡住、行情停滯或 WS 停止重連、歷史資料不完整、策略評估例外、DRA 狀態還原失敗。

### 參考舊專案 CryptoTradingBot（唯讀，2025-02-16 `ff5cdeb`）

| 做法 | 是否沿用 |
|---|---|
| 固定主選單與指令清單（`/start`、`/help`、`/status`、`/signal`…）、按鈕集中定義成 enum | 沿用設計，前提是能接收訊息 |
| 版型與傳送分開（`MessageTemplates`、按訊息類型的 builder） | 沿用。Rust 用每種 `kind` 一個純函式渲染，可做快照測試 |
| 分段標題、條列、末尾更新時間 | 沿用。時間統一標明時區 |
| 查詢失敗回固定錯誤訊息並附主選單 | 沿用 |
| 未知指令提示用 `/help` | 沿用 |
| 業務程式直接組訊息送出、沒有紀錄、去重、重試 | 不沿用 |
| 指令沒有限制誰可以用 | 不沿用。若做互動，只接受白名單 chat id |
| 版型含止損、倉位建議、做空等本服務沒有的欄位 | 不沿用 |

該專案的 `TelegramMessageFormatter.java` 只略讀方法清單與部分內容；沒有讀任何設定檔。

**互動功能的限制。** 依 `SERVICE_BOUNDARY.md`，webhook 與指令分派屬 AgoraMarketAPI。同一個 bot 只能有一個接收端，本服務不能另外 polling。要做按鈕有兩條路：AgoraMarketAPI 轉呼叫本服務的唯讀端點（建議，需改那個 repo），或本服務另開一個 bot。互動一律唯讀，不提供任何下單指令。

### P3 結果（2026-12-23）

`rust/crates/notify`：`Notice` → 規則 → 本機 SQLite outbox → 通道（Telegram 或假通道）。假通道情境測試通過；另以本機假 Telegram 跑過整個服務（啟動摘要、掛單建議、每日摘要各送一則，建議狀態轉為 `TELEGRAM_ACCEPTED`）。P2 對照仍是 51/54。沒有送出任何真訊息。

**預設不送。** 要送必須明確設 `TRADING_NOTIFY_CHANNEL=telegram`（只有 token 不夠）。

| 變數 | 預設 |
|---|---|
| `TRADING_NOTIFY_CHANNEL` | `off` |
| `TRADING_NOTIFY_DISABLED_KINDS`（逗號分隔） | 空 |
| `TRADING_NOTIFY_MUTE`（假期靜音，`CRITICAL` 除外） | `false` |
| `TRADING_NOTIFY_OUTBOX_FILE` | `~/.agora-state/notifications.sqlite` |
| `TRADING_NOTIFY_RETENTION_DAYS` | `365` |
| `TRADING_NOTIFY_DAILY_HOUR`（台灣時間） | `9` |

掛單建議另受 `TRADING_BTC_ORDER_ADVICE_NOTIFICATIONS_ENABLED` 控制。新增端點：`/api/trading/internal/reports/notifications`、`/api/actuator/health/notifications`（不影響整體 health）。

與上面設計不同或沒做到：

- 沒有寫相容用的 `tg_notification_log`：本段不得寫共用庫。切換前要決定是否需要。
- 已接上的通知只有啟動摘要、每日摘要、行情停滯（讀 `md_kline`）和掛單建議。DRA 訂單不明、DRA 狀態還原失敗、策略評估例外、歷史不完整只有版型與規則，來源在 P4／P5。WebSocket 停止重連的告警未做（服務不訂閱）。
- MCP 安全狀態沒有新增欄位（保持與 Java 一致），改用上面的兩個新端點。
- 假期靜音是開關，不是 Java 的正規表示式。超過 4096 字的訊息記 `FAILED`（每日摘要會先截短）。
- 互動按鈕未做（需改 AgoraMarketAPI）。第二通道未做（第 10 題）。
- 切換時 Java 與 Rust 不可同時開通知，否則重複發送。

## 9. 主要風險

| 風險 | 影響 | 對策 |
|---|---|---|
| 切換時重複下單 | 真金損失 | key 隔離、不重疊、切換前檢查 |
| DRA 狀態雜湊不符 | DRA 停擺 | P1 用全部歷史 evidence 驗證，切換前再驗一次 |
| 509 浮點差異 | 之後訊號全部偏移 | 全歷史逐 bit 比對 |
| 影子程序污染共用表 | Java 漏單 | 唯讀 DB 帳號 |
| 正式機環境與文件不同 | 行為不一致 | 切換前逐一核對實際值 |
| 改寫期間 Java 又改 | 基準漂移 | 凍結功能變更 |
| 509 訊號一天一次、實盤樣本少 | 影子期間可能沒有任何買賣訊號 | 主要靠歷史重播與故障注入，不把影子期當成下單路徑的證明 |

最後一項要特別注意：影子模式只能證明「決策相同」，下單與對帳的正確性靠 P5 的測試。

## 正式機比對發現的判定差異（2026-12-23，已修）

`getOpenSpotPositions` 的已平倉績效有一筆（TV509）Java 判為 `UNRECONCILED_BASE_QUANTITY_OR_DUST`，Rust 判為已對帳。原因是 Rust 帳本的容許值寫成 1e-8，Java `SpotFillReceiptEvidence.near` 是 1e-12。帳本的回條計算改成照 Java：容許值、base 手續費換算 USDT 時四捨五入到 8 位、分配量檢查、錯誤代碼、接受字串型數字。只有唯讀報表用這段；509 成交入帳原本就照 Java，DRA 出場用的 1e-8 對應 Java 自己的 `DUST_QTY`。

## 切換阻擋缺陷：509 不接受 `SCORE_BUY_V2`（2026-12-23）

- **現象**：正式機唯讀重播，509 的 60 天全部 `unsupported strategy type`，另有 93 條 `only Java has SIGNAL_EVAL`。
- **原因**：正式機策略 485 的類型是 `SCORE_BUY_V2`（Java 的 `ScoreBuyV2Strategy` 一律委派給 `ScoreBuyStrategy`）。Rust 只接受 `SCORE_BUY`，本機測試資料也只插 `SCORE_BUY`。
- **影響**：若切換，509 每根日線在讀策略時就失敗，**不買、不出場、不對帳未完成訂單**，也沒有稽核紀錄。DRA 不受影響。
- **修正**：兩種類型都接受（和 Java 一樣不分大小寫），稽核的 `strategyType` 寫資料庫原值；live 啟動前先檢查策略列。測試的策略列改用 `SCORE_BUY_V2`。
- **`config_json`**：Java 強制 parity 模式，實盤判斷只受 `tradingViewRequireFullHistory` 與 `tradingViewReplayStartTime` 影響，兩者 Rust 都讀。`bt_strategy.enabled` 兩邊都不看。正式機 485 的實際內容仍未匯出，以重跑 2.3 驗證。
- **驗證**：本機 130 項測試通過（含資料庫情境）、clippy 與 fmt 乾淨。未在正式機重跑重播，未在 ARM64 重跑。

## 三個會讓實盤安靜停住的缺陷（2026-12-24，本機已修，未部署）

以下三項 Rust 原本照 Java 行為，現在刻意和 Java 不同。

| 項目 | Java | Rust 現在 |
|---|---|---|
| 行情重連 | 連續 5 次失敗後放棄該串流 | 照樣送一次通知，之後每 60 秒持續重連；中斷期間 `health/execution` 回 503，收到資料後恢復 |
| 連線握手 | 沒有另設上限 | 30 秒逾時 |
| 下單明確被拒或連不上 | 保留維持未確認，之後只對帳 | 解除保留：509 買單關閉（該 K 線不重送）、賣單還原持倉；DRA 嘗試記為 `REJECTED`，`provider_order_id` 記 `NOT_PLACED-<代碼>-<clOrdId>` |
| 卡住的保留 | DRA 只報查不到的嘗試；509 只在送單當下告警 | 直接查資料列，重啟後也會報（`ORDER_STUCK`，每列每 6 小時一次） |

- **不讓程序結束的理由**：出場、對帳和維護可以照常跑，也不會在長時間斷網時用完 systemd 15 分鐘 5 次的重啟上限後永久停住。
- **哪些算明確被拒**：只有連線沒建立成功，或回應 `code=1`、沒有 `ordId`、且 `sCode` 是 `51000`、`51006`、`51008`、`51020`、`51121`、`51131`、`51201` 之一。其他代碼、逾時、斷線、5xx、查不到一律維持保留，由人工處理（步驟見切換手冊「卡住的訂單」）。清單故意保守，漏掉的代碼只會變成人工處理。
- **OKX 保留期限**：官方文件寫「未成交就撤銷的訂單只保留 2 小時」是針對訂單歷史；單筆查詢是否同樣如此沒有查證到原文。設計上查不到永遠不視為沒成交。
- **回退到 Java**：新寫入的標記與狀態都是 Java 認得的值。

## 設計檢查的另外五項（2026-12-24，本機已修，未部署）

| 項目 | 是否成立 | 處理 | 和 Java 的差異 |
|---|---|---|---|
| 4 長中斷後 DRA 停住（含出場） | 成立 | 缺口補齊往回補到 DRA 狀態停下的地方（30 天內）；其他讓每根 K 線被擋的原因一律告警 | Java 只回看 25 小時 |
| 5 509 漏掉日線 | 成立 | 只告警（`DAILY_BAR_MISSED`），不補下單 | Java 沒有告警 |
| 6 零頭擋住買入 | 成立（讀程式） | 只告警，關閉與否由人決定 | Java 沒有告警 |
| 7 部位列與嘗試紀錄之間當機 | 成立 | 沒有任何嘗試紀錄的保留自動關閉（送單前一定先有紀錄，所以沒有送出過） | Java 永久保留 |
| 8 手續費一直查不到擋住出場 | 程式上會擋；OKX 是否真的會這樣沒有證據 | 超過 30 分鐘告警 | Java 沒有告警 |

- 補回的舊 K 線超過訊號時效（預設 15 分鐘），不會下單；只讓 DRA 狀態往前走。
- 補齊在每小時 01 分執行，長中斷後大約一到兩小時恢復出場判斷。
- 中斷超過 30 天（`CATCH_UP_LIMIT_EXCEEDED`）仍然停住，只會告警。可選的解法：重新 bootstrap 狀態（虛擬部位歸零），或讓出場不依賴 runtime 狀態。兩者都改變交易行為，尚未決定。
- 509 漏掉的日線若要補做，需要定義時效（例如收盤後幾小時內），也是交易行為的改變，尚未決定。
