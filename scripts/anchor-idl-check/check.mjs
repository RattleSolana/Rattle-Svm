// Reads an Anchor-format IDL from rattle-svm (`--idl-format anchor`) with
// Codama (converts it and renders a JS client) and with Anchor's own
// TypeScript coder, and checks its encodings against rattle-svm's, for
// compiler/tests/programs/anchor_idl.rt. See run.sh.
import fs from "node:fs";
import { rootNodeFromAnchor } from "@codama/nodes-from-anchor";
import { createFromRoot } from "codama";
import anchor from "@coral-xyz/anchor";

const idl = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
// Codama: the IDL converts, and a JS client renders from it.
const root = rootNodeFromAnchor(idl);
const codama = createFromRoot(root);
const program = root.program;
console.log("codama:", program.name, program.instructions.map(i => i.name), program.accounts.map(a => a.name), program.errors.length, "errors");
const { renderVisitor } = await import("@codama/renderers-js");
await codama.accept(renderVisitor("generated", { deleteFolderBeforeRendering: true, formatCode: false }));
console.log("codama js client:", fs.readdirSync("generated").join(" "));

// Anchor: instruction, account and event encodings.
const coder = new anchor.BorshCoder(idl);
const data = coder.instruction.encode("deposit", { amount: new anchor.BN("1234567890123"), tip: 9 });
const want = Buffer.concat([Buffer.from([7]), Buffer.from(new BigUint64Array([1234567890123n]).buffer), Buffer.from([9])]);
if (!data.equals(want)) throw new Error(`instruction data ${data.toString("hex")} != ${want.toString("hex")}`);
console.log("anchor instruction data:", data.toString("hex"));
const acct = Buffer.alloc(8 + 56);
Buffer.from(idl.accounts[0].discriminator).copy(acct, 0);
acct[8] = 1;
Buffer.alloc(32, 7).copy(acct, 9);
acct.writeBigUInt64LE(555n, 8 + 40);
acct.writeUInt16LE(77, 8 + 48);
const v = coder.accounts.decode("Vault", acct);
if (v.flag !== 1 || v.amount.toString() !== "555" || v.small !== 77 || v.authority.toBuffer()[0] !== 7) throw new Error("account decode: " + JSON.stringify(v));
console.log("anchor account decode: ok", v.amount.toString(), v.small);
if (process.argv[3]) {
  const ev = coder.events.decode(process.argv[3]);
  console.log("anchor event decode:", ev.name, ev.data.amount.toString(), ev.data.ok);
}
