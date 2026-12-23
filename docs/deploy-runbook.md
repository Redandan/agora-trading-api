# Trading Deployment Runbook

> **This runbook deploys the Java service, which is no longer in production.**
> Since 2026-12-23 16:33 UTC production runs the Rust service under systemd; see
> [rust-cutover-runbook.md](rust-cutover-runbook.md). Use this file only as part
> of a rollback, after the Rust service is disabled (section 4 there). The
> owner 509 and DRA limits below still describe the authorized configuration.

## Scope

This runbook covers deployment of the standalone Trading service and the
explicitly authorized owner 509 plus DRA LIVE configurations below. It does not authorize
manual/test orders, OCO/Grid mutations, fund movement, Earn actions, database
migrations, or unrelated production data changes.

Use `split-acceptance-status.md` for the current deployed handoff and
`current-design-debt-and-next-actions.md` for current maintenance priorities.
Historical commands in Git history or `SPLIT_PROGRESS.md` are not deployment
instructions.

The automated test tree and non-deployment scripts were intentionally removed
during the strategy-first simplification. Historical documents may still name
retired scripts; those names are not runnable instructions.

## Required server state

Default application directory:

```bash
/home/ubuntu/agora-trading-api
```

Default secrets file:

```bash
/home/ubuntu/.env.trading.secrets
```

Required deployment values include:

```bash
AGORA_MARKET_BASE_URL=https://agoramarketapi.purrtechllc.com
AGORA_MARKET_INTERNAL_API_KEY=<configured internal key>
AGORA_MARKET_INTERNAL_TIMEOUT_MS=3000
TRADING_MCP_KEY=<configured MCP key>
SPRING_DATASOURCE_URL=jdbc:mysql://<host>:3306/agora_market
SPRING_DATASOURCE_USERNAME=<configured user>
SPRING_DATASOURCE_PASSWORD=<configured password>
SPRING_JPA_HIBERNATE_DDL_AUTO=validate
SPRING_FLYWAY_ENABLED=true
SPRING_FLYWAY_TABLE=trading_flyway_schema_history
SPRING_FLYWAY_BASELINE_ON_MIGRATE=true
SPRING_FLYWAY_BASELINE_VERSION=1
PORT=8084
```

Use `.env.trading.secrets.example` as the complete key inventory. Never commit
the real secrets file.

`TRADING_MCP_KEY` supplies the Trading MCP Bearer credential used by both the
DEV and OPS compatibility properties. Trading has no Guardian key,
External-AI session key, or Telegram approval state. Server-local and dedicated
public MCP checks must send this Bearer key; unknown and unannotated tools fail
closed.

## Owner 509 LIVE deployment contract

The owner authorized this bounded LIVE configuration:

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

Owner 509 sends at most one aggregated buy for a genuine current Binance daily
bar and never replays historical/catch-up signals. It may aggregate eligible
509 lots into one profit-only sell. Every provider submission has a durable
reservation and OKX client order ID; an ambiguous result is alerted and never
blindly retried. OKX Native Spot Grid remains independently configured and its
BTC is outside owner 509 inventory.

Market-data startup has one global switch and a provider safety allowlist:

```bash
MARKET_WS_AUTO_SUBSCRIBE_ENABLED=true
MARKET_WS_AUTO_SUBSCRIBE_PROVIDERS=binance,okx
```

Donchian remains a research lane:

```bash
TRADING_BTC_DONCHIAN_SHADOW_MODE=OFF
```

DRA defaults to `OFF`. The owner authorized this exact bounded LIVE canary on
2026-07-26:

```bash
TRADING_BTC_DRA_MODE=LIVE
TRADING_BTC_DRA_RISK_MODE=AGGRESSIVE
TRADING_BTC_DRA_LIVE_NOTIONAL_USDT=30.00
TRADING_BTC_DRA_MAX_LIVE_EXPOSURE_USDT=30.00
TRADING_BTC_DRA_LIVE_MAX_SIGNAL_AGE_MINUTES=15
```

