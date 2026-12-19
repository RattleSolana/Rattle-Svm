//! `rattle-svm profile`: where a run of a program spent its compute units,
//! by source line.
//!
//! The run is a register trace, as Solana's VM records one (litesvm writes
//! one per program invocation to `SBF_TRACE_DIR` as a `.regs` file): for
//! each instruction executed, the twelve registers before it, the last of
//! them the instruction's index. Every instruction costs one unit; a
//! syscall costs more, which the trace doesn't record, so it is worked out
//! here from its arguments as the VM does. A few syscalls' cost depends on
//! memory the trace doesn't hold (`sol_log_data`, `sol_sha256`, a call of
//! another program); given the units the VM reported, those get what is
//! left, so the profile adds up to exactly that. Each instruction belongs
//! to the source place of the expression or statement it was compiled
//! from (`Output::lines`); the code a `#[accounts]` struct or the
//! instruction dispatch generates belongs to the attribute that asked for
//! it.

use crate::codegen::Output;
use crate::error::Pos;
use crate::sbpf;

/// One traced step: the registers before the instruction; `[11]` is its index.
pub type Step = [u64; 12];

/// The steps of a `.regs` file: twelve little-endian words each.
pub fn parse_regs(bytes: &[u8]) -> Result<Vec<Step>, String> {
    if bytes.len() % 96 != 0 {
        return Err(format!("a register trace is a multiple of 96 bytes; this is {}", bytes.len()));
    }
    Ok(bytes
        .chunks(96)
        .map(|c| {
            let mut s = [0u64; 12];
            for (k, w) in c.chunks(8).enumerate() {
                s[k] = u64::from_le_bytes(w.try_into().unwrap());
            }
            s
        })
        .collect())
}

/// A syscall and how its cost is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cost {
    /// Known from its arguments.
    Exact(u64),
    /// At least this; the rest depends on memory.
    AtLeast(u64),
}

const SYSCALLS: [&str; 14] = [
    "abort",
    "sol_create_program_address",
    "sol_get_clock_sysvar",
    "sol_get_rent_sysvar",
    "sol_invoke_signed_c",
    "sol_log_",
    "sol_log_64_",
    "sol_log_data",
    "sol_log_pubkey",
    "sol_memcmp_",
    "sol_memcpy_",
    "sol_sha256",
    "sol_try_find_program_address",
    "sol_log_compute_units_",
];

/// The syscall an instruction calls, if it calls one.
fn syscall_of(insn: &sbpf::Insn) -> Option<&'static str> {
    if insn.opc != sbpf::CALL || insn.src != 0 {
        return None;
    }
    SYSCALLS.iter().copied().find(|n| sbpf::syscall_id(n) == insn.imm)
}

/// What a syscall costs beyond its `call` instruction, from the registers
/// it is called with, as the VM's default compute budget prices it.
fn syscall_cost(name: &str, r: &Step) -> Cost {
    const BASE: u64 = 100;
    const MEM_OP: u64 = 10;
    const BYTES_PER_UNIT: u64 = 250;
    match name {
        "sol_log_" => Cost::Exact(BASE.max(r[2])),
        "sol_log_64_" | "sol_log_pubkey" | "sol_log_compute_units_" => Cost::Exact(BASE),
        "sol_memcpy_" | "sol_memcmp_" => Cost::Exact(MEM_OP.max(r[3] / BYTES_PER_UNIT)),
        "sol_create_program_address" => Cost::Exact(1500),
        // The sysvar's size on top of the base.
        "sol_get_clock_sysvar" => Cost::Exact(BASE + 40),
        "sol_get_rent_sysvar" => Cost::Exact(BASE + 17),
        "abort" => Cost::Exact(0),
        // Its fields' bytes are in memory.
        "sol_log_data" => Cost::AtLeast(BASE + BASE * r[2]),
        "sol_sha256" => Cost::AtLeast(85),
        // Each bump tried costs as much again.
        "sol_try_find_program_address" => Cost::AtLeast(1500),
        // The called program's units, and the accounts' data, on top.
        _ => Cost::AtLeast(1000),
    }
}

/// Where a run spent its units.
#[derive(Clone, Debug)]
pub struct Profile {
    /// Units for each instruction of the program, by index.
    pub per_insn: Vec<u64>,
    /// How many times each instruction ran.
    pub runs: Vec<u64>,
    /// Instructions executed.
    pub steps: u64,
    /// Units in all.
    pub total: u64,
    /// Whether some syscalls' share is an estimate (several of those whose
    /// cost depends on memory, or no reported total to settle them).
    pub estimated: bool,
}

