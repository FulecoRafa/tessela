//! Recursive descent for statements, precedence climbing for expressions.

use crate::ast::*;
use crate::lexer::{Part, Tok, Token};
use crate::{CompileError, MAX_DEPTH};

/// Words that cannot name a variable. `from`, `default` and `to` are only
/// special where they appear.
const KEYWORDS: &[&str] = &[
    "val", "var", "fun", "if", "else", "when", "for", "while", "in", "return", "import", "export",
    "true", "false", "null", "break", "continue",
];

pub fn parse(toks: Vec<Token>) -> Result<Block, CompileError> {
    let mut p = Parser {
        toks,
        i: 0,
        depth: 0,
        peak: 0,
    };
    let mut stmts = Vec::new();
    p.skip_semis();
    while !p.at_eof() {
        stmts.push(p.top_statement()?);
        p.end_statement()?;
    }
    Ok(Block { stmts })
}

struct Parser {
    toks: Vec<Token>,
    i: usize,
    /// The height of the tree above what is being parsed; see `enter`.
    depth: usize,
    /// The highest `depth` since the last `mark`.
    peak: usize,
}

type R<T> = Result<T, CompileError>;

impl Parser {
    fn peek(&self) -> &Token {
        &self.toks[self.i.min(self.toks.len() - 1)]
    }

    fn peek_at(&self, n: usize) -> &Token {
        &self.toks[(self.i + n).min(self.toks.len() - 1)]
    }

    fn next(&mut self) -> Token {
        let t = self.peek().clone();
        if self.i < self.toks.len() {
            self.i += 1;
        }
        t
    }