DRA's risk-mode extension defaults to AGGRESSIVE (30 USDT new buys), preserving
the previously authorized LIVE allocation. Explicit CONSERVATIVE selects
15 USDT for new buys. Leave both existing notional/cap settings at 30.00.
Omitting the new key also resolves to AGGRESSIVE for existing deployments;
blank/unknown values fail preflight/startup. Mode selection never changes an
existing lot, the virtual cooldown, or the profit-only exit. Read the effective
mode and new-buy amount from `getStrategyRuntimeCatalog`; verification checks
both against the environment selection. No automatic risk sell or stop loss
is added. Owner 509's configuration is independent.

DRA permits one actual OKX spot lot, uses no leverage, and sells only its own
recorded BTC after the profit-only exit condition. It does not authorize a
second lot, 250 USDT live exposure, test/manual orders, OCO, Grid, fund
movement, or Telegram sends.

When enabled, the runtime catalog—not database `enabled` rows or environment
item lists—selects exact streams. Owner 509 uses Binance `BTCUSDT@1d`;
Donchian and DRA use the same deduplicated OKX `BTCUSDT@1h` requirement only
while their respective switches allow evaluation. There is no startup warm-up,
database-change resubscription, or dual-provider divergence setting.

## Retained scripts

The 2026-10-06 repair adds no environment setting, schema migration, timer or
manual order. Verify `DRA_OWNED_QUANTITY_V1`, account risk schema V2 and its
explicit equity valuation basis. Existing DRA quantity repair runs on the
retained receipt clock only with fresh matching BUY proof and no SELL attempt;
acceptance must verify its quantity audit, unchanged provider fills/cost and
no duplicate correction. Binance reconnect warnings require a later recovery
of the same stream and remain subject to a count limit.

The 2026-10-03 execution repair adds no environment setting or schema migration.
The existing ten-minute OCO maintenance callback first invokes DRA receipt-only
reconciliation, even when OCO polling or DRA entry is disabled. It cannot submit
an order. The verifier requires `DRA_PROFIT_EXIT_IOC_V1`, independent receipt
maintenance and the fresh account risk snapshot. Verify the current profile,
existing positions and pending receipts after deployment; never send a test
order to prove the exit adapter. The account risk view explicitly excludes Earn;
reported bot equity is already included, while bot lifecycle PnL is not proved.

| File | Purpose |
|---|---|
| `deploy.sh` | Server-side blue/green deployment and health-gated switch |
| `scripts/deploy_ssh.ps1` | Durable Windows-to-server deployment wrapper |
| `scripts/bootstrap_server.sh` | Clone/update the server worktree and inspect prerequisites |
| `scripts/preflight_server.sh` | Validate environment, dependencies, ports, and script syntax |
| `scripts/install_nginx_path.sh` | Install Trading nginx routes |
| `scripts/rewrite_nginx_trading_routes.awk` | Deterministically rewrite Trading nginx locations |
| `scripts/verify_server.sh` | Verify deployed process, health, routes, metadata, and optional schema comparison |
| `scripts/verify_server_ssh.ps1` | Run the server verifier from Windows |
| `scripts/check_server_runtime_log.sh` | Fail on material runtime errors and operation-like logs |
| `scripts/schema_baseline_compare_server.sh` | Read-only source-to-database table comparison |
| `scripts/schema_baseline_entity_table_parser.pl` | Parse entity table ownership for schema comparison |
| `scripts/validate_env_template.ps1` | Validate the checked-in environment template |

No other script is part of the supported deployment workflow.

## Local build

### BTC order advice release

The V1 advice addition has no schema migration and no order execution. Existing
LIVE/OCO/Grid settings and the ten-tool MCP registry stay unchanged. Read
`btc-order-advice-v1.md` before enabling its separate monitor or Telegram push.
Both new enablement settings default to false. Verify the existing internal
`/analysis` response and new `/btc-order-advice` response with the internal API
key; invalid keys must return 401. Verify that the state file is writable by the
service user and survives blue/green deployments. A missing/invalid quote,
pending execution or inconsistent inventory must invalidate actionable advice.
Do not place a test order to verify this feature. Compare the report against
fresh provider inputs and preserve `UNPROVEN` performance status even when
functional checks pass. Enable Telegram only for the explicitly selected
configured destination; successful API return and actual Telegram acknowledgement
are separate acceptance facts.

The broad historical test tree remains intentionally removed. The narrow
bootstrap and execution-attempt LIVE-contract suite is retained:

