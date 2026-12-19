#!/bin/sh
# Rebuilds every benchmark program, runs them all in Solana's VM, checks they
# agree, and regenerates results.json and chart.svg.
#
# Needs: cargo-build-sbf (Solana platform tools v1.57 or later, for sBPF v3),
# Rust 1.98.1 (installed by rustup from runner/rust-toolchain.toml), python3.
set -eu
cd "$(dirname "$0")"

for dir in programs/native/* programs/pinocchio/* programs/anchor/*; do
    (cd "$dir" && cargo-build-sbf --arch v3 --tools-version v1.57 2>&1 | grep -E '^error|Finished' || true)
done
(cd runner && cargo run --release -- ..) | tee table.md
python3 -I chart.py results.json chart.svg
echo "wrote results.json, table.md and chart.svg"
