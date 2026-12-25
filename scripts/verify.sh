#!/usr/bin/env bash
# The one command that says whether a change is acceptable.
# Cheap checks first; the differential run against the golden traces last.
#   scripts/verify.sh              everything
#   scripts/verify.sh mqtt_light   only matching scenarios (globs allowed)
set -euo pipefail
cd "$(dirname "$0")/.."
unset UV_NATIVE_TLS
export UV_SYSTEM_CERTS=1

command -v mosquitto >/dev/null || { echo "mosquitto is not installed (apt-get install -y mosquitto)"; exit 2; }

echo "== vendored sources"
# As taken in, but for changes listed in vendor/README.md: after one, list
# it there and run
#   git ls-files vendor/unsafe-libyaml | xargs sha256sum > vendor/SHA256SUMS
sha256sum --quiet --check vendor/SHA256SUMS
echo "== build"
cargo build --quiet
echo "== core purity (no clock, no random source, no printing)"
# Built alone, so the binary's features do not leak in: marge-core gets
# neither chrono's clock nor ulid's random source, and clippy refuses the
# clock and print calls std always has (crates/marge-core/clippy.toml).
cargo check --quiet -p marge-core --lib
# Without its YAML reader the core refuses all unsafe code (src/lib.rs).
cargo check --quiet -p marge-core --lib --no-default-features
cargo clippy --quiet -p marge-core --lib -- -F clippy::disallowed_methods -F clippy::disallowed_types -F clippy::disallowed_macros
echo "== rust tests (unit + property)"
status=0
out=$(cargo test --quiet 2>&1) || status=$?
echo "$out" | grep -E "^test result|FAILED|panicked|failing input" || true
[ "$status" -eq 0 ] || { echo "rust tests failed: run cargo test"; exit 1; }
echo "== harness self-tests"
(cd oracle && uv run --quiet pytest -q 2>&1 | tail -1)
echo "== differential run against the oracle"
cd oracle && uv run --quiet oracle verify "$@"
