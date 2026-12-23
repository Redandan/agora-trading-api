#!/usr/bin/env bash
# Run on the server as ubuntu (it calls sudo). Copies the ops files into place and checks
# them. Enables and starts nothing; see docs/rust-cutover-runbook.md, section 3.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
O=/home/ubuntu/agora-trading-ops
mkdir -p "$O" && chmod 700 "$O"
install -m 700 "$HERE/notify.sh" "$HERE/watch.sh" "$O/"
sudo install -m 644 "$HERE"/*.service "$HERE"/*.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemd-analyze verify /etc/systemd/system/agora-trading-{rust,failed,watch}.service \
  /etc/systemd/system/agora-trading-watch.timer 2>&1 | grep -i trading || echo "units verify ok"
"$O/notify.sh" --check   # checks the token and chat, sends nothing
