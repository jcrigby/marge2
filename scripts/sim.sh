#!/usr/bin/env bash
# Launch Marge's 3-Way Simulation Station (Home Assistant vs Marge Rust vs Marge-Forth).
set -euo pipefail
cd "$(dirname "$0")/.."

echo "Ensuring all three engines & Forth compiler are built..."
if [ ! -x target/release/marge ]; then
  cargo build --release -p marge
fi
if [ ! -x tools/forth-cc/target/release/marge-forth-cc ]; then
  cargo build --release --manifest-path tools/forth-cc/Cargo.toml
fi
make -s -C forth

PORT="${MARGE_SIM_PORT:-8765}"
HOST="${MARGE_SIM_HOST:-127.0.0.1}"
echo "Starting Marge 3-Way Simulation Station on http://${HOST}:${PORT}"
exec uv --directory oracle run python ../tools/sim-station/server.py
