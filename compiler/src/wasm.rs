//! The compiler's interface when built as WebAssembly, for the browser.
//!
//! No bindings generator: plain C-ABI functions over linear memory.
//!
//! 1. `alloc(len)` returns a buffer; the caller writes UTF-8 source into it.
//! 2. `compile(ptr, len)` compiles it and returns a pointer to the result,
//!    `result_len()` bytes long, laid out as little-endian u32s and bytes:
//!
//!    ```text
//!    status (0 ok, 1 error) | so_len | asm_len | error_len | instructions
//!    | .so bytes | asm listing (UTF-8) | error text (UTF-8)
//!    ```
//!
//!    An error's text starts with `line:col: `.
//! 3. `dealloc(ptr, len)` frees the source buffer. The result stays valid
//!    until the next `compile`.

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
    let (status, so, asm, err, count) = match std::str::from_utf8(src) {
        Err(_) => (1u32, Vec::new(), String::new(), "1:1: source is not valid UTF-8".to_string(), 0),
        Ok(src) => match crate::compile_to_output(src) {
            Ok(out) => {
                let so = crate::elf::write(&out);
                (0, so, crate::asm::listing(&out), String::new(), out.text.len())
            }
            Err(e) => (1, Vec::new(), String::new(), e.to_string(), 0),
        },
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
