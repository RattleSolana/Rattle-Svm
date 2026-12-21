//! The compiler's interface when built as WebAssembly, for the browser.
//!
//! No bindings generator: plain C-ABI functions over linear memory.
//!
//! 1. `alloc(len)` returns a buffer; the caller writes UTF-8 source into it.
//! 2. `compile(ptr, len)` compiles it and returns a pointer to the result,
//!    `result_len()` bytes long, laid out as little-endian u32s and bytes:
//!
//!    ```text
//!    status (0 ok, 1 error) | so_len | asm_len | diagnostics_len | instructions
//!    | .so bytes | asm listing (UTF-8) | warnings on success or error text (UTF-8)
//!    ```
//!
//!    An error's text starts with `line:col: ` and goes on with the source
//!    line, a caret under the column, and a suggestion if there is one.
//! 3. `dealloc(ptr, len)` frees the source buffer. The result stays valid
//!    until the next `compile`.
//!
//! `idl(ptr, len)` gives the program's interface (docs/IDL.md) as JSON, in
//! the asm listing's place of the result.
//!
//! `compile_files(ptr, len)` compiles a program of several files (for
//! `mod`). Its input is the files, the root file first, each as
//! `name_len | name | source_len | source` (little-endian u32s and UTF-8),
//! after a u32 count. Names are paths such as `examples/cpi.rt` and
//! `lib/cpi.rt`; a `mod` resolves against the declaring file's directory.
//! The result is laid out as for `compile`, and an error in a file other
//! than the root starts with `name:line:col: `.

use std::cell::RefCell;

thread_local! {
    static RESULT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// # Safety
/// `ptr` and `len` must come from one call to `alloc`.
#[no_mangle]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    drop(Vec::from_raw_parts(ptr, 0, len));
}

/// # Safety
/// `ptr` must point to `len` initialized bytes.
#[no_mangle]
pub unsafe extern "C" fn compile(ptr: *const u8, len: usize) -> *const u8 {
    let src = std::slice::from_raw_parts(ptr, len);
    let result = match std::str::from_utf8(src) {
        Err(_) => Err("1:1: source is not valid UTF-8".to_string()),
        Ok(src) => compile_source("main.rt", src, &mut |_| None),
    };
    finish(result)
}

/// Splits `compile_files` input into (name, source) pairs.
fn file_map(mut input: &[u8]) -> Option<Vec<(String, String)>> {
    let word = |input: &mut &[u8]| -> Option<usize> {
        let (w, rest) = input.split_first_chunk::<4>()?;
        *input = rest;
        Some(u32::from_le_bytes(*w) as usize)
    };
    let count = word(&mut input)?;
    let mut files = Vec::new();
    for _ in 0..count {
        let text = |input: &mut &[u8]| -> Option<String> {
            let n = word(input)?;
            if input.len() < n {
                return None;
            }
            let (s, rest) = input.split_at(n);
            *input = rest;
            String::from_utf8(s.to_vec()).ok()
        };
        let name = text(&mut input)?;
        let src = text(&mut input)?;
        files.push((name, src));
    }
    (!files.is_empty()).then_some(files)
}

/// # Safety
/// `ptr` must point to `len` initialized bytes.
#[no_mangle]
pub unsafe extern "C" fn compile_files(ptr: *const u8, len: usize) -> *const u8 {
    let input = std::slice::from_raw_parts(ptr, len);
    let result = match file_map(input) {
        None => Err("1:1: malformed file list (or a file that is not valid UTF-8)".to_string()),
        Some(files) => {
            let mut read = |name: &str| files.iter().find(|f| f.0 == name).map(|f| f.1.clone());
            compile_source(&files[0].0, &files[0].1, &mut read)
        }
    };
    finish(result)
}

/// The program's IDL (docs/IDL.md) as JSON, laid out as `compile`'s result
/// with the JSON where the asm listing goes and no `.so`.
///
/// # Safety
/// `ptr` must point to `len` initialized bytes.
#[no_mangle]
pub unsafe extern "C" fn idl(ptr: *const u8, len: usize) -> *const u8 {
    let src = std::slice::from_raw_parts(ptr, len);
    let result = match std::str::from_utf8(src) {
        Err(_) => Err("1:1: source is not valid UTF-8".to_string()),
        Ok(src) => crate::idl_files("main.rt", src, &mut |_| None, "program").map_err(|e| e.render()),
    };
    let (status, json, err) = match result {
        Ok(j) => (0u32, j, String::new()),
        Err(e) => (1, String::new(), e),
    };
    let mut buf = Vec::new();
    for word in [status, 0, json.len() as u32, err.len() as u32, 0] {
        buf.extend_from_slice(&word.to_le_bytes());
    }
    buf.extend_from_slice(json.as_bytes());
    buf.extend_from_slice(err.as_bytes());
    RESULT.with(|r| {
        *r.borrow_mut() = buf;
        r.borrow().as_ptr()
    })
}

fn compile_source(name: &str, src: &str, read: &mut dyn FnMut(&str) -> Option<String>) -> Result<crate::Build, String> {
    crate::build_files(name, src, read, crate::Options::default(), crate::WarningPolicy::Warn).map_err(|e| e.render())
}

/// Lays out a compile's result in `RESULT` and returns its address.
fn finish(result: Result<crate::Build, String>) -> *const u8 {
    let (status, so, asm, err, count) = match result {
        Ok(build) => {
            let out = build.output;
            let so = crate::elf::write(&out);
            let warnings = build.warnings.iter().map(crate::Error::render).collect::<Vec<_>>().join("\n\n");
            (0u32, so, crate::asm::listing(&out), warnings, out.text.len())
        }
        Err(e) => (1, Vec::new(), String::new(), e, 0),
    };
    let mut buf = Vec::with_capacity(20 + so.len() + asm.len() + err.len());
    for word in [status, so.len() as u32, asm.len() as u32, err.len() as u32, count as u32] {
        buf.extend_from_slice(&word.to_le_bytes());
    }
    buf.extend_from_slice(&so);
    buf.extend_from_slice(asm.as_bytes());
    buf.extend_from_slice(err.as_bytes());
    RESULT.with(|r| {
        *r.borrow_mut() = buf;
        r.borrow().as_ptr()
    })
}

#[no_mangle]
pub extern "C" fn result_len() -> usize {
    RESULT.with(|r| r.borrow().len())
}
