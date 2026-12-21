//! Query the local Z3 executable on a generated SMT-LIB script. A success
//! requires one complete response per query in the expected order.

use super::{Checked, Obligation};
use crate::ast::Type;
use crate::error::{Error, Pos};
use std::io::Write;
use std::process::{Command, Output, Stdio};

impl Obligation {
    pub(super) fn values(&self) -> String {
        let names = (0..self.inputs.len())
            .map(|k| format!("x{k}"))
            .collect::<Vec<_>>()
            .join(" ");
        format!("(get-value ({names}))\n")
    }

    /// Accept assignments only to our generated identifiers, in parameter
    /// order, with the type and range originally declared by the user.
    fn assignment(&self, text: &str) -> Option<String> {
        let mut rest = text.trim().strip_prefix('(')?;
        let mut values = Vec::new();
        for (i, (name, ty)) in self.inputs.iter().enumerate() {
            let (pair, next) = rest.trim_start().strip_prefix('(')?.split_once(')')?;
            let mut words = pair.split_whitespace();
            if words.next()? != format!("x{i}") {
                return None;
            }
            let value = words.next()?;
            match ty {
                Type::U64 => {
                    value.parse::<u64>().ok()?;
                }
                Type::U128 => {
                    value.parse::<u128>().ok()?;
                }
                Type::Bool if matches!(value, "true" | "false") => {}
                _ => return None,
            }
            if words.next().is_some() {
                return None;
            }
            values.push(format!("{name} = {value}"));
            rest = next;
        }
        (rest.trim() == ")").then(|| values.join(", "))
    }
}

fn run(src: &str) -> std::io::Result<Output> {
    // Limit the entire run, each query, and memory. The solver receives
    // standard input only. No project files or project scripts are run.
    let mut child = Command::new("z3")
        .args(["-smt2", "-in", "-T:60", "-t:5000", "-memory:768"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut pipe = child.stdin.take().expect("piped stdin");
    // Read replies concurrently so a long module cannot fill both pipes.
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || pipe.write_all(src.as_bytes()));
        let result = child.wait_with_output();
        writer.join().expect("solver input thread")?;
        result
    })
}

fn unexpected(site: Pos) -> Box<Error> {
    Error::at(site, "missing or unexpected Z3 output").into()
}

/// A counterexample is a failed proof even if the follow-up model query
/// times out or cannot render the assignments. Never use a retry to accept.
fn counterexample(src: &str, id: usize, goal: &Obligation) -> Option<String> {
    if goal.inputs.is_empty() {
        return None;
    }
    let script = format!("{}{}(exit)\n", &src[..goal.offset], goal.values());
    let out = run(&script).ok()?;
    if !out.status.success() || !out.stderr.is_empty() {
        return None;
    }
    let reply = std::str::from_utf8(&out.stdout).ok()?.replace("\r\n", "\n");
    let (_, values) = reply.rsplit_once(&format!("query-{id}\nsat\n"))?;
    goal.assignment(values)
}

