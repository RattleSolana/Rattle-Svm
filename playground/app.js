// The playground page. The compiler is rattlec.wasm, run in this page.

import { Connection, PublicKey } from "@solana/web3.js";
import { loadCompiler } from "./rattlec.js";
import { deploy } from "./deploy.js";
import { fetchProgramBytes, sameProgram } from "./verify.js";

const $ = (id) => document.getElementById(id);
const conn = new Connection(new URLSearchParams(location.search).get("rpc") ?? "https://api.devnet.solana.com", "confirmed");
const explorer = (kind, id) => `https://explorer.solana.com/${kind}/${id}?cluster=devnet`;
let compiler = null;
// The compiler our devnet programs were built with: output has changed since,
// so Verify tries it too, and says which version matched.
let compiler010 = null;
let last = null; // the last successful compile
let wallet = null;

function setResult(el, text, kind, link) {
  el.className = `result ${kind ?? ""}`;
  el.textContent = text;
  if (link) {
    const a = document.createElement("a");
    a.href = link;
    a.target = "_blank";
    a.rel = "noopener";
    a.textContent = " View on explorer";
    el.append(a);
  }
}

// ----------------------------------------------------------------- compile

function compile() {
  if (!compiler) return null;
  const t0 = performance.now();
  const r = compiler.compile($("source").value);
  const elapsed = performance.now() - t0;
  const ms = elapsed < 0.1 ? "under 0.1" : elapsed.toFixed(1);
  const status = $("status");
  if (r.ok) {
    last = r;
    const stats = `${r.instructions} instructions, ${r.so.length.toLocaleString()} bytes, in ${ms} ms`;
    status.className = r.warnings ? "status warning" : "status ok";
    status.textContent = r.warnings ? `Warning at ${r.warnings.split("\n")[0]}` : `✓ ${stats}`;
    status.title = r.warnings ? "Click to go to the first warning" : "";
    const notes = r.warnings ? `${stats}\n\n${r.warnings}\n\n` : "";
    $("asm").textContent = notes + r.asm.trimStart();
  } else {
    last = null;
    status.className = "status error";
    // The first line in the status; the whole error, with the source line,
    // a caret under the column and any suggestion, where the listing goes.
    status.textContent = `✕ ${r.error.split("\n")[0]}`;
    status.title = "Click to go to the error";
    $("asm").textContent = r.error;
  }
  if (!r.ok || r.warnings) $("asm").scrollTop = 0;
  $("download").disabled = !r.ok;
  $("deploy").disabled = !r.ok || !wallet;
  return r;
}

/** Selects the first warning or error in the source. */
function goToError() {
  const m = $("status").textContent.match(/(\d+):(\d+):/);
  if (!m) return;
  const lines = $("source").value.split("\n");
  const line = Number(m[1]) - 1;
  const start = lines.slice(0, line).reduce((n, l) => n + l.length + 1, 0);
  $("source").focus();
  $("source").setSelectionRange(start, start + (lines[line]?.length ?? 0));
}

async function loadExample(name) {
  const res = await fetch(`../examples/${name}.rt`);
  $("source").value = res.ok ? await res.text() : `// Couldn't load examples/${name}.rt`;
  compile();
}

function download() {
  if (!last) return;
  const url = URL.createObjectURL(new Blob([last.so], { type: "application/octet-stream" }));
  const a = Object.assign(document.createElement("a"), { href: url, download: `${$("example").value}.so` });
  a.click();
  URL.revokeObjectURL(url);
}

// ------------------------------------------------------------------ wallet

const provider = () => window.phantom?.solana ?? window.solflare ?? window.backpack ?? window.solana ?? null;

async function connect() {
  const p = provider();
  if (!p) {
    setResult($("deploy-status"), "No Solana wallet found. Install Phantom, Solflare or Backpack, and switch it to devnet.", "error");
    return;
  }
  try {
    await p.connect();
    wallet = p;
    const key = wallet.publicKey.toBase58();
    const balance = (await conn.getBalance(wallet.publicKey)) / 1e9;
    $("connect").textContent = `${key.slice(0, 4)}…${key.slice(-4)} · ${balance.toFixed(3)} SOL`;
    $("deploy").disabled = !last;
  } catch (e) {
    setResult($("deploy-status"), `Wallet: ${e.message ?? e}`, "error");
  }
}

async function deployNow() {
  if (!last || !wallet) return;
  $("deploy").disabled = true;
  const out = $("deploy-status");
  try {
    const signAll = (txs) => (wallet.signAllTransactions ? wallet.signAllTransactions(txs) : Promise.all(txs.map((t) => wallet.signTransaction(t))));
    const { programId, signature } = await deploy(conn, wallet.publicKey, last.so, signAll, (t) => setResult(out, t));
    setResult(out, `Deployed at ${programId.toBase58()}.`, "ok", explorer("tx", signature));
    $("address").value = programId.toBase58();
  } catch (e) {
    setResult(out, `Deploy failed: ${e.message ?? e}`, "error");
  } finally {
    $("deploy").disabled = !last;
  }
}

// ------------------------------------------------------------------ verify

async function verify() {
  const out = $("verify-status");
  let id;
  try {
    id = new PublicKey($("address").value.trim());
  } catch {
    setResult(out, "That isn't a Solana address.", "error");
    return;
  }
  const r = compile();
  if (!r?.ok) {
    setResult(out, "The source in the editor doesn't compile.", "error");
    return;
  }
  setResult(out, "Fetching the program from devnet…");
  try {
    const bytes = await fetchProgramBytes(conn, id);
    let v = sameProgram(bytes, r.so);
    let by = "";
    if (!v.same) {
      compiler010 ??= await loadCompiler(await (await fetch("rattle_svm-0.1.0.wasm")).arrayBuffer());
      const old = compiler010.compile($("source").value);
      const w = old.ok ? sameProgram(bytes, old.so) : null;
      if (w?.same) [v, by] = [w, " as compiled by rattle-svm 0.1.0 (this page's compiler is newer and makes different code)"];
    }
    setResult(out, v.same ? `✓ Match: ${v.why}. This program is exactly the source in the editor${by}.` : `✕ Mismatch: ${v.why}.`, v.same ? "ok" : "error", explorer("address", id.toBase58()));
  } catch (e) {
    setResult(out, `✕ ${e.message ?? e}`, "error");
  }
}

// ----------------------------------------------------------------- wire up

$("compile").onclick = compile;
$("status").onclick = goToError;
$("download").onclick = download;
$("connect").onclick = connect;
$("deploy").onclick = deployNow;
$("verify").onclick = verify;
$("example").onchange = (e) => loadExample(e.target.value);
$("source").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
    e.preventDefault();
    compile();
  } else if (e.key === "Tab") {
    e.preventDefault();
    $("source").setRangeText("    ", $("source").selectionStart, $("source").selectionEnd, "end");
  }
});
document.querySelectorAll("[data-verify]").forEach((b) => (b.onclick = async () => {
  $("example").value = b.dataset.verify;
  await loadExample(b.dataset.verify);
  $("address").value = b.dataset.address;
  verify();
}));

compiler = await loadCompiler(await (await fetch("rattlec.wasm")).arrayBuffer());
const params = new URLSearchParams(location.search);
if (params.get("example")) $("example").value = params.get("example");
await loadExample($("example").value);
if (params.get("verify")) {
  $("address").value = params.get("verify");
  verify();
}
provider()?.connect?.({ onlyIfTrusted: true }).then(connect).catch(() => {});
