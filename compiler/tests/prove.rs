//! End-to-end proof checks. Only the solver tests need a Z3 installation.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("rattlec-proof-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn run(&self, src: &str, args: &[&str]) -> Output {
        fs::write(self.0.join("main.rt"), src).unwrap();
        Command::new(env!("CARGO_BIN_EXE_rattlec"))
            .current_dir(&self.0)
            .args(["prove", "main.rt"])
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn unsupported_proofs_are_not_successes() {
    let f = Fixture::new("unsupported");
    for (src, why) in [
        ("fn entrypoint() -> u64 { 0 }", "no proof obligations"),
        (
            "fn entrypoint() -> u64 ensures { missing ≡ 0 } { 0 }",
            "missing",
        ),
        (
            "fn entrypoint() -> u64 requires { result > 0 } { 0 }",
            "result",
        ),
        ("fn entrypoint() -> u64 ensures { 4 } { 0 }", "proposition"),
        (
            "fn entrypoint() -> u64 ensures { true } { prove! { false }; 0 }",
            "prove!",
        ),
        (
            "ghost { anything }; fn entrypoint() -> u64 ensures { true } { 0 }",
            "ghost",
        ),
        (
            "#[partial] fn entrypoint() -> u64 ensures { true } { 0 }",
            "partial",
        ),
        (
            "fn entrypoint(x: u64) -> u64 ensures { result ≡ 0 } { sol::load_u64(x) }",
            "unsupported",
        ),
    ] {
        let out = f.run(src, &["--emit-smt2", "Proof.smt2"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains(why), "{src}: {err}");
        assert!(!f.0.join("Proof.smt2").exists());
    }
}

#[test]
#[ignore = "needs Z3"]
fn proves_only_the_selected_unlock_helper() {
    let f = Fixture::new("unlock");
    let src = include_str!("../../examples/unlock.rt");
    let out = f.run(src, &["--function", "opens", "--emit-smt2", "Proof.smt2"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("opens") && stdout.contains("ensures") && stdout.contains("outside"),
        "{stdout}"
    );
    let proof = fs::read_to_string(f.0.join("Proof.smt2")).unwrap();
    assert!(
        proof.contains("(check-sat)") && proof.contains("(get-value") && proof.contains("(exit)")
    );
    let full = f.run(src, &[]);
    assert!(!full.status.success());
    assert!(String::from_utf8_lossy(&full.stderr).contains("entrypoint"));
}

#[test]
fn rejects_bad_contracts_before_calling_the_solver() {
    let f = Fixture::new("clauses");
    for (clause, why) in [
        ("ensures { true false }", "unexpected token"),
        ("ensures { result ≤ 2 ^ 65 }", "power"),
        ("ensures { result ≤ 18446744073709551617 }", "literal"),
        ("ensures { true + x ≡ x }", "operand types"),
        ("ensures { x ∧ true }", "operand types"),
        ("ensures { result = 0 }", "unexpected token"),
        ("ensures { result == x / 0 }", "unexpected token"),
        (
            "ensures { true } ensures bad { true ; false }",
            "unexpected token",
        ),
        ("ensures { true } ensures more { x < }", "expression"),
        ("ensures { by trivial }", "by"),
        ("ensures { (true }", "expected"),
        ("ensures { }", "expression"),
    ] {
        let src = format!("fn entrypoint(x: u64) -> u64\n    {clause}\n{{ x }}");
        let out = f.run(&src, &["--emit-smt2", "ShouldNotExist.smt2"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains(why) && err.contains("main.rt:2:"),
            "{clause}: {err}"
        );
        assert!(!f.0.join("ShouldNotExist.smt2").exists());
    }
}

#[test]
fn requires_an_explicit_unambiguous_scope() {
    let f = Fixture::new("scope");
    let src = "fn entrypoint() -> u64 ensures { true } { 0 }";
    for args in [
        vec!["--function", "missing"],
        vec!["--function", "entrypoint", "--function", "entrypoint"],
        vec!["--function", "--emit-smt2"],
        vec!["--emit-smt2"],
        vec!["--emit-smt2", "a", "--emit-smt2", "b"],
        vec!["--strict"],
        vec!["--no-opt"],
    ] {
        let out = f.run(src, &args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success()
                && (err.contains("no proof obligations") || err.contains("usage:")),
            "{args:?}: {err}"
        );
    }
    for other in [
        "#![total]",
        "#![targets(sbf)]",
        "#[accounts] struct Unused { a: Account }",
        "fn ignored() -> u64 { prove! { true }; 0 }",
    ] {
        let out = f.run(&format!("{other}\n{src}"), &["--function", "entrypoint"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains("unsupported"),
            "{other}: {err}"
        );
    }
}

#[test]
#[ignore = "needs Z3"]
fn checks_all_paths_and_named_postconditions() {
    let f = Fixture::new("positive");
    let src = r#"
        #[total]
        fn add(x: u64, y: u64) -> u64
            requires bound { x + y < 2 ^ 64 }
            ensures sum { result ≡ x + y }
            ensures monotone { result ≥ x ∧ result ≥ y }
        { let sum: u64 = x + y; sum }
        fn sub(x: u64, y: u64) -> u64
            ensures bounded { result ≤ x }
            ensures exact { y ≤ x → result == x - y }
        { if y > x { 0 } else { x - y } }
        fn test(x: u64) -> bool
            ensures { result ↔ (x > 0) }
        { x > 0 && x - 1 < x }
        fn guard(x: u64, safe: bool) -> bool
            requires { safe ∨ x ≠ 0 }
            ensures { result }
        { safe || x - 1 < x }
        fn constant() -> u64 ensures { result == 3 } { 3 }
        fn entrypoint() -> u64 { 0 }
    "#;
    let out = f.run(src, &["--emit-smt2", "RattleProof.smt2"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("17 source obligations") && stdout.contains("ensures monotone"),
        "{stdout}"
    );
    let script = fs::read_to_string(f.0.join("RattleProof.smt2")).unwrap();
    assert_eq!(script.matches("(check-sat)").count(), 17);
    let elf = rattlec::compile(src).unwrap();
    let hash = rattlec::sha256::digest(&elf)
        .iter()
        .map(|n| format!("{n:02x}"))
        .collect::<String>();
    assert!(stdout.contains(&hash) && script.contains(&hash));
}

#[test]
#[ignore = "needs Z3"]
fn failures_are_located_and_emit_nothing() {
    let f = Fixture::new("negative");
    for (contract, body, why) in [
        ("ensures wrong { result ≡ x }", "0", "ensures wrong"),
        (
            "ensures { result ≡ x } ensures wrong { false }",
            "x",
            "ensures wrong",
        ),
        ("ensures { result ≡ x + 1 }", "x + 1", "arithmetic"),
        (
            "ensures { result ≡ 0 }",
            "let unused = x - 1; 0",
            "arithmetic",
        ),
        ("ensures { true }", "1 / x", "arithmetic"),
    ] {
        let src = format!("fn entrypoint(x: u64) -> u64\n    {contract}\n{{ {body} }}");
        let out = f.run(&src, &["--emit-smt2", "Failure.smt2"]);
        let err = String::from_utf8_lossy(&out.stderr);
        let line = if why == "arithmetic" {
            "main.rt:1:"
        } else {
            "main.rt:2:"
        };
        assert!(
            !out.status.success()
                && err.contains("unproved entrypoint")
                && err.contains(why)
                && err.contains(line),
            "{contract} {body}: {err}"
        );
        assert!(out.stdout.is_empty() && !f.0.join("Failure.smt2").exists());
    }
}

#[test]
#[ignore = "needs Z3"]
fn proves_called_preconditions_only_on_reached_paths() {
    let f = Fixture::new("call");
    fs::write(
        f.0.join("ops.rt"),
        r#"
        const LIMIT: u64 = 10;
        pub fn small(x: u64) -> u64
            requires in_range { x ≤ LIMIT }
            ensures exact { result == x }
        { x }
        pub fn other() -> u64 ensures { false } { 0 }
    "#,
    )
    .unwrap();
    let src = r#"mod ops;
        fn entrypoint(x: u64) -> u64
            ensures { result ≤ 10 }
        { relay(x) }
        fn relay(x: u64) -> u64 { limit(x) }
        #[never_panics]
        fn limit(x: u64) -> u64 {
            if x > 10 { 10 } else { ops::small(x) }
        }
    "#;
    let args = ["--function", "entrypoint", "--emit-smt2", "Checked.smt2"];
    let out = f.run(src, &args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("proved ops::small")
            && stdout.contains("proved limit")
            && stdout.contains("outside selected scope: ops::other")
            && stdout.contains("call sites only: relay"),
        "{stdout}"
    );
    let proof = fs::read_to_string(f.0.join("Checked.smt2")).unwrap();
    assert!(proof.contains("ops::small") && proof.contains("ops::other"));
    // The callee always returns x. Only its precondition rules out x == 11.
    let bad = src
        .replace("x > 10", "x > 11")
        .replace("result ≤ 10", "result ≤ 11");
    let out = f.run(&bad, &args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success()
            && err.contains("unproved limit")
            && err.contains("callee")
            && err.contains("x = 11"),
        "{err}"
    );
    assert_eq!(fs::read_to_string(f.0.join("Checked.smt2")).unwrap(), proof);
    let out = f.run(src, &args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && err.contains("cannot create proof file"),
        "{err}"
    );
    assert_eq!(fs::read_to_string(f.0.join("Checked.smt2")).unwrap(), proof);
}

#[test]
fn rejects_recursive_calls() {
    let f = Fixture::new("recursion");
    for (src, why) in [
        ("#[total] fn f(x: u64) -> u64 { f(x) }", "recursive"),
        (
            "#[total] fn f(x: u64) -> u64 { g(x) } #[total] fn g(x: u64) -> u64 { f(x) }",
            "recursive",
        ),
    ] {
        let out = f.run(
            &format!("{src} fn entrypoint() -> u64 {{ 0 }}"),
            &["--function", "f"],
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains(why), "{src}: {err}");
    }
}

#[test]
#[ignore = "needs Z3"]
fn capacity_example_uses_the_callee_only_in_its_domain() {
    let f = Fixture::new("example");
    let src = fs::read_to_string("../examples/capacity.rt").unwrap();
    let out = f.run(&src, &["--emit-smt2", "Capacity.smt2"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("proved remaining")
            && stdout.contains("proved free_slots")
            && stdout.contains("callee preconditions")
            && !stdout.contains("outside selected scope"),
        "{stdout}"
    );
    let script = fs::read_to_string(f.0.join("Capacity.smt2")).unwrap();
    let digest = rattlec::sha256::digest(src.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    assert!(script.contains(&digest));
    let bad = src.replace("if used > capacity", "if used < capacity");
    assert_ne!(src, bad);
    let out = f.run(&bad, &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && err.contains("unproved free_slots"),
        "{err}"
    );
}

#[test]
#[ignore = "needs Z3"]
fn an_unannotated_callee_is_checked_at_its_call_sites() {
    let f = Fixture::new("internal");
    let guarded = "fn dec(x: u64) -> u64 { x - 1 }
        #[total] fn entrypoint(x: u64) -> u64 { if x == 0 { 0 } else { dec(x) } }";
    let out = f.run(guarded, &[]);
    let msg = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && msg.contains("call sites only: dec") && !msg.contains("proved dec"),
        "{msg} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = f.run(&guarded.replace("x == 0", "x == 1"), &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && err.contains("unproved entrypoint"),
        "{err}"
    );
    let out = f.run(guarded, &["--function", "dec"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && err.contains("no proof obligations"),
        "{err}"
    );
}

#[test]
#[ignore = "needs Z3"]
fn arithmetic_boolean_and_boundary_contracts() {
    let f = Fixture::new("operators");
    let src = r#"#[total]
fn twice(x: u64) -> u64
    requires { x < 2 ^ 63 }
    ensures { result == x · 2 }
{ x * 2 }

fn halve(x: u64) -> u64
    ensures { result ≤ x }
    ensures { result * 2 ≤ x }
{ x / 2 }

fn parity(x: u64) -> u64
    ensures { result < 2 }
{ x % 2 }

fn invert(a: bool, b: bool) -> bool
    ensures { result ≡ (¬a ∧ b) }
{ !a && b }

fn choose(x: u64, y: u64, p: bool) -> u64
    requires { p ∧ y ≠ 0 }
    ensures { result ≡ x }
{ if p { let z = x; z } else { x / y } }

fn identity(x: u64) -> u64 requires { x ≥ u64::MAX - 1 } ensures { result == 0 }
{ if x == u64::MAX { 0 } else { u64::MAX - x - 1 } }

fn entrypoint() -> u64 ensures { result == 0 } { 0 }
"#;
    let out = f.run(src, &[]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("22 source obligations")
            && (stdout.contains("x = 18446744073709551615")
                || stdout.contains("x = 18446744073709551614")),
        "{stdout}"
    );
}

#[test]
fn a_missing_toolchain_cannot_report_success_or_write_output() {
    let f = Fixture::new("toolchain");
    fs::write(
        f.0.join("main.rt"),
        "fn entrypoint() -> u64 ensures { true } { 0 }",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rattlec"))
        .current_dir(&f.0)
        .env("PATH", &f.0)
        .env("TMPDIR", &f.0)
        .args(["prove", "main.rt", "--emit-smt2", "Absent.smt2"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && err.contains("Z3") && out.stdout.is_empty(),
        "{err}"
    );
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 1);
}

#[test]
#[ignore = "needs Z3"]
fn proof_and_elf_use_one_snapshot_including_contracts() {
    let root = "mod helpers; fn entrypoint(x: u64) -> u64 { helpers::same(x) }";
    let first = r#"/// The compiler must never copy this comment into the solver input.
        pub fn same(x: u64) -> u64
        ensures equal { result == x }
        { x }"#;
    let second = first.replace("result == x", "result <= x");
    let check = |path: &str, src: &str| {
        let mut reads = Vec::new();
        let report = rattlec::prove::prove_files(
            path,
            root,
            &mut |name| {
                reads.push(name.to_owned());
                Some(src.to_owned())
            },
            None,
        )
        .unwrap();
        assert_eq!(reads.len(), 1);
        assert!(reads[0].ends_with("helpers.rt"));
        assert!(!report.smt2.contains(path));
        assert!(!report.smt2.contains("copy this comment"));
        assert!(report.smt2.contains("Input 1 SHA-256"));
        let digest = rattlec::sha256::digest(report.smt2.as_bytes())
            .iter()
            .map(|n| format!("{n:02x}"))
            .collect::<String>();
        assert!(report.render(None).unwrap().contains(&digest));
        report
    };
    let initial = check("one/main.rt", first);
    let copy = check("two/main.rt", first);
    assert_eq!(initial.smt2, copy.smt2);
    let changed = check("one/main.rt", &second);
    assert_eq!(initial.elf_sha256, changed.elf_sha256);
    assert_ne!(initial.smt2, changed.smt2);
    let fingerprint = |s: &str| {
        s.lines()
            .find(|l| l.starts_with("; Input 1 SHA-256"))
            .unwrap()
            .to_owned()
    };
    assert_ne!(fingerprint(&initial.smt2), fingerprint(&changed.smt2));
}

#[test]
fn rejects_unsupported_code_even_when_the_postcondition_is_true() {
    let f = Fixture::new("subset");
    for (decl, reason) in [
        (
            "fn foo(x: u64) -> u64 ensures { true } { let mut y = x; y }",
            "mutable",
        ),
        (
            "fn foo(x: u64) -> u64 ensures { true } { let y = x as u32; x }",
            "expression",
        ),
        (
            "fn foo(x: u64) -> u64 ensures { true } { if x == 0 { return 0; } x }",
            "statement",
        ),
        (
            "fn foo(x: u64) -> u64 ensures { true } { x | 1 }",
            "operator",
        ),
        (
            "fn foo(x: u64) -> u64 ensures { true } { while false {} x }",
            "statement",
        ),
        ("fn foo(x: u128) -> u128 ensures { true } { x }", "u128"),
        (
            "fn foo(result: u64) -> u64 ensures { true } { result }",
            "ambiguous",
        ),
    ] {
        let out = f.run(&format!("{decl} fn entrypoint() -> u64 {{ 0 }}"), &[]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains("unsupported") && err.contains(reason),
            "{decl}: {err}"
        );
    }
}

#[test]
#[ignore = "needs Z3"]
fn proves_nonempty_domains_and_refuses_vacuous_claims() {
    let f = Fixture::new("witness");
    for clause in [
        "requires { x > 5 ∧ x < 4 }",
        "requires { false }",
        "requires { x == 0 } requires { x != 0 }",
        "requires { x > u64::MAX }",
    ] {
        let src =
            format!("fn entrypoint(x: u64) -> u64\n    {clause}\n    ensures {{ false }}\n{{ x }}");
        let out = f.run(&src, &["--emit-smt2", "Bad.smt2"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains("no witness") && err.contains("main.rt:2:"),
            "{src}: {err}"
        );
        assert!(out.stdout.is_empty() && !f.0.join("Bad.smt2").exists());
    }
    let src = "fn entrypoint(x: u64) -> u64 requires { x * 2 ≡ 42 } ensures { result ≡ 21 } { x }";
    let out = f.run(src, &[]);
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("x = 21"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Compare the translated success flag and value against the existing
/// interpreter on the same inputs. This exercises the translation itself
/// separately from the VM differential suite.
#[test]
#[ignore = "needs Z3"]
fn source_model_matches_interpreter_for_boundary_inputs() {
    use rattlec::interp::{self, Stop};
    let cases = [
        (0, 0),
        (0, 1),
        (1, 0),
        (1, 1),
        (5, 7),
        (7, 5),
        (1u64 << 32, 1u64 << 32),
        (1u64 << 63, 2),
        (u64::MAX - 1, 1),
        (u64::MAX, 1),
        (0, u64::MAX),
        (u64::MAX, u64::MAX),
    ];
    for body in [
        "x + y",
        "x - y",
        "x * y",
        "x / y",
        "x % y",
        "if y >= x { y - x } else { x - y }",
        "if y != 0 && x / y > 1 { y } else { x }",
        "if y == 0 || x % y == 0 { 1 } else { 0 }",
        "if !(x < y) && (x == y) != (y > x) { 1 } else { 0 }",
        "let unused = x - y; 0",
        "let x = x + 1; let y = { let x = y; x }; x - y",
        "first(x, 1 / y)",
    ] {
        for (x, y) in cases {
            let build = |contract: &str| {
                format!(
                    "fn first(a: u64, b: u64) -> u64 {{ a }}
                fn check(x: u64, y: u64) -> u64 {contract} {{ {body} }}
                fn entrypoint() -> u64 {{ check({x}, {y}) }}"
                )
            };
            let (program, _) = rattlec::modules::load("main.rt", &build(""), &mut |_| None);
            let expected = interp::run(&program.unwrap(), Default::default()).result;
            let post = match expected {
                Ok(n) => format!("result == {n}"),
                Err(Stop::Panic) => "true".to_string(),
                other => panic!("unexpected interpreter outcome: {other:?}"),
            };
            let src = build(&format!(
                "requires {{ x == {x} && y == {y} }} ensures {{ {post} }}"
            ));
            let actual = rattlec::prove::prove_files("main.rt", &src, &mut |_| None, None);
            match (actual, expected) {
                (Ok(_), Ok(_)) => {}
                (Err(err), Err(Stop::Panic))
                    if err.message.contains("unproved check")
                        && err.message.contains("arithmetic safety")
                        && err
                            .help
                            .as_deref()
                            .is_some_and(|h| h.contains(&format!("x = {x}, y = {y}"))) => {}
                (other, want) => panic!("{src}: expected {want:?}, proof error {:?}", other.err()),
            }
        }
    }
}