fn verify(src: &str, goals: &[Obligation], out: Output) -> Checked<(String, Vec<String>)> {
    let first = goals[0].site;
    let text = std::str::from_utf8(&out.stdout).map_err(|_| unexpected(first))?;
    let mut lines = text.lines();
    if lines.next() != Some("(:name \"Z3\")") {
        return Err(unexpected(first));
    }
    let version = lines
        .next()
        .and_then(|s| s.strip_prefix("(:version \""))
        .and_then(|s| s.strip_suffix("\")"))
        .filter(|v| !v.is_empty() && v.split('.').all(|n| n.parse::<u32>().is_ok()))
        .ok_or_else(|| unexpected(first))?;
    let mut checked = Vec::new();
    for (i, goal) in goals.iter().enumerate() {
        let site = goal.site;
        let desc = &goal.description;
        if lines.next() != Some(format!("query-{i}").as_str()) {
            return Err(unexpected(site));
        }
        match (lines.next(), goal.domain) {
            (Some("sat"), true) => {
                if goal.inputs.is_empty() {
                    checked.push(format!("{desc} is satisfiable"));
                } else {
                    let mut pairs = String::new();
                    // One pair per input, printed on one or more lines.
                    loop {
                        let line = lines.next().ok_or_else(|| unexpected(site))?;
                        pairs.push_str(line);
                        if line.trim_end().ends_with("))") {
                            break;
                        }
                        pairs.push(' ');
                    }
                    let witness = goal.assignment(&pairs).ok_or_else(|| unexpected(site))?;
                    checked.push(format!("{desc} has a witness ({witness})"));
                }
            }
            (Some("unsat"), false) => checked.push(desc.clone()),
            (Some("unsat"), true) => {
                return Err(Error::at(site, format!("no witness for {desc}"))
                    .help("the input types and preconditions are inconsistent")
                    .into())
            }
            (Some("sat"), false) => {
                let mut e = Error::at(site, format!("unproved {desc}"));
                if let Some(values) = counterexample(src, i, goal) {
                    e = e.help(format!("source counterexample: {values}"));
                }
                return Err(e.into());
            }
            (Some("unknown"), _) => {
                return Err(
                    Error::at(site, format!("inconclusive Z3 result for {desc}"))
                        .help("the query may exceed the solver's limits")
                        .into(),
                )
            }
            (Some("timeout"), _) => {
                return Err(Error::at(site, format!("Z3 timed out on {desc}")).into())
            }
            _ => return Err(unexpected(site)),
        }
        if lines.next() != Some("end") {
            return Err(unexpected(site));
        }
    }
    if !out.status.success() || !out.stderr.is_empty() || lines.next().is_some() {
        return Err(unexpected(first));
    }
    Ok((version.to_owned(), checked))
}

pub(super) fn check(src: &str, goals: &[Obligation]) -> Checked<(String, Vec<String>)> {
    let out = run(src).map_err(|e| {
        Error::at(goals[0].site, format!("cannot run Z3 ({e})"))
            .help("install Z3 and check that `z3 -version` works")
    })?;
    verify(src, goals, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::ExitStatus;

    const HEADER: &str = "(:name \"Z3\")\n(:version \"5.1.0\")\n";

    fn reply(body: &str) -> Output {
        Output {
            status: ExitStatus::default(),
            stdout: format!("{HEADER}{body}").into_bytes(),
            stderr: vec![],
        }
    }

    fn obligation(domain: bool) -> Obligation {
        Obligation {
            description: "example".into(),
            site: Pos::default(),
            offset: 0,
            domain,
            inputs: vec![("count".into(), Type::U64), ("enabled".into(), Type::Bool)],
        }
    }

    #[test]
    fn requires_a_complete_response_and_no_other_output() {
        let goals = [obligation(false)];
        let good = "query-0\nunsat\nend\n";
        assert!(verify("", &goals, reply(good)).is_ok());
        for bad in [
            "",
            "unsat\n",
            "query-0\nunknown\nend\n",
            "query-0\ntimeout\n",
            "query-1\nunsat\nend\n",
            "query-0\nunsat\n",
            "query-0\nunsat\nend\nunsat\n",
            "query-0\n(error \"failed\")\nend\n",
        ] {
            assert!(verify("", &goals, reply(bad)).is_err(), "{bad}");
        }
        let mut noisy = reply(good);
        noisy.stderr = b"diagnostic".to_vec();
        assert!(verify("", &goals, noisy).is_err());
    }

    #[test]
    fn requires_one_correctly_typed_witness_value_per_parameter() {
        let goals = [obligation(true)];
        let good = "query-0\nsat\n((x0 18446744073709551615)\n (x1 false))\nend\n";
        let (_, claims) = verify("", &goals, reply(good)).unwrap();
        assert!(claims[0].contains("count = 18446744073709551615, enabled = false"));
        for bad in [
            "",
            "((x0 0))",
            "((x0 true) (x1 false))",
            "((x0 0) (x1 1))",
            "((x0 18446744073709551616) (x1 true))",
            "((x1 1) (x0 true))",
            "((x0 0) (x1 true) (x2 9))",
        ] {
            let output = reply(&format!("query-0\nsat\n{bad}\nend\n"));
            assert!(verify("", &goals, output).is_err(), "{bad}");
        }
    }
}
