#!/usr/bin/env bash
# run.sh start off|live, run.sh stop off|live, run.sh status
# `off` cannot order, subscribe or write. `live` refuses while a Java trading process runs,
# and needs one of these on the command line (never from the env file):
#   REUSE_JAVA_OKX_KEY=yes  Rust uses the same OKX key as Java
#   JAVA_KEY_REVOKED=yes    Rust has its own key and Java's can no longer trade
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/env.sh"
ROOT="$(cd "$HERE/../.." && pwd)"
BIN="${BIN:-$ROOT/rust/target/release/agora-trading-api}"
RUN_DIR="${RUN_DIR:-$ROOT/run}"
ENV_FILE="${ENV_FILE:-/home/ubuntu/.env.trading.rust}"
OFF_PORT="${OFF_PORT:-8093}"
LIVE_PORT="${LIVE_PORT:-8084}"
JAVA_DIR="${JAVA_DIR:-/home/ubuntu/agora-trading-api}"
JAVA_ENV_FILE="${JAVA_ENV_FILE:-/home/ubuntu/.env.trading.secrets}"
# Read before the env file is loaded, so a line in that file cannot choose.
reuse="${REUSE_JAVA_OKX_KEY:-}"
revoked="${JAVA_KEY_REVOKED:-}"
die() { echo "$*" >&2; exit 1; }
# The OKX API key of Java's env file, or of the same file set aside at the cutover.
java_okx_key() {
  local file
  for file in "$JAVA_ENV_FILE" "$JAVA_ENV_FILE.disabled"; do
    [ -r "$file" ] || continue
    sed -n 's/^TRADING_OKX_API_KEY=//p' "$file" | tail -1 | tr -d '\r'
    return
  done
}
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
  java_key="$(java_okx_key)"
  [ -n "$java_key" ] || die "cannot read Java's OKX key to compare: $JAVA_ENV_FILE[.disabled]"
  if [ "${TRADING_OKX_API_KEY:-}" = "$java_key" ]; then
    [ "$revoked" != yes ] \
      || die "this is the Java key, so it is not revoked; unset JAVA_KEY_REVOKED"
    [ "$reuse" = yes ] \
      || die "Rust would use the Java OKX key; set REUSE_JAVA_OKX_KEY=yes to accept that"
    [ -e "$JAVA_DIR/.rust-active" ] \
      || die "$JAVA_DIR/.rust-active is missing: deploy.sh could still start Java"
  else
    [ "$reuse" != yes ] || die "REUSE_JAVA_OKX_KEY=yes, but the key differs from Java's"
    [ "$revoked" = yes ] \
      || die "revoke the Java OKX key's trade permission first, then set JAVA_KEY_REVOKED=yes"
  fi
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
