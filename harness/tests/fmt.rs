//! `rattle-svm fmt`: every program in the repository is formatted, and
//! formatting never changes what a program compiles to.

use rattle_svm::fmt::{format, same_tokens};

fn compiled(path: &str, src: &str) -> Vec<u8> {
    rattle_svm::codegen::mask_positions(true);
    let dir = std::path::Path::new(path).parent().unwrap().to_path_buf();
    let mut read = |name: &str| std::fs::read_to_string(dir.join(name)).or_else(|_| std::fs::read_to_string(name)).ok();
    let out = rattle_svm::compile_files(path, src, &mut read, rattle_svm::Options::default()).unwrap_or_else(|e| panic!("{path}: {e}"));
    rattle_svm::elf::write(&out)
}

/// The same program laid out badly: tokens kept, spaces doubled, blank
/// lines added, indentation gone.
fn messy(src: &str, seed: u64) -> String {
    let mut s = seed | 1;
    let mut rnd = |n: u64| {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s % n
    };
    let mut out = String::new();
    for line in src.lines() {
        // Inside a block comment, a line keeps its own spaces.
        let line = if line.trim_start().starts_with("//") || !line.contains("/*") && !line.contains("*/") && !line.trim_start().starts_with('*') { line.trim_start() } else { line };
        for (i, part) in line.split(' ').enumerate() {
            if i > 0 {
                out.push_str(if rnd(4) == 0 && !line.contains('"') && !line.contains("//") { "  " } else { " " });
            }
            out.push_str(part);
        }
        out.push_str(if rnd(10) == 0 { "\n\n\n" } else { "\n" });
    }
    out
}

/// `lib/` holds modules, not programs: they compile as part of the
/// examples that load them, so only their text is compared.
fn check(path: &str, src: &str) {
    let program = !path.contains("/lib/");
    let compiled = |path: &str, src: &str| if program { compiled(path, src) } else { Vec::new() };
    let f = format(src).unwrap_or_else(|| panic!("{path}: not formatted"));
    assert_eq!(format(&f).as_deref(), Some(f.as_str()), "{path}: formatting it again changes it");
    assert!(same_tokens(src, &f), "{path}: formatting changed its tokens");
    assert_eq!(compiled(path, src), compiled(path, &f), "{path}: compiles to other bytes once formatted");
    for seed in 1..4 {
        let m = messy(src, seed * 7919 + path.len() as u64);
        let g = format(&m).unwrap_or_else(|| panic!("{path}: messy, not formatted"));
        assert!(same_tokens(src, &g), "{path}: messy, formatting changed its tokens");
        assert_eq!(format(&g).as_deref(), Some(g.as_str()), "{path}: messy, not idempotent");
        assert_eq!(compiled(path, &g), compiled(path, src), "{path}: messy, compiles to other bytes");
    }
}

#[test]
fn every_program_here_is_formatted_and_keeps_its_bytes() {
    let root = format!("{}/..", env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<String> = ["examples", "lib"]
        .iter()
        .flat_map(|d| std::fs::read_dir(format!("{root}/{d}")).unwrap())
        .map(|e| e.unwrap().path().to_string_lossy().into_owned())
        .filter(|p| p.ends_with(".rt"))
        .collect();
    files.sort();
    assert!(files.len() >= 11);
    for path in &files {
        let src = std::fs::read_to_string(path).unwrap();
        assert_eq!(format(&src).as_deref(), Some(src.as_str()), "{path} isn't formatted: run `rattle-svm fmt {path}`");
        check(path, &src);
    }
}

/// The programs written out in the other tests (as `r#"..."#`): each one
/// that compiles formats to a program that compiles to the same bytes,
/// and formatting is idempotent on all of them.
#[test]
fn the_tests_programs_keep_their_bytes() {
    let dir = format!("{}/tests", env!("CARGO_MANIFEST_DIR"));
    let mut seen = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let path = e.unwrap().path();
        if path.extension().and_then(|x| x.to_str()) != Some("rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for chunk in text.split("r#\"").skip(1) {
            let Some((src, _)) = chunk.split_once("\"#") else { continue };
            let name = path.display();
            let f = format(src).unwrap_or_else(|| panic!("{name}: not formatted"));
            assert_eq!(format(&f).as_deref(), Some(f.as_str()), "{name}: not idempotent\n{src}");
            assert!(same_tokens(src, &f), "{name}: formatting changed its tokens\n{src}");
            rattle_svm::codegen::mask_positions(true);
            if let Ok(a) = rattle_svm::compile(src) {
                let b = rattle_svm::compile(&f).unwrap_or_else(|e| panic!("{name}: formatted, doesn't compile: {e}\n{f}"));
                assert_eq!(a, b, "{name}: compiles to other bytes once formatted\n{src}");
                seen += 1;
            }
        }
    }
    assert!(seen >= 15, "{seen}");
}