```powershell
mvn test
```

Then compile and package the complete application:

```powershell
mvn -DskipTests package
```

Before the next Java change to order submission, fill/fee reconciliation,
position ownership, client-order idempotency, or strategy state, extend the
narrow LIVE-contract tests listed in
`current-design-debt-and-next-actions.md`. Do not restore the deleted generic
AI/backtest test infrastructure.

Before changing a retained shell script:

```bash
bash -n deploy.sh scripts/*.sh
```

Before changing a retained PowerShell script, parse it without executing it:

```powershell
$errors = $null
[void][System.Management.Automation.Language.Parser]::ParseFile(
    (Resolve-Path .\scripts\deploy_ssh.ps1),
    [ref]$null,
    [ref]$errors
)
$errors
```

## Bootstrap

On the server:

```bash
bash scripts/bootstrap_server.sh
```

Bootstrap checks the repository, Java, Maven, AgoraMarket health, secrets-file
presence, and nginx route presence. Warnings do not authorize continuing when
the later preflight fails.

## Deploy

From Windows:

```powershell
.\scripts\deploy_ssh.ps1
```

Or from the server checkout:

```bash
bash deploy.sh
```

`deploy.sh` performs a blue/green deployment, waits on the HTTP actuator health
endpoint, updates nginx only after the new instance is healthy, records deploy
metadata, and invokes server verification. After SIGTERM, deployment waits up
to 60 seconds for the old process to exit before strict post-drain verification.
Timeout preserves old PID metadata and requires inspection, not a blind second
deployment. The checkout update is fast-forward-only and preserves dirty files
and local commits. Do not bypass a failed preflight or
health gate merely to complete a deployment.

The deployment captures the commit before compilation, refuses a changed HEAD
during the build, and passes `-Dapp.git.commit=<built commit>` to the JVM. MCP
captures that metadata at startup rather than reading the current checkout.
`scripts/verify_server.sh` requires MCP's runtime commit to match `app.commit`.
For launches outside this deployment path, provide verified build metadata;
missing metadata is reported as `unknown`, never inferred from a checkout.

## Verify

From Windows:

```powershell
.\scripts\verify_server_ssh.ps1
```

Include the read-only schema comparison when schema ownership or entity mapping
changed:

```powershell
.\scripts\verify_server_ssh.ps1 -SchemaCompare
```

From the server:

```bash
bash scripts/verify_server.sh
```

The default nginx file is `/etc/nginx/sites-enabled/agoramarketapi`, matching
`deploy.sh`. Set `NGINX_CONF` or `NGINX_CONF_GLOB` explicitly for another layout;
unreadable unrelated virtual-host files are not evidence of missing Trading
routes. A docs/tooling-only checkout update may differ from `app.commit`; the
verifier checks the exact diff and refuses runtime drift.

Server verification is evidence of deployment and runtime reachability. It is
not evidence that a strategy is profitable and does not authorize live
execution.

## Nginx installation

Only when initially installing or repairing the Trading route:

```bash
sudo bash scripts/install_nginx_path.sh
```

The dedicated Trading MCP route must remain authenticated. The shared-host
legacy Trading MCP route must remain blocked.

## Schema boundary

Normal deploys do not invent, drop, or clean tables. A checked-in forward-only
Flyway migration may run only when that exact migration is explicitly
authorized as part of the release. The optional compare is read-only:

```bash
RUN_SCHEMA_BASELINE_COMPARE=1 bash scripts/verify_server.sh
```

Do not run Flyway baseline regeneration, table cleanup, or a migration merely
because comparison reports shared marketplace tables. Extra marketplace tables
are expected while Trading and AgoraMarket share `agora_market`.

The explicitly authorized 2026-07-30 release applied
`V4__spot_execution_attempt.sql`. It created
`bt_spot_execution_attempt` with zero initial rows and did not backfill
existing DRA position `263`.

## Failure handling

- If compile fails, do not deploy.
- If preflight fails, correct the environment or dependency; do not bypass it.
- If the new instance fails health, do not switch nginx.
- If server verification fails after a switch, preserve logs and deployment
  metadata before deciding whether to redeploy a known prior revision.
- A running process alone is not proof of correct orders, Grid health, or
  strategy performance.
