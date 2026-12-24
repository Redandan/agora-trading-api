#!/usr/bin/env bash
# Build the Rust service on the server and prove its arithmetic there. Changes nothing
# outside rust/target. Cargo downloads crates the first time.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
JOBS="${JOBS:-2}"

arch="$(uname -m)"
if [ "$arch" != "aarch64" ] && [ "${ALLOW_OTHER_ARCH:-0}" != "1" ]; then
  echo "expected aarch64, got $arch (set ALLOW_OTHER_ARCH=1 to build anyway)" >&2
  exit 1
fi
command -v cargo >/dev/null || { echo "cargo is not installed" >&2; exit 1; }
command -v cc >/dev/null || { echo "a C compiler is needed (SQLite, ring)" >&2; exit 1; }

cd "$ROOT/rust"
echo "commit $(git rev-parse HEAD) on $arch, $(rustc --version)"
# Parity with the Java fixtures, including the production Math.exp.
nice cargo test --release --locked -j "$JOBS" -p agora-core
nice cargo build --release --locked -j "$JOBS" -p agora-app -p agora-shadow
ls -l target/release/agora-trading-api target/release/agora-shadow
