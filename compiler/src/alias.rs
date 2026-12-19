//! `rattle-svm`: rattlec's old name, kept for v0.4.0. It says so on
//! standard error, then is rattlec: the same arguments, output and exit
//! code.

#[path = "main.rs"]
mod rattlec_main;

fn main() -> std::process::ExitCode {
    eprintln!("rattle-svm is now rattlec; this name goes away after v0.4.0");
    rattlec_main::main()
}
