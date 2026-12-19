// Deploys an example through the playground's deploy module with a local
// keypair, then verifies the deployed bytes against the source.
//   KEYPAIR=payer.json node playground/deploy-devnet.mjs hello
import { readFileSync } from "node:fs";
import { Connection, Keypair } from "@solana/web3.js";
import { loadCompiler } from "./rattle_svm.js";
import { deploy } from "./deploy.js";
import { fetchProgramBytes, sameProgram } from "./verify.js";

const root = new URL("..", import.meta.url).pathname;
const name = process.argv[2] ?? "hello";
const payer = Keypair.fromSecretKey(Uint8Array.from(JSON.parse(readFileSync(process.env.KEYPAIR, "utf8"))));
const conn = new Connection("https://api.devnet.solana.com", "confirmed");
const compiler = await loadCompiler(readFileSync(root + "playground/rattle_svm.wasm"));
const r = compiler.compile(readFileSync(`${root}examples/${name}.rt`, "utf8"));
if (!r.ok) throw new Error(r.error);
const signAll = async (txs) => txs.map((tx) => { tx.partialSign(payer); return tx; });
const { programId, signature } = await deploy(conn, payer.publicKey, r.so, signAll, console.log);
console.log(`deployed ${name} at ${programId.toBase58()} in ${signature}`);
const v = sameProgram(await fetchProgramBytes(conn, programId), r.so);
console.log(v.same ? `verified: ${v.why}` : `MISMATCH: ${v.why}`);
process.exit(v.same ? 0 : 1);
