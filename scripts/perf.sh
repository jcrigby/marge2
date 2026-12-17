#!/usr/bin/env bash
# Load-test an optimised Marge against Home Assistant, live, on this machine.
#   scripts/perf.sh                          default load
#   scripts/perf.sh --entities 2000 --readings 10
#   scripts/perf.sh --targets marge          Marge only (no Home Assistant needed)
set -euo pipefail
cd "$(dirname "$0")/.."
unset UV_NATIVE_TLS
export UV_SYSTEM_CERTS=1
cargo build --release --quiet
cd oracle && MARGE_BIN="$PWD/../target/release/marge" uv run --quiet oracle perf "$@"
