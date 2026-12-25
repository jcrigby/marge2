#!/usr/bin/env bash
# Whether this tree is slower or bigger than an earlier commit: both builds
# under the same load, in turn, so that a slow machine slows both. Judge a
# regression by this, not by rows of docs/perf-history.md.
#   scripts/perf-pair.sh             against origin/main
#   scripts/perf-pair.sh HEAD~1      against another commit
set -euo pipefail
cd "$(dirname "$0")/.."
unset UV_NATIVE_TLS
export UV_SYSTEM_CERTS=1
commit=$(git rev-parse --verify "${1:-origin/main}^{commit}")
old="$PWD/target/perf-pair"
trap 'git worktree remove --force "$old/tree" 2>/dev/null || true' EXIT
git worktree add --quiet --force --detach "$old/tree" "$commit"
(cd "$old/tree" && CARGO_TARGET_DIR="$old/build" cargo build --release --quiet)
cargo build --release --quiet
cd oracle && uv run --quiet oracle perf --pair "$old/build/release/marge" "$PWD/../target/release/marge"
