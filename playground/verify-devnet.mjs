// Checks our devnet programs against the examples' source, through the
// WebAssembly compiler: node playground/verify-devnet.mjs
import { readFileSync } from "node:fs";
import { Connection, PublicKey } from "@solana/web3.js";
import { loadCompiler } from "./rattle_svm.js";
import { fetchProgramBytes, sameProgram } from "./verify.js";

const root = new URL("..", import.meta.url).pathname;
const compiler = await loadCompiler(readFileSync(root + "playground/rattle_svm.wasm"));
const conn = new Connection("https://api.devnet.solana.com", "confirmed");
const live = {
  unlock: "7cRrQcR4si2sNAsxYuvgzV5FTvnUCaJX5CiYq1d6LQJ8",
  counter: "5kbvAcXT4Mr9jKdvx5MBMuSC6HCGFb2JvaFtHWKzhHW7",
  amm: "9DfNnunAT3s8DGVSPeCqSXyQgEiFgSpXMnKUaqP3WWn7",
  bonding_curve: "DBKYSX2aKV9EXcuYaGiW6xnzzpAiuGwQcyT8dUF4hRre",
};
let bad = 0;
for (const [name, id] of Object.entries(live)) {
  const r = compiler.compile(readFileSync(`${root}examples/${name}.rt`, "utf8"));
  const v = sameProgram(await fetchProgramBytes(conn, new PublicKey(id)), r.so);
  console.log(`${v.same ? "match   " : "MISMATCH"} ${name} ${id}: ${v.why}`);
  if (!v.same) bad++;
}
process.exit(bad ? 1 : 0);
