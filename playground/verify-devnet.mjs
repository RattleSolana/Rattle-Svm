// Checks our devnet programs against the examples' source, through the
// WebAssembly compiler they were built with, 0.1.0:
// node playground/verify-devnet.mjs
import { readFileSync } from "node:fs";
import { Connection, PublicKey } from "@solana/web3.js";
import { loadCompiler } from "./rattle_svm.js";
import { fetchProgramBytes, sameProgram } from "./verify.js";

const root = new URL("..", import.meta.url).pathname;
const compiler = await loadCompiler(readFileSync(root + "playground/rattle_svm-0.1.0.wasm"));
const conn = new Connection("https://api.devnet.solana.com", "confirmed");
const live = {
  unlock: "AFTvzSSvefzUSKLEouedr2RBiitVyoeoAx5h16n6JnkC",
  counter: "2Nxj6HWnyw6cjD7UMoTQgEgKguBGyoc2o4RMksbqmJPS",
  amm: "BJVFp5v9PL6UNFA9y3cWFicgdS76M1dU7QtN3FMxEPsq",
  bonding_curve: "9omF6fdqVGj82BwMiZXsLF4191y3AVqG5ZDFUtsR6QQS",
};
let bad = 0;
for (const [name, id] of Object.entries(live)) {
  const r = compiler.compile(readFileSync(`${root}examples/${name}.rt`, "utf8"));
  const v = sameProgram(await fetchProgramBytes(conn, new PublicKey(id)), r.so);
  console.log(`${v.same ? "match   " : "MISMATCH"} ${name} ${id}: ${v.why}`);
  if (!v.same) bad++;
}
process.exit(bad ? 1 : 0);
