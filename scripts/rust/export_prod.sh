#!/usr/bin/env bash
# export_prod.sh <ssh-target> <key-file> <out-dir>   (run by the user, from this machine)
# Copies BTCUSDT klines, the lot/attempt ledger and DRA state out of the production
# database, read-only. The files hold real trading data: keep them outside the repo.
set -euo pipefail
[ $# = 3 ] || { echo "usage: export_prod.sh <ssh-target> <key-file> <out-dir>" >&2; exit 1; }
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd -P)"
mkdir -p "$3"
out="$(cd "$3" && pwd -P)"
case "$out/" in "$ROOT"/*) echo "out-dir must be outside the repository" >&2; exit 1 ;; esac
for dataset in klines1d klines1h attempts lots dra; do
  tr -d '\r' < "$HERE/export_remote.sh" \
    | ssh -o BatchMode=yes -i "$2" "$1" "bash -s -- $dataset" > "$out/$dataset.tsv"
  echo "$dataset: $(wc -l < "$out/$dataset.tsv") rows"
done
