# Strategy-Driven Minimal Runtime

## Decision

The minimal product is a BTC spot strategy runner plus the exchange-native OKX
Spot Grid integration.

The frozen entry strategy is named `TV_BTC_DAILY_ACCUMULATION_V1`. The active
runtime is `TV_BTC_DAILY_SCORE_BUY_AUTO_EXIT_V2`, owner alias `509`, which keeps
those entries and adds per-lot profit exits. Historical V1 remains archived
under alias `508`; neither alias is a database primary key.

Owner 509 is authorized for bounded OKX spot LIVE execution. Weights `1/2/5`
map to `10/20/50 USDT`, the maximum same-bar aggregate is `80 USDT`, and total
open owner-509 cost is capped at `1 USDT` since 2026-12-30 (was `250 USDT`), so
509 buys nothing new while its open lots still exit. This authorization does not include
manual/test orders, Grid changes, transfers, OCO, or unrelated strategy actions.
Owner 509 is the TradingView-parity baseline; LIVE authorization is not a
profitability claim.

## Donchian SHADOW contract

`BTC_DONCHIAN_20D_10D_V1@v1` was an evidence-only strategy with no exchange
adapter. It was not ported to Rust: its two MCP tools answer that it is
disabled, and `TRADING_BTC_DONCHIAN_SHADOW_MODE=SHADOW` only keeps the OKX
`1h` market subscription. Its rules are in the history of this file.

## Identity correction

| Identity | Current meaning | Disposition |
| --- | --- | --- |
| owner alias `508` | Historical TradingView-validated V1 entry strategy | Preserve as archived display lineage |
| owner alias `509` | V2 score-buy plus automatic profit-only exit | Active LIVE display alias |
| canonical key `TV_BTC_DAILY_ACCUMULATION_V1` | Frozen versioned entry contract defined below | Preserve as archived entry evidence |
| canonical key `TV_BTC_DAILY_SCORE_BUY_AUTO_EXIT_V2` | Current per-lot auto-exit runtime | Register as LIVE under owner 509 |
| production DB `bt_strategy.id=485` | `SCORE_BUY_V2-BTC-1d-MLGated-v1`; captured TradingView Pine parity evidence | Temporary database mapping for migration |
| production DB `bt_strategy.id=508` | `OI_FUNDING_DIVERGENCE`; OKX market features; one-hour strategy | Archive/shadow only; never treat as the daily TradingView strategy |
| `STRATEGY_508_4H_24H_V1` | Later four-hour, 24-hour exit experiment | Retire from the canonical `508` path |

This mapping is required because using the production numeric ID as a strategy
name has already mixed three unrelated contracts.

## Frozen strategy contract

### Performance evidence boundary

The signed-in TradingView chart was rechecked on 2026-07-24:

- the account has the `AI` Pine script and its
  `AI - Strategy 485 NN Export Audit` copy; no separate saved script named 508
  was present;
- the chart is `BINANCE:BTCUSDT`, `1D`, with the same inputs captured by the
  existing parity fixture;
- TradingView displayed total PnL `+660,520.66%`, but the same report was marked
  `INVALID DATA`, showed maximum drawdown `57,401.08%`, and required
  approximately `574,010,850 USDT` of account size;
- the invalid result occurs because Pine `qty=1000/2000/5000` is interpreted as
  BTC contract quantity rather than affordable USDT notional;
- the production read-only 1,095-day parity backtest, interpreting those values
  as USDT notional and charging 0.1% fees, produced 72 intents, `-8.50%` total
  return, and `23.38%` maximum drawdown as of 2026-07-24.

Therefore exact signal parity is proven, but profitable three-year performance
is not. The owner explicitly chose bounded LIVE execution without using
simulated performance as a promotion gate. This limitation remains visible as
economic context and must not become a per-signal platform veto.

All strategy comparisons must separately report realized and unrealized PnL,
then use fee-adjusted total PnL under equal capital as the primary ranking.
Maximum drawdown, utilization, blocked entries, and holding age are required.
Realized-only ranking is invalid for profit-only strategies because losses can
remain indefinitely unrealized.

### Market and clock

- Signal market: `BINANCE:BTCUSDT`.
- Signal interval: `1D`.
- Signal evaluation: closed bars only.
- Signal time zone: Binance daily UTC bars.
- Order timing: calculate after the signal bar closes and submit at the next
  available execution opportunity. This preserves TradingView's default
  next-bar market-order semantics; `process_orders_on_close` is not assumed.
- Execution market: OKX `BTC-USDT` spot. Signal venue and execution venue are
  deliberately separate and must both be written into every intent and fill.
- Missing or stale Binance data produces `SOURCE_UNAVAILABLE`; it must not
  silently substitute an OKX candle.

### Entry intents

The captured Pine contract emits these independent entry intents, in order:

1. `TRADINGVIEW_RELATIVE_LOW`, quantity weight `1`
2. `TRADINGVIEW_POTENTIAL_LOW`, quantity weight `2`
3. `TRADINGVIEW_AI_BUY_SIGNAL`, quantity weight `5`

The original Pine quantities `1000 / 2000 / 5000` are treated as relative
notional weights, not literal live BTC quantities. When more than one intent
occurs on the same bar, the runtime persists every intent and may submit one
aggregated provider order whose weight is the sum of the intents. This preserves
economic exposure while avoiding unnecessary duplicate market orders.

The base notional is runtime configuration. PAPER defaults to `10 USDT` per
weight unit; the default per-order ceiling is `80 USDT`, which permits the
largest possible same-bar aggregate weight `1+2+5=8` without resizing it.
LIVE has no implicit authority and remains unavailable until an operator
explicitly reviews both the base notional and total BTC inventory cap.

