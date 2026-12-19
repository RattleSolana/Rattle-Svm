// Deploys a compiled program with the upgradeable loader (loader-v3), from
// the browser: create a buffer, write the program into it in chunks, then
// deploy it to a fresh program address. The cluster verifies the program.
// Mirrors deploy/src/main.rs.

import { Keypair, PublicKey, SystemProgram, SYSVAR_CLOCK_PUBKEY, SYSVAR_RENT_PUBKEY, Transaction, TransactionInstruction } from "@solana/web3.js";
import { Buffer } from "buffer";
import { LOADER_V3 } from "./verify.js";

const BUFFER_HEADER = 37; // u32 tag, Option<authority>
const PROGRAM_SIZE = 36; // u32 tag, programdata address
const CHUNK = 900;

const u32 = (n) => { const b = Buffer.alloc(4); b.writeUInt32LE(n); return b; };
const u64 = (n) => { const b = Buffer.alloc(8); b.writeBigUInt64LE(BigInt(n)); return b; };
const ix = (keys, data) => new TransactionInstruction({ programId: LOADER_V3, keys, data });

/**
 * The transactions that deploy `so` with `payer` as fee payer and upgrade
 * authority: { create, writes, deploy, signers: { buffer, program }, programId }.
 * `create` needs the buffer keypair's signature, `deploy` the program's.
 */
export async function deployTransactions(conn, payer, so) {
  const buffer = Keypair.generate();
  const program = Keypair.generate();
  const bufferSize = BUFFER_HEADER + so.length;
  const create = new Transaction().add(
    SystemProgram.createAccount({
      fromPubkey: payer, newAccountPubkey: buffer.publicKey, space: bufferSize,
      lamports: await conn.getMinimumBalanceForRentExemption(bufferSize), programId: LOADER_V3,
    }),
    ix([{ pubkey: buffer.publicKey, isSigner: false, isWritable: true }, { pubkey: payer, isSigner: false, isWritable: false }], u32(0)),
  );
  const writes = [];
  for (let at = 0; at < so.length; at += CHUNK) {
    const chunk = Buffer.from(so.subarray(at, at + CHUNK));
    writes.push(new Transaction().add(ix(
      [{ pubkey: buffer.publicKey, isSigner: false, isWritable: true }, { pubkey: payer, isSigner: true, isWritable: false }],
      Buffer.concat([u32(1), u32(at), u64(chunk.length), chunk]),
    )));
  }
  const [programData] = PublicKey.findProgramAddressSync([program.publicKey.toBuffer()], LOADER_V3);
  const deploy = new Transaction().add(
    SystemProgram.createAccount({
      fromPubkey: payer, newAccountPubkey: program.publicKey, space: PROGRAM_SIZE,
      lamports: await conn.getMinimumBalanceForRentExemption(PROGRAM_SIZE), programId: LOADER_V3,
    }),
    ix([
      { pubkey: payer, isSigner: true, isWritable: true },
      { pubkey: programData, isSigner: false, isWritable: true },
      { pubkey: program.publicKey, isSigner: false, isWritable: true },
      { pubkey: buffer.publicKey, isSigner: false, isWritable: true },
      { pubkey: SYSVAR_RENT_PUBKEY, isSigner: false, isWritable: false },
      { pubkey: SYSVAR_CLOCK_PUBKEY, isSigner: false, isWritable: false },
      { pubkey: SystemProgram.programId, isSigner: false, isWritable: false },
      { pubkey: payer, isSigner: true, isWritable: false },
    ], Buffer.concat([u32(2), u64(so.length)])),
  );
  return { create, writes, deploy, signers: { buffer, program }, programId: program.publicKey };
}

/**
 * Runs a deployment. `signAll(txs)` signs fee-payer transactions (a wallet's
 * signAllTransactions, or a keypair in tests); `progress(text)` reports.
 */
export async function deploy(conn, payer, so, signAll, progress = () => {}) {
  const d = await deployTransactions(conn, payer, so);
  const { blockhash, lastValidBlockHeight } = await conn.getLatestBlockhash();
  const all = [d.create, ...d.writes, d.deploy];
  for (const tx of all) {
    tx.feePayer = payer;
    tx.recentBlockhash = blockhash;
  }
  progress(`Approve ${all.length} transactions in your wallet…`);
  const signed = await signAll(all);
  signed[0].partialSign(d.signers.buffer);
  signed[signed.length - 1].partialSign(d.signers.program);
  const confirm = async (tx) => {
    const sig = await conn.sendRawTransaction(tx.serialize());
    const res = await conn.confirmTransaction({ signature: sig, blockhash, lastValidBlockHeight }, "confirmed");
    if (res.value.err) throw new Error(`transaction ${sig} failed: ${JSON.stringify(res.value.err)}`);
    return sig;
  };
  progress("Creating the buffer…");
  await confirm(signed[0]);
  const writes = signed.slice(1, -1);
  for (let i = 0; i < writes.length; i += 8) {
    progress(`Writing ${Math.min(i + 8, writes.length)} of ${writes.length} chunks…`);
    await Promise.all(writes.slice(i, i + 8).map(confirm));
  }
  progress("Deploying…");
  const sig = await confirm(signed[signed.length - 1]);
  return { programId: d.programId, signature: sig };
}
