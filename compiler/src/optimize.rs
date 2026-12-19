//! The optimizer: rewrites a compiled program's instructions without
//! changing what the program does.
//!
//! The code generator is deliberately simple (every value goes through a
//! stack slot, every operator through fixed registers). This pass then
//! works on the instructions, one function at a time:
//!
//! 1. **Registers for stack slots.** The four slots a function uses most,
//!    weighted by loop nesting, move into r6..r9, which the VM saves across
//!    calls. A load or store of such a slot becomes a register move. Only
//!    private slots move (see below); a function that uses r6..r9 itself
//!    keeps its slots.
//! 2. **Copy and constant propagation**, over each function's control flow
//!    (where paths join, what they all agree on): a use of a register that
//!    holds a copy of another uses the original, one that holds a known
//!    constant uses an immediate operand, and a load or store at a constant
//!    address goes through a register holding a nearby constant. It starts
//!    from what is known on entry: arguments every call passes the same
//!    constant in, and for the entry point, the input region's address in
//!    r1. It keeps what it knows about private slots across calls and
//!    stores elsewhere.
//! 3. **Constant folding**: an operation on known values becomes a load of
//!    the result, and a conditional jump on known values becomes a jump or
//!    nothing, so checks that can't fail disappear. Ranges count too: a
//!    value loaded as a byte is below 256, and after a load or store
//!    through an address succeeds that address is below 2^36 (every mapped
//!    region ends below 2^35), so adding a small constant to it can't
//!    overflow and its check goes. A jump to a
//!    conditional jump whose outcome is already known goes straight on.
//! 4. **Stack slots in straight-line code**: a load of a slot just stored
//!    becomes a move of what was stored.
//! 5. **Dead code**: instructions whose results are never used, stores to a
//!    private slot nothing reads again, values set in r0..r5 for a return that no caller reads
//!    (the runtime reads only r0 from the entry point), moves of a register
//!    to itself, code no path reaches, jumps to the next
//!    instruction; a jump to a jump goes straight to the end of the chain,
//!    and a jump to an `exit` becomes one.
//!    Arguments set for a call that the callee never reads go too: a call
//!    reads only what the callee reads (and the constant arguments it was
//!    seeded with), a syscall only its own arguments.
//! 6. **Peepholes**: a comparison made into a `bool` only to be tested
//!    becomes one conditional jump (or, when the `bool` is still needed,
//!    costs one instruction less on the way through); a `bool` negated or
//!    normalized only to be tested is tested directly; and a value loaded
//!    into one register only to be copied to another is loaded into the
//!    other; a conditional jump over an unconditional one becomes the
//!    opposite conditional jump; and an address computed only for the next
//!    load or store, `add a, K`, moves into its offset.
//! 7. **Functions no call reaches** from the entry point go, such as those
//!    whose every call the code generator inlined.
//!
//! **Private slots.** A function's stack slots are private when only its
//! own doubleword loads and stores at r10 reach them. The code generator
//! lets a frame's address out only to reach particular slots (a local
//! array's, the words of a call's arguments past the fifth, a sysvar or
//! hash read into the frame), and says which (`Output::exposed`): pointers
//! reach those bytes and no others. Every other slot is private, and so is
//! every slot of a function that lets no address out. The exposed bytes
//! are memory to every pass here: never kept in a register, never
//! remembered, never a dead store. A function that uses r10 in any way
//! but these keeps no slot private.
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
    /// The source place it was compiled from.
    pos: crate::error::Pos,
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
const OP_ARSH: u8 = 0xc0;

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
        OP_ARSH => (a as i64).wrapping_shr(b as u32) as u64,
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
        0x60 => (a as i64) > (b as i64),
        0x70 => (a as i64) >= (b as i64),
        0xc0 => (a as i64) < (b as i64),
        0xd0 => (a as i64) <= (b as i64),
        _ => return None,
    })
}

