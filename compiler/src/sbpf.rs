//! The sBPF v3 instruction set: opcodes, the 8-byte instruction encoding, and
//! the Murmur3 hash that names syscalls.
//!
//! sBPF v3 (SIMD-0178, SIMD-0189, SIMD-0377) keeps the classic eBPF encodings
//! for arithmetic, memory and jumps, and changes calls: `call` with `src = 0`
//! is a syscall named by the Murmur3 hash of its name, and `call` with
//! `src = 1` is a call to a function of the program at a relative offset.

/// Registers. r0 returns, r1..r5 pass arguments, r6..r9 are saved across calls
/// by the VM itself, and r10 is the read-only frame pointer.
pub type Reg = u8;
pub const R0: Reg = 0;
pub const R1: Reg = 1;
pub const R2: Reg = 2;
pub const R3: Reg = 3;
pub const R4: Reg = 4;
pub const R5: Reg = 5;
pub const R6: Reg = 6;
pub const R7: Reg = 7;
pub const R10: Reg = 10;

/// Virtual address of the read-only data (rodata) region in sBPF v3.
pub const MM_RODATA_START: u64 = 0;
/// Virtual address of the bytecode region.
pub const MM_BYTECODE_START: u64 = 1 << 32;
/// Virtual address of the input region (accounts and instruction data).
pub const MM_INPUT_START: u64 = 4 << 32;
/// Bytes of stack each call frame gets (the runtime's `stack_frame_size`).
pub const STACK_FRAME_SIZE: i64 = 4096;
/// The `e_flags` value that marks an ELF as sBPF v3.
pub const SBPF_V3: u32 = 3;

// Arithmetic, 64-bit (class 0x07). `_K` takes the immediate, `_X` a register.
pub const ADD64_K: u8 = 0x07;
pub const ADD64_X: u8 = 0x0f;
pub const SUB64_K: u8 = 0x17;
pub const SUB64_X: u8 = 0x1f;
pub const MUL64_K: u8 = 0x27;
pub const MUL64_X: u8 = 0x2f;
pub const DIV64_K: u8 = 0x37;
pub const DIV64_X: u8 = 0x3f;
pub const OR64_K: u8 = 0x47;
pub const OR64_X: u8 = 0x4f;
pub const AND64_K: u8 = 0x57;
pub const AND64_X: u8 = 0x5f;
pub const LSH64_K: u8 = 0x67;
pub const LSH64_X: u8 = 0x6f;
pub const RSH64_K: u8 = 0x77;
pub const RSH64_X: u8 = 0x7f;
pub const MOD64_X: u8 = 0x9f;
pub const XOR64_K: u8 = 0xa7;
pub const XOR64_X: u8 = 0xaf;
pub const MOV64_K: u8 = 0xb7;
pub const MOV64_X: u8 = 0xbf;
pub const ARSH64_K: u8 = 0xc7;
pub const ARSH64_X: u8 = 0xcf;

// Memory. `LDX` loads into dst from [src + off]; `STX` stores src into [dst + off].
pub const LDXB: u8 = 0x71;
pub const LDXH: u8 = 0x69;
pub const LDXW: u8 = 0x61;
pub const LDXDW: u8 = 0x79;
pub const STXB: u8 = 0x73;
pub const STXH: u8 = 0x6b;
pub const STXW: u8 = 0x63;
pub const STXDW: u8 = 0x7b;
/// Loads a 64-bit immediate; takes two instruction slots.
pub const LDDW: u8 = 0x18;

// Control flow, 64-bit comparisons (class 0x05).
pub const JA: u8 = 0x05;
pub const JEQ_K: u8 = 0x15;
pub const JEQ_X: u8 = 0x1d;
pub const JGT_X: u8 = 0x2d;
pub const JGE_X: u8 = 0x3d;
pub const JNE_K: u8 = 0x55;
pub const JNE_X: u8 = 0x5d;
pub const JLT_X: u8 = 0xad;
pub const JLE_X: u8 = 0xbd;
pub const JGT_K: u8 = 0x25;
pub const JGE_K: u8 = 0x35;
pub const JSGT_X: u8 = 0x6d;
pub const JSGE_X: u8 = 0x7d;
pub const JSLT_X: u8 = 0xcd;
pub const JSLE_X: u8 = 0xdd;
pub const JSGE_K: u8 = 0x75;
pub const JSLT_K: u8 = 0xc5;
pub const CALL: u8 = 0x85;
/// A call to an address in a register.
pub const CALLX: u8 = 0x8d;
pub const EXIT: u8 = 0x95;

/// One 8-byte instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insn {
    pub opc: u8,
    pub dst: Reg,
    pub src: Reg,
    pub off: i16,
    pub imm: i32,
}

impl Insn {
    pub const fn new(opc: u8, dst: Reg, src: Reg, off: i16, imm: i32) -> Insn {
        Insn { opc, dst, src, off, imm }
    }

    pub fn encode(&self) -> [u8; 8] {
        let off = self.off.to_le_bytes();
        let imm = self.imm.to_le_bytes();
        [self.opc, (self.src << 4) | (self.dst & 0x0f), off[0], off[1], imm[0], imm[1], imm[2], imm[3]]
    }

    pub fn decode(bytes: &[u8]) -> Insn {
        Insn {
            opc: bytes[0],
            dst: bytes[1] & 0x0f,
            src: bytes[1] >> 4,
            off: i16::from_le_bytes([bytes[2], bytes[3]]),
            imm: i32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }
    }
}

/// Murmur3 (x86, 32-bit, seed 0): how sBPF names syscalls.
pub fn murmur3_32(data: &[u8]) -> u32 {
    const C1: u32 = 0xcc9e_2d51;
    const C2: u32 = 0x1b87_3593;
    let mut h: u32 = 0;
    let mut chunks = data.chunks_exact(4);
    for chunk in &mut chunks {
        let mut k = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        k = k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        h ^= k;
        h = h.rotate_left(13).wrapping_mul(5).wrapping_add(0xe654_6b64);
    }
    let rest = chunks.remainder();
    if !rest.is_empty() {
        let mut k: u32 = 0;
        for (i, b) in rest.iter().enumerate() {
            k |= (*b as u32) << (8 * i);
        }
        k = k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        h ^= k;
    }
    h ^= data.len() as u32;
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    h
}

/// The id a `call` instruction uses for the syscall `name`.
pub fn syscall_id(name: &str) -> i32 {
    murmur3_32(name.as_bytes()) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syscall_ids_match_the_runtime() {
        // The ids Solana programs use for these syscalls.
        assert_eq!(murmur3_32(b"sol_log_"), 0x2075_59bd);
        assert_eq!(murmur3_32(b"abort"), 0xb6fc_1a11);
        assert_eq!(murmur3_32(b"sol_log_64_"), 0x5c2a_3178);
        assert_eq!(murmur3_32(b"sol_panic_"), 0x6860_93bb);
    }

    #[test]
    fn encoding_round_trips() {
        let insn = Insn::new(MOV64_K, 2, 1, 0x3456, 0x789a_bcde_u32 as i32);
        let bytes = insn.encode();
        assert_eq!(bytes, [0xb7, 0x12, 0x56, 0x34, 0xde, 0xbc, 0x9a, 0x78]);
        assert_eq!(Insn::decode(&bytes), insn);
    }
}
