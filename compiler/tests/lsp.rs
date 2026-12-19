//! `rattle-svm lsp`, driven over standard input and output as an editor
//! drives it.

use rattle_svm::lsp::Json;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u32,
}

impl Client {
    fn start() -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rattle-svm"))
            .arg("lsp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the server");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Client { child, stdin, stdout, next: 1 }
    }

    fn send(&mut self, msg: &str) {
        write!(self.stdin, "Content-Length: {}\r\n\r\n{msg}", msg.len()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn receive(&mut self) -> Json {
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert!(self.stdout.read_line(&mut line).unwrap() > 0, "the server closed its output");
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some(v) = line.strip_prefix("Content-Length: ") {
                length = v.parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        self.stdout.read_exact(&mut body).unwrap();
        Json::parse(std::str::from_utf8(&body).unwrap()).expect("JSON")
    }

    /// Sends a request; its response's result.
    fn request(&mut self, method: &str, params: &str) -> Json {
        let id = self.next;
        self.next += 1;
        self.send(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#));
        loop {
            let m = self.receive();
            if m.get("id").num() == Some(id as f64) {
                return m.get("result").clone();
            }
        }
    }

    /// Sends a notification; the diagnostics it publishes.
    fn notify(&mut self, method: &str, params: &str) -> Json {
        self.send(&format!(r#"{{"jsonrpc":"2.0","method":"{method}","params":{params}}}"#));
        let m = self.receive();
        assert_eq!(m.get("method").str(), Some("textDocument/publishDiagnostics"));
        m.get("params").get("diagnostics").clone()
    }
}

fn quote(s: &str) -> String {
    Json::Str(s.to_string()).text()
}

fn at(uri: &str, line: u32, col: u32) -> String {
    format!(r#"{{"textDocument":{{"uri":"{uri}"}},"position":{{"line":{line},"character":{col}}}}}"#)
}

const MAIN: &str = r#"use sol::*;
mod util;

/// The pool's state.
#[repr(C)]
struct Pool {
    flag: u8,
    reserve: u64,
    owner: [u8; 32],
}

const FEE: u64 = 3;

/// Adds the fee.
fn with_fee(amount: u64) -> u64 {
    amount + FEE
}

#[entrypoint]
fn main(input: u64) -> u64 {
    let pool = Pool::at(input);
    let total = with_fee(pool.reserve);
    util::half(total)
}
"#;

const UTIL: &str = "/// Half of `x`.\npub fn half(x: u64) -> u64 {\n    x / 2\n}\n";

#[test]
fn a_session() {
    let dir = std::env::temp_dir().join(format!("rattle-lsp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("util.rt"), UTIL).unwrap();
    let main_path = dir.join("main.rt");
    let uri = format!("file://{}", main_path.display());
    let mut c = Client::start();

    let init = c.request("initialize", r#"{"processId":null,"rootUri":null,"capabilities":{}}"#);
    let caps = init.get("capabilities");
    assert_eq!(caps.get("textDocumentSync").num(), Some(1.0));
    assert_eq!(caps.get("hoverProvider"), &Json::Bool(true));
    c.send(r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#);

    // An error, then its fix.
    let broken = MAIN.replace("with_fee(pool.reserve)", "with_fee(pool.reserv)");
    let diags = c.notify("textDocument/didOpen", &format!(r#"{{"textDocument":{{"uri":"{uri}","languageId":"rattle","version":1,"text":{}}}}}"#, quote(&broken)));
    let d = &diags.arr()[0];
    assert!(d.get("message").str().unwrap().contains("reserv"), "{}", diags.text());
    let start = d.get("range").get("start");
    assert_eq!((start.get("line").num(), start.get("character").num()), (Some(21.0), Some(30.0)), "{}", diags.text());
    assert_eq!(d.get("range").get("end").get("character").num(), Some(36.0));
    let diags = c.notify("textDocument/didChange", &format!(r#"{{"textDocument":{{"uri":"{uri}","version":2}},"contentChanges":[{{"text":{}}}]}}"#, quote(MAIN)));
    assert_eq!(diags.arr().len(), 0, "{}", diags.text());

    // Several errors: each one, up to 10.
    let many: String = MAIN.to_string() + &(1..=12).map(|k| format!("fn f{k}() -> u64 {{\n    a{k}\n}}\n")).collect::<String>();
    let diags = c.notify("textDocument/didChange", &format!(r#"{{"textDocument":{{"uri":"{uri}","version":3}},"contentChanges":[{{"text":{}}}]}}"#, quote(&many)));
    assert_eq!(diags.arr().len(), 10, "{}", diags.text());
    c.notify("textDocument/didChange", &format!(r#"{{"textDocument":{{"uri":"{uri}","version":4}},"contentChanges":[{{"text":{}}}]}}"#, quote(MAIN)));

    // Hover: a struct's layout, a function's signature, a field, a local,
    // a constant, a function in a module's file.
    let h = c.request("textDocument/hover", &at(&uri, 20, 16)).get("contents").get("value").str().unwrap().to_string();
    assert!(h.contains("struct Pool  // 48 bytes") && h.contains("| 8 | 8 | `reserve: u64` |") && h.contains("| 16 | 32 | `owner: [u8; 32]` |"), "{h}");
    let h = c.request("textDocument/hover", &at(&uri, 21, 17)).get("contents").get("value").str().unwrap().to_string();
    assert!(h.contains("fn with_fee(amount: u64) -> u64") && h.contains("Adds the fee."), "{h}");
    let h = c.request("textDocument/hover", &at(&uri, 21, 33)).get("contents").get("value").str().unwrap().to_string();
    assert!(h.contains("reserve: u64") && h.contains("at offset 8"), "{h}");
    let h = c.request("textDocument/hover", &at(&uri, 22, 15)).get("contents").get("value").str().unwrap().to_string();
    assert!(h.contains("let total = with_fee(pool.reserve)"), "{h}");
    let h = c.request("textDocument/hover", &at(&uri, 15, 14)).get("contents").get("value").str().unwrap().to_string();
    assert!(h.contains("const FEE: u64 = 3"), "{h}");
    let h = c.request("textDocument/hover", &at(&uri, 22, 11)).get("contents").get("value").str().unwrap().to_string();
    assert!(h.contains("pub fn half(x: u64) -> u64") && h.contains("util.rt") && h.contains("Half of"), "{h}");

    // Go to definition: here, and in the module's file.
    let d = c.request("textDocument/definition", &at(&uri, 21, 17));
    assert_eq!(d.get("uri").str(), Some(uri.as_str()));
    assert_eq!(d.get("range").get("start").get("line").num(), Some(14.0));
    let d = c.request("textDocument/definition", &at(&uri, 22, 11));
    assert!(d.get("uri").str().unwrap().ends_with("/util.rt"), "{}", d.text());
    assert_eq!(d.get("range").get("start").get("line").num(), Some(1.0));
    let d = c.request("textDocument/definition", &at(&uri, 21, 31));
    assert_eq!(d.get("range").get("start").get("line").num(), Some(7.0), "{}", d.text());
    let d = c.request("textDocument/definition", &at(&uri, 1, 5));
    assert!(d.get("uri").str().unwrap().ends_with("/util.rt"), "{}", d.text());

    // Document symbols, nested.
    let syms = c.request("textDocument/documentSymbol", &format!(r#"{{"textDocument":{{"uri":"{uri}"}}}}"#));
    let names: Vec<&str> = syms.arr().iter().map(|s| s.get("name").str().unwrap()).collect();
    assert_eq!(names, ["util", "Pool", "FEE", "with_fee", "main"]);
    let fields: Vec<&str> = syms.arr()[1].get("children").arr().iter().map(|s| s.get("name").str().unwrap()).collect();
    assert_eq!(fields, ["flag", "reserve", "owner"]);
    assert_eq!(syms.arr()[1].get("kind").num(), Some(23.0));

    // Completion: attributes, fields, a module's items, names.
    let with = |text: &str, c: &mut Client| {
        c.notify("textDocument/didChange", &format!(r#"{{"textDocument":{{"uri":"{uri}","version":5}},"contentChanges":[{{"text":{}}}]}}"#, quote(text)));
    };
    let labels = |r: &Json| r.get("items").arr().iter().map(|i| i.get("label").str().unwrap().to_string()).collect::<Vec<_>>();
    with(&MAIN.replace("#[entrypoint]", "#[sig"), &mut c);
    let got = labels(&c.request("textDocument/completion", &at(&uri, 18, 5)));
    assert_eq!(got, ["signer"]);
    with(&MAIN.replace("    util::half(total)", "    pool.\n    util::half(total)"), &mut c);
    let got = labels(&c.request("textDocument/completion", &at(&uri, 22, 9)));
    assert!(got.starts_with(&["flag".to_string(), "reserve".to_string(), "owner".to_string()]), "{got:?}");
    with(&MAIN.replace("    util::half(total)", "    util::h\n    util::half(total)"), &mut c);
    let got = labels(&c.request("textDocument/completion", &at(&uri, 22, 11)));
    assert_eq!(got, ["half"]);
    with(&MAIN.replace("    util::half(total)", "    w\n    util::half(total)"), &mut c);
    let got = labels(&c.request("textDocument/completion", &at(&uri, 22, 5)));
    assert!(got.contains(&"while".to_string()) && got.contains(&"with_fee".to_string()) && got.iter().all(|l| l.starts_with('w')), "{got:?}");

    // Unknown requests are errors; shutdown, then exit with 0.
    c.send(r#"{"jsonrpc":"2.0","id":99,"method":"textDocument/rename","params":{}}"#);
    assert_eq!(c.receive().get("error").get("code").num(), Some(-32601.0));
    assert_eq!(c.request("shutdown", "null"), Json::Null);
    c.send(r#"{"jsonrpc":"2.0","method":"exit"}"#);
    let status = c.child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every request at every place in the examples answers, without a panic.
#[test]
fn every_place_in_the_examples() {
    let root = format!("{}/../examples", env!("CARGO_MANIFEST_DIR"));
    let mut server = rattle_svm::lsp::Server::default();
    let mut answered = 0;
    for e in std::fs::read_dir(&root).unwrap() {
        let path = e.unwrap().path();
        let src = std::fs::read_to_string(&path).unwrap();
        let uri = format!("file://{}", path.display());
        let open = Json::parse(&format!(r#"{{"method":"textDocument/didOpen","params":{{"textDocument":{{"uri":"{uri}","text":{}}}}}}}"#, quote(&src))).unwrap();
        let diags = server.handle(&open);
        assert_eq!(diags[0].get("params").get("diagnostics").arr().len(), 0, "{}: {}", path.display(), diags[0].text());
        for (line, text) in src.lines().enumerate() {
            for col in (0..text.encode_utf16().count() as u32 + 1).step_by(3) {
                for method in ["textDocument/hover", "textDocument/definition", "textDocument/completion"] {
                    let req = Json::parse(&format!(r#"{{"id":1,"method":"{method}","params":{}}}"#, at(&uri, line as u32, col))).unwrap();
                    let r = server.handle(&req);
                    if r[0].get("result") != &Json::Null {
                        answered += 1;
                    }
                }
            }
        }
        let req = Json::parse(&format!(r#"{{"id":1,"method":"textDocument/documentSymbol","params":{{"textDocument":{{"uri":"{uri}"}}}}}}"#)).unwrap();
        assert!(!server.handle(&req)[0].get("result").arr().is_empty());
    }
    assert!(answered > 1000, "{answered}");
}
