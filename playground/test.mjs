// Compiles every example with the WebAssembly build of rattlec and checks
// that the program is byte-for-byte what the native compiler produces.
//
//   node playground/test.mjs

import { readFileSync, readdirSync, mkdtempSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { loadCompiler } from "./rattlec.js";

const root = new URL("..", import.meta.url).pathname;
const compiler = await loadCompiler(readFileSync(join(root, "playground/rattlec.wasm")));
const out = mkdtempSync(join(tmpdir(), "rattlec-"));
let failed = 0;

// Every file an example may load with `mod`: the examples and lib/.
const files = {};
for (const dir of ["examples", "lib"]) {
  for (const f of readdirSync(join(root, dir)).filter((f) => f.endsWith(".rt"))) {
    files[`${dir}/${f}`] = readFileSync(join(root, dir, f), "utf8");
  }
}

for (const file of readdirSync(join(root, "examples")).filter((f) => f.endsWith(".rt")).sort()) {
  const src = files[`examples/${file}`];
  const r = src.includes("\nmod ") ? compiler.compileFiles(`examples/${file}`, files) : compiler.compile(src);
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
const errOk = !bad.ok && /^4:1: /.test(bad.error) && bad.error.includes("\n  |\n4 | }\n  | ^");
console.log(`${errOk ? "ok  " : "FAIL"} errors carry line:col and the line, with a caret: ${bad.error.split("\n")[0]}`);
const typo = compiler.compile("use sol::*;\nfn entrypoint() -> u64 {\n    let amount: u64 = 1;\n    ammount\n}\n");
const typoOk = !typo.ok && typo.error.endsWith("^^^^^^^ did you mean `amount`?");
console.log(`${typoOk ? "ok  " : "FAIL"} errors suggest names: ${typo.error.split("\n").pop()}`);
if (!typoOk) failed++;
if (!errOk) failed++;

// The single-file and multi-file entry points agree, and an error in a
// module names its file.
const one = compiler.compile(files["examples/hello.rt"]);
const many = compiler.compileFiles("examples/hello.rt", { "examples/hello.rt": files["examples/hello.rt"] });
const agree = one.ok && many.ok && one.so.length === many.so.length && one.so.every((b, i) => b === many.so[i]);
console.log(`${agree ? "ok  " : "FAIL"} compile and compileFiles agree on hello.rt`);
if (!agree) failed++;
const modErr = compiler.compileFiles("src/main.rt", {
  "src/main.rt": "mod util;\nuse util::*;\nfn entrypoint() -> u64 { twice(2) }\n",
  "src/util.rt": "pub fn twice(x: u64) -> u64 {\n    x * 2 +\n}\n",
});
const modOk = !modErr.ok && /^src\/util\.rt:3:1: /.test(modErr.error);
console.log(`${modOk ? "ok  " : "FAIL"} errors in a module name its file: ${modErr.error}`);
if (!modOk) failed++;

// Deep nesting: an error past the limit, a program within it, never a trap.
const deepErr = compiler.compile(`fn entrypoint() -> u64 { ${"(".repeat(100000)}1${")".repeat(100000)} }`);
const deepOk = compiler.compile(`fn entrypoint() -> u64 { ${"(".repeat(250)}1${")".repeat(250)} }`);
const nestOk = !deepErr.ok && /nested too deeply/.test(deepErr.error) && deepOk.ok;
console.log(`${nestOk ? "ok  " : "FAIL"} deep nesting: an error past the limit, compiles within it`);
if (!nestOk) failed++;

// The IDL from the WebAssembly build: the AMM's three instructions.
const idl = compiler.idl(readFileSync(join(root, "examples/amm_accounts.rt"), "utf8"));
const idlOk = idl.ok && idl.idl.instructions.map((i) => i.name).join() === "init,swap_x,swap_y" && idl.idl.accounts[0].size === 24;
console.log(`${idlOk ? "ok  " : "FAIL"} the IDL of amm_accounts.rt`);
if (!idlOk) failed++;

const annotated = compiler.compile("fn entrypoint() -> u64 requires { false } { 0 }");
const imported = compiler.compileFiles("main.rt", {
  "main.rt": "mod m; fn entrypoint() -> u64 { m::run() }",
  "m.rt": "pub fn run() -> u64 ensures { false } { 0 }",
});
if (!annotated.ok || !annotated.warnings?.includes("requires") ||
    !imported.ok || !imported.warnings?.includes("m.rt:1:21:") || !imported.warnings.includes("unchecked")) {
  console.log("FAIL unchecked annotations must be visible in both compiler entry points");
  failed++;
}

const manual = compiler.compile(`
#[accounts] struct A { #[signer] viewer: Account }
fn entrypoint(input: u64) -> u64 { if input > 0 { let a = A::load(input); } 0 }
`);
if (!manual.ok || !manual.warnings?.includes("return success without loading")) {
  console.log("FAIL conditional account loading should produce a warning");
  failed++;
}

if (failed) {
  console.log(`${failed} failed`);
  process.exit(1);
}
console.log("all identical");