/// Adds up a trace of `out`'s program. `reported`, the units the VM
/// reported for the run, settles the syscalls whose cost the trace can't
/// tell; it must be at least what the trace accounts for.
pub fn profile(out: &Output, trace: &[Step], reported: Option<u64>) -> Result<Profile, String> {
    let n = out.text.len();
    let mut per_insn = vec![0u64; n];
    let mut runs = vec![0u64; n];
    // The calls whose cost isn't known exactly: their instruction, their
    // least cost.
    let mut open: Vec<(usize, u64)> = Vec::new();
    for step in trace {
        let pc = step[11] as usize;
        let Some(insn) = out.text.get(pc) else {
            return Err(format!("the trace runs instruction {pc}, past the program's {n}: is it a trace of this program, built with the same options?"));
        };
        per_insn[pc] += 1;
        runs[pc] += 1;
        if let Some(name) = syscall_of(insn) {
            match syscall_cost(name, step) {
                Cost::Exact(c) => per_insn[pc] += c,
                Cost::AtLeast(c) => {
                    per_insn[pc] += c;
                    open.push((pc, c));
                }
            }
        }
    }
    let counted: u64 = per_insn.iter().sum();
    let mut estimated = !open.is_empty() && reported.is_none();
    if let Some(total) = reported {
        if total < counted {
            return Err(format!("the VM reported {total} units, fewer than the {counted} this trace accounts for: is it this program's trace?"));
        }
        let rest = total - counted;
        if rest > 0 {
            if open.is_empty() {
                return Err(format!(
                    "the VM reported {total} units, {rest} more than this trace accounts for; a trace holds one program invocation: did the run call the program more than once?"
                ));
            }
            // Shared in proportion to each call's least cost.
            estimated |= open.len() > 1;
            let weight: u64 = open.iter().map(|o| o.1).sum();
            let mut given = 0;
            for (k, (pc, c)) in open.iter().enumerate() {
                let share = if k + 1 == open.len() { rest - given } else { rest * c / weight.max(1) };
                per_insn[*pc] += share;
                given += share;
            }
        }
    }
    let total = per_insn.iter().sum();
    Ok(Profile { per_insn, runs, steps: trace.len() as u64, total, estimated })
}

/// The units of a profile by source place: (file, line) → units.
fn by_line(out: &Output, p: &Profile) -> std::collections::BTreeMap<(u32, u32), u64> {
    let mut m = std::collections::BTreeMap::new();
    for (pc, &cu) in p.per_insn.iter().enumerate() {
        if cu == 0 {
            continue;
        }
        let pos = out.lines.get(pc).copied().unwrap_or_default();
        *m.entry((pos.file, pos.line)).or_insert(0) += cu;
    }
    m
}

/// The units each function spent in its own instructions.
fn by_function(out: &Output, p: &Profile) -> Vec<(String, u64)> {
    let mut starts: Vec<(usize, &str)> = out.functions.iter().map(|(n, s)| (*s, n.as_str())).collect();
    starts.sort();
    let mut out_list = Vec::new();
    for (k, (s, name)) in starts.iter().enumerate() {
        let e = starts.get(k + 1).map(|x| x.0).unwrap_or(p.per_insn.len());
        let cu: u64 = p.per_insn[*s..e.min(p.per_insn.len())].iter().sum();
        if cu > 0 {
            out_list.push((name.to_string(), cu));
        }
    }
    out_list.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    out_list
}

