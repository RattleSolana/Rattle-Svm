// The launchpad page: lists launches, launches tokens, and trades on a curve.
// Token names come from the chain, so they are only ever set as text.

import { Connection } from "@solana/web3.js";
import * as curve from "./curve.js";

const RPC = new URLSearchParams(location.search).get("rpc") ?? "https://api.devnet.solana.com";
const conn = new Connection(RPC, "confirmed");
const $ = (id) => document.getElementById(id);
const explorer = (kind, id) => `https://explorer.solana.com/${kind}/${id}?cluster=devnet`;

let wallet = null; // the wallet's provider, once connected
let launches = [];
let open = null; // the curve shown in the dialog
let position = null; // the wallet's position on it
let side = "buy";

$("program-link").href = explorer("address", curve.PROGRAM_ID.toBase58());

// --------------------------------------------------------------- format

const sol = (lamports) => `${(Number(lamports) / 1e9).toLocaleString(undefined, { maximumFractionDigits: 4 })} SOL`;
const tokens = (base) => (Number(base) / 1e6).toLocaleString(undefined, { maximumFractionDigits: 2 });
const short = (key) => `${key.slice(0, 4)}…${key.slice(-4)}`;
const price = (c) => `${curve.priceSol(c).toPrecision(3)} SOL`;

function toast(text, link, error = false) {
  const el = document.createElement("div");
  el.className = `toast${error ? " error" : ""}`;
  el.textContent = text;
  if (link) {
    const a = document.createElement("a");
    a.href = link;
    a.target = "_blank";
    a.rel = "noopener";
    a.textContent = " View transaction";
    el.append(a);
  }
  $("toasts").append(el);
  setTimeout(() => el.remove(), 12_000);
}

/** Parses a decimal string into base units with `decimals` places. */
function parseAmount(text, decimals) {
  const t = text.trim();
  if (!/^\d*\.?\d*$/.test(t) || t === "" || t === ".") return null;
  const [whole, frac = ""] = t.split(".");
  if (frac.length > decimals) return null;
  return BigInt(whole || "0") * 10n ** BigInt(decimals) + BigInt(frac.padEnd(decimals, "0") || "0");
}

// --------------------------------------------------------------- wallet

function provider() {
  return window.phantom?.solana ?? window.solflare ?? window.backpack ?? window.solana ?? null;
}

async function connect() {
  const p = provider();
  if (!p) {
    toast("No Solana wallet found. Install Phantom, Solflare or Backpack, and switch it to devnet.", null, true);
    return;
  }
  try {
    await p.connect();
    wallet = p;
    const key = wallet.publicKey.toBase58();
    const balance = await conn.getBalance(wallet.publicKey);
    $("connect").textContent = `${short(key)} · ${sol(balance)}`;
    $("launch").disabled = false;
    if (open) await showDetail(open.key);
  } catch (e) {
    toast(`Wallet: ${e.message ?? e}`, null, true);
  }
}

/** Signs with the wallet, then with any new accounts' keypairs, and sends. */
async function send({ tx, signers }, what) {
  const { blockhash, lastValidBlockHeight } = await conn.getLatestBlockhash();
  tx.feePayer = wallet.publicKey;
  tx.recentBlockhash = blockhash;
  try {
    const signed = await wallet.signTransaction(tx);
    if (signers.length) signed.partialSign(...signers);
    const sig = await conn.sendRawTransaction(signed.serialize());
    await conn.confirmTransaction({ signature: sig, blockhash, lastValidBlockHeight }, "confirmed");
    const status = await conn.getSignatureStatus(sig);
    if (status.value?.err) throw new Error(JSON.stringify(status.value.err));
    toast(`${what}: done.`, explorer("tx", sig));
    $("connect").textContent = `${short(wallet.publicKey.toBase58())} · ${sol(await conn.getBalance(wallet.publicKey))}`;
    return sig;
  } catch (e) {
    toast(`${what} failed: ${curve.explain(e)}`, null, true);
    return null;
  }
}

// ------------------------------------------------------------- launches

