//! The optimizer: rewrites a compiled program's instructions without
//! changing what the program does.
//!
//! The code generator is deliberately simple (every value goes through a
//! stack slot, every operator through fixed registers). This pass then
//! works on the instructions, one function at a time:
//!
//! 1. **Registers for stack slots.** The four slots a function uses most,
//!    weighted by loop nesting, move into r6..r9, which the VM saves across
//!    calls. A load or store of such a slot becomes a register move. A
//!    function whose stack address escapes (`slot()`, long argument lists)
//!    or that uses r6..r9 itself keeps its slots.
//! 2. **Dead code**: instructions whose results are never used.
//!
//! Dead code goes until none is left. Nothing here reorders memory
//! accesses, removes a store, a call, or an instruction that can fail (a
//! division by a register, a load or store outside the stack).

use crate::codegen::Output;
use crate::sbpf::{self, Insn, Reg};

const R10: Reg = 10;
/// The registers the VM saves across calls.
const SAVED: [Reg; 4] = [6, 7, 8, 9];

/// One instruction, or the two halves of an `lddw`.
#[derive(Clone, Copy)]
struct Node {
    insn: Insn,
    /// The second half of an `lddw`.
    hi: Option<Insn>,
    /// For a jump or a call within the program, the node it goes to.
    target: Option<usize>,
    dead: bool,
}

fn class(opc: u8) -> u8 {
    opc & 0x07
}
const ALU64: u8 = 0x07;
const JMP: u8 = 0x05;
const LDX: u8 = 0x01;
const STX: u8 = 0x03;

const OP_DIV: u8 = 0x30;
const OP_MOD: u8 = 0x90;
const OP_MOV: u8 = 0xb0;

fn is_reg_form(opc: u8) -> bool {
    opc & 0x08 != 0
}

fn is_call(i: &Insn) -> bool {
    i.opc == sbpf::CALL
}

fn is_exit(i: &Insn) -> bool {
    i.opc == sbpf::EXIT
}

fn is_ja(i: &Insn) -> bool {
    i.opc == sbpf::JA
}

fn bit(r: Reg) -> u16 {
    1 << r
}

const ARGS: u16 = 0b11_1110; // r1..r5
const CLOBBERED: u16 = 0b11_1111; // r0..r5

/// The registers an instruction reads.
fn uses(n: &Node) -> u16 {
    let i = &n.insn;
    match class(i.opc) {
        ALU64 if i.opc & 0xf0 == OP_MOV => if is_reg_form(i.opc) { bit(i.src) } else { 0 },
        ALU64 => bit(i.dst) | if is_reg_form(i.opc) { bit(i.src) } else { 0 },
        LDX => bit(i.src),
        STX => bit(i.dst) | bit(i.src),
        JMP if is_call(i) => ARGS,
        // A function returns up to two words; a helper up to four. Assume
        // the caller may read any of r0..r5.
        JMP if is_exit(i) => CLOBBERED,
        JMP if is_ja(i) => 0,
        JMP => bit(i.dst) | if is_reg_form(i.opc) { bit(i.src) } else { 0 },
        _ if i.opc == sbpf::LDDW => 0,
        // Anything else: assume it reads everything.
        _ => 0xffff,
    }
}

/// The registers an instruction writes.
fn defs(n: &Node) -> u16 {
    let i = &n.insn;
    match class(i.opc) {
        ALU64 | LDX => bit(i.dst),
        JMP if is_call(i) => CLOBBERED,
        _ if i.opc == sbpf::LDDW => bit(i.dst),
        _ => 0,
    }
}

/// Whether an instruction can go when its result is unused: it has no
/// other effect and can't fail.
fn removable(n: &Node) -> bool {
    let i = &n.insn;
    match class(i.opc) {
        ALU64 => {
            let op = i.opc & 0xf0;
            i.dst != R10 && !(matches!(op, OP_DIV | OP_MOD) && is_reg_form(i.opc))
        }
        // A load from this function's own stack frame can't fail.
        LDX => i.src == R10 && i.dst != R10,
        _ => i.opc == sbpf::LDDW && i.dst != R10,
    }
}

