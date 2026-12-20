// Loads the rattlec compiler, built as WebAssembly, and compiles Rattle
// source to a Solana program, in the browser or in Node.
//
//   const compiler = await loadCompiler(wasmBytes);
//   const r = compiler.compile(source);
//   r.ok ? r.so /* Uint8Array */ : r.error /* "line:col: message" */
//   if (r.ok && r.warnings) console.warn(r.warnings);
//
// A program of several files (`mod cpi;`) compiles with compileFiles: the
// root file's name, and every file by name, the root included.
//
//   compiler.compileFiles("examples/cpi.rt", {
//     "examples/cpi.rt": source,
//     "lib/cpi.rt": library,
//   });
//
// compiler.idl(source) gives the program's interface (docs/IDL.md), parsed.
//
// An error in a file other than the root starts with its name:
// "lib/cpi.rt:12:5: message".

export async function loadCompiler(wasmBytes) {
  // Compiled once; instantiated again if the compiler ever traps, because a
  // trap leaves an instance's memory in an unknown state.
  const module = await WebAssembly.compile(wasmBytes);
  let x = new WebAssembly.Instance(module, {}).exports;
  const enc = new TextEncoder();
  const dec = new TextDecoder();
  // Runs `entry` over `input`, copied into wasm memory, and decodes the result.
  function run(name, input) {
    try {
      return runOnce(x[name], input);
    } catch (e) {
      if (!(e instanceof WebAssembly.RuntimeError)) throw e;
      x = new WebAssembly.Instance(module, {}).exports;
      return { ok: false, error: `the compiler stopped unexpectedly (${e.message}); please report this program` };
    }
  }

  function runOnce(entry, input) {
    const ptr = x.alloc(input.length);
    new Uint8Array(x.memory.buffer, ptr, input.length).set(input);
    const at = entry(ptr, input.length);
    const len = x.result_len();
    x.dealloc(ptr, input.length);
    // Copy out: the result lives in wasm memory until the next compile.
    const buf = new Uint8Array(x.memory.buffer, at, len).slice();
    const view = new DataView(buf.buffer);
    const [status, soLen, asmLen, errLen, instructions] = [0, 4, 8, 12, 16].map((o) => view.getUint32(o, true));
    let o = 20;
    const so = buf.slice(o, (o += soLen));
    const asm = dec.decode(buf.slice(o, (o += asmLen)));
    const diagnostics = dec.decode(buf.slice(o, o + errLen));
    return status === 0 ? { ok: true, so, asm, instructions, warnings: diagnostics } : { ok: false, error: diagnostics };
  }

  return {
    compile(source) {
      return run("compile", enc.encode(source));
    },
    // The program's interface, docs/IDL.md: { ok, idl } with `idl` parsed.
    idl(source) {
      const r = run("idl", enc.encode(source));
      return r.ok ? { ok: true, idl: JSON.parse(r.asm) } : r;
    },
    compileFiles(rootName, files) {
      const names = [rootName, ...Object.keys(files).filter((n) => n !== rootName)];
      const parts = [u32(names.length)];
      for (const name of names) {
        const n = enc.encode(name);
        const s = enc.encode(files[name] ?? "");
        parts.push(u32(n.length), n, u32(s.length), s);
      }
      const input = new Uint8Array(parts.reduce((a, p) => a + p.length, 0));
      let o = 0;
      for (const p of parts) {
        input.set(p, o);
        o += p.length;
      }
      return run("compile_files", input);
    },
  };
}

function u32(n) {
  const b = new Uint8Array(4);
  new DataView(b.buffer).setUint32(0, n, true);
  return b;
}