async function loadLaunches() {
  try {
    launches = (await curve.fetchCurves(conn)).sort((a, b) => curve.marketCapSol(b) - curve.marketCapSol(a));
  } catch (e) {
    $("grid").textContent = `Couldn't load launches: ${e.message}`;
    return;
  }
  const grid = $("grid");
  grid.replaceChildren();
  if (!launches.length) {
    const p = document.createElement("p");
    p.className = "muted";
    p.textContent = "No launches yet. Be the first.";
    grid.append(p);
  }
  for (const c of launches) {
    const card = document.createElement("button");
    card.className = "token";
    const h = document.createElement("h3");
    h.textContent = c.name || "(unnamed)";
    const by = document.createElement("div");
    by.className = "muted mono";
    by.textContent = `by ${short(c.creator.toBase58())}`;
    const row = (label, value) => {
      const r = document.createElement("div");
      r.className = "row";
      const b = document.createElement("b");
      b.textContent = value;
      r.append(label, b);
      return r;
    };
    const bar = document.createElement("div");
    bar.className = "progress";
    const fill = document.createElement("i");
    fill.style.width = `${Math.max(curve.progress(c) * 100, 0.5)}%`;
    bar.append(fill);
    card.append(h, by,
      row("Market cap", sol(BigInt(Math.round(curve.marketCapSol(c) * 1e9)))),
      row("Sold", `${(curve.progress(c) * 100).toFixed(2)}%`),
      bar);
    card.onclick = () => showDetail(c.key);
    grid.append(card);
  }
}

async function launch() {
  const name = $("name").value.trim();
  if (!name || new TextEncoder().encode(name).length > 32) {
    toast("A name is 1 to 32 bytes.", null, true);
    return;
  }
  $("launch").disabled = true;
  try {
    const built = await curve.createCurveTx(conn, wallet.publicKey, name);
    if (await send(built, `Launch ${name}`)) {
      $("name").value = "";
      await loadLaunches();
      await showDetail(built.curve);
    }
  } finally {
    $("launch").disabled = false;
  }
}

// --------------------------------------------------------------- detail

function drawChart(c) {
  // Along the curve, price = k / (virtual tokens)², as tokens sell.
  const k = Number(c.virtualSol) * Number(c.virtualTokens);
  const start = Number(curve.INITIAL_VIRTUAL_TOKENS);
  const forSale = Number(curve.INITIAL_REAL_TOKENS);
  const priceAt = (sold) => (k / (start - sold) ** 2) * 1e6 / 1e9;
  const W = 600, H = 220, pad = 28;
  const max = priceAt(forSale);
  const x = (sold) => pad + (sold / forSale) * (W - 2 * pad);
  const y = (p) => H - pad - (p / max) * (H - 2 * pad);
  const pts = [];
  for (let i = 0; i <= 100; i++) pts.push(`${x(forSale * i / 100).toFixed(1)},${y(priceAt(forSale * i / 100)).toFixed(1)}`);
  const sold = forSale - Number(c.realTokens);
  const done = pts.slice(0, Math.round(sold / forSale * 100) + 1);
  const svg = $("chart");
  svg.innerHTML = `
    <line x1="${pad}" y1="${H - pad}" x2="${W - pad}" y2="${H - pad}" stroke="#262b33"/>
    <polyline points="${pts.join(" ")}" fill="none" stroke="#3a414c" stroke-width="2"/>
    <polygon points="${x(0)},${H - pad} ${done.join(" ")} ${x(sold)},${H - pad}" fill="rgba(126,224,168,.15)"/>
    <polyline points="${done.join(" ")}" fill="none" stroke="#7ee0a8" stroke-width="2.5"/>
    <circle cx="${x(sold)}" cy="${y(priceAt(sold))}" r="5" fill="#7ee0a8"/>
    <text x="${pad}" y="${H - 8}" fill="#8b93a1" font-size="11">0 sold</text>
    <text x="${W - pad}" y="${H - 8}" fill="#8b93a1" font-size="11" text-anchor="end">793.1M sold</text>
    <text x="${pad + 4}" y="${pad - 8}" fill="#8b93a1" font-size="11">price, SOL per token (top ${max.toPrecision(2)})</text>`;
}

