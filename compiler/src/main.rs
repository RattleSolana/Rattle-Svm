//! `rattlec build program.rt -o program.so [--emit-asm] [--no-opt]`
//!
//! Files that `program.rt` loads with `mod` are read from disk, relative to
//! the file that declares them.

use std::process::ExitCode;

fn usage() -> ExitCode {
    eprintln!("usage: rattlec build <input.rt> [-o <output.so>] [--emit-asm] [--no-opt] [--strict|--require-proofs [--deny-assumptions]] [--idl <output.json>]");
    eprintln!("                        [--idl-format rattle|anchor] [--address <program id>]");
    eprintln!("                        --strict rejects warnings, including unchecked proof annotations");
    eprintln!("                        --require-proofs checks all source contracts with Z3 and rejects other warnings");
    eprintln!("                        --deny-assumptions also rejects calls to `requires` functions from unproved code");
    eprintln!("       rattlec prove <input.rt> [--function module::name] [--emit-smt2 Proof.smt2]");
    eprintln!("                        check pure source contracts with Z3");
    eprintln!("       rattlec annotate <input.rt> [log]   explain a program log (read from stdin without a file)");
    eprintln!("       rattlec fmt [--check] <file.rt>..   format files in place (--check: list those that aren't)");
    eprintln!("       rattlec profile <input.rt> <trace.regs> [--cu <units>] [--top <n>] [--asm] [--no-opt]");
    eprintln!("                                              compute units by source line, from a register trace");
    eprintln!("       rattlec lsp                         a language server, on standard input and output");
    eprintln!("       rattlec --version                   print the compiler version");
    ExitCode::from(2)
}

pub fn main() -> ExitCode {
    // The compiler walks the syntax tree recursively, and nesting may go 256
    // levels deep; a debug build needs more than the main thread's stack
    // for that on some platforms. 64 MiB is reserved, not used.
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(run)
        .expect("start the compiler thread")
        .join()
        .unwrap_or(ExitCode::FAILURE)
}

fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.as_slice(), [arg] if arg == "--version" || arg == "-V") {
        println!("rattlec {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if args.first().map(String::as_str) == Some("prove") {
        return prove(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("annotate") {
        return annotate(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("lsp") {
        let code = rattlec::lsp::serve(&mut std::io::stdin().lock(), &mut std::io::stdout().lock());
        return ExitCode::from(code as u8);
    }
    if args.first().map(String::as_str) == Some("profile") {
        return profile(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("fmt") {
        return fmt(&args[1..]);
    }
    if args.first().map(String::as_str) != Some("build") || args.len() < 2 {
        return usage();
    }
    let input = &args[1];
    let mut output = None;
    let mut emit_asm = false;
    let mut policy = rattlec::WarningPolicy::Warn;
    let mut idl = None;
    let mut anchor = false;
    let mut address: Option<String> = None;
    let mut deny_assumptions = false;
    let mut options = rattlec::Options::default();
    let mut i = 2;
    while i < args.len() {
        // A missing value must never consume a build-policy switch.
        let has_value = args.get(i + 1).is_some_and(|v| !v.is_empty() && !v.starts_with("--"));
        match args[i].as_str() {
            "-o" if has_value => {
                output = Some(args[i + 1].clone());
                i += 1;
            }
            "--emit-asm" => emit_asm = true,
            "--deny-assumptions" if !deny_assumptions => deny_assumptions = true,
            "--strict" if policy == rattlec::WarningPolicy::Warn => policy = rattlec::WarningPolicy::Deny,
            "--require-proofs" if policy == rattlec::WarningPolicy::Warn => policy = rattlec::WarningPolicy::RequireProofs,
            "--idl" if has_value => {
                idl = Some(args[i + 1].clone());
                i += 1;
            }
            "--no-opt" => options.optimize = false,
            "--idl-format" if i + 1 < args.len() && matches!(args[i + 1].as_str(), "rattle" | "anchor") => {
                anchor = args[i + 1] == "anchor";
                i += 1;
            }
            "--address" if has_value => {
                address = Some(args[i + 1].clone());
                i += 1;
            }
            _ => return usage(),
        }
        i += 1;
    }
    if deny_assumptions && policy != rattlec::WarningPolicy::RequireProofs {
        eprintln!("rattlec: --deny-assumptions needs --require-proofs");
        return ExitCode::from(2);
    }
    let output = output.unwrap_or_else(|| {
        let stem = input.strip_suffix(".rt").unwrap_or(input);
        format!("{stem}.so")
    });
    let src = match std::fs::read_to_string(input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("rattlec: can't read {input}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut read = |name: &str| std::fs::read_to_string(name).ok();
    let mut build = match rattlec::build_files(input, &src, &mut read, options, policy) {
        Ok(o) => o,
        Err(mut e) => {
            // Name the file, as `examples/x.rt:3:5: ...`.
            e.file.get_or_insert_with(|| input.to_string());
            for m in &mut e.more {
                m.file.get_or_insert_with(|| input.to_string());
            }
            eprintln!("{}", e.render());
            return ExitCode::FAILURE;
        }
    };
    let out = &build.output;
    if let Some(proof) = &build.proof {
        match proof.render(None) {
            Ok(text) => eprint!("{text}"),
            Err(err) => {
                eprintln!("rattlec: {err}");
                return ExitCode::FAILURE;
            }
        }
        if deny_assumptions && !proof.assumptions.is_empty() {
            eprintln!(
                "rattlec: --deny-assumptions rejected {} unproved call site(s); nothing was written",
                proof.assumptions.len()
            );
            return ExitCode::FAILURE;
        }
    }
    for w in &mut build.warnings {
        w.file.get_or_insert_with(|| input.to_string());
        eprintln!("warning: {}", w.render());
    }
    if emit_asm {
        print!("{}", rattlec::asm::listing_with_lines(out));
    }
    let bytes = rattlec::elf::write(out);
    if let Err(e) = std::fs::write(&output, &bytes) {
        eprintln!("rattlec: can't write {output}: {e}");
        return ExitCode::FAILURE;
    }
    eprintln!("rattlec: wrote {output} ({} instructions, {} bytes)", out.text.len(), bytes.len());
    if let Some(path) = idl {
        let name = std::path::Path::new(input).file_stem().and_then(|s| s.to_str()).unwrap_or("program");
        let json = build.idl(name);
        let json = if anchor {
            let addr = address.clone().unwrap_or_else(|| {
                eprintln!("rattlec: no --address given; the Anchor IDL names the system program's address in its place");
                "11111111111111111111111111111111".to_string()
            });
            match rattlec::anchor_idl::from_idl(&json, &addr, "0.1.0") {
                Ok(j) => j,
                Err(e) => {
                    eprintln!("rattlec: {e}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            json
        };
        if let Err(e) = std::fs::write(&path, json) {
            eprintln!("rattlec: can't write {path}: {e}");
            return ExitCode::FAILURE;
        }
        eprintln!("rattlec: wrote {path}");
    }
    ExitCode::SUCCESS
}

fn prove(args: &[String]) -> ExitCode {
    let Some((input, flags)) = args.split_first() else { return usage() };
    let Some(options) = rattlec::prove::Flags::parse(flags) else { return usage() };
    let src = match std::fs::read_to_string(input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("rattlec: can't read {input}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut read = |name: &str| std::fs::read_to_string(name).ok();
    match rattlec::prove::prove_files(input, &src, &mut read, options.function)
        .map_err(|mut e| {
            e.file.get_or_insert_with(|| input.to_string());
            e.render()
        })
        .and_then(|r| r.render(options.emit_smt2)) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

/// `rattlec annotate <input.rt> [log]`: the log (a file, or standard
/// input) with what its panics, error codes and faults mean.
fn annotate(args: &[String]) -> ExitCode {
    let Some(input) = args.first() else { return usage() };
    let src = match std::fs::read_to_string(input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("rattlec: can't read {input}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let log = match args.get(1) {
        Some(path) => std::fs::read_to_string(path),
        None => std::io::read_to_string(std::io::stdin()),
    };
    let log = match log {
        Ok(l) => l,
        Err(e) => {
            eprintln!("rattlec: can't read the log: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut read = |name: &str| std::fs::read_to_string(name).ok();
    match rattlec::annotate_files(input, &src, &mut read, &log) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(mut e) => {
            e.file.get_or_insert_with(|| input.to_string());
            eprintln!("{}", e.render());
            ExitCode::FAILURE
        }
    }
}

/// `rattlec fmt [--check] <file.rt>..`: formats each file in place, or
/// with `--check` lists the files that aren't formatted and fails.
fn fmt(args: &[String]) -> ExitCode {
    let check = args.iter().any(|a| a == "--check");
    let files: Vec<&String> = args.iter().filter(|a| *a != "--check").collect();
    if files.is_empty() {
        return usage();
    }
    let mut unformatted = false;
    for path in files {
        let src = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("rattlec: can't read {path}: {e}");
                return ExitCode::FAILURE;
            }
        };
        let Some(out) = rattlec::fmt::format(&src) else {
            eprintln!("rattlec: {path}: an unterminated string or comment; not formatted");
            return ExitCode::FAILURE;
        };
        if out == src {
            continue;
        }
        if check {
            println!("{path}");
            unformatted = true;
        } else if let Err(e) = std::fs::write(path, out) {
            eprintln!("rattlec: can't write {path}: {e}");
            return ExitCode::FAILURE;
        }
    }
    if unformatted { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// `rattlec profile <input.rt> <trace.regs> [--cu N] [--top N] [--no-opt]`:
/// where a run spent its compute units, by source line.
fn profile(args: &[String]) -> ExitCode {
    let (Some(input), Some(trace_path)) = (args.first(), args.get(1)) else { return usage() };
    let mut options = rattlec::Options::default();
    let (mut reported, mut top, mut asm) = (None, 15, false);
    let mut i = 2;
    while i < args.len() {
        match (args[i].as_str(), args.get(i + 1).and_then(|v| v.parse::<u64>().ok())) {
            ("--cu", Some(v)) => reported = Some(v),
            ("--top", Some(v)) => top = v as usize,
            ("--asm", _) => {
                asm = true;
                i += 1;
                continue;
            }
            ("--no-opt", _) => {
                options.optimize = false;
                i += 1;
                continue;
            }
            _ => return usage(),
        }
        i += 2;
    }
    let src = match std::fs::read_to_string(input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("rattlec: can't read {input}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let trace = match std::fs::read(trace_path).map_err(|e| e.to_string()).and_then(|b| rattlec::profile::parse_regs(&b)) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("rattlec: {trace_path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut read = |name: &str| std::fs::read_to_string(name).ok();
    match rattlec::profile_files(input, &src, &mut read, options, &trace, reported, top, asm) {
        Ok((text, _)) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("rattlec: {e}");
            ExitCode::FAILURE
        }
    }
}
