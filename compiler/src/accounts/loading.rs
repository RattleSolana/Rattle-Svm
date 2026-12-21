//! Follow only paths on which no generated loader has run. A manual
//! dispatcher can select different account groups for different tags.
//! A nonzero exit or an abort needs no successful load.

use crate::ast::{BinOp, Block, Expr, ExprKind, FnDef, Item, Program, Stmt};
use crate::error::{Error, Pos};
use std::collections::{HashMap, HashSet};

pub(super) fn manual<'a>(program: &'a Program, warnings: &mut Vec<Error>) -> HashSet<&'a str> {
    let mut functions = HashMap::new();
    let mut entry = "entrypoint";
    let mut constants = HashMap::new();
    for item in &program.items {
        match item {
            Item::Fn(f) => {
                if f.attrs.iter().any(|attr| attr == "entrypoint") {
                    entry = &f.name;
                }
                functions.insert(f.name.as_str(), f);
            }
            Item::Const(c) => {
                if let ExprKind::Int(n, _) = c.value.kind {
                    constants.insert(c.name.as_str(), Outcomes::from(n != 0));
                }
            }
            _ => {}
        }
    }
    let groups: HashSet<_> = program
        .interface
        .structs
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    let mut loaded = HashSet::new();
    let mut pending = vec![entry];
    let mut callers: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut exits = HashMap::new();
    let mut order = Vec::new();
    while let Some(name) = pending.pop() {
        let Some(f) = functions.get(name) else {
            continue;
        };
        if exits.contains_key(name) {
            continue;
        }
        exits.insert(name, NONE);
        if let Some(group) = name.strip_suffix("__load").filter(|n| groups.contains(n)) {
            loaded.insert(group);
            // Treat a generated load as one operation. Its normal return
            // always passes validation, and the other exit is an abort.
            continue;
        }
        if name
            .strip_suffix("__try_load")
            .is_some_and(|n| groups.contains(n))
        {
            exits.insert(name, ANY);
            continue;
        }
        order.push(name);
        crate::codegen::visit_block(&f.body, &mut |e| {
            let unchecked = match &e.kind {
                ExprKind::Call(path, _) => match path.as_slice() {
                    [callee] => {
                        if let Some(next) = functions.get(callee.as_str()) {
                            pending.push(&next.name);
                            callers.entry(&next.name).or_default().push(name);
                        }
                        callee
                            .strip_suffix("__try_load")
                            .filter(|g| groups.contains(g))
                            .map(|g| (g, callee.to_owned()))
                    }
                    [group, method]
                        if groups.contains(group.as_str())
                            && matches!(method.as_str(), "at" | "slice_at" | "zeroed") =>
                    {
                        Some((group.as_str(), format!("{group}::{method}")))
                    }
                    _ => None,
                },
                ExprKind::StructLit(group, _) if groups.contains(group.as_str()) => {
                    Some((group.as_str(), group.clone()))
                }
                _ => None,
            };
            if let Some((group, what)) = unchecked {
                warnings.push(
                    Error::at(
                        e.pos,
                        format!("`{what}` does not guarantee the account checks for `{group}`"),
                    )
                    .help(format!("obtain this group from `{group}::load(input)`")),
                );
            }
        });
    }

    // Never-loaded declarations already have their own diagnostic. Compute
    // a least fixed point over the remaining call graph. Each summary has
    // two bits and can grow at most twice, including for recursive calls.
    if !loaded.is_empty() {
        while let Some(name) = order.pop() {
            let mut flow = Flow::new(&exits, &constants);
            let result = flow.function(functions[name]);
            if let Some(pos) = flow.success.filter(|_| name == entry) {
                warnings.push(Error::at(pos, "this entry point can return success without loading any declared account group")
                    .help("load the appropriate group on each successful path, return an error, or use `#[instruction(N)]`"));
                break;
            }
            if exits.insert(name, result) != Some(result) {
                if let Some(next) = callers.get(name) {
                    order.extend(next.iter().copied());
                }
            }
        }
    }
    loaded
}

/// Possible return values without passing a loader. Unknown data may be
/// either zero or nonzero. NONE means no such path reaches this point.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Outcomes {
    zero: bool,
    nonzero: bool,
}

const NONE: Outcomes = Outcomes {
    zero: false,
    nonzero: false,
};
const ZERO: Outcomes = Outcomes {
    zero: true,
    nonzero: false,
};
const NONZERO: Outcomes = Outcomes {
    zero: false,
    nonzero: true,
};
const ANY: Outcomes = Outcomes {
    zero: true,
    nonzero: true,
};

impl From<bool> for Outcomes {
    fn from(b: bool) -> Self {
        if b {
            NONZERO
        } else {
            ZERO
        }
    }
}

impl Outcomes {
    fn join(self, other: Self) -> Self {
        Self {
            zero: self.zero || other.zero,
            nonzero: self.nonzero || other.nonzero,
        }
    }

    fn unknown(self) -> Self {
        if self == NONE {
            NONE
        } else {
            ANY
        }
    }

    fn invert(self) -> Self {
        Self {
            zero: self.nonzero,
            nonzero: self.zero,
        }
    }
}

struct Flow<'a, 'p> {
    exits: &'a HashMap<&'p str, Outcomes>,
    constants: &'a HashMap<&'p str, Outcomes>,
    locals: Vec<(&'p str, Outcomes)>,
    returns: Outcomes,
    success: Option<Pos>,
    breaks: bool,
}

impl<'a, 'p> Flow<'a, 'p> {
    fn new(
        exits: &'a HashMap<&'p str, Outcomes>,
        constants: &'a HashMap<&'p str, Outcomes>,
    ) -> Self {
        Self {
            exits,
            constants,
            locals: vec![],
            returns: NONE,
            success: None,
            breaks: false,
        }
    }

