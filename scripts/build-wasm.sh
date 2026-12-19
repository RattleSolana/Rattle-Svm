#!/bin/sh
# Builds the compiler as WebAssembly for the playground:
#   scripts/build-wasm.sh  ->  playground/rattle_svm.wasm
#
# Paths compiled into the binary are remapped, so it holds no local paths.
set -eu
cd "$(dirname "$0")/.."
RUSTFLAGS="--remap-path-prefix=$HOME=~ --remap-path-prefix=$(pwd)=." \
  cargo rustc -q --release --lib -p rattle-svm --target wasm32-unknown-unknown --crate-type cdylib
out=target/wasm32-unknown-unknown/release/rattle_svm.wasm
if strings "$out" | grep -q "$HOME"; then
  echo "build-wasm: the binary still contains a local path; not copying it" >&2
  exit 1
fi
cp "$out" playground/rattle_svm.wasm
ls -l playground/rattle_svm.wasm | awk '{print "playground/rattle_svm.wasm: " $5 " bytes"}'
