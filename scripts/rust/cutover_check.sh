#!/usr/bin/env bash
# Read-only checks for unfinished orders, used before a rollback to Java: SELECT statements and environment variable
# names. No value from the env file is printed. Exit 1 when something blocks the switch.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/env.sh"
ENV_FILE="${ENV_FILE:-/home/ubuntu/.env.trading.secrets}"
load_env_file "$ENV_FILE"
failed=0
bad() { echo "BLOCK  $*"; failed=1; }
note() { echo "CHECK  $*"; }
ok() { echo "ok     $*"; }

for key in SPRING_DATASOURCE_URL SPRING_DATASOURCE_USERNAME TRADING_OKX_API_KEY \
  TRADING_OKX_SECRET_KEY TRADING_OKX_PASSPHRASE TRADING_MCP_KEY; do
  [ -n "${!key:-}" ] && ok "$key present" || bad "$key missing"
done
[ "${TRADING_OKX_ENABLED:-}" = true ] || bad "TRADING_OKX_ENABLED is not true"
[ "${MARKET_WS_AUTO_SUBSCRIBE_ENABLED:-}" = true ] || bad "MARKET_WS_AUTO_SUBSCRIBE_ENABLED is not true"
if [ "${TRADING_BTC_DRA_MODE:-OFF}" != OFF ] && [ "${TRADING_RUNTIME_EVIDENCE_ENABLED:-false}" != true ]; then
  bad "DRA is ${TRADING_BTC_DRA_MODE} but TRADING_RUNTIME_EVIDENCE_ENABLED is not true: Rust would ignore every bar"
fi
[ "${META_CONTROL_HOURLY_ORCHESTRATOR_ENABLED:-false}" = true ] \
  || note "gap backfill is off (META_CONTROL_HOURLY_ORCHESTRATOR_ENABLED), as in this Java setting"
[ "${TRADING_NOTIFY_CHANNEL:-OFF}" = TELEGRAM ] \
  || note "Rust will send no Telegram message (TRADING_NOTIFY_CHANNEL is not TELEGRAM)"

# The running Java process may have settings the env file does not.
pid="$(java_trading_pids | head -1)"
if [ -n "$pid" ] && [ -r "/proc/$pid/environ" ]; then
  while IFS='=' read -r -d '' key value; do
    case "$key" in
      TRADING*|MARKET_*|SPRING_*|META_*|TELEGRAM_*|MCP_*)
        [ "$key" = PORT ] && continue
        if [ -z "${!key+x}" ]; then note "Java has $key, the env file does not"
        elif [ "${!key}" != "$value" ]; then note "$key differs between Java and the env file"
        fi ;;
    esac
  done < "/proc/$pid/environ"
  note "Java command line -D settings: $(tr '\0' '\n' < "/proc/$pid/cmdline" | grep '^-D' | cut -d= -f1 | tr '\n' ' ')"
else
  note "no readable Java process: its environment was not compared"
fi

url="${SPRING_DATASOURCE_URL#jdbc:mysql://}"
url="${url%%\?*}"
hostport="${url%%/*}"
database="${url#*/}"
host="${hostport%%:*}"
port="${hostport##*:}"
[ "$port" = "$host" ] && port=3306
query() {
  MYSQL_PWD="${CHECK_DB_PASSWORD-${SPRING_DATASOURCE_PASSWORD:-}}" "${MYSQL:-mysql}" \
    --no-defaults --protocol=TCP -h "$host" -P "$port" \
    -u "${CHECK_DB_USER:-$SPRING_DATASOURCE_USERNAME}" -N -B \
    --init-command="SET SESSION TRANSACTION READ ONLY" "$database" -e "$1"
}
expect_none() {
  local label="$1" count
  count="$(query "$2")" || { bad "$label: query failed"; return; }
  [ "$count" = 0 ] && ok "$label: none" || bad "$label: $count"
}
expect_none "attempts not finished" \
  "SELECT COUNT(*) FROM bt_spot_execution_attempt WHERE state IN ('RESERVED','SUBMITTING','SUBMISSION_UNKNOWN','PROVIDER_ACCEPTED')"
expect_none "fills waiting for their fee" \
  "SELECT COUNT(*) FROM bt_spot_execution_attempt WHERE fee_reconciliation_status = 'PENDING'"
expect_none "reserved 509 lots" \
  "SELECT COUNT(*) FROM bt_live_signal WHERE filter_reason LIKE '%\\_RESERVED:%'"
expect_none "open lots with an OCO order" \
  "SELECT COUNT(*) FROM bt_live_signal WHERE oco_order_list_id IS NOT NULL AND exit_time IS NULL"

echo "--- open lots (compare with the OKX balance by hand)"
query "SELECT id, strategy_id, symbol, traded_qty, created_at FROM bt_live_signal WHERE auto_traded = 1 AND exit_time IS NULL ORDER BY id" \
  || bad "open lots: query failed"
echo "--- newest DRA state"
query "SELECT id, evidence_time, final_outcome FROM bt_runtime_decision_evidence WHERE policy_mode = 'BTC_DAILY_REVERSAL_ACCUMULATION_V1' ORDER BY id DESC LIMIT 1" \
  || bad "DRA state: query failed"

[ "$failed" = 0 ] && echo "no blocking finding" || echo "blocking findings above"
exit "$failed"
