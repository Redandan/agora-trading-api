# Sourced by the other scripts here. Loads an env file of plain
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
