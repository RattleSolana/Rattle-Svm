// Verifies a deployed program against Rattle source: fetches the program's
// bytes from the chain (upgradeable loader) and compares them with what the
// compiler produces from the source.

import { PublicKey } from "@solana/web3.js";

export const LOADER_V3 = new PublicKey("BPFLoaderUpgradeab1e11111111111111111111111");
const PROGRAMDATA_HEADER = 45; // u32 tag, u64 slot, Option<authority>

/** The deployed bytes of `programId`, with the loader's zero padding kept. */
export async function fetchProgramBytes(conn, programId) {
  const program = await conn.getAccountInfo(programId);
  if (!program) throw new Error("no account at that address");
  if (!program.owner.equals(LOADER_V3)) throw new Error("not a program of the upgradeable loader");
  if (program.data.length < 36 || program.data.readUInt32LE(0) !== 2) throw new Error("not a program account");
  const programData = new PublicKey(program.data.subarray(4, 36));
  const pd = await conn.getAccountInfo(programData);
  if (!pd) throw new Error("program data account is missing (the program may be closed)");
  return new Uint8Array(pd.data.subarray(PROGRAMDATA_HEADER));
}

/** Whether `deployed` is exactly `compiled`, followed only by zero padding. */
export function sameProgram(deployed, compiled) {
  if (deployed.length < compiled.length) return { same: false, why: `the deployed program is ${deployed.length} bytes; the source compiles to ${compiled.length}` };
  for (let i = 0; i < compiled.length; i++) {
    if (deployed[i] !== compiled[i]) return { same: false, why: `bytes differ from offset ${i}` };
  }
  for (let i = compiled.length; i < deployed.length; i++) {
    if (deployed[i] !== 0) return { same: false, why: `the deployed program has ${deployed.length - compiled.length} more bytes` };
  }
  return { same: true, why: `all ${compiled.length} bytes match` };
}
