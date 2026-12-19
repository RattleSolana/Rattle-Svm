//! Compiles every example in docs/LANGUAGE.md, so the language reference
//! can't drift from the compiler: each ```rust block must compile, and each
//! ```rust,compile_fail block must fail with the error named on its first
//! line (`// error: <part of the message>`).

const DOC: &str = include_str!("../../docs/LANGUAGE.md");

fn blocks(tag: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut lines = DOC.lines().enumerate();
    while let Some((n, line)) = lines.next() {
        if line.trim_end() == format!("```{tag}") {
            let body: Vec<&str> = lines.by_ref().map(|(_, l)| l).take_while(|l| !l.starts_with("```")).collect();
            out.push((n + 1, body.join("\n")));
        }
    }
    out
}

#[test]
fn every_example_compiles() {
    let examples = blocks("rust");
    assert!(examples.len() >= 10, "found only {} examples", examples.len());
    for (line, src) in examples {
        if let Err(e) = rattle_svm::compile(&src) {
            panic!("docs/LANGUAGE.md:{line}: the example doesn't compile: {e}\n{src}");
        }
    }
}

#[test]
fn every_counterexample_fails_as_documented() {
    let examples = blocks("rust,compile_fail");
    assert!(examples.len() >= 5, "found only {} counterexamples", examples.len());
    for (line, src) in examples {
        let want = src
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("// error: "))
            .unwrap_or_else(|| panic!("docs/LANGUAGE.md:{line}: a compile_fail block starts with `// error: ...`"));
        match rattle_svm::compile(&src) {
            Ok(_) => panic!("docs/LANGUAGE.md:{line}: this should fail to compile:\n{src}"),
            Err(e) => assert!(e.message.contains(want), "docs/LANGUAGE.md:{line}: expected an error containing {want:?}, got {:?}", e.message),
        }
    }
}