/// The profile as text: a summary, the `top` costliest lines, the
/// functions, and each file that spent units, annotated line by line.
/// `names` and `sources` are the program's files, by `Pos::file`.
pub fn report(out: &Output, p: &Profile, names: &[String], sources: &[String], top: usize) -> String {
    let approx = if p.estimated { "~" } else { "" };
    let syscalls = p.total - p.steps;
    let mut s = format!(
        "{approx}{} compute units: {} instructions executed, {approx}{syscalls} in syscalls\n",
        p.total, p.steps
    );
    let lines = by_line(out, p);
    let text = |file: u32, line: u32| -> String {
        if line == 0 {
            return String::new();
        }
        sources.get(file as usize).and_then(|src| src.lines().nth(line.saturating_sub(1) as usize)).unwrap_or("").trim().to_string()
    };
    let place = |file: u32, line: u32| -> String {
        if line == 0 {
            return "(runtime helpers)".to_string();
        }
        let name = names.get(file as usize).map(String::as_str).unwrap_or("?");
        let name = name.rsplit('/').next().unwrap_or(name);
        format!("{name}:{line}")
    };
    let mut ranked: Vec<(&(u32, u32), &u64)> = lines.iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    s.push_str(&format!("\nTop {} lines\n\n{:>8} {:>6}  {:<22} source\n", top.min(ranked.len()), "units", "%", "line"));
    for ((file, line), cu) in ranked.iter().take(top) {
        let pct = **cu as f64 * 100.0 / p.total.max(1) as f64;
        s.push_str(&format!("{:>8} {:>5.1}%  {:<22} {}\n", cu, pct, place(*file, *line), text(*file, *line)));
    }
    s.push_str(&format!("\nFunctions (own instructions)\n\n{:>8} {:>6}  function\n", "units", "%"));
    for (name, cu) in by_function(out, p) {
        let pct = cu as f64 * 100.0 / p.total.max(1) as f64;
        s.push_str(&format!("{cu:>8} {pct:>5.1}%  {name}\n"));
    }
    let files: std::collections::BTreeSet<u32> = lines.keys().map(|k| k.0).collect();
    for file in files {
        let name = names.get(file as usize).map(String::as_str).unwrap_or("?");
        s.push_str(&format!("\n{name}\n\n"));
        let Some(src) = sources.get(file as usize) else { continue };
        for (k, l) in src.lines().enumerate() {
            match lines.get(&(file, k as u32 + 1)) {
                Some(cu) => s.push_str(&format!("{cu:>8} {:>4} | {l}\n", k + 1)),
                None => s.push_str(&format!("{:>8} {:>4} | {l}\n", "", k + 1)),
            }
        }
    }
    s
}

/// The program's instructions, each with how many times it ran and its
/// units, and its source place: `--asm`.
pub fn report_asm(out: &Output, p: &Profile) -> String {
    let mut s = format!("{:>6} {:>7}  {:>5}  instruction\n", "runs", "units", "pc");
    for (pc, insn) in out.text.iter().enumerate() {
        if let Some((name, _)) = out.functions.iter().find(|(_, start)| *start == pc) {
            s.push_str(&format!("\n{name}:\n"));
        }
        if pc > 0 && out.text[pc - 1].opc == sbpf::LDDW {
            continue;
        }
        let at = out.lines.get(pc).map(|l| format!("{}:{}", l.line, l.col)).unwrap_or_default();
        let (runs, cu) = (p.runs[pc], p.per_insn[pc]);
        let (runs, cu) = if runs == 0 { (String::new(), String::new()) } else { (runs.to_string(), cu.to_string()) };
        s.push_str(&format!("{runs:>6} {cu:>7}  {pc:5}  {:<40} ; {at}\n", crate::asm::mnemonic(insn)));
    }
    s
}

/// The source place of instruction `pc`, for tools.
pub fn place_of(out: &Output, pc: usize) -> Option<Pos> {
    out.lines.get(pc).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hand_made_trace() {
        let src = "use sol::*;\n#[entrypoint]\nfn main(input: u64) -> u64 {\n    let x = input + 1;\n    log(\"hi\");\n    0\n}\n";
        let out = crate::compile_with(src, crate::Options { optimize: false }).unwrap();
        assert_eq!(out.lines.len(), out.text.len());
        // Every instruction once, straight through, as if no jumps.
        let trace: Vec<Step> = (0..out.text.len())
            .map(|pc| {
                let mut s = [0u64; 12];
                s[2] = 2;
                s[11] = pc as u64;
                s
            })
            .collect();
        let p = profile(&out, &trace, None).unwrap();
        let logs = out.text.iter().filter(|i| syscall_of(i) == Some("sol_log_")).count() as u64;
        assert!(logs >= 1);
        assert_eq!(p.total, out.text.len() as u64 + 100 * logs);
        assert!(!p.estimated);
        let r = report(&out, &p, &["main.rt".into()], &[src.into()], 5);
        assert!(r.contains("main.rt:5"), "{r}");
        assert!(profile(&out, &trace, Some(1)).is_err());
        let mut bad = trace.clone();
        bad[0][11] = 99_999;
        assert!(profile(&out, &bad, None).is_err());
    }
}
