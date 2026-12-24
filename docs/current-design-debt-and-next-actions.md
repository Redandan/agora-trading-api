# Current Design Debt and Next Actions

The dated repair history of the Java service is in git history.

## Product decision

The product is a small strategy-driven BTC spot runtime:

1. owner 509 is the TradingView-parity LIVE baseline;
2. DRA V1 is an independent one-lot, 30 USDT LIVE canary;
3. Donchian remains evidence-only SHADOW;
4. OKX Native Spot Grid remains provider-managed and read-only from this
   service;
5. the platform supplies market data, ownership accounting, idempotent order
   submission, reconciliation, observability, and deployment safety.

Do not restore AI/ML ensemble voting, TQS/Autopilot promotion, shared
strategy-quality gates, generic exits, or a second strategy orchestration
framework without a new versioned requirement and causal evidence. Those
systems increased maintenance cost and blocked strategy intent without proving
economic value.

## Economic comparison contract

Every comparison must use the same initial capital, market window, source,
fees, adverse slippage, and final valuation time. Report these fields
separately:

| Field | Required meaning |
| --- | --- |
| Realized PnL | Net PnL from completed lots only |
| Unrealized PnL | Estimated net liquidation value minus remaining cost |
| Total PnL | Realized plus unrealized PnL |
| Maximum drawdown | Drawdown of total marked-to-market equity |
| Capital utilization | Average and maximum open cost divided by the common capital |
| Blocked entries | Signals skipped because the strategy had no available capital or lot capacity |
| Holding age | Oldest and average age of open lots |

Realized PnL alone is never the ranking metric. A profit-only strategy can make
realized PnL look good by leaving losing inventory open. The primary ranking is
fee-adjusted total PnL under equal capital; realized and unrealized PnL remain
visible as separate diagnostic fields.

Provider receipts are the final source of truth for fills and fees. A database
value derived before the provider fee is available is provisional and must not
be described as exact-net performance.

## Current strategy interpretation

### Owner 509

Owner 509 proves that the runtime can reproduce the chosen TradingView entry
logic and execute it with bounded notional. It is a LIVE baseline, not a
profitable benchmark:

- the 1,095-day parity run produced 72 intents, `-8.50%` total return, and
  `23.38%` maximum drawdown;
- the later fair-reset comparison also left materially negative unrealized
  inventory;
- therefore 509 should remain bounded and must not be scaled on parity evidence
  alone.

### DRA V1

DRA V1 has better historical and out-of-sample economics under its 250 USDT
multi-lot reference model. Production does not run that model. Production is
limited to one 30 USDT lot, so its fair LIVE comparison is the one-lot overlay,
not the headline 250 USDT reference result.

The frozen V1 choice is:

- daily reversal/trend confirmation for entry;
- one 30 USDT LIVE lot;
- `+5%` estimated net profit exit;
- no stop-loss, time exit, drawdown gate, or forced end liquidation.

Changing the exit target, adding partial profit-taking, or adding an intrabar
exit creates DRA V2 and requires a new causal/OOS comparison. It must not be
silently inserted into V1.

## Accepted choices, not defects

The following are deliberate boundaries:

- no AI/ML, ensemble, TQS, or shared strategy risk veto;
- DRA limited to a 30 USDT single-lot canary;
- no automatic loss sale or time exit in 509 and DRA V1;
- historical strategy and evidence rows remain in the shared database;
- OKX Native Grid is provider-managed;
- aliases `508` and `509` remain display lineage while canonical strategy keys
  own runtime behavior.

The absence of a stop-loss is high risk, but it is a strategy choice rather
than an execution-platform defect. It is acceptable only while unrealized PnL,
holding age, utilization, and blocked opportunity cost remain visible.

## Actual design debt

### P0 — Observe the first complete DRA lifecycle

Do not change DRA V1 entry economics, 30 USDT notional, one-lot ownership, or
the +5% net-profit exit while its first live lot remains open. A complete
provider buy-to-sell cycle is still needed to validate entry ownership, exit
eligibility, actual fee reconciliation, realized PnL, and duplicate prevention.
Deployment and continuity evidence are functional evidence, not profitability
evidence.

The owner authorized one narrow exception on 2026-07-29: bootstrap must replay
historical arm, expiry, last-entry-signal, and cooldown state before the first
genuine closed bar. It must not reconstruct historical lots or submit a
historical, deployment, restart, or test order. This lifecycle correction does
not authorize DRA V2, scaling, a new entry factor, or a changed exit.

### P2 — Separate current state from evidence history

