//! A readable listing of compiled sBPF, for `--emit-asm`.

use crate::codegen::Output;
use crate::sbpf::{self, Insn};

fn mnemonic(i: &Insn) -> String {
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
        sbpf::JEQ_K | sbpf::JEQ_X => jmp("jeq"),
        sbpf::JNE_K | sbpf::JNE_X => jmp("jne"),
        sbpf::JGT_K | sbpf::JGT_X => jmp("jgt"),
        sbpf::JGE_K | sbpf::JGE_X => jmp("jge"),
        sbpf::JLT_X => jmp("jlt"),
        sbpf::JLE_X => jmp("jle"),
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
