#!/usr/bin/env bash
# notify.sh "text" sends one Telegram message; notify.sh --check verifies token and chat only.
# The token goes to curl on stdin so it never appears in the process list.
set -euo pipefail
. /home/ubuntu/agora-trading-api-rust/scripts/rust/env.sh
load_env_file /home/ubuntu/.env.trading.rust
base="${TELEGRAM_API_BASE_URL:-https://api.telegram.org}/bot${TELEGRAM_BOT_TOKEN}"
chat="${TELEGRAM_BOT_CHANNEL_ID:-$TELEGRAM_CHANNEL_ID}"
if [ "${1:-}" = --check ]; then
  printf 'url = "%s/getChat"\n' "$base" | curl -sS -m 20 -K - --data-urlencode "chat_id=$chat" -o /dev/null -w 'getChat %{http_code}\n'
else
  printf 'url = "%s/sendMessage"\n' "$base" | curl -sS -f -m 20 -K - --data-urlencode "chat_id=$chat" --data-urlencode "text=$1" -o /dev/null
fi
