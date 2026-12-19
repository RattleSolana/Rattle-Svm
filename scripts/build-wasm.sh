#!/bin/sh
# Builds the compiler as WebAssembly for the playground:
#   scripts/build-wasm.sh  ->  playground/rattle_svm.wasm
#
# Paths compiled into the binary are remapped, so it holds no local paths.
set -eu
cd "$(dirname "$0")/.."
# Built for size, in its own target folder so the native release build keeps
# its speed settings: about half the size, and compiles still take ~2 ms.
# A 16 MB stack (the default is 1 MB): the compiler walks the syntax tree
# recursively, and the parser allows nesting up to 256 levels deep.
RUSTFLAGS="--remap-path-prefix=$HOME=~ --remap-path-prefix=$(pwd)=. -C link-arg=-zstack-size=16777216" \
CARGO_PROFILE_RELEASE_OPT_LEVEL=z CARGO_PROFILE_RELEASE_LTO=true \
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 CARGO_PROFILE_RELEASE_PANIC=abort \
CARGO_PROFILE_RELEASE_STRIP=true CARGO_TARGET_DIR=target/wasm-size \
  cargo rustc -q --release --lib -p rattle-svm --target wasm32-unknown-unknown --crate-type cdylib
out=target/wasm-size/wasm32-unknown-unknown/release/rattle_svm.wasm
# Binaryen's optimizer takes off another ~12%. Required, so every build of
# the published file is the same.
if ! command -v wasm-opt >/dev/null; then
  echo "build-wasm: needs wasm-opt (binaryen): brew install binaryen, or apt install binaryen" >&2
  exit 1
fi
wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext \
  --enable-mutable-globals "$out" -o "$out.opt"
out="$out.opt"
if strings "$out" | grep -q "$HOME"; then
  echo "build-wasm: the binary still contains a local path; not copying it" >&2
  exit 1
fi
cp "$out" playground/rattle_svm.wasm
ls -l playground/rattle_svm.wasm | awk '{print "playground/rattle_svm.wasm: " $5 " bytes"}'
