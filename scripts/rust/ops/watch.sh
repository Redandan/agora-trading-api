#!/usr/bin/env bash
# Run every 5 minutes. Alerts after two failed checks, repeats every 6 hours, reports recovery.
set -uo pipefail
O=/home/ubuntu/agora-trading-ops
state="$O/watch.state"
url="${HEALTH_URL:-http://127.0.0.1:8084/api/actuator/health/execution}"
notify="${NOTIFY:-$O/notify.sh}"
fails=0; alerted=0
[ -f "$state" ] && read -r fails alerted < "$state"
now=$(date +%s)
code=$(curl -s -m 10 -o /dev/null -w '%{http_code}' "$url")
if [ "$code" = 200 ]; then
  if [ "$alerted" != 0 ]; then "$notify" "【交易服務】已恢復正常" || exit 1; fi
  fails=0; alerted=0
else
  fails=$((fails + 1))
  if [ "$fails" -ge 2 ] && [ $((now - alerted)) -ge 21600 ]; then
    "$notify" "【交易服務異常】下單健康檢查失敗（HTTP $code，連續 $fails 次）。服務可能停止，持倉不會自動停利。" && alerted=$now
  fi
fi
echo "$fails $alerted" > "$state"