async function showDetail(key) {
  const c = await curve.fetchCurve(conn, key);
  if (!c) {
    toast("That account isn't a curve of this program.", null, true);
    return;
  }
  open = c;
  history.replaceState(null, "", `?token=${c.key.toBase58()}`);
  $("d-name").textContent = c.name || "(unnamed)";
  $("d-key").textContent = c.key.toBase58();
  $("d-price").textContent = price(c);
  $("d-mcap").textContent = sol(BigInt(Math.round(curve.marketCapSol(c) * 1e9)));
  $("d-sol").textContent = sol(c.realSol);
  $("d-sold").textContent = `${(curve.progress(c) * 100).toFixed(2)}%`;
  drawChart(c);
  position = wallet ? await curve.findPosition(conn, c.key, wallet.publicKey) : null;
  $("holding").textContent = wallet ? `You hold ${tokens(position?.balance ?? 0n)} tokens.` : "Connect a wallet to trade.";
  const isCreator = wallet && c.creator.equals(wallet.publicKey);
  $("creator").hidden = !isCreator;
  $("d-fees").textContent = sol(c.fees);
  $("claim").disabled = c.fees === 0n;
  updateQuote();
  if (!$("detail").open) $("detail").showModal();
}

function setSide(s) {
  side = s;
  document.querySelectorAll(".tab").forEach((t) => t.classList.toggle("active", t.dataset.side === s));
  $("amount-label").textContent = s === "buy" ? "Pay (SOL)" : "Sell (tokens)";
  $("trade").textContent = s === "buy" ? "Buy" : "Sell";
  $("amount").value = "";
  updateQuote();
}

/** The quote for the amount typed, with a 1% slippage floor; or null. */
function currentQuote() {
  if (!open) return null;
  const amount = parseAmount($("amount").value, side === "buy" ? 9 : 6);
  if (amount === null || amount === 0n) return null;
  if (side === "buy") {
    const q = curve.quoteBuy(open, amount);
    return q && { amount, out: q.tokensOut, min: curve.withSlippage(q.tokensOut), refund: q.refund };
  }
  if (amount > (position?.balance ?? 0n)) return { amount, error: "You don't hold that many tokens." };
  const q = curve.quoteSell(open, amount);
  return q && { amount, out: q.solOut, min: curve.withSlippage(q.solOut) };
}

function updateQuote() {
  const q = currentQuote();
  const el = $("quote");
  if (!q) {
    el.textContent = "\u00a0";
  } else if (q.error) {
    el.textContent = q.error;
  } else if (side === "buy") {
    el.textContent = `≈ ${tokens(q.out)} tokens (at least ${tokens(q.min)})${q.refund > 0n ? `; ${sol(q.refund)} refunded: the sale sells out` : ""}`;
  } else {
    el.textContent = `≈ ${sol(q.out)} (at least ${sol(q.min)})`;
  }
  $("trade").disabled = !wallet || !q || !!q.error;
}

async function trade() {
  const q = currentQuote();
  if (!q || q.error || !wallet) return;
  $("trade").disabled = true;
  if (side === "buy") {
    const built = await curve.buyTx(conn, wallet.publicKey, open.key, q.amount, q.min, position?.key);
    await send(built, `Buy ${open.name}`);
  } else {
    await send(curve.sellTx(wallet.publicKey, open.key, position.key, q.amount, q.min), `Sell ${open.name}`);
  }
  $("amount").value = "";
  await showDetail(open.key);
  loadLaunches();
}

async function claim() {
  $("claim").disabled = true;
  await send(curve.claimFeesTx(wallet.publicKey, open.key), "Claim fees");
  await showDetail(open.key);
}

// ---------------------------------------------------------------- wire up

$("connect").onclick = connect;
$("launch").onclick = launch;
$("refresh").onclick = loadLaunches;
$("close").onclick = () => { $("detail").close(); open = null; history.replaceState(null, "", location.pathname); };
$("amount").oninput = updateQuote;
$("trade").onclick = trade;
$("claim").onclick = claim;
document.querySelectorAll(".tab").forEach((t) => (t.onclick = () => setSide(t.dataset.side)));
provider()?.connect?.({ onlyIfTrusted: true }).then(connect).catch(() => {});
loadLaunches();
const linked = new URLSearchParams(location.search).get("token");
if (linked) {
  import("@solana/web3.js").then(({ PublicKey }) => showDetail(new PublicKey(linked))).catch(() => toast("That token link is broken.", null, true));
}
setInterval(() => { loadLaunches(); if (open && !$("amount").value) showDetail(open.key); }, 15_000);
