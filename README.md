# agora-trading-api

Strategy-driven BTC-USDT spot trading service.

## Current product boundary

- The owner-facing `509` strategy is the daily BTCUSDT score-buy plus
  profit-only auto-exit strategy defined in
  `docs/strategy-driven-minimal-runtime.md`.
- Its temporary database mapping remains strategy `485`; database strategy
  `508` is a different legacy strategy and must not be treated as the owner
  alias.
- Owner 509 is explicitly authorized for bounded LIVE OKX spot execution:
  weights `1/2/5` map to `10/20/50 USDT`, with an `80 USDT` same-bar order cap
  and `250 USDT` open-cost cap.
- Owner 509 is the TradingView-parity LIVE baseline, not a proven-profitable
  strategy. Performance decisions must include both realized and unrealized
  PnL under equal capital.
- Market WebSockets are derived from the versioned runtime catalog, not
  database `enabled` flags: owner 509 requires Binance `BTCUSDT@1d`, and the
  Donchian lane requires OKX `BTCUSDT@1h` only while it is explicitly SHADOW.
- `BTC_DAILY_REVERSAL_ACCUMULATION_V1` (`DRA`) is authorized as a separate
  one-lot `30 USDT` LIVE canary. Its `250 USDT` multi-lot backtest is research
  context and must not be presented as the economics of the LIVE canary.
- Retired MEI rows remain immutable historical evidence and cannot restore into
  DRA state or enter the active runtime.
- OKX Native Spot Grid remains provider-managed and independently running;
  this service exposes read-only status and economic evidence only.
- Mechanical execution safety remains; legacy strategy selection, AI/ML
  promotion, experimental entries, and strategy-imposed exits are outside the
  minimal path.
- Trading MCP uses one fail-closed Bearer API-key boundary for its read-only
  tool whitelist. The retired Guardian and cross-JVM Telegram approval paths
  are not part of this service.

## Layout

- `rust/` — the service (Rust 1.94.1). Crates: `core` (pure strategy and money
  logic), `adapters`, `trade` (the only crate that can order), `lane-509`,
  `lane-dra`, `notify`, `app` (binary `agora-trading-api`), `shadow`, `research`
  (offline DRA tools, see `docs/dra-research-tools.md`).
- `rust/fixtures/` — recorded behavior of the retired Java implementation that
  `cargo test` must reproduce.
- `rust/schema/` — table structure used by the database tests.
- `scripts/rust/` — build, run, pre-checks and systemd units for the server.
- `scripts/install_nginx_path.sh` — nginx route installation.

## Build and test

In `rust/`:

```powershell
cargo test --locked --workspace
```

The database scenario tests need a local throwaway MySQL (they refuse any other
host and drop databases named `agora_t_*`):

```powershell
$env:AGORA_TEST_MYSQL = "mysql://root@127.0.0.1:33917"; cargo test --locked --workspace -- --include-ignored --skip stored_dra_states
```

`stored_dra_states` checks exported production data and is skipped without it.

## Run locally

Configuration comes from environment variables; see `.env.trading.rust.example`.
`TRADING_EXECUTION` defaults to `off`: read-only, no market subscription, no
database writes, no orders.

```powershell
cargo run --release -p agora-app
```

Health endpoint: `http://localhost:8084/api/actuator/health`

## Safety

- Local builds do not prove what production is running.
- Do not enable live strategies, place orders, change Grid, move funds, run
  migrations, or mutate production configuration without explicit
  authorization.
- Marketplace access stays behind the AgoraMarket internal client or explicit
  HTTP DTO contracts.
- The shared `agora_market` database may contain marketplace tables; this
  service must not delete them.

## Documents

- `SERVICE_BOUNDARY.md`
- `docs/deploy-runbook.md`
- `docs/behavior-differences-from-java.md`
- `docs/strategy-driven-minimal-runtime.md`
- `docs/score-buy-auto-exit-v2.md`
- `docs/btc-dra-runtime-v1.md`
- `docs/dra-research-tools.md`
- `docs/btc-order-advice-v1.md`
- `docs/forward-spot-performance-v1.md`
- `docs/current-design-debt-and-next-actions.md`
