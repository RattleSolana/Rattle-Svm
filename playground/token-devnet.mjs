// Runs examples/token.rt on devnet: creates its mint (authority: one of the
// program's addresses), opens a token account, mints, and transfers.
//
//   KEYPAIR=devnet.json node token-devnet.mjs <program-id>

import { readFileSync } from "node:fs";
import {
  Connection, Keypair, PublicKey, SystemProgram, Transaction, TransactionInstruction, sendAndConfirmTransaction,
} from "@solana/web3.js";

const TOKEN = new PublicKey("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
const conn = new Connection(process.env.RPC ?? "https://api.devnet.solana.com", "confirmed");
const payer = Keypair.fromSecretKey(Uint8Array.from(JSON.parse(readFileSync(process.env.KEYPAIR, "utf8"))));
const program = new PublicKey(process.argv[2]);
const words = (...ws) => { const b = Buffer.alloc(8 * ws.length); ws.forEach((w, i) => b.writeBigUInt64LE(BigInt(w), 8 * i)); return b; };
const link = (sig) => `https://explorer.solana.com/tx/${sig}?cluster=devnet`;
const send = (ixs, signers = []) => sendAndConfirmTransaction(conn, new Transaction().add(...ixs), [payer, ...signers]);
const w = (pubkey, isSigner = false) => ({ pubkey, isSigner, isWritable: true });
const r = (pubkey, isSigner = false) => ({ pubkey, isSigner, isWritable: false });
const balance = async (a) => (await conn.getAccountInfo(a)).data.readBigUInt64LE(64);

const [mint] = PublicKey.findProgramAddressSync([Buffer.from("mint")], program);
const [authority] = PublicKey.findProgramAddressSync([Buffer.from("authority")], program);
if (!(await conn.getAccountInfo(mint))) {
  const rent = await conn.getMinimumBalanceForRentExemption(82);
  const sig = await send([new TransactionInstruction({
    programId: program,
    keys: [w(payer.publicKey, true), w(mint), r(authority), r(SystemProgram.programId), r(TOKEN)],
    data: words(0, rent, 6),
  })]);
  console.log("mint", mint.toBase58(), link(sig));
}

async function tokenAccount(owner) {
  const kp = Keypair.generate();
  const rent = await conn.getMinimumBalanceForRentExemption(165);
  await send([
    SystemProgram.createAccount({ fromPubkey: payer.publicKey, newAccountPubkey: kp.publicKey, lamports: rent, space: 165, programId: TOKEN }),
    new TransactionInstruction({ programId: TOKEN, keys: [w(kp.publicKey), r(mint)], data: Buffer.concat([Buffer.from([18]), owner.toBuffer()]) }),
  ], [kp]);
  return kp.publicKey;
}

const mine = await tokenAccount(payer.publicKey);
const theirs = await tokenAccount(Keypair.generate().publicKey);
let sig = await send([new TransactionInstruction({ programId: program, keys: [w(mint), w(mine), r(authority), r(TOKEN)], data: words(1, 1_000_000_000) })]);
console.log("mint 1,000 tokens", link(sig));
sig = await send([new TransactionInstruction({ programId: program, keys: [w(mine), w(theirs), r(payer.publicKey, true), r(TOKEN)], data: words(2, 250_000_000) })]);
console.log("transfer 250 tokens", link(sig));
const [a, b] = [await balance(mine), await balance(theirs)];
console.log("balances", Number(a) / 1e6, Number(b) / 1e6);
if (a !== 750_000_000n || b !== 250_000_000n) { console.error("FAILED: wrong balances"); process.exit(1); }
console.log("ok");
