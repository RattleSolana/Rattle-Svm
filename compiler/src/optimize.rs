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
//! 2. **Copy and constant propagation**, within straight-line code: a use of
//!    a register that holds a copy of another uses the original, and one
//!    that holds a known constant uses an immediate operand.
//! 3. **Constant folding**: an operation on known values becomes a load of
//!    the result, and a conditional jump on known values becomes a jump or
//!    nothing, so checks that can't fail disappear.
//! 4. **Stack slots in straight-line code**: a load of a slot just stored
//!    becomes a move of what was stored.
//! 5. **Dead code**: instructions whose results are never used, stores to a
//!    slot nothing reads again (in a function whose frame's address never
//!    leaves it), values set in r0..r5 for a return that no caller reads
//!    (the runtime reads only r0 from the entry point), moves of a register
//!    to itself, code no path reaches, jumps to the next
//!    instruction; a jump to a jump goes straight to the end of the chain,
//!    and a jump to an `exit` becomes one.
//! 6. **Peepholes**: a comparison made into a `bool` only to be tested
//!    becomes one conditional jump, and a value loaded into one register
//!    only to be copied to another is loaded into the other.
//!
//! Steps 2 to 6 repeat until nothing changes. Nothing here reorders memory
//! accesses, or removes a call, a store other than to a private stack slot,
//! or an instruction that can fail (a division by a register, a load or
//! store outside the stack).

use std::collections::HashSet;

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

const OP_ADD: u8 = 0x00;
const OP_SUB: u8 = 0x10;
const OP_MUL: u8 = 0x20;
const OP_DIV: u8 = 0x30;
const OP_OR: u8 = 0x40;
const OP_AND: u8 = 0x50;
const OP_LSH: u8 = 0x60;
const OP_RSH: u8 = 0x70;
const OP_MOD: u8 = 0x90;
const OP_XOR: u8 = 0xa0;
const OP_MOV: u8 = 0xb0;

const J_JA: u8 = 0x00;
const J_CALL: u8 = 0x80;
const J_EXIT: u8 = 0x90;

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

/// A conditional jump.
fn is_cond(i: &Insn) -> bool {
    class(i.opc) == JMP && !matches!(i.opc & 0xf0, J_JA | J_CALL | J_EXIT)
}

/// The value an immediate operand stands for: it is sign-extended.
fn imm64(imm: i32) -> u64 {
    imm as i64 as u64
}

/// The immediate for `v`, if one can say it.
fn as_imm(v: u64) -> Option<i32> {
    let i = v as i64;
    (i >= i32::MIN as i64 && i <= i32::MAX as i64).then_some(i as i32)
}

/// The result of an ALU operation, or `None` if it would fail.
fn alu(op: u8, a: u64, b: u64) -> Option<u64> {
    Some(match op {
        OP_ADD => a.wrapping_add(b),
        OP_SUB => a.wrapping_sub(b),
        OP_MUL => a.wrapping_mul(b),
        OP_DIV => a.checked_div(b)?,
        OP_MOD => a.checked_rem(b)?,
        OP_OR => a | b,
        OP_AND => a & b,
        OP_LSH => a.wrapping_shl(b as u32),
        OP_RSH => a.wrapping_shr(b as u32),
        OP_XOR => a ^ b,
        OP_MOV => b,
        _ => return None,
    })
}

/// Whether a conditional jump is taken.
fn taken(op: u8, a: u64, b: u64) -> Option<bool> {
    Some(match op {
        0x10 => a == b,
        0x20 => a > b,
        0x30 => a >= b,
        0x50 => a != b,
        0xa0 => a < b,
        0xb0 => a <= b,
        _ => return None,
    })
}

