# Runs on the server as `bash -s -- <dataset>`: SELECT only in a read-only session, and
# nothing is written there. The database login comes from the running service's
# environment and is used directly, never printed. EXPORT_URL/USER/PASSWORD replace that
# lookup for local testing.
set -euo pipefail
url="${EXPORT_URL:-}"; user="${EXPORT_USER:-}"; pass="${EXPORT_PASSWORD:-}"
if [ -z "$url" ]; then
  pid="$(pgrep -f 'java.*agora-trading-api[^ ]*\.jar' | head -1)"
  [ -n "$pid" ] || { echo "no trading process" >&2; exit 1; }
  while IFS= read -r -d '' entry; do
    case "$entry" in
      SPRING_DATASOURCE_URL=*) url="${entry#*=}" ;;
      SPRING_DATASOURCE_USERNAME=*) user="${entry#*=}" ;;
      SPRING_DATASOURCE_PASSWORD=*) pass="${entry#*=}" ;;
    esac
  done < "/proc/$pid/environ"
fi
url="${url#jdbc:mysql://}"; url="${url%%\?*}"
hostport="${url%%/*}"; database="${url#*/}"; host="${hostport%%:*}"; port="${hostport##*:}"
[ "$port" = "$host" ] && port=3306
query() {
  MYSQL_PWD="$pass" "${MYSQL:-mysql}" --no-defaults --protocol=TCP -h "$host" -P "$port" -u "$user" \
    --default-character-set=utf8mb4 -N -B --raw --quick \
    --init-command="SET SESSION transaction_read_only=1, time_zone='+00:00'" "$database" -e "$1"
}
# One JSON object per row, every value as text.
dump() {
  local table="$1" where="$2" columns
  columns="$(query "SET SESSION group_concat_max_len = 65536; SELECT GROUP_CONCAT(CONCAT('''', column_name, ''',', IF(data_type='bit', CONCAT(column_name,'+0'), CONCAT('CAST(',column_name,' AS CHAR)'))) ORDER BY ordinal_position SEPARATOR ',') FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = '$table'")"
  query "SELECT JSON_OBJECT($columns) FROM $table WHERE $where"
}
klines() {
  query "SELECT DATE_FORMAT(open_time,'%Y-%m-%d %H:%i:%s'), open_price, high_price, low_price, close_price, volume FROM md_kline WHERE symbol='BTCUSDT' AND $1 ORDER BY md_kline.open_time"
}
case "${1:-}" in
  klines1d) klines "interval_code='1d' AND source='binance' AND open_time >= '2017-08-17'" ;;
  klines1h) klines "interval_code='1h' AND source='okx'" ;;
  attempts) dump bt_spot_execution_attempt "1=1 ORDER BY id" ;;
  lots) dump bt_live_signal "auto_traded = 1 OR filter_reason LIKE 'LOCAL_TRADINGVIEW_BTC_BASE%' OR filter_reason LIKE '%RESERVED%' OR id IN (SELECT live_signal_id FROM bt_spot_execution_attempt) ORDER BY id" ;;
  dra) dump bt_runtime_decision_evidence "policy_mode='BTC_DAILY_REVERSAL_ACCUMULATION_V1' AND symbol='BTCUSDT' AND interval_code='1h' ORDER BY id" ;;
  *) echo "usage: klines1d|klines1h|attempts|lots|dra" >&2; exit 1 ;;
esac
