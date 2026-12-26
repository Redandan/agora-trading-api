#!/usr/bin/env bash
# Fetch public daily data and run the USDT supply backtest on it. No key, no database.
#   bash scripts/research/usdt_flow.sh [--days 30] [--buy 0] [--sell 0] [--from 2018-03-01]
# Options are passed to `agora-research usdt-flow`. The data goes to DATA_DIR (a new
# temporary directory by default), never into the repository.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
DATA="${DATA_DIR:-$(mktemp -d)}"
mkdir -p "$DATA"

curl -fsS -m 60 -o "$DATA/supply.json" "https://stablecoins.llama.fi/stablecoincharts/all?stablecoin=1"

# Closed daily bars only, 1000 per request, from August 2017, so a long average is ready in 2018.
start=1501545600000
end=$(($(date -u +%s) / 86400 * 86400 * 1000 - 1))
: >"$DATA/klines.json"
while [ "$start" -lt "$end" ]; do
  page="$(curl -fsS -m 60 "https://data-api.binance.vision/api/v3/klines?symbol=BTCUSDT&interval=1d&limit=1000&startTime=$start&endTime=$end")"
  last="$(printf '%s' "$page" | grep -oE '\[[0-9]{13},' | tail -1 | tr -dc 0-9 || true)"
  [ -n "$last" ] || break
  printf '%s\n' "$page" >>"$DATA/klines.json"
  start=$((last + 86400000))
done
echo "data in $DATA"

cd "$ROOT/rust"
cargo run --quiet --release --locked -p agora-research -- usdt-flow \
  --supply "$DATA/supply.json" --prices "$DATA/klines.json" "$@"
