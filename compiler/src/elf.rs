//! Writes a compiled program as an sBPF v3 ELF file, the format Solana loads.
//!
//! The layout, in file order:
//!
//! ```text
//! ELF header                                  64 bytes
//! program headers: rodata (R), bytecode (X)   2 x 56 bytes
//! .rodata    loaded at 0x0
//! .text      loaded at 0x1_0000_0000
//! .symtab, .strtab, .shstrtab                 not loaded; name the functions
//! section headers
//! ```
//!
//! v3's loader reads only the ELF header and the program headers. The section
//! headers are there for tools and for VMs that read function names from the
//! symbol table, so every function gets a unique `STT_FUNC` symbol.

use crate::codegen::Output;
use crate::sbpf::{MM_BYTECODE_START, MM_RODATA_START, SBPF_V3};

const EHDR_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;
const SHDR_SIZE: usize = 64;
const SYM_SIZE: usize = 24;

const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_R: u32 = 4;
const SHT_PROGBITS: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_STRTAB: u32 = 3;
const SHF_ALLOC: u64 = 2;
const SHF_EXECINSTR: u64 = 4;
const STB_GLOBAL: u8 = 1;
const STT_FUNC: u8 = 2;
const EM_BPF: u16 = 247;
const ET_DYN: u16 = 3;

fn pad8(buf: &mut Vec<u8>) {
    while buf.len() % 8 != 0 {
        buf.push(0);
    }
}

fn u16le(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn u32le(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn u64le(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_le_bytes());
}

struct Section {
    name: u32,
    kind: u32,
    flags: u64,
    addr: u64,
    offset: u64,
    size: u64,
    link: u32,
    info: u32,
    align: u64,
    entsize: u64,
}

pub fn write(out: &Output) -> Vec<u8> {
    let text: Vec<u8> = out.text.iter().flat_map(|i| i.encode()).collect();
    let mut rodata = out.rodata.clone();
    pad8(&mut rodata);

    // Two loadable segments, right after the program headers.
    let rodata_off = EHDR_SIZE + 2 * PHDR_SIZE; // 176, a multiple of 8
    let text_off = rodata_off + rodata.len();
    let text_vaddr = MM_BYTECODE_START;
    let entry = text_vaddr + 8 * out.entry as u64;

    let mut buf = Vec::new();
    // ELF header.
    buf.extend_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    u16le(&mut buf, ET_DYN);
    u16le(&mut buf, EM_BPF);
    u32le(&mut buf, 1);
    u64le(&mut buf, entry);
    u64le(&mut buf, EHDR_SIZE as u64); // e_phoff
    let shoff_at = buf.len();
    u64le(&mut buf, 0); // e_shoff, patched below
    u32le(&mut buf, SBPF_V3);
    u16le(&mut buf, EHDR_SIZE as u16);
    u16le(&mut buf, PHDR_SIZE as u16);
    u16le(&mut buf, 2);
    u16le(&mut buf, SHDR_SIZE as u16);
    u16le(&mut buf, 6); // null, .text, .rodata, .symtab, .strtab, .shstrtab
    u16le(&mut buf, 5); // e_shstrndx
    assert_eq!(buf.len(), EHDR_SIZE);

    // Program headers: read-only data, then bytecode.
    for (flags, off, vaddr, size) in [
        (PF_R, rodata_off, MM_RODATA_START, rodata.len()),
        (PF_X, text_off, text_vaddr, text.len()),
    ] {
        u32le(&mut buf, PT_LOAD);
        u32le(&mut buf, flags);
        u64le(&mut buf, off as u64);
        u64le(&mut buf, vaddr);
        u64le(&mut buf, vaddr);
        u64le(&mut buf, size as u64);
        u64le(&mut buf, size as u64);
        u64le(&mut buf, 8);
    }
    buf.extend_from_slice(&rodata);
    buf.extend_from_slice(&text);

    // Symbol and string tables, after the loaded bytes.
    let mut strtab = vec![0u8];
    let mut symtab = vec![0u8; SYM_SIZE]; // the null symbol
    for (name, start) in &out.functions {
        let name_off = strtab.len() as u32;
        strtab.extend_from_slice(name.as_bytes());
        strtab.push(0);
        u32le(&mut symtab, name_off);
        symtab.push((STB_GLOBAL << 4) | STT_FUNC);
        symtab.push(0);
        u16le(&mut symtab, 1); // defined in .text
        u64le(&mut symtab, text_vaddr + 8 * *start as u64);
        u64le(&mut symtab, 0);
    }
    let mut shstrtab = vec![0u8];
    let mut name = |s: &str| {
        let off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(s.as_bytes());
        shstrtab.push(0);
        off
    };
    let names = [name(".text"), name(".rodata"), name(".symtab"), name(".strtab"), name(".shstrtab")];

    pad8(&mut buf);
    let symtab_off = buf.len();
    buf.extend_from_slice(&symtab);
    let strtab_off = buf.len();
    buf.extend_from_slice(&strtab);
    let shstrtab_off = buf.len();
    buf.extend_from_slice(&shstrtab);
    pad8(&mut buf);

    let sections = [
        Section { name: names[0], kind: SHT_PROGBITS, flags: SHF_ALLOC | SHF_EXECINSTR, addr: text_vaddr, offset: text_off as u64, size: text.len() as u64, link: 0, info: 0, align: 8, entsize: 0 },
        Section { name: names[1], kind: SHT_PROGBITS, flags: SHF_ALLOC, addr: MM_RODATA_START, offset: rodata_off as u64, size: rodata.len() as u64, link: 0, info: 0, align: 8, entsize: 0 },
        Section { name: names[2], kind: SHT_SYMTAB, flags: 0, addr: 0, offset: symtab_off as u64, size: symtab.len() as u64, link: 4, info: 1, align: 8, entsize: SYM_SIZE as u64 },
        Section { name: names[3], kind: SHT_STRTAB, flags: 0, addr: 0, offset: strtab_off as u64, size: strtab.len() as u64, link: 0, info: 0, align: 1, entsize: 0 },
        Section { name: names[4], kind: SHT_STRTAB, flags: 0, addr: 0, offset: shstrtab_off as u64, size: shstrtab.len() as u64, link: 0, info: 0, align: 1, entsize: 0 },
    ];
    let shoff = buf.len() as u64;
    buf[shoff_at..shoff_at + 8].copy_from_slice(&shoff.to_le_bytes());
    buf.extend_from_slice(&[0u8; SHDR_SIZE]); // the null section
    for s in &sections {
        u32le(&mut buf, s.name);
        u32le(&mut buf, s.kind);
        u64le(&mut buf, s.flags);
        u64le(&mut buf, s.addr);
        u64le(&mut buf, s.offset);
        u64le(&mut buf, s.size);
        u32le(&mut buf, s.link);
        u32le(&mut buf, s.info);
        u64le(&mut buf, s.align);
        u64le(&mut buf, s.entsize);
    }
    buf
}
