# Java 行為基準（P0）

由 `ParityFixtureExporterTest` 產生。輸入是固定亂數種子的**合成 K 線**，不含任何正式資料。`rust/crates/core` 必須逐字重現：在 `rust/` 執行 `cargo test --release`。

## 重新產生

```powershell
mvn test "-Dtest=ParityFixtureExporterTest" "-Dparity.out=$PWD/rust/fixtures"
```

輸出是確定性的；Java 邏輯沒改時 `git diff` 應為空。沒有 `-Dparity.out` 時這些案例會略過。

正式機是 aarch64，它的 `Math.exp` 與 x86_64 不同。`*-aarch64` 檔案用下面的指令產生（在 x86_64 上關掉 `exp` intrinsic，走與 aarch64 相同的 fdlibm）：

```powershell
mvn test "-Dtest=ParityFixtureExporterTest" "-Dparity.out=$PWD/rust/fixtures" "-DargLine=-XX:+UnlockDiagnosticVMOptions -XX:DisableIntrinsic=_dexp"
```

## 內容

| 路徑 | 內容 | 比對方式 |
|---|---|---|
| `owner509/bars.csv` | 2017-08-17 起 3415 根日線 | 輸入 |
| `owner509/series.csv` | 每根的訊號、intent、指標與 NN | `f64` 以 IEEE-754 十六進位位元表示，必須完全相同 |
| `owner509/series-aarch64.csv` | 同上，正式機平台 | 同上 |
| `dra/bars.csv` | 2160 根 bootstrap + 6000 根小時線 | 輸入 |
| `dra/steps.jsonl` | 第 2160 根起每根的狀態 SHA-256；有事件及每 168 根附 canonical JSON、signal、events | 字串逐位元組相同 |
| `dra-capacity/` | 窄幅波動情境，走到虛擬容量上限 | 同上 |
| `execution/cases.jsonl` | 淨數量、進場價、淨報酬、最低賣價、`clOrdId`、下單金額 | `BigDecimal.toString()` 字串相同（含 scale 與指數表示） |
| `math/exp.txt`、`math/exp-aarch64.txt` | 兩種平台 `Math.exp` 的輸入與結果 | 逐位元；`PARITY_EXP_FILE`、`PARITY_EXP_AARCH64_FILE` 可換成更大的樣本檔 |
| `math/ExpProbe.java` | 檢查某台機器的 JVM 是否符合記錄值 | `java ExpProbe.java exp-aarch64.txt`，兩個 mismatch 都應為 0 |

`barIndex` 從 0 起算。`bars[0..2158]` 走 `warmup` + bootstrap replayer，第 2159 根前 seed 一次，之後每根走 `step`，順序同 `BtcDraRuntimeLaneService#bootstrap`。

## 用自己的日線比對 509

把匯出結果放在 repo 之外的資料夾（`bars.csv`、`series.csv`、`series-aarch64.csv`），再指給 Rust 測試：

```powershell
$env:PARITY_OWNER509_DIR = "D:/parity-real/owner509"; cargo test --release --test parity_owner509
```

目前仍要求 3415 根（2017-08-17 至 2026-12-22）。

## 尚未涵蓋

- **沒有用正式資料比對。** 合成資料只證明演算法一致。
- AI 買點（`TRADINGVIEW_AI_BUY_SIGNAL`）在合成資料中只出現 2 天。
- OKX 請求簽章與 request body、下單與對帳的狀態流程：留在 P5，以假 OKX 情境測試處理。
- MCP 與內部報告的回應對照：留在 P2。

## 加入正式資料

整段流程有腳本：`scripts/rust/export_prod.sh`（使用者執行，唯讀匯出到 repo 之外）和 `scripts/rust/compare_real.sh`（本機比對）。以下是它們用到的查詢與指令。

以下查詢只有 `SELECT`。匯出檔含真實交易資料，**放在 repo 之外**，不要提交。查詢需由使用者執行或另行授權。

日線與小時線（`mysql --batch --skip-column-names`，輸出為 tab 分隔）：

```sql
SELECT /*+ SET_VAR(use_secondary_engine=OFF) */
       DATE_FORMAT(open_time,'%Y-%m-%d %H:%i:%s'), open_price, high_price, low_price, close_price, volume
FROM md_kline
WHERE symbol='BTCUSDT' AND interval_code='1d' AND source='binance' AND open_time >= '2017-08-17'
ORDER BY open_time;

SELECT /*+ SET_VAR(use_secondary_engine=OFF) */
       DATE_FORMAT(open_time,'%Y-%m-%d %H:%i:%s'), open_price, high_price, low_price, close_price, volume
FROM md_kline
WHERE symbol='BTCUSDT' AND interval_code='1h' AND source='okx'
ORDER BY open_time;
```

DRA 既有狀態（Rust 直接用它驗證逐小時的狀態轉移與雜湊，不經 Java）：

```sql
SELECT id, evidence_time, features_snapshot_json
FROM bt_runtime_decision_evidence
WHERE policy_mode='BTC_DAILY_REVERSAL_ACCUMULATION_V1' AND symbol='BTCUSDT' AND interval_code='1h'
ORDER BY id;
```

509 的策略參數（確認有沒有覆寫 replay 起點等預設值）：

```sql
SELECT id, strategy_type, config_json FROM bt_strategy WHERE id=485;
```

用匯出的 K 線重跑：

```powershell
mvn test "-Dtest=ParityFixtureExporterTest#owner509Series+draStateChain" "-Dparity.out=D:/parity-real" "-Dparity.klines1d=D:/parity-real/1d.tsv" "-Dparity.klines1h=D:/parity-real/1h.tsv"
```

正式資料的 `dra` 輸出是「從匯出的第一根重新 bootstrap」的結果，不會等於正式機既有狀態；既有狀態的比對要用上面第三個查詢的匯出檔。