/// Whether an ALU operation with immediate `v` is valid and means the same.
fn imm_ok(op: u8, v: u64) -> bool {
    match op {
        OP_LSH | OP_RSH => v < 64,
        OP_DIV | OP_MOD => v != 0 && as_imm(v).is_some(),
        OP_ADD | OP_SUB | OP_MUL | OP_OR | OP_AND | OP_XOR | OP_MOV => as_imm(v).is_some(),
        _ => false,
    }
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

/// A load of the constant `v` into `dst`.
fn load_const(dst: Reg, v: u64) -> (Insn, Option<Insn>) {
    match as_imm(v) {
        Some(imm) => (Insn::new(sbpf::MOV64_K, dst, 0, 0, imm), None),
        None => (
            Insn::new(sbpf::LDDW, dst, 0, 0, v as u32 as i32),
            Some(Insn::new(0, 0, 0, 0, (v >> 32) as u32 as i32)),
        ),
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

    let mut opt = Optimizer { nodes, exit_uses: Default::default() };
    let ranges = opt.ranges(&starts);
    for &(s, e) in &ranges {
        opt.promote(s, e);
    }
    for _ in 0..20 {
        let mut changed = false;
        for (s, e) in opt.ranges(&starts) {
            changed |= opt.propagate(s, e);
            changed |= opt.jumps(s, e);
            changed |= opt.unreachable(s, e);
        }
        changed |= opt.compact(&mut starts, &mut entry);
        opt.find_exit_uses(&starts, entry);
        for (s, e) in opt.ranges(&starts) {
            changed |= opt.dead_code(s, e);
        }
        changed |= opt.compact(&mut starts, &mut entry);
        opt.find_exit_uses(&starts, entry);
        for (s, e) in opt.ranges(&starts) {
            changed |= opt.peephole(s, e);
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
    /// For each function, by its first node: the registers its callers can
    /// read when it returns. Missing means r0..r5.
    exit_uses: std::collections::HashMap<usize, u16>,
}

/// What a register is known to hold.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Val {
    Unknown,
    Const(u64),
    /// The same value as another register.
    Copy(Reg),
}

struct State {
    regs: [Val; 11],
    /// Stack slots, by offset from r10, whose contents are known.
    slots: Vec<(i16, Val)>,
}

impl State {
    fn new() -> State {
        State { regs: [Val::Unknown; 11], slots: Vec::new() }
    }

    /// `r` gets a new value: forget it, and every copy of it.
    fn write(&mut self, r: Reg, v: Val) {
        for x in self.regs.iter_mut() {
            if *x == Val::Copy(r) {
                *x = Val::Unknown;
            }
        }
        self.slots.retain(|(_, x)| *x != Val::Copy(r));
        self.regs[r as usize] = match v {
            Val::Copy(s) if s == r => Val::Unknown,
            v => v,
        };
    }

    /// The constant a register holds, if known.
    fn constant(&self, r: Reg) -> Option<u64> {
        match self.regs[r as usize] {
            Val::Const(c) => Some(c),
            Val::Copy(s) => match self.regs[s as usize] {
                Val::Const(c) => Some(c),
                _ => None,
            },
            Val::Unknown => None,
        }
    }

    /// The register holding the same value as `r` that has held it longest.
    fn original(&self, r: Reg) -> Reg {
        match self.regs[r as usize] {
            Val::Copy(s) => s,
            _ => r,
        }
    }

    /// A doubleword store of register `src` to the stack slot at `off`.
    fn store_slot(&mut self, off: i16, src: Reg) {
        self.slots.retain(|(o, _)| (o - off).abs() >= 8);
        let v = match self.constant(src) {
            Some(c) => Val::Const(c),
            None => Val::Copy(self.original(src)),
        };
        self.slots.push((off, v));
    }

    fn slot(&self, off: i16) -> Option<Val> {
        self.slots.iter().find(|(o, _)| *o == off).map(|(_, v)| *v)
    }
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

    // ------------------------------------------------------ propagation

    /// Nodes that start straight-line code: function starts, jump targets,
    /// and whatever follows an unconditional jump or an exit.
    fn leaders(&self, s: usize, e: usize) -> HashSet<usize> {
        let mut set = HashSet::new();
        set.insert(s);
        for k in 0..self.nodes.len() {
            let n = &self.nodes[k];
            if n.dead {
                continue;
            }
            if let Some(t) = n.target {
                set.insert(t);
            }
            if k >= s && k < e && (is_ja(&n.insn) || is_exit(&n.insn)) {
                set.insert(k + 1);
            }
        }
        set
    }

    fn propagate(&mut self, s: usize, e: usize) -> bool {
        let leaders = self.leaders(s, e);
        let mut st = State::new();
        let mut changed = false;
        for k in s..e {
            if self.nodes[k].dead {
                continue;
            }
            if leaders.contains(&k) {
                st = State::new();
            }
            let before = (self.nodes[k].insn, self.nodes[k].hi);
            self.propagate_one(k, &mut st);
            let n = &self.nodes[k];
            if n.dead || (n.insn, n.hi) != before {
                changed = true;
            }
        }
        changed
    }

    fn propagate_one(&mut self, k: usize, st: &mut State) {
        let n = &mut self.nodes[k];
        let mut i = n.insn;
        match class(i.opc) {
            ALU64 => {
                let op = i.opc & 0xf0;
                if is_reg_form(i.opc) {
                    match st.constant(i.src) {
                        Some(c) if imm_ok(op, c) => {
                            i = Insn::new((i.opc & !0x08) | 0x07, i.dst, 0, 0, as_imm(c).unwrap());
                        }
                        _ => i.src = st.original(i.src),
                    }
                }
                // What the result is, if known.
                let b = if is_reg_form(i.opc) { st.constant(i.src) } else { Some(imm64(i.imm)) };
                let a = if op == OP_MOV { Some(0) } else { st.constant(i.dst) };
                let folded = match (a, b) {
                    (Some(a), Some(b)) => alu(op, a, b),
                    _ => None,
                };
                if let Some(v) = folded {
                    if st.constant(i.dst) == Some(v) && st.regs[i.dst as usize] == Val::Const(v) {
                        n.dead = true;
                        return;
                    }
                    let (insn, hi) = load_const(i.dst, v);
                    n.insn = insn;
                    n.hi = hi;
                    st.write(i.dst, Val::Const(v));
                    return;
                }
                if op == OP_MOV && is_reg_form(i.opc) {
                    if i.src == i.dst || st.regs[i.dst as usize] == Val::Copy(i.src) {
                        n.dead = true;
                        return;
                    }
                    n.insn = i;
                    st.write(i.dst, Val::Copy(i.src));
                    return;
                }
                n.insn = i;
                st.write(i.dst, Val::Unknown);
            }
            _ if i.opc == sbpf::LDDW => {
                let v = (i.imm as u32 as u64) | ((n.hi.unwrap().imm as u32 as u64) << 32);
                if st.regs[i.dst as usize] == Val::Const(v) {
                    n.dead = true;
                    return;
                }
                let (insn, hi) = load_const(i.dst, v);
                n.insn = insn;
                n.hi = hi;
                st.write(i.dst, Val::Const(v));
            }
            LDX => {
                // A load of a stack slot whose contents are known.
                if i.opc == sbpf::LDXDW && i.src == R10 {
                    match st.slot(i.off) {
                        Some(Val::Const(c)) => {
                            let (insn, hi) = load_const(i.dst, c);
                            n.insn = insn;
                            n.hi = hi;
                            st.write(i.dst, Val::Const(c));
                            return;
                        }
                        Some(Val::Copy(r)) => {
                            if r == i.dst || st.regs[i.dst as usize] == Val::Copy(r) {
                                n.dead = true;
                                return;
                            }
                            n.insn = Insn::new(sbpf::MOV64_X, i.dst, r, 0, 0);
                            st.write(i.dst, Val::Copy(r));
                            return;
                        }
                        _ => {}
                    }
                }
                i.src = st.original(i.src);
                n.insn = i;
                st.write(i.dst, Val::Unknown);
            }
            STX => {
                i.src = st.original(i.src);
                i.dst = st.original(i.dst);
                n.insn = i;
                if i.opc == sbpf::STXDW && i.dst == R10 {
                    st.store_slot(i.off, i.src);
                } else {
                    // It may write anywhere, the stack included.
                    st.slots.clear();
                }
            }
            JMP if is_call(&i) => {
                for r in 0..=5 {
                    st.write(r, Val::Unknown);
                }
                // A call may write the stack through a pointer it was given.
                st.slots.clear();
            }
            JMP if is_cond(&i) => {
                let op = i.opc & 0xf0;
                if is_reg_form(i.opc) {
                    match st.constant(i.src).and_then(as_imm) {
                        Some(imm) => i = Insn::new(i.opc & !0x08, i.dst, 0, i.off, imm),
                        None => i.src = st.original(i.src),
                    }
                }
                let b = if is_reg_form(i.opc) { st.constant(i.src) } else { Some(imm64(i.imm)) };
                match (st.constant(i.dst), b) {
                    (Some(a), Some(b)) if taken(op, a, b).is_some() => {
                        if taken(op, a, b).unwrap() {
                            n.insn = Insn::new(sbpf::JA, 0, 0, 0, 0);
                        } else {
                            n.dead = true;
                        }
                    }
                    _ => {
                        i.dst = st.original(i.dst);
                        n.insn = i;
                    }
                }
            }
            _ => {}
        }
    }

    // ----------------------------------------------------------- jumps

    fn jumps(&mut self, s: usize, e: usize) -> bool {
        let mut changed = false;
        for k in s..e {
            let n = self.nodes[k];
            if n.dead || class(n.insn.opc) != JMP || is_call(&n.insn) || is_exit(&n.insn) {
                continue;
            }
            let Some(mut t) = n.target else { continue };
            // Follow chains of unconditional jumps.
            let mut hops = 0;
            while t < self.nodes.len() && is_ja(&self.nodes[t].insn) && !self.nodes[t].dead && hops < 16 {
                match self.nodes[t].target {
                    Some(next) if next != t => t = next,
                    _ => break,
                }
                hops += 1;
            }
            if Some(t) != n.target {
                self.nodes[k].target = Some(t);
                changed = true;
            }
            // A jump to the next live instruction does nothing.
            let next = (k + 1..self.nodes.len()).find(|&j| !self.nodes[j].dead);
            if Some(t) == next || t == k + 1 {
                self.nodes[k].dead = true;
                changed = true;
                continue;
            }
            // A jump to an exit is an exit.
            if is_ja(&n.insn) && t < self.nodes.len() && is_exit(&self.nodes[t].insn) && !self.nodes[t].dead {
                self.nodes[k].insn = self.nodes[t].insn;
                self.nodes[k].target = None;
                changed = true;
            }
        }
        changed
    }

    fn unreachable(&mut self, s: usize, e: usize) -> bool {
        let mut seen = vec![false; e - s];
        let mut work = vec![s];
        while let Some(k) = work.pop() {
            if k >= e || seen[k - s] {
                continue;
            }
            seen[k - s] = true;
            let n = &self.nodes[k];
            if let Some(t) = n.target {
                if !is_call(&n.insn) && t >= s && t < e {
                    work.push(t);
                }
            }
            if !(is_ja(&n.insn) && !n.dead) && !(is_exit(&n.insn) && !n.dead) {
                work.push(k + 1);
            }
        }
        let mut changed = false;
        for k in s..e {
            if !seen[k - s] && !self.nodes[k].dead {
                self.nodes[k].dead = true;
                changed = true;
            }
        }
        changed
    }

    // ------------------------------------------------- what returns read

    fn exit_mask(&self, start: usize) -> u16 {
        self.exit_uses.get(&start).copied().unwrap_or(CLOBBERED)
    }

    /// Which of r0..r5 each function's callers read after it returns: the
    /// union, over its call sites, of what is live after the call. The entry
    /// point's caller, the runtime, reads only r0. Starting from "all of
    /// r0..r5" and recomputing only ever shrinks the sets, and every step is
    /// safe: what is live after a call never needs more than the callee's
    /// current set, which already covers it. Off when a call goes anywhere
    /// but a function's start.
    fn find_exit_uses(&mut self, starts: &[usize], entry: usize) {
        self.exit_uses.clear();
        let ranges = self.ranges(starts);
        let is_start = |t: usize| ranges.iter().any(|&(s, _)| s == t);
        if self.nodes.iter().any(|n| !n.dead && is_call(&n.insn) && n.target.is_some_and(|t| !is_start(t))) {
            return;
        }
        for _ in 0..8 {
            let mut next: std::collections::HashMap<usize, u16> = Default::default();
            next.insert(entry, bit(0));
            for &(s, e) in &ranges {
                let slots = self.private_slots(s, e).unwrap_or_default();
                let live_in = self.liveness(s, e, &slots);
                for k in s..e {
                    let n = &self.nodes[k];
                    if n.dead || !is_call(&n.insn) {
                        continue;
                    }
                    if let Some(t) = n.target {
                        let after = (self.live_out(k, s, e, &live_in) as u16) & CLOBBERED;
                        *next.entry(t).or_insert(0) |= after;
                    }
                }
            }
            // A function nobody calls (or only the runtime) keeps what it had.
            for &(s, _) in &ranges {
                next.entry(s).or_insert_with(|| self.exit_mask(s));
            }
            if next == self.exit_uses {
                return;
            }
            self.exit_uses = next;
        }
    }

    // ------------------------------------------------------- dead code

    /// The stack slots of a function whose frame's address never leaves
    /// it: r10 appears only as the base of doubleword loads and stores, so
    /// nothing else, not even a function it calls, can reach its slots.
    /// `None` if it does leave, or there are too many slots to track.
    fn private_slots(&self, s: usize, e: usize) -> Option<Vec<i16>> {
        let mut slots = Vec::new();
        for n in &self.nodes[s..e] {
            let i = n.insn;
            let off = match i.opc {
                sbpf::LDXDW if i.src == R10 && i.dst != R10 => Some(i.off),
                sbpf::STXDW if i.dst == R10 && i.src != R10 => Some(i.off),
                _ if i.src == R10 || i.dst == R10 => return None,
                _ => None,
            };
            if let Some(o) = off {
                if !slots.contains(&o) {
                    slots.push(o);
                }
            }
        }
        let overlap = slots.iter().any(|a| slots.iter().any(|b| a != b && (a - b).abs() < 8));
        (!overlap && slots.len() <= 112).then_some(slots)
    }

    /// Liveness of registers (bits 0..15) and, given `slots`, of those stack
    /// slots (bits 16..): what is live on entry to each node of s..e.
    fn liveness(&self, s: usize, e: usize, slots: &[i16]) -> Vec<u128> {
        let slot_bit = |off: i16| slots.iter().position(|o| *o == off).map(|p| 1u128 << (16 + p)).unwrap_or(0);
        let mut live_in = vec![0u128; e - s];
        loop {
            let mut changed = false;
            for k in (s..e).rev() {
                let out = self.live_out(k, s, e, &live_in);
                let n = &self.nodes[k];
                let i = n.insn;
                let mut u = if is_exit(&i) { self.exit_mask(s) as u128 } else { uses(n) as u128 };
                let mut d = defs(n) as u128;
                if i.opc == sbpf::LDXDW && i.src == R10 {
                    u |= slot_bit(i.off);
                }
                if i.opc == sbpf::STXDW && i.dst == R10 {
                    d |= slot_bit(i.off);
                }
                let li = u | (out & !d);
                if li != live_in[k - s] {
                    live_in[k - s] = li;
                    changed = true;
                }
            }
            if !changed {
                return live_in;
            }
        }
    }

    /// What is live after node k: the union over its successors. A frame
    /// ends at `exit`, so its slots are dead there.
    fn live_out(&self, k: usize, s: usize, e: usize, live_in: &[u128]) -> u128 {
        let n = &self.nodes[k];
        let mut out = 0;
        if !is_ja(&n.insn) && !is_exit(&n.insn) && k + 1 < e {
            out |= live_in[k + 1 - s];
        }
        if let Some(t) = n.target {
            if !is_call(&n.insn) && t >= s && t < e {
                out |= live_in[t - s];
            }
        }
        out
    }

    fn dead_code(&mut self, s: usize, e: usize) -> bool {
        let slots = self.private_slots(s, e).unwrap_or_default();
        let live_in = self.liveness(s, e, &slots);
        let mut changed = false;
        for k in s..e {
            let out = self.live_out(k, s, e, &live_in);
            let n = &self.nodes[k];
            let i = n.insn;
            let dead_store = i.opc == sbpf::STXDW
                && i.dst == R10
                && slots.iter().position(|o| *o == i.off).is_some_and(|p| out & (1u128 << (16 + p)) == 0);
            if dead_store || (removable(n) && (defs(n) as u128) & out == 0) {
                self.nodes[k].dead = true;
                changed = true;
            }
        }
        changed
    }

    /// Two peepholes that need liveness:
    ///
    /// * A comparison made into a `bool` and then tested,
    ///   `mov x, 1; jCC a, b, +1; mov x, 0; jeq x, 0, L`, becomes one jump,
    ///   `jNOT-CC a, b, L` (or `jCC` for `jne x, 0, L`), when nothing reads
    ///   `x` afterwards.
    /// * A value loaded into one register and only copied to another,
    ///   `ldx a, [..]; mov b, a`, is loaded into the other.
    fn peephole(&mut self, s: usize, e: usize) -> bool {
        let slots = self.private_slots(s, e).unwrap_or_default();
        let live_in = self.liveness(s, e, &slots);
        // How many jumps lead to each node.
        let mut into = vec![0u32; self.nodes.len() + 1];
        for n in &self.nodes {
            if let (Some(t), false) = (n.target, is_call(&n.insn)) {
                into[t] += 1;
            }
        }
        let inverse = |op: u8| match op {
            0x10 => Some(0x50),
            0x50 => Some(0x10),
            0x20 => Some(0xb0),
            0xb0 => Some(0x20),
            0x30 => Some(0xa0),
            0xa0 => Some(0x30),
            _ => None,
        };
        let mut changed = false;
        let mut k = s;
        while k < e {
            if k + 3 < e {
                let [n0, n1, n2, n3] = [self.nodes[k], self.nodes[k + 1], self.nodes[k + 2], self.nodes[k + 3]];
                let x = n0.insn.dst;
                let reads_x = n1.insn.dst == x || (is_reg_form(n1.insn.opc) && n1.insn.src == x);
                let shape = n0.insn.opc == sbpf::MOV64_K
                    && n0.insn.imm == 1
                    && is_cond(&n1.insn)
                    && n1.target == Some(k + 3)
                    && !reads_x
                    && n2.insn == Insn::new(sbpf::MOV64_K, x, 0, 0, 0)
                    && matches!(n3.insn.opc, sbpf::JEQ_K | sbpf::JNE_K)
                    && n3.insn.dst == x
                    && n3.insn.imm == 0
                    && into[k + 1] == 0
                    && into[k + 2] == 0
                    && into[k + 3] == 1;
                let cc = inverse(n1.insn.opc & 0xf0);
                if shape && cc.is_some() && self.live_out(k + 3, s, e, &live_in) & (1u128 << x) == 0 {
                    let op = if n3.insn.opc == sbpf::JEQ_K { cc.unwrap() } else { n1.insn.opc & 0xf0 };
                    let mut j = n1;
                    j.insn.opc = (n1.insn.opc & 0x0f) | op;
                    j.target = n3.target;
                    self.nodes[k + 1] = j;
                    for d in [k, k + 2, k + 3] {
                        self.nodes[d].dead = true;
                    }
                    changed = true;
                    k += 4;
                    continue;
                }
            }
            if k + 1 < e {
                let (n0, n1) = (self.nodes[k], self.nodes[k + 1]);
                let a = n0.insn.dst;
                let loads = matches!(class(n0.insn.opc), LDX)
                    || matches!(n0.insn.opc, sbpf::MOV64_K | sbpf::MOV64_X | sbpf::LDDW);
                if loads
                    && n1.insn.opc == sbpf::MOV64_X
                    && n1.insn.src == a
                    && n1.insn.dst != a
                    && n1.insn.dst != R10
                    && into[k + 1] == 0
                    && self.live_out(k + 1, s, e, &live_in) & (1u128 << a) == 0
                {
                    self.nodes[k].insn.dst = n1.insn.dst;
                    self.nodes[k + 1].dead = true;
                    changed = true;
                    k += 2;
                    continue;
                }
            }
            k += 1;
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