pub fn optimize(out: &mut Output) {
    let mut nodes = Vec::new();
    let mut node_at = vec![usize::MAX; out.text.len() + 1];
    let mut pc = 0;
    while pc < out.text.len() {
        node_at[pc] = nodes.len();
        let insn = out.text[pc];
        let hi = (insn.opc == sbpf::LDDW).then(|| out.text[pc + 1]);
        nodes.push(Node { insn, hi, target: None, dead: false });
        pc += if hi.is_some() { 2 } else { 1 };
    }
    // Absolute targets for jumps and calls within the program.
    let mut pc = 0;
    for n in nodes.iter_mut() {
        let i = n.insn;
        let to = if class(i.opc) == JMP && !is_call(&i) && !is_exit(&i) {
            Some(pc as i64 + 1 + i.off as i64)
        } else if is_call(&i) && i.src == 1 {
            Some(pc as i64 + 1 + i.imm as i64)
        } else {
            None
        };
        n.target = to.map(|t| node_at[t as usize]);
        pc += if n.hi.is_some() { 2 } else { 1 };
    }
    let mut starts: Vec<usize> = out.functions.iter().map(|(_, pc)| node_at[*pc]).collect();
    let mut entry = node_at[out.entry];

    let mut opt = Optimizer { nodes };
    let ranges = opt.ranges(&starts);
    for &(s, e) in &ranges {
        opt.promote(s, e);
    }
    for _ in 0..20 {
        let mut changed = false;
        for (s, e) in opt.ranges(&starts) {
            changed |= opt.dead_code(s, e);
        }
        changed |= opt.compact(&mut starts, &mut entry);
        if !changed {
            break;
        }
    }

    // Back to instructions, with offsets for the new positions.
    let mut pos = Vec::with_capacity(opt.nodes.len() + 1);
    let mut pc = 0;
    for n in &opt.nodes {
        pos.push(pc);
        pc += if n.hi.is_some() { 2 } else { 1 };
    }
    pos.push(pc);
    let mut text = Vec::with_capacity(pc);
    for (k, n) in opt.nodes.iter().enumerate() {
        let mut insn = n.insn;
        if let Some(t) = n.target {
            let rel = pos[t] as i64 - (pos[k] as i64 + 1);
            if is_call(&insn) {
                insn.imm = rel as i32;
            } else {
                insn.off = rel as i16;
            }
        }
        text.push(insn);
        if let Some(hi) = n.hi {
            text.push(hi);
        }
    }
    out.text = text;
    for (f, s) in out.functions.iter_mut().zip(&starts) {
        f.1 = pos[*s];
    }
    out.entry = pos[entry];
}

struct Optimizer {
    nodes: Vec<Node>,
}

impl Optimizer {
    /// Each function's nodes, from the sorted starts.
    fn ranges(&self, starts: &[usize]) -> Vec<(usize, usize)> {
        let mut s: Vec<usize> = starts.to_vec();
        s.sort_unstable();
        s.dedup();
        let mut out = Vec::new();
        for (k, &a) in s.iter().enumerate() {
            let b = s.get(k + 1).copied().unwrap_or(self.nodes.len());
            out.push((a, b));
        }
        out
    }

    // ------------------------------------------------------------ slots

