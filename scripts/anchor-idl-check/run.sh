#!/bin/sh
# Checks rattle-svm's Anchor-format IDL with the ecosystem's own tools:
# Codama converts it and renders a JS client from it, and Anchor's
# TypeScript coder encodes an instruction and decodes an account and an
# event exactly as rattle-svm's program does. Needs node and npm, and
# rattle-svm built (cargo build --release).
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
root="$here/../.."
cd "$here"
npm install --no-audit --no-fund --silent
out="$(mktemp -d)"
trap 'rm -rf "$out" "$here/generated"' EXIT
"$root/target/release/rattle-svm" build "$root/compiler/tests/programs/anchor_idl.rt" -o "$out/p.so" \
    --idl "$out/p.json" --idl-format anchor --address 9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin
# The event `deposit` logs for user 0x05.. , amount 42, ok: as Anchor's events are.
event="$(python3 -I -c "
import json, base64, struct, sys
d = json.load(open(sys.argv[1]))
print(base64.b64encode(bytes(d['events'][0]['discriminator']) + bytes([5] * 32) + struct.pack('<Q', 42) + bytes([1])).decode())" "$out/p.json")"
node check.mjs "$out/p.json" "$event"
"$root/target/release/rattle-svm" build "$root/compiler/tests/programs/anchor_args.rt" -o "$out/a.so" \
    --idl "$out/a.json" --idl-format anchor --address 9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin
node args.mjs "$out/a.json"
