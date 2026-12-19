# Rattle Launch

A launchpad for tokens on a bonding curve, on Solana devnet. The curve is
[`examples/bonding_curve.rt`](../examples/bonding_curve.rt): a Solana program
written in Rattle and compiled to sBPF by rattle-svm.

* Launch a token with a name; 793.1M tokens go on sale.
* Price follows x · y = k over virtual reserves (30 SOL, 1.073B tokens).
* Buy and sell against the curve; every trade pays a 1% fee to the token's
  creator, who can claim it.
* Link straight to a token with `?token=<curve address>`.

Program: [`DBKYSX2aKV9EXcuYaGiW6xnzzpAiuGwQcyT8dUF4hRre`](https://explorer.solana.com/address/DBKYSX2aKV9EXcuYaGiW6xnzzpAiuGwQcyT8dUF4hRre?cluster=devnet)

## Run it

It's a static page. Serve the folder and open it with a Solana wallet
(Phantom, Solflare or Backpack) set to devnet:

```console
python3 -m http.server 8080
```

## Files

* [`curve.js`](curve.js): the program's account layouts, its maths (the same
  formulas, in BigInt), and the transactions the page sends.
* [`app.js`](app.js), [`index.html`](index.html), [`style.css`](style.css): the page.
* [`test/devnet.mjs`](test/devnet.mjs): launches, buys, sells and claims on
  devnet with a local keypair, and checks each result against the quote:
  `npm install && KEYPAIR=devnet.json npm run devnet`.

## How a buy works

rattle-svm can't make cross-program calls yet, so a buy is two instructions
in one transaction: a system transfer of SOL into the curve, then the
curve's `buy`, which credits exactly the SOL that arrived. Transactions are
atomic, so nothing can run between the two.

Tokens are balances in a position account per holder. They aren't SPL
tokens yet, so wallets don't show them; that needs cross-program calls too.