    fn promote(&mut self, s: usize, e: usize) {
        let mut weight: Vec<(i16, u64)> = Vec::new();
        let mut depth = vec![0u32; e - s];
        for k in s..e {
            if let Some(t) = self.nodes[k].target {
                if t <= k && t >= s && !is_call(&self.nodes[k].insn) {
                    for d in &mut depth[t - s..=k - s] {
                        *d += 1;
                    }
                }
            }
        }
        for k in s..e {
            let i = self.nodes[k].insn;
            // The function must not use r6..r9 itself, nor let its frame's
            // address out: r10 appears only as the base of a doubleword
            // load or store.
            let slot_access = (i.opc == sbpf::LDXDW && i.src == R10 && i.dst != R10)
                || (i.opc == sbpf::STXDW && i.dst == R10 && i.src != R10);
            let mentions = |r: Reg| i.src == r || i.dst == r;
            if (!slot_access && mentions(R10)) || (!is_call(&i) && SAVED.iter().any(|&r| mentions(r))) {
                return;
            }
            let slot = match i.opc {
                sbpf::LDXDW if i.src == R10 => Some(i.off),
                sbpf::STXDW if i.dst == R10 => Some(i.off),
                _ => None,
            };
            if let Some(off) = slot {
                let w = 10u64.saturating_pow(depth[k - s].min(6));
                match weight.iter_mut().find(|(o, _)| *o == off) {
                    Some(entry) => entry.1 += w,
                    None => weight.push((off, w)),
                }
            }
        }
        // Slots must not overlap: each is a whole doubleword at its offset.
        let offs: Vec<i16> = weight.iter().map(|w| w.0).collect();
        weight.retain(|(o, _)| !offs.iter().any(|p| p != o && (p - o).abs() < 8));
        weight.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let chosen: Vec<(i16, Reg)> = weight.iter().take(SAVED.len()).zip(SAVED).map(|(w, r)| (w.0, r)).collect();
        for k in s..e {
            let i = self.nodes[k].insn;
            let reg_of = |off: i16| chosen.iter().find(|(o, _)| *o == off).map(|(_, r)| *r);
            match i.opc {
                sbpf::LDXDW if i.src == R10 => {
                    if let Some(r) = reg_of(i.off) {
                        self.nodes[k].insn = Insn::new(sbpf::MOV64_X, i.dst, r, 0, 0);
                    }
                }
                sbpf::STXDW if i.dst == R10 => {
                    if let Some(r) = reg_of(i.off) {
                        self.nodes[k].insn = Insn::new(sbpf::MOV64_X, r, i.src, 0, 0);
                    }
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------- dead code

    fn dead_code(&mut self, s: usize, e: usize) -> bool {
        let len = e - s;
        let mut live_in = vec![0u16; len + 1];
        let succs = |opt: &Optimizer, k: usize| -> Vec<usize> {
            let n = &opt.nodes[k];
            let mut v = Vec::new();
            if !is_ja(&n.insn) && !is_exit(&n.insn) && k + 1 < e {
                v.push(k + 1);
            }
            if let Some(t) = n.target {
                if !is_call(&n.insn) && t >= s && t < e {
                    v.push(t);
                }
            }
            v
        };
        loop {
            let mut changed = false;
            for k in (s..e).rev() {
                let out: u16 = succs(self, k).iter().fold(0, |acc, &j| acc | live_in[j - s]);
                let n = &self.nodes[k];
                let li = uses(n) | (out & !defs(n));
                if li != live_in[k - s] {
                    live_in[k - s] = li;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut changed = false;
        for k in s..e {
            let out: u16 = succs(self, k).iter().fold(0, |acc, &j| acc | live_in[j - s]);
            let n = &self.nodes[k];
            if removable(n) && defs(n) & out == 0 {
                self.nodes[k].dead = true;
                changed = true;
            }
        }
        changed
    }

    /// Removes dead nodes; a jump to one goes to the next live node.
    fn compact(&mut self, starts: &mut [usize], entry: &mut usize) -> bool {
        if !self.nodes.iter().any(|n| n.dead) {
            return false;
        }
        let mut map = vec![0; self.nodes.len() + 1];
        let mut kept = 0;
        for (k, n) in self.nodes.iter().enumerate() {
            map[k] = kept;
            if !n.dead {
                kept += 1;
            }
        }
        map[self.nodes.len()] = kept;
        let mut nodes = Vec::with_capacity(kept);
        for n in &self.nodes {
            if !n.dead {
                let mut n = *n;
                n.target = n.target.map(|t| map[t]);
                nodes.push(n);
            }
        }
        self.nodes = nodes;
        for s in starts.iter_mut() {
            *s = map[*s];
        }
        *entry = map[*entry];
        true
    }
}