### Position and exit semantics

- Position model: BTC inventory accumulation, not one isolated OCO position per
  signal.
- Pyramiding/additions: allowed when a new closed daily bar emits an intent.
- Strategy exit: `NONE` in V1.
- TP, SL, OCO, maximum holding time, trailing stop, break-even movement, aged
  position review, and forced risk reduction are not part of this strategy.
- Performance is mark-to-market BTC inventory performance, including actual
  fees and slippage. It must not be compared with a round-trip/OCO backtest.
- A future sell rule requires a new versioned strategy contract. It must not be
  injected by the platform under the same V1 identity.

The first such strategy version is documented in
`score-buy-auto-exit-v2.md`. It keeps V1 entries and tracks each buy bar as an
independent lot, queuing a profit-only exit after estimated net return reaches
5%. The current source retains V1 as `ARCHIVED` and registers V2/owner 509 as
`LIVE`. Actual OKX fills are stored in `bt_live_signal`; historical PAPER
snapshots remain evidence only and are not consulted by the LIVE order path.

The repository has exact buy-point parity evidence. It does not contain proof
that the original Pine strategy had an exit rule. Therefore adding a local exit
would be an unverified strategy change.

## Runtime modes

Every strategy has exactly one mode:

- `ARCHIVED`: stored and queryable; never evaluated.
- `SHADOW`: evaluated and audited; no simulated or real order.
- `PAPER`: evaluated with durable simulated intents/fills and inventory.
- `LIVE`: may reach an exchange adapter after execution-safety checks.

Only `TV_BTC_DAILY_SCORE_BUY_AUTO_EXIT_V2` under owner alias `509` and the
explicitly configured DRA single-lot canary may be LIVE. The moving average
lane (`TRADING_BTC_MA_ENABLED`, default off in code; length `TRADING_BTC_MA_DAYS`,
default 150) was authorized LIVE on
2026-12-30, and changed to 50 days with one 270 USDT position on 2026-12-31. Its
short side on `BTC-USDT-SWAP` (`TRADING_BTC_MA_SHORT_ENABLED`, default off in
code) was authorized LIVE on 2027-01-01 with one 100 USDT position. All other strategies
are preserved as `ARCHIVED`, `SHADOW`, or `PAPER`; they do not receive their
own schedulers, execution services, or risk pipelines.

OKX Native Spot Grid remains a separate provider-managed lane with separate
capital ownership. This runtime can read Grid status and economic evidence but
cannot create, amend, or stop a Grid. Strategy inventory and Grid inventory
must never consume or sell each other's BTC implicitly.

`getOkxNativeSpotGridStatus` adds `rangeObservations` for each active bot:
`ABOVE_RANGE`, `BELOW_RANGE` or `WITHIN_RANGE` (bounds count as inside), with the
deviation from the nearest bound. A missing, mismatched, invalid, stale (over 60
seconds) or future (over 5 seconds) ticker or range gives `MISSING_PROOF`. These
are observations only; a provider `running` state does not mean the price is in
range. Sub-order lists that are incomplete never support an exact-net or
no-live-orders claim; a stopped bot's live list answers `51291`, which is not
proof that it has no orders.

## Runtime strategy layer

Closed bars are dispatched to owner 509 (`rust/crates/lane-509`) and then DRA
(`rust/crates/lane-dra`); daily bars then go to the moving average lane
(`rust/crates/app/src/live/ma.rs`). There is no shared risk gate, generic OCO behavior,
position-sizing opinion or cross-strategy exchange action; each lane keeps its
own state, evidence and authorized execution path.

## Platform responsibilities

The platform may enforce only mechanical execution safety:

- explicit mode and kill switch;
- exact symbol, interval, source, side, and exchange allowlists;
- closed-bar completeness and maximum signal age;
- a durable unique intent key before submission;
- duplicate prevention across restart and concurrent delivery;
- configured base notional, exchange minimums, per-order maximum, daily order
  maximum, and total strategy-owned inventory cap;
- credential presence and exchange trading availability;
- provider request/response validation and persisted provider order ID;
- partial-fill and rejected-order reconciliation;
- an ambiguous submission outcome is alerted and reconciled, never blindly
  retried;
- provider receipt fields, balances, and inventory ownership are recorded;
  delayed fees remain provisional until reconciled from the provider;
- no sell, transfer, OCO, Grid, or fund action may be inferred from a BUY intent.

These are execution correctness rules. They do not decide whether the alpha is
good.

## Removed from the active decision path

The following are strategy/risk opinions and must not block
`TV_BTC_DAILY_SCORE_BUY_AUTO_EXIT_V2`:

- ensemble votes and external AI/ML promotion gates;
- event-risk, regime, fear/greed, news, Expected-R, and trade-quality gates;
- `VersionedProfitStart` cohort/readiness/snapshot gates;
- generic TP/SL, OCO, trailing-stop, time-exit, and open-position rules;
- cross-strategy exposure optimization;
- independent 508 time-exit and legacy live evaluators;
- strategy-specific schedulers and MCP review-packet chains.

The deterministic online model contained in the captured Pine source remains
inside the strategy calculation. It is strategy code, not a platform ML gate.
Donchian remains an isolated SHADOW evidence lane; it cannot block owner 509
and has no exchange-order adapter.

## Deferred operator choices

The remaining choice is whether later evidence justifies increasing DRA beyond
the authorized one-lot 30 USDT canary. No larger DRA exposure is implicitly
authorized. The accepted limitations, required fixes, economic comparison
contract, and scaling sequence are maintained in
`current-design-debt-and-next-actions.md`.
