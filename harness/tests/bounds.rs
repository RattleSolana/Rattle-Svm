//! Audit of 482d38e, R2: the optimizer's range analysis removes an index
//! check only when the index can't be out of bounds. Since 0.5.0 a local
//! array shares its frame with slots kept in registers, so an index that
//! got past its check would write over them. Each program here indexes a
//! local array with a value whose range the optimizer can work out from a
//! byte of instruction data, a range that goes past the array's end; over
//! every byte, the VM must stop exactly where the interpreter does.

mod common;
use common::{run, Ending};

/// `byte` is the instruction data's first byte, `n` a scalar the frame
/// keeps beside the array (in a register, when the optimizer can).
fn program(body: &str) -> String {
    format!(
        "use sol::*;

fn entrypoint(input: u64) -> u64 {{
    let byte = load_u8(input + 16) as u64;
    let mut n: u64 = 7;
    let mut k: u64 = 0;
    while k < 3 {{ n = n * 3 + k; k += 1; }}
{body}
    log_u64(n, k, 0, 0, 0);
    0
}}"
    )
}

#[test]
fn index_checks_hold_over_every_byte() {
    // (body, length, the index for a byte)
    let cases: Vec<(&str, u64, fn(u64) -> u64)> = vec![
        ("    let mut a = [0u64; 255];\n    a[byte] = n;\n    n += a[byte];", 255, |b| b),
        ("    let a = [1u64; 8];\n    n += a[byte & 15];", 8, |b| b & 15),
        ("    let mut a = [1u64; 8];\n    a[byte % 9] = 2;\n    n += a[0];", 8, |b| b % 9),
        ("    let a = [3u64; 7];\n    n += a[byte >> 5];", 7, |b| b >> 5),
        ("    let mut a = [1u128; 4];\n    a[byte & 7] = 9;\n    n += a[1] as u64;", 4, |b| b & 7),
        ("    let mut a = [0u64; 255];\n    a[byte + 250 - 250] = 1;\n    n += a[byte / 2];", 255, |b| b),
        ("    let a = [5u64; 200];\n    let i = (byte & 0xf0) + (byte & 0x0f);\n    n += a[i];", 200, |b| b),
        ("    let mut a = [1u64; 3];\n    let mut i: u64 = 0;\n    while i <= (byte & 3) {\n        a[i] = i;\n        i += 1;\n    }\n    n += a[2];", 3, |b| b & 3),
    ];
    for (body, len, index) in cases {
        let src = program(body);
        for byte in 0..=255u64 {
            let (_, ending) = run(&src, &[byte as u8]);
            let out = index(byte) >= len;
            match ending {
                Ending::Panic(msg) if out => assert!(msg.contains("index out of bounds"), "{body}\nbyte {byte}: {msg}"),
                Ending::Success if !out => {}
                other => panic!("{body}\nbyte {byte}: index {} of {len}, ended {other:?}", index(byte)),
            }
        }
    }
}
