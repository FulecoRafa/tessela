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

/// How deep syntax may nest: brackets, blocks, lambdas, chains such as
/// `a.b.c` or `a + b + c`, templates inside templates. The compiler and the
/// passes over its tree recurse once per level; past the stack, Rust aborts
/// the whole process (not a panic), so a hostile file would take the host
/// down. Real code stays far below this.
pub const MAX_DEPTH: usize = 200;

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

/// The stack the compiler runs on. The deepest file accepted, of any shape,
/// fits in 4 MiB in a debug build (tests/depth.rs): more than the caller's
/// thread may have (2 MiB for a spawned one), so compiling gets a thread of
/// its own. Only the pages used are committed.
const STACK: usize = 32 << 20;

/// Compile one `.tes` file to an ES module.
pub fn compile(source: &str, components: Components<'_>) -> Result<Output, CompileError> {
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("tes-compile".into())
            .stack_size(STACK)
            .spawn_scoped(s, || {
                let toks = lexer::lex(source)?;
                let program = parser::parse(toks)?;
                codegen::generate(&program, components)
            })
            .map_err(|e| CompileError::new(0, 0, format!("cannot start the compiler: {e}")))?
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}
