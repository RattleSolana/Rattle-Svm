// The bonding-curve program's accounts, maths and transactions, shared by
// the launchpad page and its tests. Mirrors examples/bonding_curve.rt.

import {
  Keypair, PublicKey, SystemProgram, Transaction, TransactionInstruction,
} from "@solana/web3.js";
import { Buffer } from "buffer";

export const PROGRAM_ID = new PublicKey("DBKYSX2aKV9EXcuYaGiW6xnzzpAiuGwQcyT8dUF4hRre");
export const LAMPORTS_PER_SOL = 1_000_000_000n;
export const TOKEN_DECIMALS = 6;
export const TOTAL_SUPPLY = 1_000_000_000n * 10n ** 6n;
export const INITIAL_VIRTUAL_SOL = 30_000_000_000n;
export const INITIAL_VIRTUAL_TOKENS = 1_073_000_000_000_000n;
export const INITIAL_REAL_TOKENS = 793_100_000_000_000n;
export const CURVE_SIZE = 128;
export const POSITION_SIZE = 80;
const CURVE_MAGIC = 0x4556_5255_4345_5452n;
const POSITION_MAGIC = 0x4e4f_4954_4953_4f50n;

export const ERRORS = {
  1: "unknown instruction", 2: "wrong number of accounts", 3: "duplicate account",
  4: "account not owned by the program", 5: "missing signature", 6: "account not writable",
  7: "bad instruction data", 8: "already initialized", 9: "wrong account type",
  10: "position belongs to another curve", 11: "not your account", 12: "amount is zero",
  13: "price moved past your slippage limit", 14: "sold out", 15: "not enough tokens",
  16: "SOL accounting mismatch", 17: "account too small",
};

// ------------------------------------------------------------- encoding

const u64 = (bytes, at) => new DataView(bytes.buffer, bytes.byteOffset + at, 8).getBigUint64(0, true);

function words(tag, ...rest) {
  const out = new Uint8Array(8 * (1 + rest.length));
  const view = new DataView(out.buffer);
  [tag, ...rest].forEach((w, i) => view.setBigUint64(8 * i, BigInt(w), true));
  return out;
}

export function decodeCurve(data) {
  if (data.length < CURVE_SIZE || u64(data, 0) !== CURVE_MAGIC) return null;
  const nameBytes = data.slice(96, 128);
  const end = nameBytes.indexOf(0);
  return {
    virtualSol: u64(data, 8),
    virtualTokens: u64(data, 16),
    realSol: u64(data, 24),
    realTokens: u64(data, 32),
    fees: u64(data, 40),
    creator: new PublicKey(data.slice(64, 96)),
    name: new TextDecoder().decode(end < 0 ? nameBytes : nameBytes.slice(0, end)),
  };
}

export function decodePosition(data) {
  if (data.length < POSITION_SIZE || u64(data, 0) !== POSITION_MAGIC) return null;
  return {
    balance: u64(data, 8),
    curve: new PublicKey(data.slice(16, 48)),
    owner: new PublicKey(data.slice(48, 80)),
  };
}

// --------------------------------------------------------------- maths

export const feeOn = (a) => (a + 99n) / 100n;
const mulDiv = (a, b, c) => (a * b) / c;

/** What `solIn` lamports buy: { tokensOut, net, fee, refund }, or null. */
export function quoteBuy(c, solIn) {
  if (c.realTokens === 0n || solIn <= 0n) return null;
  let fee = feeOn(solIn);
  let net = solIn - fee;
  let tokensOut = mulDiv(c.virtualTokens, net, c.virtualSol + net);
  let refund = 0n;
  if (tokensOut >= c.realTokens) {
    tokensOut = c.realTokens;
    net = mulDiv(c.virtualSol, tokensOut, c.virtualTokens - tokensOut) + 1n;
    fee = feeOn(net);
    if (net + fee > solIn) return null;
    refund = solIn - net - fee;
  }
  return tokensOut === 0n ? null : { tokensOut, net, fee, refund };
}

/** What selling `tokens` pays: { solOut, gross, fee }, or null. */
export function quoteSell(c, tokens) {
  if (tokens <= 0n) return null;
  const gross = mulDiv(c.virtualSol, tokens, c.virtualTokens + tokens);
  if (gross > c.realSol) return null;
  const fee = feeOn(gross);
  const solOut = gross - fee;
  return solOut === 0n ? null : { solOut, gross, fee };
}

