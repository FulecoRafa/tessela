//! Tokens. A newline matters only where a statement can end: directly in a
//! block or at the top level, not inside `(...)` or `[...]`. Each token says
//! whether such a newline came before it.

use crate::{CompileError, MAX_DEPTH};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    Num(String),
    Str(Vec<Part>),
    Punct(&'static str),
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Lit(String),
    /// The tokens of `${...}` or `$name`, ending with `Eof`.
    Expr(Vec<Token>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
    pub col: u32,
    /// A statement-ending newline comes before this token.
    pub nl: bool,
}

/// Longest first.
const PUNCT: &[&str] = &[
    "?.", "?:", "!!", "..", "->", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=", "%=",
    "++", "--", "::", "(", ")", "[", "]", "{", "}", ",", ".", ":", ";", "=", "+", "-", "*", "/",
    "%", "<", ">", "!", "?",
];

pub fn lex(src: &str) -> Result<Vec<Token>, CompileError> {
    Lexer::new(src, 1, 1, Vec::new()).run()
}

struct Lexer {
    chars: Vec<char>,
    i: usize,
    line: u32,
    col: u32,
    /// Open brackets.
    stack: Vec<char>,
    /// How many of them were open before the source started.
    base: usize,
    /// How many templates this source is inside: `"${"${x}"}"`.
    nest: usize,
}

impl Lexer {
    fn new(src: &str, line: u32, col: u32, stack: Vec<char>) -> Self {
        Lexer {
            chars: src.chars().collect(),
            i: 0,
            line,
            col,
            base: stack.len(),
            stack,
            nest: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).copied()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.chars.get(self.i + n).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += 1;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn err(&self, msg: impl Into<String>) -> CompileError {
        CompileError::new(self.line, self.col, msg)
    }

    fn run(mut self) -> Result<Vec<Token>, CompileError> {
        let mut out = Vec::new();
        let mut nl = false;
        while let Some(c) = self.peek() {
            if c == '\n' {
                nl = true;
                self.bump();
                continue;
            }
            if c.is_whitespace() {
                self.bump();
                continue;
            }
            if c == '/' && self.peek_at(1) == Some('/') {
                while self.peek().is_some_and(|c| c != '\n') {
                    self.bump();
                }
                continue;
            }
            if c == '/' && self.peek_at(1) == Some('*') {
                nl |= self.block_comment()?;
                continue;
            }
            let (line, col) = (self.line, self.col);
            let significant = self.stack.last().is_none_or(|&b| b == '{');
            let tok = if c.is_alphabetic() || c == '_' {
                Tok::Ident(self.take_while(|c| c.is_alphanumeric() || c == '_'))
            } else if c == '`' {
                self.bump();
                let name = self.take_while(|c| c != '`' && c != '\n');
                if self.bump() != Some('`') {
                    return Err(CompileError::new(line, col, "unclosed `name`"));
                }
                Tok::Ident(name)
            } else if c.is_ascii_digit() {
                self.number()
            } else if c == '"' || c == '\'' {
                self.string(c)?
            } else {
                let p = PUNCT
                    .iter()
                    .find(|p| p.chars().enumerate().all(|(k, pc)| self.peek_at(k) == Some(pc)))
                    .ok_or_else(|| self.err(format!("unexpected character '{c}'")))?;
                for _ in 0..p.len() {
                    self.bump();
                }
                match *p {
                    "(" | "[" | "{" => self.stack.push(p.chars().next().unwrap()),
                    ")" | "]" | "}" => {
                        let open = match *p {
                            ")" => '(',
                            "]" => '[',
                            _ => '{',
                        };
                        if self.stack.len() <= self.base || self.stack.pop() != Some(open) {
                            return Err(CompileError::new(line, col, format!("unexpected '{p}'")));
                        }
                    }
                    _ => {}
                }
                Tok::Punct(p)
            };
            out.push(Token {
                tok,
                line,
                col,
                nl: nl && significant,
            });
            nl = false;
        }
        // A template's sub-lexer starts inside a `(` of its own.
        if self.stack.len() > self.base {
            let open = self.stack[self.stack.len() - 1];
            return Err(self.err(format!("'{open}' is never closed")));
        }
        out.push(Token {
            tok: Tok::Eof,
            line: self.line,
            col: self.col,
            nl: true,
        });
        Ok(out)
    }

    fn take_while(&mut self, f: impl Fn(char) -> bool) -> String {
        let mut s = String::new();
        while let Some(c) = self.peek().filter(|&c| f(c)) {
            s.push(c);
            self.bump();
        }
        s
    }

    /// Whether the comment spans a newline.
    fn block_comment(&mut self) -> Result<bool, CompileError> {
        let (line, col) = (self.line, self.col);
        self.bump();
        self.bump();
        let mut depth = 1;
        let mut nl = false;
        while depth > 0 {
            match self.bump() {
                None => return Err(CompileError::new(line, col, "unclosed comment")),
                Some('\n') => nl = true,
                Some('*') if self.peek() == Some('/') => {
                    self.bump();
                    depth -= 1;
                }
                Some('/') if self.peek() == Some('*') => {
                    self.bump();
                    depth += 1;
                }
                _ => {}
            }
        }
        Ok(nl)
    }

    fn number(&mut self) -> Tok {
        let mut s = self.take_while(|c| c.is_ascii_alphanumeric() || c == '_');
        // A decimal point, but not the range operator `1..2`.
        if self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
            s.push('.');
            s.push_str(&self.take_while(|c| c.is_ascii_alphanumeric() || c == '_'));
        }
        Tok::Num(s)
    }

    fn string(&mut self, quote: char) -> Result<Tok, CompileError> {
        let (line, col) = (self.line, self.col);
        self.bump();
        let mut parts = Vec::new();
        let mut lit = String::new();
        loop {
            let c = self
                .bump()
                .ok_or_else(|| CompileError::new(line, col, "unclosed string"))?;
            match c {
                c if c == quote => break,
                '\n' => return Err(CompileError::new(line, col, "unclosed string")),
                '\\' => {
                    let e = self
                        .bump()
                        .ok_or_else(|| CompileError::new(line, col, "unclosed string"))?;
                    lit.push(match e {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        '0' => '\0',
                        'u' => {
                            let hex: String = (0..4).filter_map(|_| self.bump()).collect();
                            u32::from_str_radix(&hex, 16)
                                .ok()
                                .and_then(char::from_u32)
                                .ok_or_else(|| self.err(format!("bad escape \\u{hex}")))?
                        }
                        '\\' | '"' | '\'' | '$' => e,
                        other => return Err(self.err(format!("unknown escape \\{other}"))),
                    });
                }
                '$' if quote == '"' && self.peek() == Some('{') => {
                    if !lit.is_empty() {
                        parts.push(Part::Lit(std::mem::take(&mut lit)));
                    }
                    self.bump();
                    let (l, c) = (self.line, self.col);
                    let inner = self.template_expr()?;
                    let mut sub = Lexer::new(&inner, l, c, vec!['(']);
                    sub.nest = self.nest + 1;
                    if sub.nest > MAX_DEPTH {
                        return Err(CompileError::new(
                            l,
                            c,
                            format!("templates nested more than {MAX_DEPTH} deep"),
                        ));
                    }
                    let toks = sub.run()?;
                    if toks.len() == 1 {
                        return Err(CompileError::new(l, c, "empty ${}"));
                    }
                    parts.push(Part::Expr(toks));
                }
                '$' if quote == '"'
                    && self.peek().is_some_and(|c| c.is_alphabetic() || c == '_') =>
                {
                    if !lit.is_empty() {
                        parts.push(Part::Lit(std::mem::take(&mut lit)));
                    }
                    let (l, c) = (self.line, self.col);
                    let name = self.take_while(|c| c.is_alphanumeric() || c == '_');
                    let eof = Token {
                        tok: Tok::Eof,
                        line: l,
                        col: c,
                        nl: true,
                    };
                    parts.push(Part::Expr(vec![
                        Token {
                            tok: Tok::Ident(name),
                            line: l,
                            col: c,
                            nl: false,
                        },
                        eof,
                    ]));
                }
                c => lit.push(c),
            }
        }
        if !lit.is_empty() || parts.is_empty() {
            parts.push(Part::Lit(lit));
        }
        Ok(Tok::Str(parts))
    }

    /// The source of `${...}` up to its closing brace, which is consumed.
    fn template_expr(&mut self) -> Result<String, CompileError> {
        let (line, col) = (self.line, self.col);
        let mut depth = 0;
        let mut s = String::new();
        let mut in_str: Option<char> = None;
        loop {
            let c = self
                .bump()
                .ok_or_else(|| CompileError::new(line, col, "unclosed ${"))?;
            match (in_str, c) {
                (Some(q), '\\') => {
                    s.push(c);
                    if let Some(e) = self.bump() {
                        s.push(e);
                    }
                    let _ = q;
                    continue;
                }
                (Some(q), c) if c == q => in_str = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => in_str = Some(c),
                (None, '{') => depth += 1,
                (None, '}') if depth == 0 => return Ok(s),
                (None, '}') => depth -= 1,
                _ => {}
            }
            s.push(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<(Tok, bool)> {
        lex(src).unwrap().into_iter().map(|t| (t.tok, t.nl)).collect()
    }

    #[test]
    fn newlines_count_only_outside_parens() {
        let toks = kinds("a(\n1)\nb");
        let nls: Vec<bool> = toks.iter().map(|t| t.1).collect();
        assert_eq!(nls, [false, false, false, false, true, true]);
    }

    #[test]
    fn templates_split_into_parts() {
        let toks = lex(r#""n=$n, d=${a + 1}!""#).unwrap();
        let Tok::Str(parts) = &toks[0].tok else {
            panic!("{toks:?}")
        };
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[0], Part::Lit("n=".into()));
        assert!(matches!(&parts[3], Part::Expr(t) if t.len() == 4));
    }

    #[test]
    fn ranges_are_not_decimals() {
        let toks = kinds("1..2 1.5");
        assert_eq!(toks[0].0, Tok::Num("1".into()));
        assert_eq!(toks[1].0, Tok::Punct(".."));
        assert_eq!(toks[3].0, Tok::Num("1.5".into()));
    }
}
