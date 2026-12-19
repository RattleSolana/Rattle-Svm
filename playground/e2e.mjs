// Drives the playground page in a real browser against devnet: compile an
// example, connect a wallet, deploy it, then verify the deployed program
// against the source. The wallet is a stand-in with the interface of browser
// wallets (connect, publicKey, signAllTransactions), signing in Node.
//
//   KEYPAIR=devnet.json CHROME=/path/to/chrome node playground/e2e.mjs
//
// Each step waits for the page's own result line and fails on an error.

import { readFileSync } from "node:fs";
import { createPrivateKey, sign } from "node:crypto";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import puppeteer from "puppeteer-core";
import { Keypair } from "@solana/web3.js";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const secret = Uint8Array.from(JSON.parse(readFileSync(process.env.KEYPAIR, "utf8")));
const keypair = Keypair.fromSecretKey(secret);
const chrome = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const port = 8000 + Math.floor(Math.random() * 1000);

// Ed25519 signing with Node's crypto: a PKCS#8 wrapper around the 32-byte seed.
const pkcs8 = Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), Buffer.from(secret.slice(0, 32))]);
const key = createPrivateKey({ key: pkcs8, format: "der", type: "pkcs8" });

const server = spawn("python3", ["-m", "http.server", String(port)], { cwd: root, stdio: "ignore" });
const browser = await puppeteer.launch({ executablePath: chrome, headless: true, args: ["--no-sandbox"], timeout: 180000, protocolTimeout: 300000 });
let failed = false;

try {
  const page = await browser.newPage();
  page.setDefaultTimeout(120_000);
  page.on("pageerror", (e) => { console.error("page error:", e.message); failed = true; });
  await page.exposeFunction("__testSign", (message) => sign(null, Buffer.from(message, "base64"), key).toString("base64"));
  await page.evaluateOnNewDocument((pubkey) => {
    window.solana = {
      isTestWallet: true,
      publicKey: null,
      async connect() {
        const { PublicKey } = await import("@solana/web3.js");
        this.publicKey = new PublicKey(pubkey);
        return { publicKey: this.publicKey };
      },
      async signTransaction(tx) {
        const message = btoa(String.fromCharCode(...tx.serializeMessage()));
        const sig = await window.__testSign(message);
        tx.addSignature(this.publicKey, Uint8Array.from(atob(sig), (c) => c.charCodeAt(0)));
        return tx;
      },
      async signAllTransactions(txs) {
        for (const tx of txs) await this.signTransaction(tx);
        return txs;
      },
    };
  }, keypair.publicKey.toBase58());

  await page.goto(`http://localhost:${port}/playground/`, { waitUntil: "networkidle0" });

  /** Waits for the result line `id` to settle; returns its text or throws. */
  async function result(id, want) {
    const h = await page.waitForFunction((id, want) => {
      const el = document.getElementById(id);
      if (el.classList.contains("error")) return { error: el.textContent };
      return el.classList.contains("ok") && el.textContent.includes(want) ? { ok: el.textContent } : false;
    }, {}, id, want);
    const v = await h.jsonValue();
    if (v.error) throw new Error(`${id}: ${v.error}`);
    console.log("✓", v.ok.replace(" View on explorer", ""));
    return v.ok;
  }

  await page.select("#example", "hello");
  await page.click("#compile");
  await page.waitForFunction(() => document.getElementById("asm").textContent.includes("exit"));
  console.log("✓ compiled:", await page.$eval("#status", (el) => el.textContent));

  await page.click("#connect");
  await page.waitForSelector("#deploy:not([disabled])");
  console.log("✓ connected");
  await page.click("#deploy");
  await result("deploy-status", "Deployed at");

  await page.click("#verify");
  await result("verify-status", "Match");
  console.log("ok: compiled, deployed with a wallet and verified, all in the page");
} catch (e) {
  console.error("FAILED:", e.message);
  failed = true;
} finally {
  await browser.close();
  server.kill();
}
process.exit(failed ? 1 : 0);
