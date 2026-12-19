//! `rattle-svm`, rattlec's old name for v0.4.0, is the same compiler: it
//! writes the same bytes and messages and exits the same way, after one
//! line on standard error saying the name changed.

use std::process::Command;

fn run(exe: &str, args: &[&str]) -> (Vec<u8>, String, Option<i32>) {
    let out = Command::new(exe).args(args).output().unwrap();
    (out.stdout, String::from_utf8(out.stderr).unwrap(), out.status.code())
}

#[test]
fn the_old_name_is_the_same_compiler() {
    let dir = std::env::temp_dir().join(format!("rattlec-alias-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/programs/anchor_args.rt");
    let mut built = Vec::new();
    for (exe, tag) in [(env!("CARGO_BIN_EXE_rattlec"), "new"), (env!("CARGO_BIN_EXE_rattle-svm"), "old")] {
        let so = dir.join(format!("{tag}.so"));
        let idl = dir.join(format!("{tag}.json"));
        let (stdout, stderr, code) = run(exe, &["build", src, "-o", so.to_str().unwrap(), "--idl", idl.to_str().unwrap(), "--idl-format", "anchor"]);
        let stderr = stderr.replace(&format!("{tag}."), "X.");
        built.push((std::fs::read(&so).unwrap(), std::fs::read(&idl).unwrap(), stdout, stderr, code));
        // A failure too: the same message and code.
        built.push((Vec::new(), Vec::new(), Vec::new(), run(exe, &["build", "/nonexistent.rt"]).1, run(exe, &["build", "/nonexistent.rt"]).2));
    }
    let note = "rattle-svm is now rattlec; this name goes away after v0.4.0\n";
    assert_eq!(code_of(&built[0]), Some(0));
    for (new, old) in [(&built[0], &built[2]), (&built[1], &built[3])] {
        assert_eq!(new.0, old.0, "program bytes");
        assert_eq!(new.1, old.1, "IDL bytes");
        assert_eq!(new.2, old.2, "stdout");
        assert_eq!(new.4, old.4, "exit code");
        assert_eq!(format!("{note}{}", new.3), old.3, "stderr");
    }
    assert!(built[0].3.starts_with("rattlec: "), "{}", built[0].3);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn code_of(b: &(Vec<u8>, Vec<u8>, Vec<u8>, String, Option<i32>)) -> Option<i32> {
    b.4
}
