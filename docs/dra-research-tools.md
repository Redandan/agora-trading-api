# Offline DRA research tools

`rust/crates/research` (binary `agora-research`) replaces three Java tools. It has
no database, network or order dependency and takes all strategy arithmetic from
`agora-core`.

```powershell
cargo run --release --locked -p agora-research -- parity --input <sealed.tsv> --output <new.json>
```

| Command | Replaces | Output |
|---|---|---|
| `parity` | `BtcDraResearchCli` | One JSON report: checkpoints, event and state hashes |
| `ledger` | `BtcDraEconomicLedgerParityCli` | Directory with `design/` and `validation/` ledgers and `result.json` |
| `live-contract` | `BtcDraLiveContractReplayCli` | One JSON report: virtual-signal, single-lot replay |

Input: `open_time close_time open high low close volume`, tab separated, times as
`yyyy-MM-ddTHH:mm:ss` UTC. All three commands accept only the sealed 52,608-row
input (SHA-256 `e436a5a2b093365886464dd3e471cc5cd55c54bd2c06ceaa898ac218c45436dd`)
and never overwrite an output.

Differences from Java: the report names (`RUST_*` schema and status values,
engine `agora_core::dra`), and the last bits of floating point statistics.

## USDT supply backtest

```bash
bash scripts/research/usdt_flow.sh --days 30
```

Holds BTC after USDT supply has grown over `--days`, holds nothing after it has
shrunk. `--buy` and `--sell` set a band in percent, `--from`, `--to` and `--split`
the dates, `--cost` the fee and slippage per change, `--lag` the delay in days. The
report compares with holding and with holding at the same exposure, repeats nearby
windows, and lists each year. Two drawdown controls are off by default: `--stop`
sells at that percent below the highest close held and waits for the supply rule to turn
off and on again; `--trend` holds only above the average of that many days. The script fetches the public DefiLlama supply and
Binance daily closes into a temporary directory; `agora-research usdt-flow` itself
only reads files. It is not part of the service and places no order.

Read a result with care: the supply is what the source reports today, and every
parameter tried raises the chance that the best one is luck. The forward record kept
by the service (`usdt30-paper.tsv`) is the check that this cannot fake.

## Evidence

- `rust/fixtures/research/` holds Java output on `rust/fixtures/dra/bars.csv`;
  `cargo test -p agora-research` must reproduce it.
- On three synthetic 52,608-bar inputs with the frozen windows, the reports
  matched and all eight ledger files were byte identical.
- The sealed production input was not available when the port was made, so the
  frozen checkpoints have not been reproduced with these binaries. The DRA engine
  itself was verified against Java on production hourly bars at the cutover.

The Java sources of the first two tools lived only on the research branch; the
third was removed from `main` after `cc8141220c4ccdabcf1d8f3bb0714ba4b4700da5`.
The Donchian historical tool was not ported: no script executes it, and the
sealed experiments that reference it only hash its source file.