DRA restores state by scanning recent evidence JSON rows. This is
acceptable for the single-instance canary because it fails closed, but
append-only evidence and mutable current state serve different purposes.
Before adding more LIVE strategies or running multiple instances, introduce
one typed current-state record per canonical strategy and keep evidence
append-only.

### P2 — Enforce strategy-and-bar uniqueness durably

The closed-bar listener is asynchronous and the in-process DRA bar guard is
process-local. Order reservation has durable uniqueness, but evidence/state
advancement is not yet protected by a database uniqueness contract for
canonical strategy plus bar. Add that constraint before multi-instance
evaluation.

## Ownership invariant

BTC is isolated by logical ledgers, not by separate exchange wallets. A sell
must reconcile the account balance against all strategy-owned, legacy, manual,
OCO-reserved, and Grid-owned quantities, then sell no more than the current
strategy's provider-verified owned quantity. Existing positions
`260/261/262`, owner-509 lots, DRA lots, manual BTC, and Grid BTC must never be
adopted across ownership boundaries.

## Risk-mode design decision — 2026-10-03

The operator requested two risk modes and explicitly selected **AGGRESSIVE
(積極)** as the default. **CONSERVATIVE (保守)** remains an explicit choice.
New mode selections should default to AGGRESSIVE; an explicitly saved
CONSERVATIVE selection must be preserved.

The operator subsequently clarified the controlling behavior: continue
aggressive participation and accept risk; do not adjust existing positions,
sell, or add stop losses merely because a risk threshold is reached. An
additional risk exit needs concrete evidence and a separately reviewed rule.
This supersedes the earlier proposal for automatic drawdown/holding-age pauses
or forced reductions. The existing +5% estimated-net profit exit remains.

The versioned DRA allocation profile `DRA_NEW_BUY_RISK_MODE_V1` implements
AGGRESSIVE new buys at 30 USDT and CONSERVATIVE new buys at 15 USDT. These are
bounded engineering defaults, not optimized parameters or return forecasts.
Selection is explicit deployment configuration; absent selection defaults to
AGGRESSIVE, and an invalid/blank selection fails closed. Both modes retain one
lot and a shared 30 USDT DRA ceiling. Existing lots, signal state, cooldown,
attempt reservations, and PnL history are not reset or resized by a switch.

Losses, drawdown and holding age are observations, not new order authority.
The budget controls capital allocated to a new spot lot; it does not guarantee
a maximum mark-to-market loss or a holding-time bound. Mechanical blockers
(unknown orders, invalid data, insufficient funds, provider minimums, occupied
lot) remain in force; recovery uses their original rules and cannot replay a
missed entry. There is no automatic risk-mode switch or loss-triggered pause.

Scope is the DRA lane only. Owner 509, Grid, OCO, legacy and manual inventory
retain their independent ownership and limits. This is not an account-wide
loss-control implementation; no pooled cross-strategy loss budget is claimed.
See `btc-dra-runtime-v1.md` for configuration, evidence and acceptance details.

## Scaling gate

The 30 USDT DRA canary may continue under the frozen V1 contract. Increasing
notional, allowing multiple live lots, or enabling another LIVE strategy
requires all of the following:

1. at least one complete real DRA buy-to-sell lifecycle with provider receipts;
2. exact fee and net-quantity reconciliation;
3. no duplicate or ambiguous order outcome;
4. the Rust test suite passing, including the database scenario tests;
5. equal-capital realized, unrealized, total, drawdown, utilization, blocked
   entry, and holding-age comparison against owner 509;
6. a new explicit operator authorization.

## Recommended order of work

1. Continue read-only DRA/509 observation until position `263` performs its
   first genuine profit-qualified sell.
2. Reconcile the provider cash result, database realized PnL, and separate BTC
   safety remainder; publish the first real economic result without
   double-counting.
3. Keep DRA at one 30 USDT lot and the frozen +5% exit until that cycle passes.
4. Re-run the equal-capital comparison after real realized evidence exists.
5. Decide whether DRA V2, larger/multi-lot DRA, or applying the same
   provider-first attempt layer to owner 509 is justified and explicitly
   authorized.
6. Only then consider typed state, database bar uniqueness, or targeted class
   extraction needed by the approved scale.

## Open decisions

- After more than 30 days of outage DRA stays stopped and only alerts. The
  options (re-bootstrap with an empty virtual position, or letting exits run
  without runtime state) both change trading behavior.
- A missed owner-509 daily bar only alerts. Re-running it needs a freshness
  rule, which also changes trading behavior.
- The OKX rejection codes that release a reservation (`51000`, `51006`,
  `51008`, `51020`, `51121`, `51131`, `51201`) are not verified against current
  official documentation.

See [behavior-differences-from-java.md](behavior-differences-from-java.md).
