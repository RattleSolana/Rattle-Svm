//! A readable listing of compiled sBPF, for `--emit-asm`.

use crate::codegen::Output;
use crate::sbpf::{self, Insn};

pub fn mnemonic(i: &Insn) -> String {
    let (d, s, off, imm) = (i.dst, i.src, i.off, i.imm);
    let alu = |name: &str| if i.opc & 0x08 != 0 { format!("{name} r{d}, r{s}") } else { format!("{name} r{d}, {imm}") };
    let jmp = |name: &str| if i.opc & 0x08 != 0 { format!("{name} r{d}, r{s}, {off:+}") } else { format!("{name} r{d}, {imm}, {off:+}") };
    match i.opc {
        sbpf::ADD64_K | sbpf::ADD64_X => alu("add64"),
        sbpf::SUB64_K | sbpf::SUB64_X => alu("sub64"),
        sbpf::MUL64_K | sbpf::MUL64_X => alu("mul64"),
        sbpf::DIV64_K | sbpf::DIV64_X => alu("div64"),
        sbpf::MOD64_X => alu("mod64"),
        sbpf::OR64_K | sbpf::OR64_X => alu("or64"),
        sbpf::AND64_K | sbpf::AND64_X => alu("and64"),
        sbpf::XOR64_K | sbpf::XOR64_X => alu("xor64"),
        sbpf::LSH64_K | sbpf::LSH64_X => alu("lsh64"),
        sbpf::RSH64_K | sbpf::RSH64_X => alu("rsh64"),
        sbpf::MOV64_K | sbpf::MOV64_X => alu("mov64"),
        sbpf::LDXB => format!("ldxb r{d}, [r{s}{off:+}]"),
        sbpf::LDXH => format!("ldxh r{d}, [r{s}{off:+}]"),
        sbpf::LDXW => format!("ldxw r{d}, [r{s}{off:+}]"),
        sbpf::LDXDW => format!("ldxdw r{d}, [r{s}{off:+}]"),
        sbpf::STXB => format!("stxb [r{d}{off:+}], r{s}"),
        sbpf::STXH => format!("stxh [r{d}{off:+}], r{s}"),
        sbpf::STXW => format!("stxw [r{d}{off:+}], r{s}"),
        sbpf::STXDW => format!("stxdw [r{d}{off:+}], r{s}"),
        sbpf::LDDW => format!("lddw r{d}, (low {imm:#x})"),
        sbpf::JA => format!("ja {off:+}"),
        sbpf::ARSH64_K | sbpf::ARSH64_X => alu("arsh64"),
        o if o & 0x07 == 0x05 && !matches!(o & 0xf0, 0x00 | 0x80 | 0x90) => {
            const NAMES: [(u8, &str); 11] = [
                (0x10, "jeq"),
                (0x20, "jgt"),
                (0x30, "jge"),
                (0x40, "jset"),
                (0x50, "jne"),
                (0x60, "jsgt"),
                (0x70, "jsge"),
                (0xa0, "jlt"),
                (0xb0, "jle"),
                (0xc0, "jslt"),
                (0xd0, "jsle"),
            ];
            match NAMES.iter().find(|(op, _)| *op == o & 0xf0) {
                Some((_, name)) => jmp(name),
                None => format!(".byte {o:#04x}"),
            }
        }
        sbpf::CALL if s == 1 => format!("call {imm:+}"),
        sbpf::CALL => format!("syscall {:#010x}", imm as u32),
        sbpf::EXIT => "exit".to_string(),
        0 => format!("  (high {imm:#x})"),
        o => format!(".byte {o:#04x}"),
    }
}

pub fn listing(out: &Output) -> String {
    let mut s = String::new();
    for (pc, insn) in out.text.iter().enumerate() {
        if let Some((name, _)) = out.functions.iter().find(|(_, start)| *start == pc) {
            s.push_str(&format!("\n{name}:\n"));
        }
        s.push_str(&format!("  {pc:5}  {}\n", mnemonic(insn)));
    }
    s
}

/// The listing with each instruction's source line, as `line:col` (in a
/// module's file, `file#:line:col`).
pub fn listing_with_lines(out: &Output) -> String {
    let mut s = String::new();
    for (pc, insn) in out.text.iter().enumerate() {
        if let Some((name, _)) = out.functions.iter().find(|(_, start)| *start == pc) {
            s.push_str(&format!("\n{name}:\n"));
        }
        let at = match out.lines.get(pc) {
            Some(p) if p.file != 0 => format!("{}:{}:{}", p.file, p.line, p.col),
            Some(p) => format!("{}:{}", p.line, p.col),
            None => String::new(),
        };
        s.push_str(&format!("  {pc:5}  {:<40} ; {at}\n", mnemonic(insn)));
    }
    s
}
