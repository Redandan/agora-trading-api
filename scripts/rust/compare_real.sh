#!/usr/bin/env bash
# compare_real.sh <export-dir>   Local only: no database, no network.
# 1. Java computes its results from the exported klines; Rust must match them.
# 2. Rust checks the DRA states production Java actually stored.
set -euo pipefail
[ $# = 1 ] || { echo "usage: compare_real.sh <export-dir>" >&2; exit 1; }
ROOT="$(cd "$(dirname "$0")/../.." && pwd -P)"
data="$(cd "$1" && pwd -P)"
case "$data/" in "$ROOT"/*) echo "export-dir must be outside the repository" >&2; exit 1 ;; esac
command -v cygpath >/dev/null && data="$(cygpath -m "$data")"
out="$data/java"
cd "$ROOT"
run_java() {
  mvn -o -q test "-Dtest=ParityFixtureExporterTest#owner509Series+draStateChain" \
    "-Dparity.out=$out" "-Dparity.klines1d=$data/klines1d.tsv" "-Dparity.klines1h=$data/klines1h.tsv" "$@"
}
run_java
# The production platform's Math.exp, reproduced on x86_64.
run_java "-DargLine=-XX:+UnlockDiagnosticVMOptions -XX:DisableIntrinsic=_dexp"
cd rust
failed=0
PARITY_OWNER509_DIR="$out/owner509" cargo test --offline --release -p agora-core --test parity_owner509 || failed=1
PARITY_DRA_DIR="$out/dra" cargo test --offline --release -p agora-core --test parity_dra state_chain_matches_java || failed=1
PARITY_REAL_DIR="$data" cargo test --offline --release -p agora-core --test real_data -- --ignored --nocapture || failed=1
exit "$failed"
