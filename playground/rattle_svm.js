// Loads the rattle-svm compiler, built as WebAssembly, and compiles Rattle
// source to a Solana program, in the browser or in Node.
//
//   const compiler = await loadCompiler(wasmBytes);
//   const r = compiler.compile(source);
//   r.ok ? r.so /* Uint8Array */ : r.error /* "line:col: message" */

export async function loadCompiler(wasmBytes) {
  const { instance } = await WebAssembly.instantiate(wasmBytes, {});
  const x = instance.exports;
  const enc = new TextEncoder();
  const dec = new TextDecoder();
  return {
    compile(source) {
      const src = enc.encode(source);
      const ptr = x.alloc(src.length);
      new Uint8Array(x.memory.buffer, ptr, src.length).set(src);
      const at = x.compile(ptr, src.length);
      const len = x.result_len();
      x.dealloc(ptr, src.length);
      // Copy out: the result lives in wasm memory until the next compile.
      const buf = new Uint8Array(x.memory.buffer, at, len).slice();
      const view = new DataView(buf.buffer);
      const [status, soLen, asmLen, errLen, instructions] = [0, 4, 8, 12, 16].map((o) => view.getUint32(o, true));
      let o = 20;
      const so = buf.slice(o, (o += soLen));
      const asm = dec.decode(buf.slice(o, (o += asmLen)));
      const error = dec.decode(buf.slice(o, (o += errLen)));
      return status === 0 ? { ok: true, so, asm, instructions } : { ok: false, error };
    },
  };
}
