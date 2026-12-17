//! JavaScript generation. Code is written straight into one buffer; each
//! output line records the source line of the first node written on it.
//!
//! Two modes matter:
//! - **code**: function bodies, handlers, top level. Plain JS statements.
//! - **UI blocks**: the trailing block of a component call and the body of a
//!   component (`fun Name(...)`). A statement that is a component call, a
//!   string, a name, an `if`, a `when` or a `for` is a child; anything else
//!   runs for its effect. Children that read signals become bindings.

use std::collections::{BTreeSet, HashMap};

use crate::ast::*;
use crate::{CompileError, Components, Output};

type R<T> = Result<T, CompileError>;

#[derive(Clone, Debug)]
enum Sym {
    /// `var x = state(...)` (or `persist`): reading is `x()`, assigning is `x.set`.
    State { mutable: bool },
    /// `val x = derived { ... }`.
    Derived,
    /// A component's parameter: the caller may pass a value or a binding.
    Prop,
    Local { mutable: bool },
    Fun {
        /// Calling it reads a signal.
        reactive: bool,
        params: Vec<String>,
    },
    Import,
}

/// Uppercase JS globals called as functions, not components.
const JS_GLOBALS: &[&str] = &[
    "String", "Number", "Boolean", "Array", "Object", "Math", "JSON", "Date", "Error", "Map", "Set",
    "Promise", "RegExp", "Symbol", "BigInt", "Intl",
];

/// JS words that are names in this language; they get a `$` suffix.
const JS_RESERVED: &[&str] = &[
    "let", "const", "function", "new", "this", "class", "typeof", "delete", "void", "with",
    "yield", "await", "switch", "case", "do", "try", "catch", "finally", "throw", "instanceof",
    "enum", "extends", "super", "debugger", "static", "implements", "interface", "package",
    "private", "protected", "public", "arguments", "eval", "default", "undefined",
];

const HELPERS: &[(&str, &str)] = &[
    ("__in", "const __in = (x, c) => c == null ? false : Array.isArray(c) || typeof c === \"string\" ? c.includes(x) : c instanceof Set || c instanceof Map ? c.has(x) : Object.prototype.hasOwnProperty.call(c, x);"),
    ("__range", "const __range = (a, b) => { const r = []; for (let i = a; i <= b; i++) r.push(i); return r; };"),
    ("__v", "const __v = (v) => (typeof v === \"function\" ? v() : v);"),
];

pub fn generate(program: &Block, components: Components<'_>) -> R<Output> {
    let mut g = Gen {
        out: String::new(),
        lines: Vec::new(),
        src: 0,
        indent: 0,
        comps: components
            .iter()
            .map(|(n, s)| (n.to_string(), s.map(str::to_string)))
            .collect(),
        scopes: vec![HashMap::new()],
        helpers: BTreeSet::new(),
        peek: 0,
    };
    g.declare(&program.stmts)?;
    for s in &program.stmts {
        g.top(s)?;
        g.nl();
    }
    let mut code = String::new();
    let mut lines = Vec::new();
    if !g.helpers.is_empty() {
        let used: Vec<&str> = HELPERS
            .iter()
            .filter(|(n, _)| g.helpers.contains(n))
            .map(|(_, code)| *code)
            .collect();
        code.push_str(&used.join(" "));
        code.push('\n');
        lines.push(0);
    }
    code.push_str(&g.out);
    lines.extend(g.lines);
    Ok(Output { code, lines })
}

struct Gen {
    out: String,
    lines: Vec<u32>,
    /// Source line of the output line being written (0: none yet).
    src: u32,
    indent: usize,
    comps: HashMap<String, Option<String>>,
    scopes: Vec<HashMap<String, Sym>>,
    helpers: BTreeSet<&'static str>,
    /// Inside a handler or `untrack`: signals are read with `peek`.
    peek: usize,
}

fn err(e: &Expr, msg: impl Into<String>) -> CompileError {
    CompileError::new(e.line, e.col, msg)
}

fn is_upper(n: &str) -> bool {
    n.chars().next().is_some_and(char::is_uppercase)
}

/// `onClick`, `on_click`: a handler, never a binding.
fn is_handler(n: &str) -> bool {
    n.strip_prefix("on")
        .and_then(|r| r.chars().next())
        .is_some_and(|c| c.is_uppercase() || c == '_')
}

fn mangle(n: &str) -> String {
    if JS_RESERVED.contains(&n) {
        format!("{n}$")
    } else {
        n.to_string()
    }
}

fn call_name(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Call { callee, .. } => match &callee.kind {
            ExprKind::Ident(n) => Some(n),
            _ => None,
        },
        _ => None,
    }
}

fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => {
                out.push_str(&format!("\\u{:04x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn template_lit(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '`' => out.push_str("\\`"),
            '\\' => out.push_str("\\\\"),
            '$' => out.push_str("\\$"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn number(n: &str) -> String {
    let n = n.replace('_', "");
    if n.starts_with("0x") || n.starts_with("0X") {
        return n;
    }
    n.trim_end_matches(['L', 'l', 'f', 'F', 'd', 'D']).to_string()
}

impl Gen {
    // ---------------------------------------------------------------- output

    fn at(&mut self, line: u32) {
        if self.src == 0 {
            self.src = line;
        }
    }

    fn w(&mut self, s: &str) {
        self.out.push_str(s);
    }

    fn nl(&mut self) {
        self.out.push('\n');
        self.lines.push(self.src);
        self.src = 0;
        for _ in 0..self.indent {
            self.out.push_str("  ");
        }
    }

    // ---------------------------------------------------------------- scopes

    fn lookup(&self, n: &str) -> Option<&Sym> {
        self.scopes.iter().rev().find_map(|s| s.get(n))
    }

    fn bind(&mut self, n: &str, s: Sym) {
        self.scopes.last_mut().expect("a scope").insert(n.to_string(), s);
    }

    fn push(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop(&mut self) {
        self.scopes.pop();
    }

    fn check_name(&self, n: &str, line: u32, col: u32) -> R<()> {
        if n.starts_with("__") {
            return Err(CompileError::new(line, col, format!("names starting with __ are reserved: {n}")));
        }
        Ok(())
    }

    /// Bind everything a block declares, before generating it: functions
    /// can be called before their declaration, and whether a function reads
    /// a signal depends on the others.
    fn declare(&mut self, stmts: &[Stmt]) -> R<()> {
        let mut funs = Vec::new();
        for s in stmts {
            let s = match s {
                Stmt::Export(inner) | Stmt::ExportDefault(inner) => inner,
                s => s,
            };
            match s {
                Stmt::Import { default, named, line, .. } => {
                    for n in default.iter().chain(named.iter().map(|(_, local)| local)) {
                        self.check_name(n, *line, 1)?;
                        self.bind(n, Sym::Import);
                    }
                }
                Stmt::Val { mutable, name, init, line, col } => {
                    self.check_name(name, *line, *col)?;
                    let sym = match call_name(init) {
                        Some("state" | "persist") if self.lookup(call_name(init).unwrap()).is_none() => {
                            Sym::State { mutable: *mutable }
                        }
                        Some("derived") if self.lookup("derived").is_none() => {
                            if *mutable {
                                return Err(CompileError::new(*line, *col, format!(
                                    "`{name}` is derived and cannot be assigned: declare it with val"
                                )));
                            }
                            Sym::Derived
                        }
                        _ => Sym::Local { mutable: *mutable },
                    };
                    self.bind(name, sym);
                }
                Stmt::Fun(f) => {
                    self.check_name(&f.name, f.line, 1)?;
                    let component = is_upper(&f.name);
                    let params = f
                        .params
                        .iter()
                        .map(|p| p.name.clone())
                        .filter(|p| !component || p != "children")
                        .collect();
                    self.bind(
                        &f.name,
                        Sym::Fun {
                            reactive: false,
                            params,
                        },
                    );
                    if !component {
                        funs.push(f);
                    }
                }
                _ => {}
            }
        }
        loop {
            let mut changed = false;
            for f in &funs {
                let unknown = matches!(
                    self.scopes.last().and_then(|s| s.get(&f.name)),
                    Some(Sym::Fun { reactive: false, .. })
                );
                if unknown && self.fun_reads(f) {
                    if let Some(Sym::Fun { reactive, .. }) =
                        self.scopes.last_mut().and_then(|s| s.get_mut(&f.name))
                    {
                        *reactive = true;
                    }
                    changed = true;
                }
            }
            if !changed {
                return Ok(());
            }
        }
    }

    // ------------------------------------------------------------- analysis

    fn fun_reads(&mut self, f: &Fun) -> bool {
        self.push();
        for p in &f.params {
            self.bind(&p.name, Sym::Local { mutable: false });
        }
        let r = match &f.body {
            FunBody::Block(b) => self.block_reads(b),
            FunBody::Expr(e) => self.reads(e),
        };
        self.pop();
        r
    }

    fn lambda_reads(&mut self, l: &Lambda) -> bool {
        self.push();
        if l.params.is_empty() {
            self.bind("it", Sym::Local { mutable: false });
        }
        for p in &l.params {
            self.bind(p, Sym::Local { mutable: false });
        }
        let r = self.block_reads(&l.body);
        self.pop();
        r
    }

    fn block_reads(&mut self, b: &Block) -> bool {
        self.push();
        let mut r = false;
        for s in &b.stmts {
            match s {
                Stmt::Val { name, init, .. } => {
                    r |= self.reads(init);
                    self.bind(name, Sym::Local { mutable: true });
                }
                Stmt::Fun(f) => {
                    self.bind(&f.name, Sym::Local { mutable: false });
                    r |= self.fun_reads(f);
                }
                Stmt::Expr(e) | Stmt::Return(Some(e), _) => r |= self.reads(e),
                Stmt::Assign { target, value, .. } => {
                    r |= self.reads(value);
                    match &target.kind {
                        ExprKind::Member { obj, .. } => r |= self.reads(obj),
                        ExprKind::Index(obj, i) => r |= self.reads(obj) | self.reads(i),
                        _ => {}
                    }
                }
                Stmt::For { var, iter, body, .. } => {
                    r |= self.reads(iter);
                    self.push();
                    self.bind(var, Sym::Local { mutable: false });
                    r |= self.block_reads(body);
                    self.pop();
                }
                Stmt::While { cond, body, .. } => r |= self.reads(cond) | self.block_reads(body),
                _ => {}
            }
        }
        self.pop();
        r
    }

    /// Whether evaluating `e` reads a signal. Component calls do not count:
    /// they make their own bindings.
    fn reads(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Ident(n) => matches!(
                self.lookup(n),
                Some(Sym::State { .. } | Sym::Derived | Sym::Prop)
            ),
            ExprKind::Num(_) | ExprKind::Bool(_) | ExprKind::Null | ExprKind::Ref(_) => false,
            ExprKind::Str(parts) => {
                let mut r = false;
                for p in parts {
                    if let StrPart::Expr(e) = p {
                        r |= self.reads(e);
                    }
                }
                r
            }
            ExprKind::Unary(_, a) | ExprKind::NotNull(a) => self.reads(a),
            ExprKind::Binary(_, a, b) | ExprKind::Index(a, b) => self.reads(a) | self.reads(b),
            ExprKind::Member { obj, .. } => self.reads(obj),
            ExprKind::Call { callee, args, block } => {
                if self.is_component(callee) {
                    return false;
                }
                if let ExprKind::Ident(n) = &callee.kind {
                    if n == "untrack" && self.lookup(n).is_none() {
                        return false;
                    }
                    if let Some(Sym::Fun { reactive: true, .. }) = self.lookup(n) {
                        return true;
                    }
                }
                let mut r = self.reads(callee);
                for a in args {
                    r |= self.reads(&a.value);
                }
                if let Some(l) = block {
                    r |= self.lambda_reads(l);
                }
                r
            }
            ExprKind::Lambda(l) => self.lambda_reads(l),
            ExprKind::If { cond, then, els } => {
                let mut r = self.reads(cond) | self.block_reads(then);
                if let Some(b) = els {
                    r |= self.block_reads(b);
                }
                r
            }
            ExprKind::When { subject, arms } => {
                let mut r = subject.as_ref().is_some_and(|s| self.reads(s));
                for a in arms {
                    r |= self.conds_read(&a.conds) | self.block_reads(&a.body);
                }
                r
            }
        }
    }

    fn conds_read(&mut self, conds: &[Cond]) -> bool {
        let mut r = false;
        for c in conds {
            let (Cond::Expr(e) | Cond::In(e)) = c;
            r |= self.reads(e);
        }
        r
    }

    fn is_component(&self, callee: &Expr) -> bool {
        match &callee.kind {
            ExprKind::Ident(n) => {
                is_upper(n)
                    && !JS_GLOBALS.contains(&n.as_str())
                    && !matches!(
                        self.lookup(n),
                        Some(Sym::Local { .. } | Sym::State { .. } | Sym::Derived | Sym::Prop)
                    )
            }
            ExprKind::Member { name, .. } => is_upper(name),
            _ => false,
        }
    }

    fn is_child(&self, s: &Stmt) -> bool {
        match s {
            Stmt::For { .. } => true,
            Stmt::Expr(e) => match &e.kind {
                ExprKind::Str(_)
                | ExprKind::Num(_)
                | ExprKind::Ident(_)
                | ExprKind::Member { .. }
                | ExprKind::NotNull(_)
                | ExprKind::If { .. }
                | ExprKind::When { .. } => true,
                ExprKind::Call { callee, .. } => self.is_component(callee),
                _ => false,
            },
            _ => false,
        }
    }

    // ------------------------------------------------------------ statements

    fn top(&mut self, s: &Stmt) -> R<()> {
        match s {
            Stmt::Import { default, named, from, line } => {
                self.at(*line);
                self.w("import ");
                if let Some(d) = default {
                    self.w(&mangle(d));
                    if !named.is_empty() {
                        self.w(", ");
                    }
                }
                if !named.is_empty() {
                    let list: Vec<String> = named
                        .iter()
                        .map(|(n, l)| {
                            if n == l {
                                mangle(n)
                            } else {
                                format!("{n} as {}", mangle(l))
                            }
                        })
                        .collect();
                    self.w(&format!("{{ {} }}", list.join(", ")));
                }
                if default.is_none() && named.is_empty() {
                    self.w("{}");
                }
                self.w(" from ");
                self.w(&quote(from));
                self.w(";");
                Ok(())
            }
            Stmt::Export(inner) => {
                self.w("export ");
                self.stmt(inner)
            }
            Stmt::ExportDefault(inner) => match inner.as_ref() {
                Stmt::Fun(f) => {
                    self.at(f.line);
                    self.w("export default ");
                    self.fun_decl(f)
                }
                Stmt::Expr(e) => {
                    self.at(e.line);
                    self.w("export default ");
                    self.expr(e)?;
                    self.w(";");
                    Ok(())
                }
                _ => unreachable!("the parser exports only expressions and functions"),
            },
            s => self.stmt(s),
        }
    }

    /// One statement in code mode, without surrounding newlines.
    fn stmt(&mut self, s: &Stmt) -> R<()> {
        match s {
            Stmt::Import { line, .. } => Err(CompileError::new(*line, 1, "import only at the top of the file")),
            Stmt::Export(inner) | Stmt::ExportDefault(inner) => {
                let line = match inner.as_ref() {
                    Stmt::Fun(f) => f.line,
                    Stmt::Val { line, .. } => *line,
                    Stmt::Expr(e) => e.line,
                    _ => 1,
                };
                Err(CompileError::new(line, 1, "export only at the top of the file"))
            }
            Stmt::Val { mutable, name, init, line, .. } => {
                self.at(*line);
                let kind = match self.lookup(name) {
                    Some(Sym::State { .. } | Sym::Derived) => "const ",
                    _ if *mutable => "let ",
                    _ => "const ",
                };
                self.w(kind);
                self.w(&mangle(name));
                self.w(" = ");
                self.expr(init)?;
                self.w(";");
                Ok(())
            }
            Stmt::Fun(f) => self.fun_decl(f),
            Stmt::Expr(e) => match &e.kind {
                ExprKind::If { cond, then, els } => self.if_stmt(e, cond, then, els.as_ref(), false),
                ExprKind::When { subject, arms } => self.when_stmt(e, subject.as_deref(), arms, false),
                _ => {
                    self.at(e.line);
                    self.expr(e)?;
                    self.w(";");
                    Ok(())
                }
            },
            Stmt::Assign { target, op, value } => {
                self.assign(target, *op, value)?;
                self.w(";");
                Ok(())
            }
            Stmt::Return(v, line) => {
                self.at(*line);
                self.w("return");
                if let Some(v) = v {
                    self.w(" ");
                    self.expr(v)?;
                }
                self.w(";");
                Ok(())
            }
            Stmt::For { var, iter, body, line } => {
                self.at(*line);
                self.check_name(var, *line, 1)?;
                self.w(&format!("for (const {} of (", mangle(var)));
                self.expr(iter)?;
                self.w(" ?? [])) ");
                self.push();
                self.bind(var, Sym::Local { mutable: false });
                self.code_block(body, false)?;
                self.pop();
                Ok(())
            }
            Stmt::While { cond, body, line } => {
                self.at(*line);
                self.w("while (");
                self.expr(cond)?;
                self.w(") ");
                self.code_block(body, false)
            }
            Stmt::Break(line) => {
                self.at(*line);
                self.w("break;");
                Ok(())
            }
            Stmt::Continue(line) => {
                self.at(*line);
                self.w("continue;");
                Ok(())
            }
        }
    }

    /// `{ ... }` in code mode. With `returning`, the last statement's value
    /// is returned, as a Kotlin lambda does.
    fn code_block(&mut self, b: &Block, returning: bool) -> R<()> {
        self.w("{");
        self.indent += 1;
        self.push();
        self.declare(&b.stmts)?;
        for (i, s) in b.stmts.iter().enumerate() {
            self.nl();
            if returning && i + 1 == b.stmts.len() {
                self.return_last(s)?;
            } else {
                self.stmt(s)?;
            }
        }
        self.pop();
        self.indent -= 1;
        self.nl();
        self.w("}");
        Ok(())
    }

    fn return_last(&mut self, s: &Stmt) -> R<()> {
        match s {
            Stmt::Expr(e) => match &e.kind {
                ExprKind::If { cond, then, els } => self.if_stmt(e, cond, then, els.as_ref(), true),
                ExprKind::When { subject, arms } => self.when_stmt(e, subject.as_deref(), arms, true),
                _ => {
                    self.at(e.line);
                    self.w("return ");
                    self.expr(e)?;
                    self.w(";");
                    Ok(())
                }
            },
            s => self.stmt(s),
        }
    }

    fn if_stmt(&mut self, e: &Expr, cond: &Expr, then: &Block, els: Option<&Block>, returning: bool) -> R<()> {
        self.at(e.line);
        self.w("if (");
        self.expr(cond)?;
        self.w(") ");
        self.code_block(then, returning)?;
        if let Some(b) = els {
            self.w(" else ");
            self.code_block(b, returning)?;
        }
        Ok(())
    }

    fn when_stmt(&mut self, e: &Expr, subject: Option<&Expr>, arms: &[Arm], returning: bool) -> R<()> {
        self.at(e.line);
        self.w("{");
        self.indent += 1;
        if let Some(s) = subject {
            self.nl();
            self.w("const __w = ");
            self.expr(s)?;
            self.w(";");
        }
        self.nl();
        for (i, arm) in arms.iter().enumerate() {
            if i > 0 {
                self.w(" else ");
            }
            if !arm.conds.is_empty() {
                self.w("if (");
                self.conds(e, subject.is_some(), &arm.conds)?;
                self.w(") ");
            }
            self.code_block(&arm.body, returning)?;
            if arm.conds.is_empty() {
                break;
            }
        }
        self.indent -= 1;
        self.nl();
        self.w("}");
        Ok(())
    }

    fn conds(&mut self, at: &Expr, subject: bool, conds: &[Cond]) -> R<()> {
        for (i, c) in conds.iter().enumerate() {
            if i > 0 {
                self.w(" || ");
            }
            match c {
                Cond::Expr(c) if subject => {
                    let eq = if matches!(c.kind, ExprKind::Null) { " == " } else { " === " };
                    self.w("__w");
                    self.w(eq);
                    self.w("(");
                    self.expr(c)?;
                    self.w(")");
                }
                Cond::Expr(c) => {
                    self.w("(");
                    self.expr(c)?;
                    self.w(")");
                }
                Cond::In(c) if subject => {
                    self.helpers.insert("__in");
                    self.w("__in(__w, ");
                    self.expr(c)?;
                    self.w(")");
                }
                Cond::In(_) => return Err(err(at, "`in` in a when needs a subject: when (x) { in xs -> ... }")),
            }
        }
        Ok(())
    }

    fn fun_decl(&mut self, f: &Fun) -> R<()> {
        self.at(f.line);
        let component = is_upper(&f.name);
        self.push();
        if component {
            self.w(&format!("function {}(__p = {{}}) {{", mangle(&f.name)));
            self.indent += 1;
            let mut has_children = false;
            for p in &f.params {
                self.check_name(&p.name, f.line, 1)?;
                self.nl();
                self.w(&format!("const {} = __p.{}", mangle(&p.name), p.name));
                if let Some(d) = &p.default {
                    self.w(" ?? ");
                    self.expr(d)?;
                }
                self.w(";");
                has_children |= p.name == "children";
                let plain = p.is_fn || is_handler(&p.name) || p.name == "children";
                self.bind(&p.name, if plain { Sym::Local { mutable: false } } else { Sym::Prop });
            }
            if !has_children {
                self.nl();
                self.w("const children = __p.children;");
                self.bind("children", Sym::Local { mutable: false });
            }
            match &f.body {
                FunBody::Block(b) => {
                    self.declare(&b.stmts)?;
                    self.nl();
                    self.w("const __c = [];");
                    self.ui_stmts(&b.stmts)?;
                    self.nl();
                    self.w("return __c.length < 2 ? (__c[0] ?? null) : __c;");
                }
                FunBody::Expr(e) => {
                    self.nl();
                    self.w("return ");
                    let s = Stmt::Expr(e.clone());
                    if self.is_child(&s) {
                        self.child(&s)?;
                    } else {
                        self.expr(e)?;
                    }
                    self.w(";");
                }
            }
            self.indent -= 1;
            self.nl();
            self.w("}");
        } else {
            self.w(&format!("function {}(", mangle(&f.name)));
            for (i, p) in f.params.iter().enumerate() {
                self.check_name(&p.name, f.line, 1)?;
                if i > 0 {
                    self.w(", ");
                }
                self.w(&mangle(&p.name));
                if let Some(d) = &p.default {
                    self.w(" = ");
                    self.expr(d)?;
                }
                self.bind(&p.name, Sym::Local { mutable: false });
            }
            self.w(") ");
            match &f.body {
                FunBody::Block(b) => self.code_block(b, false)?,
                FunBody::Expr(e) => {
                    self.w("{ return ");
                    self.expr(e)?;
                    self.w("; }");
                }
            }
        }
        self.pop();
        Ok(())
    }

    fn assign(&mut self, target: &Expr, op: Option<&str>, value: &Expr) -> R<()> {
        self.at(target.line);
        match &target.kind {
            ExprKind::Ident(n) => match self.lookup(n).cloned() {
                Some(Sym::State { mutable: true }) => {
                    self.w(&mangle(n));
                    match op {
                        None => {
                            self.w(".set(");
                            self.expr(value)?;
                            self.w(")");
                        }
                        Some(op) => {
                            self.w(&format!(".update((__x) => __x {op} ("));
                            self.expr(value)?;
                            self.w("))");
                        }
                    }
                    Ok(())
                }
                Some(Sym::State { mutable: false }) => Err(err(
                    target,
                    format!("`{n}` is a val: declare it with var to assign to it"),
                )),
                Some(Sym::Local { mutable: true }) => {
                    self.w(&mangle(n));
                    self.w(&format!(" {}= ", op.unwrap_or("")));
                    self.expr(value)
                }
                Some(Sym::Local { mutable: false }) => Err(err(
                    target,
                    format!("`{n}` is a val: declare it with var to assign to it"),
                )),
                Some(Sym::Derived) => Err(err(target, format!("`{n}` is derived and cannot be assigned"))),
                Some(Sym::Prop) => Err(err(target, format!("`{n}` is a parameter and cannot be assigned"))),
                Some(Sym::Fun { .. }) => Err(err(target, format!("`{n}` is a function and cannot be assigned"))),
                Some(Sym::Import) => Err(err(target, format!("`{n}` is imported and cannot be assigned"))),
                None => Err(err(target, format!("unknown variable `{n}`"))),
            },
            ExprKind::Member { safe: false, .. } | ExprKind::Index(..) => {
                self.expr(target)?;
                self.w(&format!(" {}= ", op.unwrap_or("")));
                self.expr(value)
            }
            _ => Err(err(target, "cannot assign to this")),
        }
    }

    // ------------------------------------------------------------- UI blocks

    /// A UI block as one JS expression: `null`, a child, an array of
    /// children, or a function run in place when the block also declares or
    /// does things.
    fn ui_block(&mut self, b: &Block) -> R<()> {
        self.push();
        self.declare(&b.stmts)?;
        if b.stmts.iter().all(|s| self.is_child(s)) {
            match b.stmts.as_slice() {
                [] => self.w("null"),
                [one] => self.child(one)?,
                many => {
                    self.w("[");
                    self.indent += 1;
                    for (i, s) in many.iter().enumerate() {
                        if i > 0 {
                            self.w(",");
                        }
                        self.nl();
                        self.child(s)?;
                    }
                    self.indent -= 1;
                    self.nl();
                    self.w("]");
                }
            }
        } else {
            self.w("(() => {");
            self.indent += 1;
            self.nl();
            self.w("const __c = [];");
            self.ui_stmts(&b.stmts)?;
            self.nl();
            self.w("return __c;");
            self.indent -= 1;
            self.nl();
            self.w("})()");
        }
        self.pop();
        Ok(())
    }

    /// The statements of a UI block, pushing children to `__c`. The caller
    /// has declared the block.
    fn ui_stmts(&mut self, stmts: &[Stmt]) -> R<()> {
        for s in stmts {
            self.nl();
            if self.is_child(s) {
                self.w("__c.push(");
                self.child(s)?;
                self.w(");");
            } else if let Stmt::Return(_, line) = s {
                return Err(CompileError::new(*line, 1, "return cannot be used in a UI block"));
            } else {
                self.stmt(s)?;
            }
        }
        Ok(())
    }

    /// The children of a component call, as extra arguments of `__jsx`.
    fn children(&mut self, b: &Block) -> R<()> {
        if b.stmts.iter().all(|s| self.is_child(s)) {
            self.indent += 1;
            for s in &b.stmts {
                self.w(",");
                self.nl();
                self.child(s)?;
            }
            self.indent -= 1;
        } else {
            self.w(", ");
            self.ui_block(b)?;
        }
        Ok(())
    }

    /// `() => ` before an expression that becomes a binding; signals inside
    /// are tracked even when the binding is made inside a handler.
    fn thunk<T>(&mut self, reactive: bool, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        if !reactive {
            return f(self);
        }
        let saved = std::mem::replace(&mut self.peek, 0);
        self.w("() => ");
        let r = f(self);
        self.peek = saved;
        r
    }

    fn child(&mut self, s: &Stmt) -> R<()> {
        match s {
            Stmt::For { var, iter, body, line } => {
                self.at(*line);
                self.check_name(var, *line, 1)?;
                let reactive = self.reads(iter);
                self.thunk(reactive, |g| {
                    g.w("Array.from(");
                    g.expr(iter)?;
                    g.w(&format!(" ?? [], ({}) => ", mangle(var)));
                    g.push();
                    g.bind(var, Sym::Local { mutable: false });
                    g.ui_block(body)?;
                    g.pop();
                    g.w(")");
                    Ok(())
                })
            }
            Stmt::Expr(e) => match &e.kind {
                ExprKind::If { cond, then, els } => {
                    self.at(e.line);
                    let reactive = self.reads(cond);
                    self.thunk(reactive, |g| {
                        g.w("(");
                        g.expr(cond)?;
                        g.w(" ? ");
                        g.ui_block(then)?;
                        g.w(" : ");
                        match els {
                            Some(b) => g.ui_block(b)?,
                            None => g.w("null"),
                        }
                        g.w(")");
                        Ok(())
                    })
                }
                ExprKind::When { subject, arms } => {
                    self.at(e.line);
                    let mut reactive = subject.as_ref().is_some_and(|s| self.reads(s));
                    for a in arms {
                        reactive |= self.conds_read(&a.conds);
                    }
                    self.thunk(reactive, |g| g.when_expr(e, subject.as_deref(), arms, true))
                }
                ExprKind::Call { callee, args, block } if self.is_component(callee) => {
                    self.component(callee, args, block.as_ref())
                }
                ExprKind::Ident(_) if self.is_component(e) => self.component(e, &[], None),
                _ => {
                    let reactive = self.reads(e);
                    self.thunk(reactive, |g| g.expr(e))
                }
            },
            _ => unreachable!("only children reach child()"),
        }
    }

    fn component(&mut self, callee: &Expr, args: &[Arg], block: Option<&Lambda>) -> R<()> {
        self.at(callee.line);
        let shown = match &callee.kind {
            ExprKind::Ident(n) => n.clone(),
            ExprKind::Member { name, .. } => name.clone(),
            _ => String::new(),
        };
        // The props positional arguments fill, if known.
        let positional: Option<Vec<String>> = match &callee.kind {
            ExprKind::Ident(n) => match self.lookup(n) {
                Some(Sym::Fun { params, .. }) => Some(params.clone()),
                Some(_) => None,
                None => match self.comps.get(n) {
                    Some(sh) => Some(sh.iter().cloned().collect()),
                    None => return Err(err(callee, format!("unknown component `{n}`"))),
                },
            },
            _ => None,
        };
        self.w("__jsx(");
        self.expr(callee)?;
        self.w(", {");
        let mut pos = 0;
        for (i, a) in args.iter().enumerate() {
            let key = match &a.name {
                Some(k) => k.clone(),
                None => {
                    let names = positional.as_ref().ok_or_else(|| {
                        err(&a.value, format!(
                            "name this argument, as in {shown}(title = ...): positional arguments need a component built in or declared in this file"
                        ))
                    })?;
                    let k = names.get(pos).ok_or_else(|| {
                        err(&a.value, format!("{shown} takes no positional argument here; name it"))
                    })?;
                    pos += 1;
                    k.clone()
                }
            };
            if key == "children" {
                return Err(err(&a.value, "children go in the trailing block: Name { ... }"));
            }
            if args[..i].iter().any(|b| b.name.as_deref() == Some(key.as_str())) {
                return Err(err(&a.value, format!("`{key}` is given twice")));
            }
            self.w(if i == 0 { " " } else { ", " });
            self.w(&key);
            self.w(": ");
            self.prop_value(&key, &a.value)?;
        }
        self.w(if args.is_empty() { "}" } else { " }" });
        if let Some(l) = block {
            if !l.params.is_empty() {
                return Err(err(callee, "a children block takes no parameters"));
            }
            self.children(&l.body)?;
        }
        self.w(")");
        Ok(())
    }

    fn prop_value(&mut self, key: &str, v: &Expr) -> R<()> {
        if let ExprKind::Lambda(l) = &v.kind {
            return self.lambda(l, is_handler(key));
        }
        if is_handler(key) {
            return self.expr(v);
        }
        let reactive = self.reads(v);
        self.thunk(reactive, |g| g.expr(v))
    }

    // ----------------------------------------------------------- expressions

    fn expr(&mut self, e: &Expr) -> R<()> {
        self.at(e.line);
        match &e.kind {
            ExprKind::Num(n) => self.w(&number(n)),
            ExprKind::Str(parts) => self.string(parts)?,
            ExprKind::Bool(b) => self.w(if *b { "true" } else { "false" }),
            ExprKind::Null => self.w("null"),
            ExprKind::Ident(n) => self.read(e, n)?,
            ExprKind::Ref(n) => {
                if self.lookup(n).is_none() {
                    return Err(err(e, format!("unknown variable `{n}`")));
                }
                self.w(&mangle(n));
            }
            ExprKind::Unary(op, a) => {
                self.w(op);
                self.w("(");
                self.expr(a)?;
                self.w(")");
            }
            ExprKind::Binary(op, a, b) => self.binary(op, a, b)?,
            ExprKind::Member { obj, name, safe } => {
                let paren = matches!(obj.kind, ExprKind::Num(_));
                if paren {
                    self.w("(");
                }
                self.expr(obj)?;
                if paren {
                    self.w(")");
                }
                self.w(if *safe { "?." } else { "." });
                self.w(name);
            }
            ExprKind::Index(a, i) => {
                self.expr(a)?;
                self.w("[");
                self.expr(i)?;
                self.w("]");
            }
            ExprKind::NotNull(a) => self.expr(a)?,
            ExprKind::Call { callee, args, block } => {
                if self.is_component(callee) {
                    self.component(callee, args, block.as_ref())?
                } else {
                    self.call(e, callee, args, block.as_ref())?
                }
            }
            ExprKind::Lambda(l) => self.lambda(l, false)?,
            ExprKind::If { cond, then, els } => {
                self.w("(");
                self.expr(cond)?;
                self.w(" ? ");
                self.value_block(then)?;
                self.w(" : ");
                match els {
                    Some(b) => self.value_block(b)?,
                    None => self.w("undefined"),
                }
                self.w(")");
            }
            ExprKind::When { subject, arms } => self.when_expr(e, subject.as_deref(), arms, false)?,
        }
        Ok(())
    }

    fn read(&mut self, e: &Expr, n: &str) -> R<()> {
        match self.lookup(n) {
            Some(Sym::State { .. } | Sym::Derived) => {
                self.w(&mangle(n));
                self.w(if self.peek > 0 { ".peek()" } else { "()" });
            }
            Some(Sym::Prop) => {
                self.helpers.insert("__v");
                self.w(&format!("__v({})", mangle(n)));
            }
            Some(_) => self.w(&mangle(n)),
            None => {
                if n.starts_with("__") {
                    return Err(err(e, format!("names starting with __ are reserved: {n}")));
                }
                // A global: a component, `log`, `Math`...
                self.w(n);
            }
        }
        Ok(())
    }

    fn binary(&mut self, op: &str, a: &Expr, b: &Expr) -> R<()> {
        let (open, mid, close) = match op {
            "?:" => ("(", " ?? ", ")"),
            "==" | "!=" => {
                let null = matches!(a.kind, ExprKind::Null) || matches!(b.kind, ExprKind::Null);
                self.w("(");
                self.expr(a)?;
                self.w(&format!(" {op}{} ", if null { "" } else { "=" }));
                self.expr(b)?;
                self.w(")");
                return Ok(());
            }
            ".." => {
                self.helpers.insert("__range");
                ("__range(", ", ", ")")
            }
            "in" => {
                self.helpers.insert("__in");
                ("__in(", ", ", ")")
            }
            "to" => ("[", ", ", "]"),
            _ => {
                self.w("(");
                self.expr(a)?;
                self.w(&format!(" {op} "));
                self.expr(b)?;
                self.w(")");
                return Ok(());
            }
        };
        self.w(open);
        self.expr(a)?;
        self.w(mid);
        self.expr(b)?;
        self.w(close);
        Ok(())
    }

    fn string(&mut self, parts: &[StrPart]) -> R<()> {
        if let [StrPart::Lit(s)] = parts {
            self.w(&quote(s));
            return Ok(());
        }
        self.w("`");
        for p in parts {
            match p {
                StrPart::Lit(s) => self.w(&template_lit(s)),
                StrPart::Expr(e) => {
                    self.w("${");
                    self.expr(e)?;
                    self.w("}");
                }
            }
        }
        self.w("`");
        Ok(())
    }

    /// A block used as a value: its one expression, or a function run in
    /// place that returns the last one.
    fn value_block(&mut self, b: &Block) -> R<()> {
        match b.stmts.as_slice() {
            [] => self.w("undefined"),
            [Stmt::Expr(e)] => self.expr(e)?,
            _ => {
                self.w("(() => ");
                self.code_block(b, true)?;
                self.w(")()");
            }
        }
        Ok(())
    }

    fn when_expr(&mut self, e: &Expr, subject: Option<&Expr>, arms: &[Arm], ui: bool) -> R<()> {
        if subject.is_some() {
            self.w("((__w) => ");
        } else {
            self.w("(");
        }
        let mut has_else = false;
        for arm in arms {
            if arm.conds.is_empty() {
                if ui { self.ui_block(&arm.body)? } else { self.value_block(&arm.body)? }
                has_else = true;
                break;
            }
            self.w("(");
            self.conds(e, subject.is_some(), &arm.conds)?;
            self.w(") ? ");
            if ui { self.ui_block(&arm.body)? } else { self.value_block(&arm.body)? }
            self.w(" : ");
        }
        if !has_else {
            self.w(if ui { "null" } else { "undefined" });
        }
        self.w(")");
        if let Some(s) = subject {
            self.w("(");
            self.expr(s)?;
            self.w(")");
        }
        Ok(())
    }

    fn lambda(&mut self, l: &Lambda, handler: bool) -> R<()> {
        let params: Vec<String> = if l.params.is_empty() {
            vec!["it".into()]
        } else {
            l.params.clone()
        };
        if handler {
            self.peek += 1;
        }
        self.push();
        for p in &params {
            self.bind(p, Sym::Local { mutable: false });
        }
        let names: Vec<String> = params.iter().map(|p| mangle(p)).collect();
        self.w(&format!("({}) => ", names.join(", ")));
        let r = match l.body.stmts.as_slice() {
            [Stmt::Expr(e)] if !matches!(e.kind, ExprKind::If { .. } | ExprKind::When { .. }) => {
                self.w("(");
                let r = self.expr(e);
                self.w(")");
                r
            }
            _ => self.code_block(&l.body, true),
        };
        self.pop();
        if handler {
            self.peek -= 1;
        }
        r
    }

    fn call(&mut self, e: &Expr, callee: &Expr, args: &[Arg], block: Option<&Lambda>) -> R<()> {
        if let ExprKind::Ident(n) = &callee.kind
            && self.lookup(n).is_none()
            && self.builtin(e, n, args, block)?
        {
            return Ok(());
        }
        // Named arguments: only for functions declared here, whose
        // parameters are known.
        let ordered: Vec<Option<&Expr>> = if args.iter().any(|a| a.name.is_some()) {
            let params = match &callee.kind {
                ExprKind::Ident(n) => match self.lookup(n) {
                    Some(Sym::Fun { params, .. }) => params.clone(),
                    _ => {
                        return Err(err(e, format!(
                            "named arguments need a function declared in this file; `{n}` is not"
                        )));
                    }
                },
                _ => return Err(err(e, "named arguments need a function declared in this file")),
            };
            let mut out: Vec<Option<&Expr>> = vec![None; params.len()];
            let mut pos = 0;
            for a in args {
                let i = match &a.name {
                    Some(name) => params
                        .iter()
                        .position(|p| p == name)
                        .ok_or_else(|| err(&a.value, format!("no parameter named `{name}`")))?,
                    None => {
                        pos += 1;
                        pos - 1
                    }
                };
                if i >= out.len() {
                    return Err(err(&a.value, "too many arguments"));
                }
                out[i] = Some(&a.value);
            }
            while out.last().is_some_and(Option::is_none) {
                out.pop();
            }
            out
        } else {
            args.iter().map(|a| Some(&a.value)).collect()
        };
        self.expr(callee)?;
        self.w("(");
        for (i, a) in ordered.iter().enumerate() {
            if i > 0 {
                self.w(", ");
            }
            match a {
                Some(a) => self.expr(a)?,
                None => self.w("undefined"),
            }
        }
        if let Some(l) = block {
            if !ordered.is_empty() {
                self.w(", ");
            }
            self.lambda(l, false)?;
        }
        self.w(")");
        Ok(())
    }

    /// Functions the language provides. Whether `n` was one.
    fn builtin(&mut self, e: &Expr, n: &str, args: &[Arg], block: Option<&Lambda>) -> R<bool> {
        let list = |g: &mut Self, open: &str, close: &str| -> R<bool> {
            if let Some(a) = args.iter().find(|a| a.name.is_some()) {
                return Err(err(&a.value, format!("{n} takes no named arguments")));
            }
            g.w(open);
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    g.w(", ");
                }
                g.expr(&a.value)?;
            }
            g.w(close);
            Ok(true)
        };
        let block_only = |what: &str| -> R<&Lambda> {
            match block {
                Some(l) if args.is_empty() && l.params.is_empty() => Ok(l),
                _ => Err(err(e, format!("{what} takes a block: {what} {{ ... }}"))),
            }
        };
        match n {
            "state" if block.is_none() => list(self, "signal(", ")"),
            "persist" if block.is_none() => list(self, "persist(", ")"),
            "listOf" | "mutableListOf" | "arrayOf" if block.is_none() => list(self, "[", "]"),
            "setOf" | "mutableSetOf" if block.is_none() => list(self, "new Set([", "])"),
            "mapOf" | "mutableMapOf" if block.is_none() => list(self, "Object.fromEntries([", "])"),
            "println" if block.is_none() => list(self, "log(", ")"),
            "derived" => {
                let l = block_only("derived")?;
                self.w("memo(");
                let saved = std::mem::replace(&mut self.peek, 0);
                self.w("() => ");
                self.value_block(&l.body)?;
                self.peek = saved;
                self.w(")");
                Ok(true)
            }
            "untrack" => {
                let l = block_only("untrack")?;
                self.peek += 1;
                self.w("(");
                self.value_block(&l.body)?;
                self.w(")");
                self.peek -= 1;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::compile;

    const COMPS: &[(&str, Option<&str>)] = &[
        ("Column", None),
        ("Row", None),
        ("Text", Some("text")),
        ("Button", Some("label")),
    ];

    fn js(src: &str) -> String {
        compile(src, COMPS).unwrap_or_else(|e| panic!("{e}")).code
    }

    fn fails(src: &str) -> String {
        compile(src, COMPS).unwrap_err().to_string()
    }

    #[test]
    fn signals_in_props_become_bindings() {
        let out = js(r#"
var count = state(0)
export default Column(gap = 4) {
    Text("Clicks: $count")
    Text("static")
    Button("More", onClick = { count += 1 })
}
"#);
        assert!(out.contains("const count = signal(0);"), "{out}");
        assert!(out.contains("text: () => `Clicks: ${count()}`"), "{out}");
        assert!(out.contains(r#"__jsx(Text, { text: "static" })"#), "{out}");
        assert!(out.contains("onClick: (it) => {"), "{out}");
        assert!(out.contains("count.update((__x) => __x + (1));"), "{out}");
    }

    #[test]
    fn control_flow_reading_signals_is_reactive() {
        let out = js(r#"
var n = state(0)
val items = state(listOf("a", "b"))
val fixed = listOf(1)
export default Column {
    if (n > 3) Text("many")
    for (i in items) Text(i)
    for (i in fixed) Text("$i")
}
"#);
        assert!(out.contains("() => ((n() > 3) ? __jsx(Text"), "{out}");
        assert!(out.contains("() => Array.from(items() ?? [], (i) =>"), "{out}");
        assert!(out.contains("Array.from(fixed ?? [], (i) =>"), "{out}");
        assert!(!out.contains("() => Array.from(fixed"), "{out}");
    }

    #[test]
    fn handlers_peek() {
        let out = js(r#"
var n = state(0)
export default Button("x", onClick = { log("n is $n") })
"#);
        assert!(out.contains("n.peek()"), "{out}");
    }

    #[test]
    fn functions_that_read_signals_are_reactive() {
        let out = js(r#"
var n = state(0)
fun label() = "n=$n"
fun twice(x: Int) = x * 2
export default Column {
    Text(label())
    Text("${twice(2)}")
}
"#);
        assert!(out.contains("text: () => label()"), "{out}");
        assert!(out.contains("text: `${twice(2)}`"), "{out}");
    }

    #[test]
    fn components_take_props_as_values_or_bindings() {
        let out = js(r#"
fun Card(title: String, onPick: () -> Unit = {}) {
    Text("[$title]")
    children
}
var n = state(1)
export default Card("n$n", onPick = { n = 0 }) { Text("inside") }
"#);
        assert!(out.contains("function Card(__p = {})"), "{out}");
        assert!(out.contains("text: () => `[${__v(title)}]`"), "{out}");
        assert!(out.contains("title: () => `n${n()}`"), "{out}");
        assert!(out.contains("n.set(0)"), "{out}");
    }

    #[test]
    fn derived_and_untrack() {
        let out = js(r#"
var n = state(2)
val sq = derived { n * n }
export default Text(untrack { "first: $n" } + " now: $sq")
"#);
        assert!(out.contains("const sq = memo(() => (n() * n()));"), "{out}");
        assert!(out.contains("n.peek()"), "{out}");
        assert!(out.contains("sq()"), "{out}");
    }

    #[test]
    fn when_in_a_ui_block() {
        let out = js(r#"
var mode = state("a")
export default Column {
    when (mode) {
        "a" -> Text("A")
        "b", "c" -> Text("BC")
        else -> Text("?")
    }
}
"#);
        assert!(out.contains("() => ((__w) => (__w === (\"a\")) ?"), "{out}");
        assert!(out.contains("(mode())"), "{out}");
    }

    /// The example in ADR 0033 compiles to what the ADR shows.
    #[test]
    fn adr_example() {
        let out = js(r#"import Card from "@kit/card"

var count = state(0)
val items = state(listOf("a", "b"))

export default Column(gap = 4) {
    Text("Cliques: $count")
    Button("Mais", onClick = { count += 1 })
    if (count > 3) Text("muito!", tone = "warning")
    for (item in items) Card(key = item, title = item)
}
"#);
        assert!(out.contains("() => ((count() > 3) ? __jsx(Text"), "{out}");
        assert!(out.contains("() => Array.from(items() ?? [], (item) => __jsx(Card, { key: item, title: item }))"), "{out}");
    }

    #[test]
    fn mistakes_are_reported_where_they_are() {
        assert_eq!(fails("export default Nope()"), "1:16: unknown component `Nope`");
        assert!(fails("val x = 1\nx = 2").starts_with("2:1: `x` is a val"));
        assert!(fails("val n = state(0)\nfun f() { n = 1 }").contains("declare it with var"));
        assert!(fails("export default Column(\"x\")").contains("takes no positional argument"));
        assert!(fails("var d = derived { 1 }").contains("declare it with val"));
        assert!(fails("val __x = 1").contains("reserved"));
    }

    #[test]
    fn each_output_line_maps_to_its_source_line() {
        let out = compile("val a = 1\n\nexport default Column {\n    Text(\"x\")\n}\n", COMPS).unwrap();
        let lines: Vec<&str> = out.code.lines().collect();
        assert_eq!(lines.len(), out.lines.len());
        let text = lines.iter().position(|l| l.contains("Text")).unwrap();
        assert_eq!(out.lines[text], 4);
        assert_eq!(out.lines[0], 1);
    }
}