    fn record(&mut self, value: Outcomes, pos: Pos) {
        if value.zero {
            self.success.get_or_insert(pos);
        }
        self.returns = self.returns.join(value);
    }

    fn function(&mut self, f: &'p FnDef) -> Outcomes {
        self.locals
            .extend(f.params.iter().map(|p| (p.name.as_str(), ANY)));
        let tail = self.block(&f.body);
        self.record(tail, f.body.tail.as_ref().map_or(f.pos, |t| t.pos));
        self.returns
    }

    fn block(&mut self, b: &'p Block) -> Outcomes {
        let base = self.locals.len();
        let result = self.statements(b);
        self.locals.truncate(base);
        result
    }

    fn statements(&mut self, b: &'p Block) -> Outcomes {
        for stmt in &b.stmts {
            let result = match stmt {
                Stmt::Let {
                    name,
                    mutable,
                    init,
                    ..
                } => {
                    let value = self.expr(init);
                    self.locals.push((name, if *mutable { ANY } else { value }));
                    value
                }
                Stmt::Expr(e) => self.expr(e),
            };
            if result == NONE {
                return NONE;
            }
        }
        b.tail.as_ref().map_or(ANY, |e| self.expr(e))
    }

    fn loop_body(&mut self, body: &'p Block, skip: bool) -> Outcomes {
        let outer = std::mem::take(&mut self.breaks);
        self.block(body);
        let breaks = std::mem::replace(&mut self.breaks, outer);
        if breaks || skip {
            ANY
        } else {
            NONE
        }
    }

    fn expr(&mut self, e: &'p Expr) -> Outcomes {
        use ExprKind::*;
        match &e.kind {
            Int(n, _) => Outcomes::from(*n != 0),
            Bool(b) => Outcomes::from(*b),
            Path(p) if p.len() == 1 => self
                .locals
                .iter()
                .rev()
                .find(|(n, _)| *n == p[0])
                .map(|(_, v)| *v)
                .or_else(|| self.constants.get(p[0].as_str()).copied())
                .unwrap_or(ANY),
            Path(_) | Str(_) => ANY,
            If(test, yes, no) => {
                let cond = self.expr(test);
                let mut result = NONE;
                if cond.nonzero {
                    result = self.block(yes);
                }
                if cond.zero {
                    result = result.join(no.as_ref().map_or(ANY, |n| self.expr(n)));
                }
                result
            }
            Return(val) => {
                let v = val.as_ref().map_or(ANY, |x| self.expr(x));
                self.record(v, e.pos);
                NONE
            }
            Block(b) => self.block(b),
            Loop(b) => self.loop_body(b, false),
            While(test, body) => {
                let cond = self.expr(test);
                if cond.nonzero {
                    self.loop_body(body, cond.zero)
                } else {
                    cond.unknown()
                }
            }
            Break => {
                self.breaks = true;
                NONE
            }
            Continue => NONE,
            Binary(op, a, b) => {
                let lhs = self.expr(a);
                if lhs == NONE {
                    return NONE;
                }
                match op {
                    BinOp::And => {
                        let skip = if lhs.zero { ZERO } else { NONE };
                        if lhs.nonzero {
                            skip.join(self.expr(b))
                        } else {
                            skip
                        }
                    }
                    BinOp::Or => {
                        let skip = if lhs.nonzero { NONZERO } else { NONE };
                        if lhs.zero {
                            skip.join(self.expr(b))
                        } else {
                            skip
                        }
                    }
                    _ => {
                        let rhs = self.expr(b);
                        if rhs == NONE {
                            return NONE;
                        }
                        match op {
                            BinOp::Eq if rhs == ZERO => lhs.invert(),
                            BinOp::Eq if lhs == ZERO => rhs.invert(),
                            BinOp::Ne if rhs == ZERO => lhs,
                            BinOp::Ne if lhs == ZERO => rhs,
                            _ => ANY,
                        }
                    }
                }
            }
            Call(path, args) | Generic(path, _, args) => {
                if args.iter().any(|a| self.expr(a) == NONE) {
                    return NONE;
                }
                match path.as_slice() {
                    [name] if self.exits.contains_key(name.as_str()) => self.exits[name.as_str()],
                    [name] if name == "abort" => NONE,
                    [module, name] if module == "sol" && name == "abort" => NONE,
                    _ => ANY,
                }
            }
            Unary(_, a) | Cast(a, _) | Field(a, _) | Repeat(a, _) => self.expr(a).unknown(),
            Assign(place, _, value) => {
                if self.expr(value) == NONE {
                    NONE
                } else {
                    self.expr(place).unknown()
                }
            }
            Index(a, b) => {
                if self.expr(a) == NONE {
                    NONE
                } else {
                    self.expr(b).unknown()
                }
            }
            MethodCall(base, _, args) => {
                if self.expr(base) == NONE || args.iter().any(|v| self.expr(v) == NONE) {
                    NONE
                } else {
                    ANY
                }
            }
            Tuple(items) | Array(items) => {
                if items.iter().any(|v| self.expr(v) == NONE) {
                    NONE
                } else {
                    ANY
                }
            }
            StructLit(_, items) => {
                if items.iter().any(|(_, v)| self.expr(v) == NONE) {
                    NONE
                } else {
                    ANY
                }
            }
        }
    }
}