    /// Go one level deeper, failing past `MAX_DEPTH`: the tree this builds
    /// is walked recursively, by this parser and by every later pass.
    fn enter(&mut self) -> R<()> {
        self.depth += 1;
        self.peak = self.peak.max(self.depth);
        if self.depth > MAX_DEPTH {
            let t = self.peek();
            return Err(self.err_at(t, format!("nested more than {MAX_DEPTH} levels deep")));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    /// Before an operand that a loop then wraps (`a.b.c`, `a + b + c`): the
    /// loop builds a tree as tall as the operand plus one per wrap, without
    /// recursing, so the operand's height must stay counted. `mark`, parse
    /// the operand, `hold` its height, `enter` once per wrap, then `release`.
    fn mark(&mut self) -> (usize, usize) {
        let outer = std::mem::replace(&mut self.peak, self.depth);
        (self.depth, outer)
    }

    fn hold(&mut self) {
        self.depth = self.peak;
    }

    fn release(&mut self, (depth, outer): (usize, usize)) {
        self.depth = depth;
        self.peak = self.peak.max(outer);
    }

    fn at_eof(&self) -> bool {
        self.peek().tok == Tok::Eof
    }

    fn is_punct(&self, p: &str) -> bool {
        matches!(self.peek().tok, Tok::Punct(q) if q == p)
    }

    fn is_word(&self, w: &str) -> bool {
        matches!(&self.peek().tok, Tok::Ident(s) if s == w)
    }

    fn eat_punct(&mut self, p: &str) -> bool {
        let yes = self.is_punct(p);
        if yes {
            self.i += 1;
        }
        yes
    }

    fn eat_word(&mut self, w: &str) -> bool {
        let yes = self.is_word(w);
        if yes {
            self.i += 1;
        }
        yes
    }

    fn err_at(&self, t: &Token, msg: impl Into<String>) -> CompileError {
        CompileError::new(t.line, t.col, msg)
    }

    fn describe(t: &Token) -> String {
        match &t.tok {
            Tok::Ident(s) => format!("'{s}'"),
            Tok::Num(n) => format!("'{n}'"),
            Tok::Str(_) => "a string".into(),
            Tok::Punct(p) => format!("'{p}'"),
            Tok::Eof => "the end of the file".into(),
        }
    }

    fn expect_punct(&mut self, p: &str) -> R<Token> {
        if self.is_punct(p) {
            Ok(self.next())
        } else {
            let t = self.peek();
            Err(self.err_at(t, format!("expected '{p}', found {}", Self::describe(t))))
        }
    }

    fn expect_word(&mut self, w: &str) -> R<()> {
        if self.eat_word(w) {
            Ok(())
        } else {
            let t = self.peek();
            Err(self.err_at(t, format!("expected '{w}', found {}", Self::describe(t))))
        }
    }

    /// A name that is not a keyword.
    fn name(&mut self) -> R<String> {
        let t = self.next();
        match t.tok {
            Tok::Ident(s) if !KEYWORDS.contains(&s.as_str()) => Ok(s),
            _ => Err(self.err_at(&t, format!("expected a name, found {}", Self::describe(&t)))),
        }
    }

    fn string_lit(&mut self) -> R<String> {
        let t = self.next();
        match &t.tok {
            Tok::Str(parts) => match parts.as_slice() {
                [Part::Lit(s)] => Ok(s.clone()),
                _ => Err(self.err_at(&t, "expected a plain string, without templates")),
            },
            _ => Err(self.err_at(&t, format!("expected a string, found {}", Self::describe(&t)))),
        }
    }

    fn skip_semis(&mut self) {
        while self.eat_punct(";") {}
    }

    /// After a statement: a `;`, a newline, a `}` or the end.
    fn end_statement(&mut self) -> R<()> {
        if self.eat_punct(";") {
            self.skip_semis();
            return Ok(());
        }
        let t = self.peek();
        if t.nl || matches!(t.tok, Tok::Punct("}") | Tok::Eof) {
            return Ok(());
        }
        Err(self.err_at(
            t,
            format!("expected a new line or ';' before {}", Self::describe(t)),
        ))
    }

    // ------------------------------------------------------------ statements

    fn top_statement(&mut self) -> R<Stmt> {
        if self.is_word("import") {
            return self.import();
        }
        if self.is_word("export") {
            let t = self.next();
            if self.eat_word("default") {
                if self.is_word("fun") {
                    return Ok(Stmt::ExportDefault(Box::new(Stmt::Fun(self.fun()?))));
                }
                return Ok(Stmt::ExportDefault(Box::new(Stmt::Expr(self.expr()?))));
            }
            let inner = self.statement()?;
            return match inner {
                Stmt::Val { .. } | Stmt::Fun(_) => Ok(Stmt::Export(Box::new(inner))),
                _ => Err(self.err_at(&t, "only val, var and fun can be exported")),
            };
        }
        self.statement()
    }

    fn import(&mut self) -> R<Stmt> {
        let line = self.next().line;
        let mut default = None;
        let mut named = Vec::new();
        if !self.is_punct("{") {
            default = Some(self.name()?);
            self.eat_punct(",");
        }
        if self.eat_punct("{") {
            while !self.eat_punct("}") {
                let name = self.name()?;
                let local = if self.eat_word("as") { self.name()? } else { name.clone() };
                named.push((name, local));
                if !self.eat_punct(",") {
                    self.expect_punct("}")?;
                    break;
                }
            }
        }
        self.expect_word("from")?;
        let from = self.string_lit()?;
        Ok(Stmt::Import {
            default,
            named,
            from,
            line,
        })
    }

    fn statement(&mut self) -> R<Stmt> {
        let t = self.peek().clone();
        match &t.tok {
            Tok::Ident(w) if w == "val" || w == "var" => {
                self.next();
                let (line, col) = (self.peek().line, self.peek().col);
                let name = self.name()?;
                if self.eat_punct(":") {
                    self.skip_type()?;
                }
                self.expect_punct("=")?;
                let init = self.expr()?;
                Ok(Stmt::Val {
                    mutable: w == "var",
                    name,
                    init,
                    line,
                    col,
                })
            }
            Tok::Ident(w) if w == "fun" => Ok(Stmt::Fun(self.fun()?)),
            Tok::Ident(w) if w == "return" => {
                self.next();
                let n = self.peek();
                let value = if n.nl || matches!(n.tok, Tok::Punct("}" | ";") | Tok::Eof) {
                    None
                } else {
                    Some(self.expr()?)
                };
                Ok(Stmt::Return(value, t.line))
            }
            Tok::Ident(w) if w == "break" => {
                self.next();
                Ok(Stmt::Break(t.line))
            }
            Tok::Ident(w) if w == "continue" => {
                self.next();
                Ok(Stmt::Continue(t.line))
            }
            Tok::Ident(w) if w == "for" => {
                self.next();
                self.expect_punct("(")?;
                let var = self.name()?;
                if self.eat_punct(":") {
                    self.skip_type()?;
                }
                self.expect_word("in")?;
                let iter = self.expr()?;
                self.expect_punct(")")?;
                let body = self.branch()?;
                Ok(Stmt::For {
                    var,
                    iter,
                    body,
                    line: t.line,
                })
            }
            Tok::Ident(w) if w == "while" => {
                self.next();
                self.expect_punct("(")?;
                let cond = self.expr()?;
                self.expect_punct(")")?;
                let body = self.branch()?;
                Ok(Stmt::While {
                    cond,
                    body,
                    line: t.line,
                })
            }
            Tok::Ident(w) if w == "import" || w == "export" => {
                Err(self.err_at(&t, format!("'{w}' only at the top of the file")))
            }
            _ => {
                let e = self.expr()?;
                let n = self.peek().clone();
                if n.nl {
                    return Ok(Stmt::Expr(e));
                }
                let op = match n.tok {
                    Tok::Punct("=") => None,
                    Tok::Punct("+=") => Some("+"),
                    Tok::Punct("-=") => Some("-"),
                    Tok::Punct("*=") => Some("*"),
                    Tok::Punct("/=") => Some("/"),
                    Tok::Punct("%=") => Some("%"),
                    Tok::Punct(p @ ("++" | "--")) => {
                        self.next();
                        let one = Expr {
                            kind: ExprKind::Num("1".into()),
                            line: n.line,
                            col: n.col,
                        };
                        return Ok(Stmt::Assign {
                            target: e,
                            op: Some(if p == "++" { "+" } else { "-" }),
                            value: one,
                        });
                    }
                    _ => return Ok(Stmt::Expr(e)),
                };
                self.next();
                let value = self.expr()?;
                Ok(Stmt::Assign {
                    target: e,
                    op,
                    value,
                })
            }
        }
    }

    fn fun(&mut self) -> R<Fun> {
        let line = self.next().line;
        let name = self.name()?;
        self.expect_punct("(")?;
        let mut params = Vec::new();
        while !self.eat_punct(")") {
            let pname = self.name()?;
            let mut is_fn = false;
            if self.eat_punct(":") {
                is_fn = self.skip_type()?;
            }
            let default = if self.eat_punct("=") { Some(self.expr()?) } else { None };
            params.push(Param {
                name: pname,
                is_fn,
                default,
            });
            if !self.eat_punct(",") {
                self.expect_punct(")")?;
                break;
            }
        }
        if self.eat_punct(":") {
            self.skip_type()?;
        }
        let body = if self.eat_punct("=") {
            FunBody::Expr(self.expr()?)
        } else {
            FunBody::Block(self.block()?)
        };
        Ok(Fun {
            name,
            params,
            body,
            line,
        })
    }

    /// Skips a type; whether it is a function type.
    fn skip_type(&mut self) -> R<bool> {
        if self.eat_punct("(") {
            while !self.eat_punct(")") {
                self.skip_type()?;
                if !self.eat_punct(",") {
                    self.expect_punct(")")?;
                    break;
                }
            }
            self.expect_punct("->")?;
            self.skip_type()?;
            self.eat_punct("?");
            return Ok(true);
        }
        self.name()?;
        while self.eat_punct(".") {
            self.name()?;
        }
        if self.eat_punct("<") {
            loop {
                if !self.eat_punct("*") {
                    self.skip_type()?;
                }
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.expect_punct(">")?;
        }
        self.eat_punct("?");
        Ok(false)
    }

    fn block(&mut self) -> R<Block> {
        self.expect_punct("{")?;
        self.block_rest()
    }

    /// Statements up to the closing brace; the opening one is consumed.
    fn block_rest(&mut self) -> R<Block> {
        self.enter()?;
        let mut stmts = Vec::new();
        self.skip_semis();
        while !self.eat_punct("}") {
            if self.at_eof() {
                let t = self.peek();
                return Err(self.err_at(t, "expected '}'"));
            }
            stmts.push(self.statement()?);
            self.end_statement()?;
        }
        self.leave();
        Ok(Block { stmts })
    }

    /// The body of `if`, `else`, `for`, `while` or a `when` arm: a block, or
    /// one statement.
    fn branch(&mut self) -> R<Block> {
        if self.is_punct("{") {
            self.block()
        } else {
            self.enter()?;
            let stmt = self.statement()?;
            self.leave();
            Ok(Block { stmts: vec![stmt] })
        }
    }

    // ----------------------------------------------------------- expressions

    pub fn expr(&mut self) -> R<Expr> {
        self.enter()?;
        let e = self.binary(1)?;
        self.leave();
        Ok(e)
    }

    fn binop(&self) -> Option<(&'static str, u8)> {
        let t = self.peek();
        let (op, prec) = match &t.tok {
            Tok::Punct("||") => ("||", 1),
            Tok::Punct("&&") => ("&&", 2),
            Tok::Punct("==") => ("==", 3),
            Tok::Punct("!=") => ("!=", 3),
            Tok::Punct(p @ ("<" | ">" | "<=" | ">=")) => (*p, 4),
            Tok::Ident(w) if w == "in" => ("in", 5),
            Tok::Punct("?:") => ("?:", 6),
            Tok::Ident(w) if w == "to" => ("to", 7),
            Tok::Punct("..") => ("..", 8),
            Tok::Punct(p @ ("+" | "-")) => (*p, 9),
            Tok::Punct(p @ ("*" | "/" | "%")) => (*p, 10),
            _ => return None,
        };
        // On a new line, only these continue the expression above.
        if t.nl && !matches!(op, "?:" | "&&" | "||") {
            return None;
        }
        Some((op, prec))
    }

    fn binary(&mut self, min: u8) -> R<Expr> {
        let m = self.mark();
        let mut lhs = self.unary()?;
        self.hold();
        while let Some((op, prec)) = self.binop() {
            if prec < min {
                break;
            }
            self.next();
            self.enter()?;
            let rhs = self.binary(prec + 1)?;
            lhs = Expr {
                line: lhs.line,
                col: lhs.col,
                kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)),
            };
        }
        self.release(m);
        Ok(lhs)
    }

    fn unary(&mut self) -> R<Expr> {
        let t = self.peek().clone();
        let op = match t.tok {
            Tok::Punct("-") => "-",
            Tok::Punct("+") => "+",
            Tok::Punct("!") => "!",
            Tok::Punct("::") => {
                self.next();
                let name = self.name()?;
                return Ok(Expr {
                    kind: ExprKind::Ref(name),
                    line: t.line,
                    col: t.col,
                });
            }
            _ => {
                let m = self.mark();
                let p = self.primary()?;
                self.hold();
                let e = self.postfix(p)?;
                self.release(m);
                return Ok(e);
            }
        };
        self.next();
        self.enter()?;
        let e = self.unary()?;
        self.leave();
        Ok(Expr {
            kind: ExprKind::Unary(op, Box::new(e)),
            line: t.line,
            col: t.col,
        })
    }

    /// Wraps `e` once per suffix; see `mark`.
    fn postfix(&mut self, mut e: Expr) -> R<Expr> {
        loop {
            let t = self.peek().clone();
            let at = |kind| Expr {
                kind,
                line: e.line,
                col: e.col,
            };
            match t.tok {
                Tok::Punct(p @ ("." | "?.")) => {
                    self.enter()?;
                    self.next();
                    let n = self.next();
                    let Tok::Ident(name) = n.tok else {
                        return Err(self.err_at(&n, "expected a name after '.'"));
                    };
                    e = Expr {
                        kind: ExprKind::Member {
                            obj: Box::new(e.clone()),
                            name,
                            safe: p == "?.",
                        },
                        line: e.line,
                        col: e.col,
                    };
                }
                _ if t.nl => break,
                Tok::Punct("!!") => {
                    self.enter()?;
                    self.next();
                    e = at(ExprKind::NotNull(Box::new(e.clone())));
                }
                Tok::Punct("(") => {
                    self.enter()?;
                    self.next();
                    let args = self.args()?;
                    let block = if self.is_punct("{") && !self.peek().nl {
                        self.next();
                        Some(self.lambda_rest()?)
                    } else {
                        None
                    };
                    e = at(ExprKind::Call {
                        callee: Box::new(e.clone()),
                        args,
                        block,
                    });
                }
                Tok::Punct("[") => {
                    self.enter()?;
                    self.next();
                    let idx = self.expr()?;
                    self.expect_punct("]")?;
                    e = at(ExprKind::Index(Box::new(e.clone()), Box::new(idx)));
                }
                // A trailing lambda after a name: `Column { ... }`.
                Tok::Punct("{") if matches!(e.kind, ExprKind::Ident(_) | ExprKind::Member { .. }) => {
                    self.enter()?;
                    self.next();
                    let block = Some(self.lambda_rest()?);
                    e = at(ExprKind::Call {
                        callee: Box::new(e.clone()),
                        args: vec![],
                        block,
                    });
                }
                _ => break,
            }
        }
        Ok(e)
    }

    fn args(&mut self) -> R<Vec<Arg>> {
        let mut args = Vec::new();
        while !self.eat_punct(")") {
            let named = matches!(&self.peek().tok, Tok::Ident(s) if !KEYWORDS.contains(&s.as_str()))
                && matches!(self.peek_at(1).tok, Tok::Punct("="));
            let name = if named {
                let n = self.name()?;
                self.next();
                Some(n)
            } else {
                None
            };
            let value = self.expr()?;
            args.push(Arg { name, value });
            if !self.eat_punct(",") {
                self.expect_punct(")")?;
                break;
            }
        }
        Ok(args)
    }

    /// A lambda after its `{`: `x, y -> body` or just `body`.
    fn lambda_rest(&mut self) -> R<Lambda> {
        let mut j = 0;
        let mut has_params = false;
        loop {
            match &self.peek_at(j).tok {
                Tok::Ident(s) if !KEYWORDS.contains(&s.as_str()) => j += 1,
                _ => break,
            }
            match self.peek_at(j).tok {
                Tok::Punct(",") => j += 1,
                Tok::Punct("->") => {
                    has_params = true;
                    break;
                }
                _ => break,
            }
        }
        let mut params = Vec::new();
        if has_params {
            while !self.eat_punct("->") {
                params.push(self.name()?);
                self.eat_punct(",");
            }
        }
        Ok(Lambda {
            params,
            body: self.block_rest()?,
        })
    }

    fn primary(&mut self) -> R<Expr> {
        let t = self.next();
        let at = |kind| Expr {
            kind,
            line: t.line,
            col: t.col,
        };
        Ok(match &t.tok {
            Tok::Num(n) => at(ExprKind::Num(n.clone())),
            Tok::Str(parts) => {
                let mut out = Vec::new();
                for part in parts {
                    out.push(match part {
                        Part::Lit(s) => StrPart::Lit(s.clone()),
                        Part::Expr(toks) => {
                            let mut p = Parser {
                                toks: toks.clone(),
                                i: 0,
                                depth: self.depth,
                                peak: self.depth,
                            };
                            let e = p.expr()?;
                            self.peak = self.peak.max(p.peak);
                            if !p.at_eof() {
                                let t = p.peek();
                                return Err(p.err_at(
                                    t,
                                    format!("unexpected {} in template", Self::describe(t)),
                                ));
                            }
                            StrPart::Expr(e)
                        }
                    });
                }
                at(ExprKind::Str(out))
            }
            Tok::Punct("(") => {
                let e = self.expr()?;
                self.expect_punct(")")?;
                e
            }
            Tok::Punct("{") => at(ExprKind::Lambda(self.lambda_rest()?)),
            Tok::Ident(w) => match w.as_str() {
                "true" => at(ExprKind::Bool(true)),
                "false" => at(ExprKind::Bool(false)),
                "null" => at(ExprKind::Null),
                "if" => {
                    self.expect_punct("(")?;
                    let cond = self.expr()?;
                    self.expect_punct(")")?;
                    let then = self.branch()?;
                    // `else` may start the next line.
                    let save = self.i;
                    self.skip_semis();
                    let els = if self.eat_word("else") {
                        Some(self.branch()?)
                    } else {
                        self.i = save;
                        None
                    };
                    at(ExprKind::If {
                        cond: Box::new(cond),
                        then,
                        els,
                    })
                }
                "when" => {
                    let subject = if self.eat_punct("(") {
                        let s = self.expr()?;
                        self.expect_punct(")")?;
                        Some(Box::new(s))
                    } else {
                        None
                    };
                    self.expect_punct("{")?;
                    let mut arms = Vec::new();
                    self.skip_semis();
                    while !self.eat_punct("}") {
                        let mut conds = Vec::new();
                        if !self.eat_word("else") {
                            loop {
                                conds.push(if self.eat_word("in") {
                                    Cond::In(self.expr()?)
                                } else {
                                    Cond::Expr(self.expr()?)
                                });
                                if !self.eat_punct(",") {
                                    break;
                                }
                            }
                        }
                        self.expect_punct("->")?;
                        let body = self.branch()?;
                        arms.push(Arm { conds, body });
                        self.end_statement()?;
                    }
                    at(ExprKind::When { subject, arms })
                }
                w if KEYWORDS.contains(&w) => {
                    return Err(self.err_at(&t, format!("unexpected '{w}'")));
                }
                _ => at(ExprKind::Ident(w.clone())),
            },
            _ => return Err(self.err_at(&t, format!("unexpected {}", Self::describe(&t)))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    fn parse_src(src: &str) -> Block {
        parse(lex(src).unwrap()).unwrap()
    }

    fn parse_err(src: &str) -> String {
        parse(lex(src).unwrap()).unwrap_err().to_string()
    }

    #[test]
    fn trailing_block_only_on_the_same_line() {
        let b = parse_src("Column(gap = 4) { Text(\"a\") }");
        let Stmt::Expr(Expr { kind: ExprKind::Call { args, block, .. }, .. }) = &b.stmts[0] else {
            panic!("{b:?}")
        };
        assert_eq!(args[0].name.as_deref(), Some("gap"));
        assert_eq!(block.as_ref().unwrap().body.stmts.len(), 1);

        let b = parse_src("val x = f()\n{ 1 }");
        assert_eq!(b.stmts.len(), 2);
    }

    #[test]
    fn else_may_start_a_new_line() {
        let b = parse_src("if (a) b()\nelse c()");
        assert_eq!(b.stmts.len(), 1);
    }

    #[test]
    fn statements_need_a_separator() {
        assert!(parse_err("val a = 1 val b = 2").contains("new line"));
    }

    #[test]
    fn lambda_params() {
        let b = parse_src("xs.map { x, i -> x + i }");
        let Stmt::Expr(Expr { kind: ExprKind::Call { block: Some(l), .. }, .. }) = &b.stmts[0] else {
            panic!("{b:?}")
        };
        assert_eq!(l.params, ["x", "i"]);
    }
}
