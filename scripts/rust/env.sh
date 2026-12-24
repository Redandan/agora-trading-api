# Sourced by the other scripts here. Loads an env file the way deploy.sh does: plain
# KEY=VALUE lines, never evaluated by the shell.
load_env_file() {
  local line key value
  [ -f "$1" ] || { echo "env file missing: $1" >&2; return 1; }
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%$'\r'}"
    case "$line" in ''|\#*) continue ;; esac
    key="${line%%=*}"
    value="${line#*=}"
    case "$key" in [A-Za-z_]*) export "$key=$value" ;; esac
  done < "$1"
}

# PIDs of a running Java trading service. Without pgrep nothing can be ruled out, so it
# reports "unknown" and live refuses to start.
java_trading_pids() {
  command -v pgrep >/dev/null 2>&1 || { echo unknown; return; }
  pgrep -f 'java.*agora-trading-api[^ ]*\.jar' || true
}
