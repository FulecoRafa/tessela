//! Compiler for `.tes`, Tessela's Kotlin-style UI language (ADR 0033).
//!
//! A `.tes` file compiles, on the host, to an ES module that calls the same
//! globals as transpiled TSX (`__jsx`, `signal`, `memo`, `persist`, `log`),
//! so the QuickJS engine runs it unchanged and it can import and be imported
//! by `.tsx` files.
//!
//! ```text
//! var count = state(0)
//! export default Column(gap = 4) {
//!     Text("Clicks: $count")
//!     Button("More", onClick = { count += 1 })
//!     if (count > 3) Text("a lot!", tone = "warning")
//! }
//! ```
//!
//! Reactivity is inferred: an expression that reads a signal becomes a
//! binding (`() => ...`) where it is used as a prop or a child; one that does
//! not stays a value. Handlers read signals with `peek`.

mod ast;
mod codegen;
mod lexer;
mod parser;

use std::fmt;

/// A compile error at a 1-based line and column of the source.
#[derive(Debug, Clone, PartialEq)]
pub struct CompileError {
    pub line: u32,
    pub col: u32,
    pub message: String,
}

impl CompileError {
    pub(crate) fn new(line: u32, col: u32, message: impl Into<String>) -> Self {
        CompileError {
            line,
            col,
            message: message.into(),
        }
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for CompileError {}

/// The compiled module.
#[derive(Debug, Clone)]
pub struct Output {
    pub code: String,
    /// For each line of `code`, the source line it came from (1-based; 0
    /// where unknown).
    pub lines: Vec<u32>,
}

/// The components a file can use without importing them: each name, and the
/// prop its first positional argument fills (`Text("hi")` is
/// `Text(text = "hi")`).
pub type Components<'a> = &'a [(&'a str, Option<&'a str>)];

/// Compile one `.tes` file to an ES module.
pub fn compile(source: &str, components: Components<'_>) -> Result<Output, CompileError> {
    let toks = lexer::lex(source)?;
    let program = parser::parse(toks)?;
    codegen::generate(&program, components)
}
