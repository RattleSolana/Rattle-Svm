//! What a developer can rely on when a declaration compiles.

use std::fs;
use std::process::Command;

fn warnings(src: &str) -> Vec<rattlec::Error> {
    rattlec::compile(src).unwrap_or_else(|e| panic!("{}", e.render()));
    rattlec::warnings_files("main.rt", src, &mut |_| None)
}

#[test]
fn compiler_reports_the_crate_version() {
    for arg in ["--version", "-V"] {
        let out = Command::new(env!("CARGO_BIN_EXE_rattlec"))
            .arg(arg)
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim(),
            concat!("rattlec ", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[test]
fn proof_syntax_is_reported_at_source_and_does_not_change_the_program() {
    let annotated = r#"#![dialect(Rust)]
ghost { from native.List use get_elem? };
#[total]
#[never_panics]
fn entrypoint() -> u64
    requires { false }
    ensures exact { result ≡ 42 }
{
    ghost { let x = 2 };
    prove! { false };
    0
}"#;
    let w = warnings(annotated);
    let sites = [
        (2, "ghost"),
        (3, "total"),
        (4, "never_panics"),
        (6, "requires"),
        (7, "ensures exact"),
        (9, "ghost"),
        (10, "prove!"),
    ];
    assert_eq!(w.len(), sites.len(), "{w:?}");
    for (diag, (line, name)) in w.iter().zip(sites) {
        assert_eq!(diag.pos.line, line);
        assert!(
            diag.message.contains(name) && diag.message.contains("unchecked"),
            "{diag}"
        );
        assert!(diag.line_text.as_ref().unwrap().contains(name));
    }
    let plain = "fn entrypoint() -> u64 { 0 }";
    assert_eq!(
        rattlec::compile(annotated).unwrap(),
        rattlec::compile(plain).unwrap()
    );
    assert!(warnings(
        r#"// requires { false }
fn entrypoint() -> u64 { sol::log("prove! { false }"); let ensures = 0; ensures }"#
    )
    .is_empty());
}

#[test]
fn file_defaults_and_inline_modules_are_visible() {
    let w = warnings("#![total]\nmod util { pub fn f() -> u64 ensures { false } { 0 } }\nfn entrypoint() -> u64 { util::f() }");
    assert_eq!(w.len(), 2);
    assert!(w[0].message.contains("#![total]"));
    assert_eq!(w[1].pos.line, 2);
}

#[test]
fn strict_builds_reject_each_kind_of_warning() {
    let examples = [
        ("#![targets(host)] fn entrypoint() -> u64 { 0 }", "targets"),
        ("#![unconfined] fn entrypoint() -> u64 { 0 }", "unconfined"),
        ("#[partial] fn entrypoint() -> u64 { 0 }", "partial"),
        ("fn entrypoint() -> u64 { prove! { false }; 0 }", "prove!"),
        ("fn entrypoint() -> u64 { ghost { false }; 0 }", "ghost"),
        ("fn entrypoint() -> u64 requires named { false } { 0 }", "requires named"),
        ("#[accounts] struct A {} fn entrypoint() -> u64 { 0 }", "never loaded"),
        ("use sol::*; #[accounts] struct A {} #[instruction(0)] fn run(a: &A) -> u64 { store_u64(0x3_0000_7000, 0); 0 }", "writes at"),
    ];
    for (src, what) in examples {
        let build = |policy| {
            rattlec::build_files(
                "main.rt",
                src,
                &mut |_| None,
                rattlec::Options::default(),
                policy,
            )
        };
        let normal = build(rattlec::WarningPolicy::Warn).unwrap();
        let error = build(rattlec::WarningPolicy::Deny).err().unwrap();
        assert_eq!(normal.warnings.len(), 1, "{src}");
        assert_eq!(normal.warnings[0].pos, error.pos);
        assert!(normal.warnings[0].message.contains(what), "{src}: {error}");
        assert!(
            error.message.contains(what) && error.message.contains("strict"),
            "{src}: {error}"
        );
    }
}

#[test]
fn wrong_attributes_are_errors_even_without_strict_mode() {
    for (attr, item) in [
        ("#[acounts]", "struct A {}"),
        ("#[accounts]", "fn f() {}"),
        ("#[signer]", "struct A {}"),
        ("#[instruction(1)]", "struct A {}"),
        ("#[accounts(x)]", "struct A {}"),
        ("#[accounts] #[event]", "struct A {}"),
        ("#[accounts] #[accounts]", "struct A {}"),
        ("#[entrypoint(extra)]", "fn f() -> u64 { 0 }"),
        ("#[never_panics(extra)]", "fn f() {}"),
        ("#[repr(not_packed)]", "struct A { x: u64 }"),
        ("#[path = \"x.rt\"]", "mod a {}"),
        ("#![signer]", "fn f() {}"),
        ("#[error]", "fn f() {}"),
        ("#[constraint(true)]", "const N: u64 = 3;"),
    ] {
        let src = format!("{attr} {item}\nfn entrypoint() -> u64 {{ 0 }}");
        let e = rattlec::parse_program(&src)
            .err()
            .unwrap_or_else(|| panic!("accepted {src}"));
        assert_eq!(e.pos.line, 1, "{src}: {e}");
        assert!(e.message.contains('#'), "{src}: {e}");
    }
    for src in [
        "enum E { #[signer] A } fn entrypoint() -> u64 { 0 }",
        "fn entrypoint() -> u64 { 0 } #[accounts]",
        "#[accounts] struct A {} #[instruction(1)] #[instruction(2)] fn f(a: &A) -> u64 { 0 }",
    ] {
        assert!(rattlec::parse_program(src).is_err(), "accepted {src}");
    }
}

#[test]
fn field_checks_cannot_be_overwritten_or_take_ignored_arguments() {
    for attr in [
        "#[signer(false)]",
        "#[writable(if_admin)]",
        "#[mut(ignored)]",
        "#[writable] #[mut]",
        "#[signer] #[signer]",
        "#[mint] #[token]",
        "#[owner(program)] #[owner(program)]",
        "#[seeds(\"one\")] #[seeds(\"two\")]",
        "#[token(mint = a, mint = b)]",
        "#[token(authority = a, authority = b)]",
        "#[token(allow_frozen, allow_frozen)]",
        "#[token(no_extensions)] #[token]",
        "#[seeds(\"one\") trailing]",
        "#[signer()]",
        "#[discriminator(_1)]",
        "#[init(payer = a, payer = b)]",
        "#[realloc(space = 8, payer = a, zero, zero)]",
        "#[realloc(space = 8, space = 16, payer = a)]",
    ] {
        let src = format!("#[accounts] struct A {{ a: Account, b: Account,\n {attr} t: Account }}\n#[instruction(0)] fn f(x: &A) -> u64 {{ 0 }}");
        let e = rattlec::parse_program(&src)
            .err()
            .unwrap_or_else(|| panic!("accepted {attr}"));
        assert_eq!(e.pos.line, 2, "{src}: {e}");
    }
}

#[test]
fn malformed_declarations_do_not_turn_into_valid_ones() {
    for clause in ["requires(false)", "ensures name [true]"] {
        let src = format!("fn entrypoint() -> u64 {clause} {{ 0 }}");
        assert!(rattlec::compile(&src).is_err(), "accepted {clause}");
    }
    let group = "#[accounts] struct S { #[signer] user: Account }";
    for (tag, valid) in [
        ("_1", false),
        ("0x1_2", true),
        ("1_2", true),
        ("7u8", false),
    ] {
        let src = format!("{group} #[instruction({tag})] fn run(a: &S) -> u64 {{ 0 }}");
        assert_eq!(rattlec::compile(&src).is_ok(), valid, "tag {tag}");
    }
    let imported = format!("{group} #[instruction(1)] fn run(a: &S) -> u64 {{ 0 }}");
    let err = rattlec::compile_files(
        "main.rt",
        "mod m; fn entrypoint() -> u64 { 0 }",
        &mut |_| Some(imported.clone()),
        rattlec::Options::default(),
    )
    .err()
    .unwrap();
    assert!(
        err.message.contains("#[instruction]") && err.message.contains("root"),
        "{err}"
    );
    assert_eq!(err.file.as_deref(), Some("m.rt"));
}

#[test]
fn imported_groups_keep_their_locations_and_can_be_loaded_from_helpers() {
    let group = "#![dialect(Rust)]\n#[accounts] pub struct S { #[signer] user: Account }";
    let build = |body: &str| {
        rattlec::build_files(
            "main.rt",
            &format!("mod m; #[entrypoint] fn go(input: u64) -> u64 {{ {body} 0 }}"),
            &mut |_| Some(group.to_owned()),
            rattlec::Options::default(),
            rattlec::WarningPolicy::Warn,
        )
        .unwrap()
    };
    let w = build("").warnings;
    assert_eq!(w.len(), 1);
    assert_eq!((w[0].file.as_deref(), w[0].pos.line), (Some("m.rt"), 2));
    assert!(w[0].message.contains("m::S"));
    assert!(build("let s = m::S::load(input);").warnings.is_empty());
}

#[test]
fn account_checks_require_dispatch_or_an_explicit_load() {
    let decl = "#[accounts] struct A { #[signer] user: Account }\n";
    let unused = format!("{decl}fn entrypoint() -> u64 {{ 0 }}");
    let w = warnings(&unused);
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].message.contains("A") && w[0].message.contains("load"));
    let dead = format!(
        "{decl}fn never(input: u64) {{ let a = A::load(input); }} fn entrypoint() -> u64 {{ 0 }}"
    );
    assert_eq!(warnings(&dead).len(), 1);
    for body in [
        "fn entrypoint(input: u64) -> u64 { let a = A::load(input); 0 }",
        "fn check(input: u64) { let a = A::load(input); } fn entrypoint(input: u64) -> u64 { check(input); 0 }",
        "#[instruction(0)] fn go(a: &A) -> u64 { 0 }",
    ] {
        assert!(warnings(&format!("{decl}{body}")).is_empty(), "{body}");
    }
}

#[test]
fn manual_dispatch_checks_paths_that_can_succeed() {
    let declarations = r#"
        #[accounts] struct A { #[signer] user: Account }
        fn checked(input: u64) -> bool { let group = A::load(input); true }
        fn require(input: u64) { let group = A::load(input); }
        fn conditional(input: u64) -> u64 {
            if input == 0 { return 1; }
            require(input);
            0
        }
    "#;
    for body in [
        "if input > 1 { require(input); } 0",
        "if input > 1 { return 0; } require(input); 0",
        "if false { require(input); } 0",
        "let b = input == 0 || checked(input); 0",
        "let b = input != 0 && checked(input); 0",
        "while input > 0 { require(input); break; } 0",
        "loop { if input == 1 { break; } require(input); break; } 0",
        "conditional(input); 0",
        "if input == 0 { require(input); return 1; } input",
        "return 0; require(input); 1",
    ] {
        let source = format!("{declarations} fn entrypoint(input: u64) -> u64 {{ {body} }}");
        let diags = warnings(&source);
        assert!(
            diags
                .iter()
                .any(|w| w.message.contains("return success without loading")),
            "{body}: {diags:?}"
        );
        let err = rattlec::build_files(
            "main.rt",
            &source,
            &mut |_| None,
            Default::default(),
            rattlec::WarningPolicy::Deny,
        )
        .err()
        .unwrap();
        assert!(
            err.message.contains("return success without loading"),
            "{body}: {err}"
        );
    }
    for body in [
        "if input > 0 { return 7; } require(input); 0",
        "if input > 0 { sol::abort(); } require(input); 0",
        "if input > 0 { require(input); } else { require(input); } 0",
        "if input > 0 { require(input); 0 } else { 1 }",
        "if checked(input) { return 0; } 1",
        "let _checked = true && checked(input); 0",
        "let _checked = false || checked(input); 0",
        "loop { require(input); break; } 0",
        "while true { require(input); break; } 0",
        "conditional(input)",
        "let code = conditional(input); code",
        "if conditional(input) != 0 { return 1; } 0",
    ] {
        let source = format!("{declarations} fn entrypoint(input: u64) -> u64 {{ {body} }}");
        assert!(
            warnings(&source).is_empty(),
            "{body}: {:?}",
            warnings(&source)
        );
        rattlec::compile(&source).unwrap_or_else(|e| panic!("{body}: {e}"));
    }
}

#[test]
fn manual_dispatch_permits_different_groups_and_follows_recursion() {
    let src = r#"
        #[accounts] struct A { #[signer] user: Account }
        #[accounts] struct B { #[writable] vault: Account }
        fn choose(input: u64, n: u64) -> u64 {
            if n == 0 { let a = A::load(input); return 0; }
            if n == 1 { let b = B::load(input); return 0; }
            choose(input, n - 1)
        }
        #[entrypoint] fn start(input: u64) -> u64 { choose(input, input) }
    "#;
    assert!(warnings(src).is_empty(), "{:?}", warnings(src));
    rattlec::compile(src).unwrap();
    let missed = src.replace(
        "choose(input, n - 1)",
        "if n == 2 { 0 } else { choose(input, n - 1) }",
    );
    let w = warnings(&missed);
    assert!(
        w.iter().any(|e| e.message.contains("without loading")),
        "{w:?}"
    );
}

#[test]
fn manually_constructed_groups_are_reported_even_after_loading_another_group() {
    let src = r#"
        #[accounts] struct A { #[signer] user: Account }
        #[accounts] struct B { #[signer] user: Account }
        fn entrypoint(input: u64) -> u64 {
            if input == 1 { let a = A::load(input); return 0; }
            let b = B::load(input);
            let other = A::at(input);
            0
        }
    "#;
    let diags = warnings(src);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert!(diags[0].message.contains("A::at") && diags[0].message.contains("checks"));
}

#[test]
fn dispatch_must_refer_to_declared_accounts() {
    let src = "struct Plain { x: u64 } #[instruction(0)] fn run(a: &Plain) -> u64 { 0 }";
    let e = rattlec::idl_files("main.rt", src, &mut |_| None, "demo").unwrap_err();
    assert!(e.message.contains("#[accounts]"), "{e}");
}

#[test]
fn manual_loading_rejects_features_that_require_the_dispatcher() {
    for (attr, what) in [
        ("#[close(to = destination)]", "close"),
        ("#[realloc(space = 24, payer = destination)]", "realloc"),
        ("#[signer] #[init(payer = destination)]", "init"),
        ("#[seeds(args.id)]", "seeds"),
    ] {
        let src = format!(
            "struct V {{ x: u64 }}
            #[accounts] struct A {{
                #[signer] #[writable] destination: Account,
                #[writable] {attr} vault: Account<V>,
                #[address(\"11111111111111111111111111111111\")] system: Account,
            }}
            fn entrypoint(input: u64) -> u64 {{ let a = A::load(input); 0 }}"
        );
        let e = rattlec::compile(&src).unwrap_err();
        assert!(
            e.message.contains("#[instruction") && e.message.contains(what),
            "{attr}: {e}"
        );
    }
}

