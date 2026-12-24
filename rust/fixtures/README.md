# Java 行為基準（P0）

由 `ParityFixtureExporterTest` 產生。輸入是固定亂數種子的**合成 K 線**，不含任何正式資料。`rust/crates/core` 必須逐字重現：在 `rust/` 執行 `cargo test --release`。

## 重新產生

產生器是 Java 測試 `ParityFixtureExporterTest`，隨 Java 原始碼一起移除。要重新產生時，切到最後一個含 Java 的 commit `cc8141220c4ccdabcf1d8f3bb0714ba4b4700da5`（需 Java 21、Maven）。這些檔案現在就是 Rust 必須重現的固定基準。

`*-aarch64` 檔案是正式機平台的值：aarch64 的 `Math.exp` 與 x86_64 不同。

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

`barIndex` 從 0 起算。`bars[0..2158]` 走 `warmup` + bootstrap replayer，第 2159 根前 seed 一次，之後每根走 `step`，順序同 Java 的 `BtcDraRuntimeLaneService#bootstrap`。

## 用自己的日線比對 509

把匯出結果放在 repo 之外的資料夾（`bars.csv`、`series.csv`、`series-aarch64.csv`），再指給 Rust 測試：

```powershell
$env:PARITY_OWNER509_DIR = "D:/parity-real/owner509"; cargo test --release --test parity_owner509
```

目前仍要求 3415 根（2017-08-17 至 2026-12-22）。

## 尚未涵蓋

- 這裡只有合成資料；正式資料的比對結果不在 repo 的 fixtures 裡。
- AI 買點（`TRADINGVIEW_AI_BUY_SIGNAL`）在合成資料中只出現 2 天。
- OKX 請求簽章與 request body、下單與對帳的狀態流程：留在 P5，以假 OKX 情境測試處理。
- MCP 與內部報告的回應對照：留在 P2。

用正式資料和 Java 做的比對在切換前完成，匯出與比對腳本隨 Java 一起移除（見 git 歷史）。匯出檔含真實交易資料，不可放進 repo。
