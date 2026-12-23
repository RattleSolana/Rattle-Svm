//! Nothing a program states as a check may be dropped without notice.
//! Each construct below is either rejected, or warned about as unchecked
//! (and so rejected by `--strict`). Runtime checks must be ordinary code.

use std::fs;
use std::process::{Command, Output};

fn build(name: &str, decl: &str, body: &str, strict: bool) -> (Output, bool) {
    let dir = std::env::temp_dir().join(format!("rattlec-unchecked-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let src = format!(
        "#![dialect(Rust)]\nuse sol::*;\n{decl}\n#[entrypoint]\nfn main(input: u64) -> u64 {{ let n = load_u64(input); {body} }}\n"
    );
    fs::write(dir.join("main.rt"), src).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rattlec"));
    cmd.current_dir(&dir).args(["build", "main.rt", "-o", "main.so"]);
    if strict {
        cmd.arg("--strict");
    }
    let out = cmd.output().unwrap();
    let wrote = dir.join("main.so").exists();
    fs::remove_dir_all(&dir).unwrap();
    (out, wrote)
}

/// Constructs that look like checks but would generate none: refused.
#[test]
fn check_like_macros_and_attributes_are_refused() {
    let cases = [
        ("assert", "", "assert!(n == 0); 0"),
        ("assert_eq", "", "assert_eq!(n, 0); 0"),
        ("debug_assert", "", "debug_assert!(n == 0); 0"),
        ("require", "", "require!(n == 0, 1); 0"),
        ("panic", "", "if n != 0 { panic!(\"no\"); } 0"),
        ("ghost", "", "ghost let g = n; 0"),
        ("unknown_attr", "#[made_up]\nfn f(n: u64) -> u64 { n }", "f(n)"),
        ("access_control", "#[access_control(only_admin)]\nfn f(n: u64) -> u64 { n }", "f(n)"),
        ("signer_attr", "#[signer]\nfn f(n: u64) -> u64 { n }", "f(n)"),
        (
            "field_constraint",
            "#[repr(C)]\nstruct Cfg { #[account(has_one = admin)] admin: [u8; 32], fee: u64 }",
            "Cfg::at(input).fee",
        ),
    ];
    for (name, decl, body) in cases {
        let (out, wrote) = build(name, decl, body, false);
        assert!(
            !out.status.success() && !wrote,
            "{name} was accepted: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Proof annotations add no runtime check: always warned about, and
/// refused by a strict build.
#[test]
fn proof_annotations_are_warned_and_strictly_refused() {
    let cases = [
        ("requires", "fn f(n: u64) -> u64 requires { n ≡ 0 } { n }", "f(n)", "`requires` is unchecked"),
        ("ensures", "fn f(n: u64) -> u64 ensures { result ≡ 0 } { n }", "f(n)", "`ensures` is unchecked"),
        ("total", "#[total]\nfn f(n: u64) -> u64 { n + 1 }", "f(n)", "`#[total]` is unchecked"),
        ("never_panics", "#[never_panics]\nfn f(n: u64) -> u64 { n - 1 }", "f(n)", "`#[never_panics]` is unchecked"),
        ("partial", "#[partial]\nfn f(n: u64) -> u64 { n }", "f(n)", "`#[partial]` is unchecked"),
        ("unconfined", "#[unconfined]\nfn f(n: u64) -> u64 { n }", "f(n)", "`#[unconfined]` is unchecked"),
        ("prove", "", "prove!(n == 0); 0", "`prove!` is unchecked"),
    ];
    for (name, decl, body, warning) in cases {
        let (out, wrote) = build(name, decl, body, false);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && wrote && err.contains(warning), "{name}: {err}");
        let (out, wrote) = build(name, decl, body, true);
        assert!(!out.status.success() && !wrote, "{name} passed --strict");
    }
}

/// The supported runtime check compiles to a branch and an abort.
#[test]
fn an_explicit_guard_is_a_runtime_check() {
    let (out, wrote) = build("guard", "", "if n != 0 { abort(); } 0", true);
    assert!(out.status.success() && wrote, "{}", String::from_utf8_lossy(&out.stderr));
}