#[test]
fn idl_and_diagnostics_use_the_same_loaded_module() {
    let mut reads = 0;
    let src = "mod accounts; #[instruction(0)] fn pay(a: &accounts::Pay) -> u64 { 0 }";
    let build = rattlec::build_files(
        "main.rt",
        src,
        &mut |file| {
            assert_eq!(file, "accounts.rt");
            reads += 1;
            Some("#[accounts] pub struct Pay { #[signer] payer: Account }".into())
        },
        rattlec::Options::default(),
        rattlec::WarningPolicy::Deny,
    )
    .unwrap();
    assert!(build.warnings.is_empty());
    assert!(build.idl("demo").contains("\"payer\""));
    assert_eq!(reads, 1);
}

#[test]
fn profiling_reports_unchecked_specifications_in_imports() {
    let (report, _) = rattlec::profile_files(
        "main.rt",
        "mod m; fn entrypoint() -> u64 { m::f() }",
        &mut |_| Some("pub fn f() -> u64 ensures { false } { 0 }".into()),
        rattlec::Options::default(),
        &[],
        None,
        5,
        false,
    )
    .unwrap();
    assert!(
        report.contains("warning: m.rt:1:") && report.contains("unchecked"),
        "{report}"
    );
}

#[test]
fn strict_build_fails_on_a_module_before_writing_elf_or_idl() {
    let root = std::env::temp_dir().join(format!("rattlec-declarations-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("main.rt"),
        "mod m; fn entrypoint() -> u64 { m::run() }",
    )
    .unwrap();
    fs::write(
        root.join("m.rt"),
        "pub fn run() -> u64\n    ensures { false }\n{ 0 }",
    )
    .unwrap();
    let build = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rattlec"))
            .current_dir(&root)
            .args(["build", "main.rt", "--idl", "out.json"])
            .args(extra)
            .output()
            .unwrap()
    };
    let strict = build(&["--strict", "--no-opt"]);
    let created = root.join("main.so").exists() || root.join("out.json").exists();
    let normal = build(&[]);
    fs::remove_dir_all(&root).unwrap();
    for run in [&normal, &strict] {
        let msg = String::from_utf8_lossy(&run.stderr);
        assert!(
            msg.contains("m.rt:2:5:") && msg.contains("unchecked") && msg.contains("ensures"),
            "{msg}"
        );
    }
    assert!(normal.status.success());
    assert!(!strict.status.success() && !created);
}
