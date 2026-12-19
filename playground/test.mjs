// Compiles every example with the WebAssembly build of rattle-svm and checks
// that the program is byte-for-byte what the native compiler produces.
//
//   node playground/test.mjs

import { readFileSync, readdirSync, mkdtempSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { loadCompiler } from "./rattle_svm.js";

const root = new URL("..", import.meta.url).pathname;
const compiler = await loadCompiler(readFileSync(join(root, "playground/rattle_svm.wasm")));
const out = mkdtempSync(join(tmpdir(), "rattle-svm-"));
let failed = 0;

for (const file of readdirSync(join(root, "examples")).filter((f) => f.endsWith(".rt")).sort()) {
  const r = compiler.compile(readFileSync(join(root, "examples", file), "utf8"));
  if (!r.ok) {
    console.log(`FAIL ${file}: ${r.error}`);
    failed++;
    continue;
  }
  const so = join(out, file.replace(/\.rt$/, ".so"));
  execFileSync("cargo", ["run", "-q", "--release", "--", "build", join("examples", file), "-o", so], { cwd: root, stdio: ["ignore", "ignore", "inherit"] });
  const native = readFileSync(so);
  const same = native.length === r.so.length && native.every((b, i) => b === r.so[i]);
  console.log(`${same ? "ok  " : "FAIL"} ${file}: ${r.so.length} bytes, ${r.instructions} instructions${same ? ", identical to native" : ", DIFFERS from native"}`);
  if (!same) failed++;
}

// Errors come back with their position.
const bad = compiler.compile("#[entrypoint]\nfn entrypoint() -> u64 {\n    1 +\n}\n");
const errOk = !bad.ok && /^4:1: /.test(bad.error);
console.log(`${errOk ? "ok  " : "FAIL"} errors carry line:col: ${bad.error}`);
if (!errOk) failed++;

if (failed) {
  console.log(`${failed} failed`);
  process.exit(1);
}
console.log("all identical");