/// Whether an ALU operation with immediate `v` is valid and means the same.
fn imm_ok(op: u8, v: u64) -> bool {
    match op {
        OP_LSH | OP_RSH | OP_ARSH => v < 64,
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
        JMP if is_call(i) && i.src == 0 => syscall_args(i.imm),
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

/// The condition that holds exactly when `op`'s doesn't (`jset` has none).
fn negated(op: u8) -> Option<u8> {
    const PAIRS: [(u8, u8); 5] = [(0x10, 0x50), (0x20, 0xb0), (0x30, 0xa0), (0x60, 0xd0), (0x70, 0xc0)];
    PAIRS.iter().find_map(|&(a, b)| if op == a { Some(b) } else if op == b { Some(a) } else { None })
}

/// The registers a syscall reads: its arguments, for the ones rattlec
/// emits; r1..r5 for any other.
fn syscall_args(id: i32) -> u16 {
    const KNOWN: [(&str, u16); 11] = [
        ("abort", 0),
        ("sol_log_", 2),
        ("sol_log_64_", 5),
        ("sol_panic_", 4),
        ("sol_log_pubkey", 1),
        ("sol_memcpy_", 3),
        ("sol_memcmp_", 4),
        ("sol_get_clock_sysvar", 1),
        ("sol_invoke_signed_c", 5),
        ("sol_create_program_address", 4),
        ("sol_try_find_program_address", 5),
    ];
    match KNOWN.iter().find(|(name, _)| sbpf::syscall_id(name) == id) {
        Some(&(_, n)) => ((1u16 << (n + 1)) - 1) & !1,
        None => ARGS,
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

/// After a load or store at `base + off` that didn't fail, the address is
/// in a mapped region, and every region ends below 2^35 (the input region,
/// the highest, starts at 2^34 and holds at most a few GiB). With `off <= 0`
/// the address can't have wrapped around past zero into the read-only
/// region there, so `base` is below 2^35 + 2^15 < 2^36. (With `off > 0` it
/// could have, so nothing is learned.)
///
/// This depends on the runtime's memory layout: if a future input layout
/// put regions at or above 2^35 (say, one region per account at
/// 0x4_0000_0000 + k * 2^32), this bound must change with it.
fn accessed(st: &mut State, base: Reg, off: i16) {
    if base != R10 && off <= 0 {
        st.narrow(base, (0, 36));
    }
}

/// Whether a comparison of a value in `a` with the constant `b` always
/// goes one way, from the value's range.
fn by_range(op: u8, a: Range, b: u64) -> Option<bool> {
    let max = if a.1 >= 64 { u64::MAX } else { (1u64 << a.1) - 1 };
    match op {
        0x30 if a.0 >= b => Some(true),   // jge
        0x30 if max < b => Some(false),
        0xa0 if a.0 >= b => Some(false),  // jlt
        0xa0 if max < b => Some(true),
        0x20 if a.0 > b => Some(true),    // jgt
        0x20 if max <= b => Some(false),
        0xb0 if a.0 > b => Some(false),   // jle
        0xb0 if max <= b => Some(true),
        0x10 | 0x50 if b < a.0 || b > max => Some(op == 0x50), // jeq, jne
        _ => None,
    }
}

/// A memory access at a constant address `base + off`, where another
/// register holds a constant close enough, goes through that register with
/// an adjusted offset, so the base's own constant may become unused. The
/// address is the same, so the access is too. Prefers r6..r9, which calls
/// keep, then the lowest register.
fn rebase(st: &State, base: &mut Reg, off: &mut i16) {
    if *base == R10 {
        return;
    }
    let Some(c) = st.constant(*base) else { return };
    let addr = c.wrapping_add(*off as i64 as u64);
    for r in [6, 7, 8, 9, 0, 1, 2, 3, 4, 5] {
        if r == *base {
            continue;
        }
        if let Some(b) = st.constant(r) {
            let d = addr.wrapping_sub(b) as i64;
            if let Ok(o) = i16::try_from(d) {
                *base = r;
                *off = o;
                return;
            }
        }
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
        nodes.push(Node { insn, pos: out.lines.get(pc).copied().unwrap_or_default(), hi, target: None, dead: false });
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

    let mut frames: std::collections::HashMap<usize, Vec<(i16, i16)>> = Default::default();
    for (k, (_, pc)) in out.functions.iter().enumerate() {
        let ranges = out.exposed.get(k).cloned().unwrap_or_default();
        frames.entry(node_at[*pc]).or_default().extend(ranges);
    }
    let mut opt = Optimizer { nodes, exit_uses: Default::default(), entry_uses: Default::default(), seeds: Default::default(), frames };
    let ranges = opt.ranges(&starts);
    for &(s, e) in &ranges {
        opt.promote(s, e);
    }
    for _ in 0..20 {
        let mut changed = false;
        opt.find_seeds(&starts, entry);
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

    // Functions no call reaches from the entry point (all of whose calls
    // were inlined, say) go.
    let ranges = opt.ranges(&starts);
    let mut reached: HashSet<usize> = HashSet::new();
    let mut work = vec![entry];
    while let Some(f) = work.pop() {
        if !reached.insert(f) {
            continue;
        }
        if let Some(&(s, e)) = ranges.iter().find(|r| r.0 == f) {
            for n in &opt.nodes[s..e] {
                if !n.dead && is_call(&n.insn) && n.insn.src == 1 {
                    work.extend(n.target);
                }
            }
        }
    }
    let kept: Vec<bool> = starts.iter().map(|s| reached.contains(s)).collect();
    for &(s, e) in &ranges {
        if !reached.contains(&s) {
            for n in &mut opt.nodes[s..e] {
                n.dead = true;
            }
        }
    }
    opt.compact(&mut starts, &mut entry);

    // Back to instructions, with offsets for the new positions.
    let mut pos = Vec::with_capacity(opt.nodes.len() + 1);
    let mut pc = 0;
    for n in &opt.nodes {
        pos.push(pc);
        pc += if n.hi.is_some() { 2 } else { 1 };
    }
    pos.push(pc);
    let mut text = Vec::with_capacity(pc);
    let mut lines = Vec::with_capacity(pc);
    for (k, n) in opt.nodes.iter().enumerate() {
        lines.push(n.pos);
        if n.hi.is_some() {
            lines.push(n.pos);
        }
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
    out.lines = lines;
    for (f, s) in out.functions.iter_mut().zip(&starts) {
        f.1 = pos[*s];
    }
    let mut keep = kept.iter();
    out.functions.retain(|_| *keep.next().unwrap_or(&true));
    let mut keep = kept.iter();
    out.exposed.retain(|_| *keep.next().unwrap_or(&true));
    out.entry = pos[entry];
}

struct Optimizer {
    nodes: Vec<Node>,
    /// For each function, by its first node: the registers its callers can
    /// read when it returns. Missing means r0..r5.
    exit_uses: std::collections::HashMap<usize, u16>,
    /// For each function, by its first node: the argument registers it
    /// reads. Missing means r1..r5.
    entry_uses: std::collections::HashMap<usize, u16>,
    /// For each function, by its first node: argument registers that hold
    /// the same constant at every call (for the entry point, r1 holds the
    /// input region's address).
    seeds: std::collections::HashMap<usize, Vec<(Reg, u64)>>,
    /// For each function, by its first node: the bytes of its frame that
    /// pointers can reach (`Output::exposed`).
    frames: std::collections::HashMap<usize, Vec<(i16, i16)>>,
}

/// What a register is known to hold.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Val {
    Unknown,
    Const(u64),
    /// The same value as another register.
    Copy(Reg),
}

/// What is known of a value's size: at least `.0`, and below 2^`.1`.
type Range = (u64, u8);
const ANY: Range = (0, 64);

fn bitlen(v: u64) -> u8 {
    64 - v.leading_zeros() as u8
}

/// The range of an ALU result from those of its operands (`b` and, for an
/// immediate operand, its value), or `ANY`. Only operations that can't wrap
/// within the given sizes narrow it.
fn alu_range(op: u8, a: Range, b: Range, imm: Option<u64>) -> Range {
    match op {
        OP_ADD if a.1 < 63 && b.1 < 63 => (a.0 + b.0, a.1.max(b.1) + 1),
        // A mask with the top bit clear bounds the result; one that only
        // clears low bits (-2^k) rounds down, keeping the size.
        OP_AND => match imm {
            Some(m) if m >> 63 == 0 => (0, a.1.min(bitlen(m))),
            Some(m) if (!m).wrapping_add(1).is_power_of_two() => (a.0 & m, a.1),
            Some(_) => (0, a.1),
            None => (0, a.1.min(b.1)),
        },
        OP_OR | OP_XOR => (0, a.1.max(b.1)),
        OP_MUL if a.1 as u32 + b.1 as u32 <= 64 => (a.0.saturating_mul(b.0), a.1 + b.1),
        // A quotient is at most the dividend, and dividing by k >= 2^j takes
        // j bits off; a remainder is below the divisor. (Dividing by zero
        // stops the program.)
        OP_DIV => match imm {
            Some(k) if k > 0 => (a.0 / k, a.1.saturating_sub(bitlen(k) - 1)),
            _ => (0, a.1),
        },
        OP_MOD => match imm {
            Some(k) if k > 0 => (0, a.1.min(bitlen(k - 1))),
            _ => (0, a.1.min(b.1)),
        },
        OP_RSH => match imm {
            Some(k) if k < 64 => (a.0 >> k, a.1.saturating_sub(k as u8)),
            _ => (0, a.1),
        },
        OP_LSH => match imm {
            Some(k) if (a.1 as u64) + k <= 64 => (a.0 << k, a.1 + k as u8),
            _ => ANY,
        },
        _ => ANY,
    }
}

#[derive(Clone, PartialEq)]
struct State {
    regs: [Val; 11],
    /// Each register's range, when it isn't a known constant.
    ranges: [Range; 11],
    /// Stack slots, by offset from r10, whose contents are known.
    slots: Vec<(i16, Val)>,
}

impl State {
    fn new() -> State {
        State { regs: [Val::Unknown; 11], ranges: [ANY; 11], slots: Vec::new() }
    }

    /// What is known of `r`'s size.
    fn range(&self, r: Reg) -> Range {
        match self.constant(r) {
            Some(c) => (c, bitlen(c)),
            None => match self.regs[r as usize] {
                Val::Copy(s) => self.ranges[s as usize],
                _ => self.ranges[r as usize],
            },
        }
    }

    /// `r` and every register holding the same value are within `range`.
    fn narrow(&mut self, r: Reg, range: Range) {
        let o = self.original(r);
        for x in 0..11u8 {
            if x == o || self.regs[x as usize] == Val::Copy(o) {
                let old = self.ranges[x as usize];
                self.ranges[x as usize] = (old.0.max(range.0), old.1.min(range.1));
            }
        }
    }

    /// `r` gets a new value: forget it, and every copy of it.
    fn write(&mut self, r: Reg, v: Val) {
        // Copies of r keep its old value, and so its range.
        let old = self.range(r);
        for x in 0..11 {
            if self.regs[x] == Val::Copy(r) {
                self.regs[x] = Val::Unknown;
                self.ranges[x] = old;
            }
        }
        self.ranges[r as usize] = match v {
            Val::Const(c) => (c, bitlen(c)),
            Val::Copy(s) => self.range(s),
            Val::Unknown => ANY,
        };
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

    /// What both `self` and `other` know: where two paths join.
    fn meet(&self, other: &State) -> State {
        let mut regs = [Val::Unknown; 11];
        for r in 0..11 {
            if self.regs[r] == other.regs[r] {
                regs[r] = self.regs[r];
            }
        }
        let slots = self.slots.iter().filter(|s| other.slots.contains(s)).copied().collect();
        let mut ranges = [ANY; 11];
        for (r, range) in ranges.iter_mut().enumerate() {
            let (a, b) = (self.range(r as Reg), other.range(r as Reg));
            *range = (a.0.min(b.0), a.1.max(b.1));
        }
        State { regs, ranges, slots }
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
        // Only private slots move: those of a frame no pointer reaches, or
        // outside the bytes pointers can reach.
        let Some(private) = self.private_slots(s, e) else { return };
        for k in s..e {
            let i = self.nodes[k].insn;
            // The function must not use r6..r9 itself.
            let mentions = |r: Reg| i.src == r || i.dst == r;
            if !is_call(&i) && SAVED.iter().any(|&r| mentions(r)) {
                return;
            }
            let slot = match i.opc {
                sbpf::LDXDW if i.src == R10 => Some(i.off),
                sbpf::STXDW if i.dst == R10 => Some(i.off),
                _ => None,
            }
            .filter(|o| private.contains(o));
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

    /// Constant arguments: for each function, the registers among r1..r5
    /// that hold the same constant before every call to it, by propagation
    /// through each caller (which may itself start from constant arguments
    /// found before). The runtime starts the entry point with r1 holding the
    /// input region's address, 0x4_0000_0000: the VM sets
    /// `registers[1] = MM_INPUT_START` before the first instruction.
    ///
    /// While a function has seeds, calls to it count those registers as
    /// read (see `call_uses`), so the instructions that set them stay.
    fn find_seeds(&mut self, starts: &[usize], entry: usize) {
        let ranges = self.ranges(starts);
        let is_start = |t: usize| ranges.iter().any(|&(s, _)| s == t);
        // An indirect call (`callx`) could go anywhere: no seeds at all.
        if self.nodes.iter().any(|n| !n.dead && (n.insn.opc == sbpf::CALLX || (is_call(&n.insn) && n.insn.src == 1 && !n.target.is_some_and(is_start)))) {
            self.seeds.clear();
            return;
        }
        let mut found: std::collections::HashMap<usize, [Option<u64>; 6]> = Default::default();
        let mut entry_args = [None; 6];
        entry_args[1] = Some(sbpf::MM_INPUT_START);
        found.insert(entry, entry_args);
        for &(s, e) in &ranges {
            let private = self.private_slots(s, e);
            let (blocks, ins) = self.block_states(s, e);
            for (bi, &b) in blocks.iter().enumerate() {
                let end = blocks.get(bi + 1).copied().unwrap_or(e);
                // A block no path reaches: its calls never happen.
                let Some(mut st) = ins.get(&b).cloned() else { continue };
                for k in b..end {
                    let n = self.nodes[k];
                    if n.dead {
                        continue;
                    }
                    if is_call(&n.insn) && n.insn.src == 1 {
                        let t = n.target.unwrap();
                        let mut args = [None; 6];
                        for (r, a) in args.iter_mut().enumerate().skip(1) {
                            *a = st.constant(r as Reg);
                        }
                        let slot = found.entry(t).or_insert(args);
                        for r in 1..6 {
                            if slot[r] != args[r] {
                                slot[r] = None;
                            }
                        }
                    }
                    let mut copy = n;
                    Self::step(&mut copy, &mut st, private.as_deref());
                }
            }
        }
        // A function no reachable call reaches keeps no seeds.
        self.seeds.clear();
        for (t, args) in found {
            let v: Vec<(Reg, u64)> = (1..6).filter_map(|r| args[r].map(|c| (r as Reg, c))).collect();
            if !v.is_empty() {
                self.seeds.insert(t, v);
            }
        }
    }

    /// The registers a call within the program reads: what the callee
    /// reads, and the arguments it is seeded with.
    fn call_uses(&self, target: usize) -> u16 {
        let seeded = self.seeds.get(&target).map_or(0, |v| v.iter().fold(0, |m, &(r, _)| m | bit(r)));
        self.entry_mask(target) | seeded
    }

    /// Copy and constant propagation over the function's control flow: what
    /// is known at the start of each block is what every path into it
    /// agrees on, found by iterating until nothing changes; then each
    /// instruction is rewritten with what is known just before it.
    /// The start of each block of s..e (`blocks`, sorted) and what is known
    /// on entry to it, for blocks some path reaches.
    fn block_states(&self, s: usize, e: usize) -> (Vec<usize>, std::collections::HashMap<usize, State>) {
        let leaders = self.leaders(s, e);
        let private = self.private_slots(s, e);
        let mut blocks: Vec<usize> = leaders.iter().copied().filter(|&k| k >= s && k < e).collect();
        blocks.sort_unstable();
        let mut start = State::new();
        for &(r, c) in self.seeds.get(&s).map(|v| v.as_slice()).unwrap_or(&[]) {
            start.regs[r as usize] = Val::Const(c);
        }
        let mut ins: std::collections::HashMap<usize, State> = Default::default();
        ins.insert(s, start);
        let merge = |ins: &mut std::collections::HashMap<usize, State>, t: usize, st: &State| -> bool {
            match ins.get_mut(&t) {
                None => {
                    ins.insert(t, st.clone());
                    true
                }
                Some(old) => {
                    let m = old.meet(st);
                    if m != *old {
                        *old = m;
                        true
                    } else {
                        false
                    }
                }
            }
        };
        // Each state only ever loses facts, so this ends.
        loop {
            let mut changed = false;
            for (bi, &b) in blocks.iter().enumerate() {
                let Some(mut st) = ins.get(&b).cloned() else { continue };
                let end = blocks.get(bi + 1).copied().unwrap_or(e);
                let mut falls = true;
                for k in b..end {
                    let n = self.nodes[k];
                    if n.dead {
                        continue;
                    }
                    let mut copy = n;
                    Self::step(&mut copy, &mut st, private.as_deref());
                    if let Some(t) = n.target {
                        if class(n.insn.opc) == JMP && !is_call(&n.insn) && t >= s && t < e {
                            changed |= merge(&mut ins, t, &st);
                        }
                    }
                    if is_ja(&n.insn) || is_exit(&n.insn) {
                        falls = false;
                        break;
                    }
                }
                if falls && end < e {
                    changed |= merge(&mut ins, end, &st);
                }
            }
            if !changed {
                break;
            }
        }
        (blocks, ins)
    }

    fn propagate(&mut self, s: usize, e: usize) -> bool {
        let private = self.private_slots(s, e);
        let (blocks, ins) = self.block_states(s, e);
        let mut changed = false;
        for (bi, &b) in blocks.iter().enumerate() {
            // No path reaches a block without a state; leave it to the
            // unreachable-code pass.
            let Some(mut st) = ins.get(&b).cloned() else { continue };
            let end = blocks.get(bi + 1).copied().unwrap_or(e);
            for k in b..end {
                if self.nodes[k].dead {
                    continue;
                }
                let before = (self.nodes[k].insn, self.nodes[k].hi, self.nodes[k].target);
                if let Some(j) = self.needless_check(k, end, &st) {
                    self.nodes[j].insn = Insn::new(sbpf::JA, 0, 0, 0, 0);
                    changed = true;
                }
                let mut n = self.nodes[k];
                Self::step(&mut n, &mut st, private.as_deref());
                // Jump threading: a jump to a conditional jump whose outcome
                // is already known here goes straight to where that one
                // would go.
                if !n.dead && class(n.insn.opc) == JMP && !is_call(&n.insn) && !is_exit(&n.insn) {
                    if let Some(t) = n.target {
                        if let Some(to) = self.decided(t, &st, s, e) {
                            n.target = Some(to);
                        }
                    }
                }
                self.nodes[k] = n;
                if n.dead || (n.insn, n.hi, n.target) != before {
                    changed = true;
                }
            }
        }
        changed
    }

    /// An overflow check after node `k` that the operands' ranges in `st`
    /// show can't fail: the jump past its panic, which can then always be
    /// taken. Two shapes, as the code generator emits them:
    /// `add a, b; jge a, b` (a sum that wraps is below either operand) and
    /// `mul t, b; jeq a, 0; mov u, t; div u, a; jeq u, b` (with `t` a copy
    /// of `a`).
    fn needless_check(&self, k: usize, e: usize, st: &State) -> Option<usize> {
        let live: Vec<usize> = (k + 1..e).filter(|&j| !self.nodes[j].dead).take(4).collect();
        let i = self.nodes[k].insn;
        // Nothing jumps into a block (`end` is the next leader), so these run in
        // order after `k`.
        if class(i.opc) != ALU64 || self.nodes[k].target.is_some() {
            return None;
        }
        let b = if is_reg_form(i.opc) { st.range(i.src) } else { (imm64(i.imm), bitlen(imm64(i.imm))) };
        let a = st.range(i.dst);
        let same_b = |x: &Insn| {
            if is_reg_form(i.opc) {
                is_reg_form(x.opc) && x.src == i.src
            } else {
                !is_reg_form(x.opc) && x.imm == i.imm
            }
        };
        let first = self.nodes[*live.first()?].insn;
        match i.opc & 0xf0 {
            OP_ADD => {
                let fits = a.1 < 64 && b.1 < 64;
                (fits && first.opc & 0xf0 == 0x30 && class(first.opc) == JMP && first.dst == i.dst && same_b(&first))
                    .then_some(live[0])
            }
            OP_MUL => {
                if live.len() < 4 || a.1 as u32 + b.1 as u32 > 64 {
                    return None;
                }
                let [j0, j1, j2, j3] = [live[0], live[1], live[2], live[3]];
                let (c0, m, d, c1) = (first, self.nodes[j1].insn, self.nodes[j2].insn, self.nodes[j3].insn);
                let x = c0.dst; // the factor whose copy `t` is
                let ok = c0.opc == sbpf::JEQ_K
                    && c0.imm == 0
                    && st.original(x) == st.original(i.dst)
                    && x != i.dst
                    && m.opc == sbpf::MOV64_X
                    && m.src == i.dst
                    && m.dst != x
                    && !(is_reg_form(i.opc) && i.src == m.dst)
                    && d.opc == sbpf::DIV64_X
                    && d.dst == m.dst
                    && d.src == x
                    && c1.opc & 0xf0 == 0x10
                    && class(c1.opc) == JMP
                    && c1.dst == m.dst
                    && same_b(&c1)
                    && self.nodes[j0].target.is_some()
                    && self.nodes[j0].target == self.nodes[j3].target;
                ok.then_some(j0)
            }
            _ => None,
        }
    }

    /// Where execution goes from node `t` of s..e, if `t` is a conditional
    /// jump (the first live node from `t` on) that `st` decides.
    fn decided(&self, t: usize, st: &State, s: usize, e: usize) -> Option<usize> {
        let t = (t..e).find(|&j| !self.nodes[j].dead)?;
        let n = &self.nodes[t];
        if !is_cond(&n.insn) {
            return None;
        }
        let a = st.constant(n.insn.dst)?;
        let b = if is_reg_form(n.insn.opc) { st.constant(n.insn.src)? } else { imm64(n.insn.imm) };
        let to = if taken(n.insn.opc & 0xf0, a, b)? { n.target? } else { t + 1 };
        (to >= s && to < e && to != t).then_some(to)
    }

    /// One instruction: rewrites it with what `st` knows, and updates `st`.
    /// `private`: the slots (`private_slots`) that only the function's own
    /// doubleword loads and stores at r10 touch: no pointer reaches them,
    /// neither its own nor a callee's. Programs can't reach the stack by
    /// address (it is the compiler's own; see the language reference's
    /// memory map). `None`: any store or call may write any slot.
    fn step(n: &mut Node, st: &mut State, private: Option<&[i16]>) {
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
                let b = if is_reg_form(i.opc) { st.range(i.src) } else { (imm64(i.imm), bitlen(imm64(i.imm))) };
                let imm = (!is_reg_form(i.opc)).then(|| imm64(i.imm));
                let range = alu_range(op, st.range(i.dst), b, imm);
                st.write(i.dst, Val::Unknown);
                st.ranges[i.dst as usize] = range;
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
                if i.opc == sbpf::LDXDW && i.src == R10 && private.is_none_or(|p| p.contains(&i.off)) {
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
                rebase(st, &mut i.src, &mut i.off);
                n.insn = i;
                accessed(st, i.src, i.off);
                st.write(i.dst, Val::Unknown);
                st.ranges[i.dst as usize] = (0, [32, 16, 8, 64][((i.opc & 0x18) >> 3) as usize]);
            }
            STX => {
                i.src = st.original(i.src);
                i.dst = st.original(i.dst);
                rebase(st, &mut i.dst, &mut i.off);
                n.insn = i;
                accessed(st, i.dst, i.off);
                if i.opc == sbpf::STXDW && i.dst == R10 && private.is_none_or(|p| p.contains(&i.off)) {
                    st.store_slot(i.off, i.src);
                } else if private.is_none() {
                    // It may write anywhere, the stack included.
                    st.slots.clear();
                }
                // Else it writes memory no private slot is in: a pointer's
                // bytes (exposed, which are never tracked) or elsewhere.
            }
            JMP if is_call(&i) => {
                for r in 0..=5 {
                    st.write(r, Val::Unknown);
                }
                // A call may write the stack through a pointer it was given,
                // but only the exposed bytes, which aren't tracked.
                if private.is_none() {
                    st.slots.clear();
                }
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
                    _ => match (!is_reg_form(i.opc)).then(|| by_range(op, st.range(i.dst), imm64(i.imm))).flatten() {
                        Some(true) => n.insn = Insn::new(sbpf::JA, 0, 0, 0, 0),
                        Some(false) => n.dead = true,
                        None => {
                            i.dst = st.original(i.dst);
                            n.insn = i;
                        }
                    },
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

    fn entry_mask(&self, start: usize) -> u16 {
        self.entry_uses.get(&start).copied().unwrap_or(ARGS)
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
        self.entry_uses.clear();
        let ranges = self.ranges(starts);
        let is_start = |t: usize| ranges.iter().any(|&(s, _)| s == t);
        if self.nodes.iter().any(|n| !n.dead && is_call(&n.insn) && n.target.is_some_and(|t| !is_start(t))) {
            return;
        }
        for _ in 0..8 {
            let mut next: std::collections::HashMap<usize, u16> = Default::default();
            let mut next_entry: std::collections::HashMap<usize, u16> = Default::default();
            next.insert(entry, bit(0));
            for &(s, e) in &ranges {
                let slots = self.private_slots(s, e).unwrap_or_default();
                let live_in = self.liveness(s, e, &slots);
                if e > s {
                    next_entry.insert(s, (live_in[0] as u16) & ARGS);
                }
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
            if next == self.exit_uses && next_entry == self.entry_uses {
                return;
            }
            self.exit_uses = next;
            self.entry_uses = next_entry;
        }
    }

    // ------------------------------------------------------- dead code

    /// The private stack slots of a function: those that nothing but its
    /// own doubleword loads and stores at r10 reaches, not a pointer, not a
    /// function it calls. r10 may appear only
    ///
    /// * as the base of a doubleword load or store outside the bytes the
    ///   code generator says pointers can reach (`Output::exposed`): a
    ///   private slot;
    /// * as the base of a load or store of any width inside those bytes;
    /// * copied, `mov rX, r10`, which the code generator does only to make
    ///   a pointer into those bytes (`frame_addr`), and so only in a
    ///   function that has some.
    ///
    /// `None` if it appears otherwise, or a private slot overlaps another,
    /// or there are too many to track: then any store or call may write
    /// any slot.
    fn private_slots(&self, s: usize, e: usize) -> Option<Vec<i16>> {
        let exposed = self.frames.get(&s).map(|v| v.as_slice()).unwrap_or(&[]);
        let within = |off: i16, len: i32| exposed.iter().any(|&(lo, hi)| off as i32 >= lo as i32 && off as i32 + len <= hi as i32);
        let touches = |off: i16, len: i32| exposed.iter().any(|&(lo, hi)| (off as i32) < hi as i32 && (lo as i32) < off as i32 + len);
        let mut slots = Vec::new();
        for n in &self.nodes[s..e] {
            let i = n.insn;
            let width = [4, 2, 1, 8][((i.opc & 0x18) >> 3) as usize];
            let off = match class(i.opc) {
                LDX if i.src == R10 && i.dst != R10 => {
                    if i.opc == sbpf::LDXDW && !touches(i.off, 8) {
                        Some(i.off)
                    } else if within(i.off, width) {
                        None
                    } else {
                        return None;
                    }
                }
                STX if i.dst == R10 && i.src != R10 => {
                    if i.opc == sbpf::STXDW && !touches(i.off, 8) {
                        Some(i.off)
                    } else if within(i.off, width) {
                        None
                    } else {
                        return None;
                    }
                }
                _ if i.opc == sbpf::MOV64_X && i.src == R10 && i.dst != R10 && !exposed.is_empty() => None,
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
                let mut u = if is_exit(&i) {
                    self.exit_mask(s) as u128
                } else if is_call(&i) && i.src == 1 {
                    n.target.map_or(ARGS, |t| self.call_uses(t)) as u128
                } else {
                    uses(n) as u128
                };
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
            0x60 => Some(0xd0),
            0xd0 => Some(0x60),
            0x70 => Some(0xc0),
            0xc0 => Some(0x70),
            _ => None,
        };
        let mut changed = false;
        let mut k = s;
        while k < e {
            // A conditional jump over an unconditional one,
            // `jCC a, b, +1; ja L`, is `jNOT-CC a, b, L`.
            if k + 2 < e {
                let (n0, n1) = (self.nodes[k], self.nodes[k + 1]);
                if is_cond(&n0.insn)
                    && n0.target == Some(k + 2)
                    && is_ja(&n1.insn)
                    && n1.target.is_some_and(|t| t >= s && t < e)
                    && into[k + 1] == 0
                {
                    if let Some(op) = negated(n0.insn.opc & 0xf0) {
                        self.nodes[k].insn.opc = (n0.insn.opc & 0x0f) | op;
                        self.nodes[k].target = n1.target;
                        self.nodes[k + 1].dead = true;
                        changed = true;
                        k += 2;
                        continue;
                    }
                }
            }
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
                // The same, when the bool is still read where the test
                // jumps to (where it is 0): set it to 0 first and to 1 only
                // on the way through, `mov x, 0; jNOT-CC a, b, L; mov x, 1`.
                if shape && cc.is_some() && n3.insn.opc == sbpf::JEQ_K && self.live_out(k + 3, s, e, &live_in) & (1u128 << x) != 0 {
                    let mut j = n1;
                    j.insn.opc = (n1.insn.opc & 0x0f) | cc.unwrap();
                    j.target = n3.target;
                    self.nodes[k].insn.imm = 0;
                    self.nodes[k + 1] = j;
                    self.nodes[k + 2].insn.imm = 1;
                    self.nodes[k + 3].dead = true;
                    changed = true;
                    k += 4;
                    continue;
                }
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
            // A bool made 0 or 1 and then tested against 1,
            // `jeq x, 0, +1; mov x, 1; jeq x, 1, L`, is `jne x, 0, L` when
            // nothing reads x afterwards.
            if k + 2 < e {
                let [n0, n1, n2] = [self.nodes[k], self.nodes[k + 1], self.nodes[k + 2]];
                let x = n0.insn.dst;
                if n0.insn == Insn::new(sbpf::JEQ_K, x, 0, n0.insn.off, 0)
                    && n0.target == Some(k + 2)
                    && n1.insn == Insn::new(sbpf::MOV64_K, x, 0, 0, 1)
                    && n2.insn.opc == sbpf::JEQ_K
                    && n2.insn.dst == x
                    && n2.insn.imm == 1
                    && into[k + 1] == 0
                    && into[k + 2] == 1
                    && self.live_out(k + 2, s, e, &live_in) & (1u128 << x) == 0
                {
                    let mut j = n2;
                    j.insn.opc = sbpf::JNE_K;
                    j.insn.imm = 0;
                    self.nodes[k] = j;
                    self.nodes[k + 1].dead = true;
                    self.nodes[k + 2].dead = true;
                    changed = true;
                    k += 3;
                    continue;
                }
            }
            // An address computed only for the next load or store,
            // `add a, K; ldx d, [a+off]`, goes in its offset,
            // `ldx d, [a+off+K]`: the same address.
            if k + 1 < e {
                let (n0, n1) = (self.nodes[k], self.nodes[k + 1]);
                let a = n0.insn.dst;
                let base = match class(n1.insn.opc) {
                    LDX => Some(n1.insn.src),
                    STX if n1.insn.src != a => Some(n1.insn.dst),
                    _ => None,
                };
                let off = n1.insn.off as i64 + n0.insn.imm as i64;
                let a_dead = (class(n1.insn.opc) == LDX && n1.insn.dst == a)
                    || self.live_out(k + 1, s, e, &live_in) & (1u128 << a) == 0;
                if n0.insn.opc == sbpf::ADD64_K
                    && a != R10
                    && base == Some(a)
                    && i16::try_from(off).is_ok()
                    && into[k + 1] == 0
                    && a_dead
                {
                    self.nodes[k + 1].insn.off = off as i16;
                    self.nodes[k].dead = true;
                    changed = true;
                    k += 2;
                    continue;
                }
            }
            if k + 1 < e {
                let (n0, n1) = (self.nodes[k], self.nodes[k + 1]);
                // `xor x, 1; jeq x, 0, L` is `jeq x, 1, L` (and `jne`
                // likewise) when nothing reads x afterwards: x ^ 1 is 0
                // exactly when x is 1.
                let x = n0.insn.dst;
                if n0.insn == Insn::new(sbpf::XOR64_K, x, 0, 0, 1)
                    && matches!(n1.insn.opc, sbpf::JEQ_K | sbpf::JNE_K)
                    && n1.insn.dst == x
                    && n1.insn.imm == 0
                    && into[k + 1] == 0
                    && self.live_out(k + 1, s, e, &live_in) & (1u128 << x) == 0
                {
                    self.nodes[k + 1].insn.imm = 1;
                    self.nodes[k].dead = true;
                    changed = true;
                    k += 2;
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
        // What is kept per function is keyed by its first node.
        self.seeds = std::mem::take(&mut self.seeds).into_iter().map(|(k, v)| (map[k], v)).collect();
        self.exit_uses = std::mem::take(&mut self.exit_uses).into_iter().map(|(k, v)| (map[k], v)).collect();
        self.entry_uses = std::mem::take(&mut self.entry_uses).into_iter().map(|(k, v)| (map[k], v)).collect();
        // Two functions whose first nodes meet (one had none left) share
        // what either exposes.
        let mut frames: std::collections::HashMap<usize, Vec<(i16, i16)>> = Default::default();
        for (k, v) in std::mem::take(&mut self.frames) {
            frames.entry(map[k]).or_default().extend(v);
        }
        self.frames = frames;
        *entry = map[*entry];
        true
    }
}
