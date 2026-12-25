#!/usr/bin/env bash
# Look for memory errors in the YAML parser, the one place with unsafe code:
# Miri runs Marge's reader over a few hundred texts, damaged ones among
# them, and checks what they come to as well.
#   scripts/miri.sh                                  this machine's target
#   scripts/miri.sh i686-unknown-linux-gnu           a 32-bit one
set -euo pipefail
cd "$(dirname "$0")/.."
toolchain=nightly-2026-12-25  # Miri comes only with nightly; pinned, so that it changes when asked to
target=${1:-x86_64-unknown-linux-gnu}
rustup toolchain list | grep -q "^$toolchain" ||
  rustup toolchain install "$toolchain" --profile minimal --component miri,rust-src
# Alignment is checked by what the types promise, not by where memory
# happened to be.
MIRIFLAGS="-Zmiri-symbolic-alignment-check" \
  cargo "+$toolchain" miri test --quiet --target "$target" --target-dir target/miri \
  -p marge-core --lib yaml::tests::a_sample
