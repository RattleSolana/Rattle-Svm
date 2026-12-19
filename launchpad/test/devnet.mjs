// Runs the launchpad's transactions against devnet with a local keypair:
// launch, buy (opening a position), sell half, claim fees. Each step checks
// the chain against the quote the page would show.
//
//   KEYPAIR=path/to/devnet-keypair.json npm run devnet

import { readFileSync } from "node:fs";
import { Connection, Keypair, sendAndConfirmTransaction } from "@solana/web3.js";
import * as curve from "../curve.js";

const conn = new Connection(process.env.RPC ?? "https://api.devnet.solana.com", "confirmed");
const payer = Keypair.fromSecretKey(Uint8Array.from(JSON.parse(readFileSync(process.env.KEYPAIR, "utf8"))));
const send = async ({ tx, signers }) => sendAndConfirmTransaction(conn, tx, [payer, ...signers]);
const assert = (ok, what) => { if (!ok) { console.error("FAILED:", what); process.exit(1); } };
const link = (sig) => `https://explorer.solana.com/tx/${sig}?cluster=devnet`;

const name = process.argv[2] ?? "Rattle";
const launch = await curve.createCurveTx(conn, payer.publicKey, name);
console.log("launch", name, link(await send(launch)));
let c = await curve.fetchCurve(conn, launch.curve);
assert(c && c.name === name && c.realTokens === curve.INITIAL_REAL_TOKENS, "the curve starts fresh");
console.log("curve", launch.curve.toBase58());

const solIn = 500_000_000n;
const q = curve.quoteBuy(c, solIn);
const buy = await curve.buyTx(conn, payer.publicKey, launch.curve, solIn, curve.withSlippage(q.tokensOut));
console.log("buy 0.5 SOL", link(await send(buy)));
let p = await curve.findPosition(conn, launch.curve, payer.publicKey);
assert(p && p.balance === q.tokensOut, `bought ${q.tokensOut} tokens (got ${p?.balance})`);
c = await curve.fetchCurve(conn, launch.curve);
console.log(`  ${Number(q.tokensOut) / 1e6} tokens, price ${curve.priceSol(c).toExponential(4)} SOL, ${(curve.progress(c) * 100).toFixed(3)}% sold`);

const half = p.balance / 2n;
const s = curve.quoteSell(c, half);
const before = await conn.getBalance(payer.publicKey);
console.log("sell half", link(await send(curve.sellTx(payer.publicKey, launch.curve, p.key, half, curve.withSlippage(s.solOut)))));
const after = await conn.getBalance(payer.publicKey);
assert(BigInt(after - before) === s.solOut - 5000n, `sold for ${s.solOut} lamports (got ${after - before + 5000})`);
p = await curve.findPosition(conn, launch.curve, payer.publicKey);
assert(p.balance === q.tokensOut - half, "the position holds the rest");

c = await curve.fetchCurve(conn, launch.curve);
assert(BigInt(c.lamports) === BigInt(await conn.getMinimumBalanceForRentExemption(curve.CURVE_SIZE)) + c.realSol + c.fees, "the books balance");
console.log("claim", Number(c.fees) / 1e9, "SOL of fees", link(await send(curve.claimFeesTx(payer.publicKey, launch.curve))));
c = await curve.fetchCurve(conn, launch.curve);
assert(c.fees === 0n, "fees claimed");
console.log("ok");
