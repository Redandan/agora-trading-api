#!/usr/bin/env bash
# run.sh start off|live, run.sh stop off|live, run.sh status
# `off` cannot order, subscribe or write. `live` refuses while a Java trading process runs.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/env.sh"
ROOT="$(cd "$HERE/../.." && pwd)"
BIN="${BIN:-$ROOT/rust/target/release/agora-trading-api}"
RUN_DIR="${RUN_DIR:-$ROOT/run}"
ENV_FILE="${ENV_FILE:-/home/ubuntu/.env.trading.rust}"
OFF_PORT="${OFF_PORT:-8090}"
LIVE_PORT="${LIVE_PORT:-8084}"
die() { echo "$*" >&2; exit 1; }
alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }

mode="${2:-}"
case "${1:-}" in
  status)
    for m in off live; do
      alive "$RUN_DIR/$m.pid" && echo "$m running, pid $(cat "$RUN_DIR/$m.pid")" || echo "$m not running"
    done
    echo "java trading pids: $(java_trading_pids | tr '\n' ' ')"
    exit 0 ;;
  stop)
    [[ "$mode" =~ ^(off|live)$ ]] || die "usage: run.sh stop off|live"
    pidfile="$RUN_DIR/$mode.pid"
    alive "$pidfile" || die "$mode is not running"
    kill "$(cat "$pidfile")"
    # A live process finishes an order in progress before it exits; do not kill it harder.
    for _ in $(seq 90); do alive "$pidfile" || break; sleep 1; done
    alive "$pidfile" && die "$mode is still running after 90s; inspect its log"
    rm -f "$pidfile"
    echo "$mode stopped"
    exit 0 ;;
  start) [[ "$mode" =~ ^(off|live)$ ]] || die "usage: run.sh start off|live" ;;
  *) die "usage: run.sh start|stop off|live, or run.sh status" ;;
esac

[ -x "$BIN" ] || die "not built: $BIN"
alive "$RUN_DIR/$mode.pid" && die "$mode is already running"
load_env_file "$ENV_FILE"
if [ "$mode" = off ]; then
  export TRADING_EXECUTION=off PORT="$OFF_PORT" TRADING_NOTIFY_CHANNEL=OFF
  export TRADING_BTC_ORDER_ADVICE_MONITOR_ENABLED=false
  # Never the file the running Java service uses.
  export TRADING_BTC_ORDER_ADVICE_STATE_FILE="$RUN_DIR/off-advice.json"
  export TRADING_NOTIFY_OUTBOX_FILE="$RUN_DIR/off-notify.sqlite"
else
  [ -z "$(java_trading_pids)" ] || die "a Java trading process is still running"
  [ "${JAVA_KEY_REVOKED:-}" = yes ] \
    || die "revoke the Java OKX key's trade permission first, then set JAVA_KEY_REVOKED=yes"
  export TRADING_EXECUTION=live PORT="$LIVE_PORT"
fi
export APP_GIT_COMMIT="$(git -C "$ROOT" rev-parse HEAD)"
mkdir -p "$RUN_DIR"
log="$RUN_DIR/$mode-$(date -u +%Y%m%dT%H%M%SZ).log"
nohup "$BIN" > "$log" 2>&1 &
echo "$!" > "$RUN_DIR/$mode.pid"
for _ in $(seq 60); do
  alive "$RUN_DIR/$mode.pid" || { tail -40 "$log" >&2; die "$mode exited while starting"; }
  if curl -fsS -m 2 "http://127.0.0.1:$PORT/api/actuator/health" >/dev/null 2>&1; then
    echo "$mode ready on port $PORT, pid $(cat "$RUN_DIR/$mode.pid"), log $log"
    exit 0
  fi
  sleep 1
done
tail -40 "$log" >&2
die "$mode did not become healthy; it is still running"