/** SOL per whole token. */
export const priceSol = (c) => (Number(c.virtualSol) / 1e9) / (Number(c.virtualTokens) / 1e6);
/** Price × total supply, in SOL. */
export const marketCapSol = (c) => priceSol(c) * Number(TOTAL_SUPPLY) / 1e6;
/** Share of the sale sold so far, 0 to 1. */
export const progress = (c) => Number(INITIAL_REAL_TOKENS - c.realTokens) / Number(INITIAL_REAL_TOKENS);
/** A slippage floor: `amount` less `bps` basis points. */
export const withSlippage = (amount, bps = 100n) => amount - (amount * bps) / 10_000n;

// ------------------------------------------------------------- reading

export async function fetchCurves(conn, programId = PROGRAM_ID) {
  const accounts = await conn.getProgramAccounts(programId, { filters: [{ dataSize: CURVE_SIZE }] });
  return accounts
    .map(({ pubkey, account }) => ({ key: pubkey, lamports: account.lamports, ...decodeCurve(account.data) }))
    .filter((c) => c.virtualSol !== undefined);
}

export async function fetchCurve(conn, key) {
  const info = await conn.getAccountInfo(key);
  const c = info && info.owner.equals(PROGRAM_ID) ? decodeCurve(info.data) : null;
  return c && { key, lamports: info.lamports, ...c };
}

export async function findPosition(conn, curve, owner, programId = PROGRAM_ID) {
  const accounts = await conn.getProgramAccounts(programId, {
    filters: [
      { dataSize: POSITION_SIZE },
      { memcmp: { offset: 16, bytes: curve.toBase58() } },
      { memcmp: { offset: 48, bytes: owner.toBase58() } },
    ],
  });
  for (const { pubkey, account } of accounts) {
    const p = decodePosition(account.data);
    if (p) return { key: pubkey, ...p };
  }
  return null;
}

// -------------------------------------------------------- transactions

const ix = (keys, data, programId) => new TransactionInstruction({ programId, keys, data: Buffer.from(data) });
const w = (pubkey, isSigner = false) => ({ pubkey, isSigner, isWritable: true });
const r = (pubkey, isSigner = false) => ({ pubkey, isSigner, isWritable: false });

async function newProgramAccount(conn, payer, size, programId) {
  const kp = Keypair.generate();
  const lamports = await conn.getMinimumBalanceForRentExemption(size);
  const create = SystemProgram.createAccount({
    fromPubkey: payer, newAccountPubkey: kp.publicKey, lamports, space: size, programId,
  });
  return { kp, create };
}

/** Launches a token: { tx, signers, curve }. */
export async function createCurveTx(conn, creator, name, programId = PROGRAM_ID) {
  const bytes = new TextEncoder().encode(name);
  if (bytes.length === 0 || bytes.length > 32) throw new Error("a name is 1 to 32 bytes");
  const { kp, create } = await newProgramAccount(conn, creator, CURVE_SIZE, programId);
  const data = new Uint8Array(40);
  data.set(words(0));
  data.set(bytes, 8);
  const tx = new Transaction().add(create, ix([w(kp.publicKey, true), r(creator, true)], data, programId));
  return { tx, signers: [kp], curve: kp.publicKey };
}

/** Buys with `solIn` lamports, opening a position first if needed. */
export async function buyTx(conn, user, curve, solIn, minTokensOut, position, programId = PROGRAM_ID) {
  const tx = new Transaction();
  const signers = [];
  let positionKey = position;
  if (!positionKey) {
    const { kp, create } = await newProgramAccount(conn, user, POSITION_SIZE, programId);
    tx.add(create, ix([w(kp.publicKey, true), r(curve), r(user, true)], words(1), programId));
    signers.push(kp);
    positionKey = kp.publicKey;
  }
  tx.add(
    SystemProgram.transfer({ fromPubkey: user, toPubkey: curve, lamports: solIn }),
    ix([w(curve), w(positionKey), w(user, true)], words(2, minTokensOut), programId),
  );
  return { tx, signers, position: positionKey };
}

export function sellTx(user, curve, position, tokens, minSolOut, programId = PROGRAM_ID) {
  const tx = new Transaction().add(ix([w(curve), w(position), w(user, true)], words(3, tokens, minSolOut), programId));
  return { tx, signers: [] };
}

export function claimFeesTx(creator, curve, programId = PROGRAM_ID) {
  const tx = new Transaction().add(ix([w(curve), w(creator, true)], words(4), programId));
  return { tx, signers: [] };
}

/** The program's error message in a failed transaction's error, if any. */
export function explain(err) {
  const text = String(err?.message ?? err);
  const m = text.match(/custom program error: 0x([0-9a-f]+)/i) ?? text.match(/"Custom":\s*(\d+)/);
  if (!m) return text;
  const code = m[0].includes("0x") ? parseInt(m[1], 16) : Number(m[1]);
  return ERRORS[code] ?? text;
}
