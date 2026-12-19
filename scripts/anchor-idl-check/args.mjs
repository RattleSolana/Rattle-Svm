// Encodes `everything` (compiler/tests/programs/anchor_args.rt) with
// Anchor's TypeScript coder from rattle-svm's Anchor IDL, and checks the
// bytes are those of everything.hex, which the `borsh` crate makes in
// harness/tests/args.rs and the program decodes. Codama converts the IDL
// too. See run.sh.
import fs from "node:fs";
import { rootNodeFromAnchor } from "@codama/nodes-from-anchor";
import anchor from "@coral-xyz/anchor";

const idl = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const want = fs.readFileSync(new URL("everything.hex", import.meta.url), "utf8").trim();
const root = rootNodeFromAnchor(idl);
console.log("codama:", root.program.instructions.map(i => [i.name, i.arguments.length]));
const coder = new anchor.BorshCoder(idl);
const key = b => new anchor.web3.PublicKey(Buffer.alloc(32, b));
const data = coder.instruction.encode("everything", {
  owner: key(1),
  seed: [1, 2, 3, 4],
  memo: Buffer.from("hi"),
  name: "héllo",
  x: new anchor.BN(5),
  p: { fee: 30, amount: new anchor.BN(2).pow(new anchor.BN(40)), open: true, tag: [7, 8, 9] },
  legs: [{ price: new anchor.BN(10), side: true }, { price: new anchor.BN(20), side: false }],
  keys: [key(4)],
  flag: null,
});
if (data.toString("hex") !== want) throw new Error(`anchor: ${data.toString("hex")}\n  borsh: ${want}`);
console.log("anchor encodes `everything` as borsh does:", data.length, "bytes");
