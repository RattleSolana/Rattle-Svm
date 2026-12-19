//! The compiler must never panic: every input, however broken, gives either
//! a program or an error. This matters most in the playground, where anyone
//! can type anything. Seeded mutations of the examples (bytes deleted,
//! duplicated, swapped or replaced with tokens that often break parsers)
//! go through the compiler; a panic fails the test and prints the input.
//!
//! `RATTLE_MUTATIONS` sets how many mutations per example (default 300).

use std::panic;

const TOKENS: &[&str] = &[
    "{", "}", "(", ")", "[", "]", ";", ",", ":", "::", "=", "==", "->", "+", "-", "*", "/", "%", "<<", ">>", "&", "|", "^",
    "!", "<", ">", "as", "u8", "u128", "fn", "let", "mut", "if", "else", "while", "loop", "return", "mod", "use", "struct",
    "const", "pub", "#[repr(C)]", "0", "1", "18446744073709551615", "340282366920938463463374607431768211456", "0xff",
    "\"", "'", "\n", " ", "self", "super", "crate", "sol::", "at(", "..", "&&", "||", "break", "continue",
];

/// A small seeded generator (xorshift), so failures reproduce.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn mutate(src: &str, rng: &mut Rng) -> String {
    let mut s: Vec<char> = src.chars().collect();
    for _ in 0..1 + rng.below(4) {
        let at = rng.below(s.len() + 1);
        match rng.below(5) {
            0 if !s.is_empty() => {
                let end = (at + 1 + rng.below(12)).min(s.len());
                s.drain(at.min(s.len())..end);
            }
            1 if !s.is_empty() => {
                let start = at.min(s.len() - 1);
                let end = (start + 1 + rng.below(40)).min(s.len());
                let piece: Vec<char> = s[start..end].to_vec();
                let to = rng.below(s.len() + 1);
                s.splice(to..to, piece);
            }
            2 if s.len() > 1 => {
                let a = rng.below(s.len());
                let b = rng.below(s.len());
                s.swap(a, b);
            }
            _ => {
                let tok: Vec<char> = TOKENS[rng.below(TOKENS.len())].chars().collect();
                s.splice(at..at, tok);
            }
        }
    }
    s.into_iter().collect()
}

#[test]
fn broken_programs_give_errors_not_panics() {
    let per: usize = std::env::var("RATTLE_MUTATIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../examples");
    let mut examples: Vec<_> = std::fs::read_dir(root).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "rt")).collect();
    examples.sort();
    assert!(!examples.is_empty());
    panic::set_hook(Box::new(|_| {}));
    let mut ran = 0;
    for (i, path) in examples.iter().enumerate() {
        let src = std::fs::read_to_string(path).unwrap();
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (i as u64 + 1));
        for _ in 0..per {
            let input = mutate(&src, &mut rng);
            let result = panic::catch_unwind(|| {
                if let Err(e) = rattle_svm::compile(&input) {
                    let _ = e.render();
                }
            });
            if result.is_err() {
                let _ = panic::take_hook();
                let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../target/no-panic");
                std::fs::create_dir_all(dir).unwrap();
                let out = format!("{dir}/case-{}-{ran}.rt", path.file_stem().unwrap().to_string_lossy());
                std::fs::write(&out, &input).unwrap();
                panic!("the compiler panicked on a mutation of {}; input saved to {out}", path.display());
            }
            ran += 1;
        }
    }
    let _ = panic::take_hook();
    eprintln!("{ran} broken programs, no panics");
}
