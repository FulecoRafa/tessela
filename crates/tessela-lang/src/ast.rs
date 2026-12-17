//! Syntax tree of a `.tes` file. Positions are 1-based lines and columns of
//! the source.

#[derive(Debug, Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Import {
        default: Option<String>,
        named: Vec<(String, String)>,
        from: String,
        line: u32,
    },
    Export(Box<Stmt>),
    /// `export default` of an expression (`Stmt::Expr`) or a `Stmt::Fun`.
    ExportDefault(Box<Stmt>),
    Val {
        mutable: bool,
        name: String,
        init: Expr,
        line: u32,
        col: u32,
    },
    Fun(Fun),
    Expr(Expr),
    Assign {
        target: Expr,
        /// `+` for `+=` and `++`; `None` for `=`.
        op: Option<&'static str>,
        value: Expr,
    },
    Return(Option<Expr>, u32),
    For {
        var: String,
        iter: Expr,
        body: Block,
        line: u32,
    },
    While {
        cond: Expr,
        body: Block,
        line: u32,
    },
    Break(u32),
    Continue(u32),
}

#[derive(Debug, Clone)]
pub struct Fun {
    pub name: String,
    pub params: Vec<Param>,
    pub body: FunBody,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub enum FunBody {
    Block(Block),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    /// Declared with a function type, `(Int) -> Unit`: passed as is, never
    /// read as a reactive value.
    pub is_fn: bool,
    pub default: Option<Expr>,
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: u32,
    pub col: u32,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Num(String),
    Str(Vec<StrPart>),
    Bool(bool),
    Null,
    Ident(String),
    /// `::name`: the variable itself (a signal, not its value).
    Ref(String),
    Unary(&'static str, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    Member {
        obj: Box<Expr>,
        name: String,
        safe: bool,
    },
    Index(Box<Expr>, Box<Expr>),
    NotNull(Box<Expr>),
    Call {
        callee: Box<Expr>,
        args: Vec<Arg>,
        block: Option<Lambda>,
    },
    Lambda(Lambda),
    If {
        cond: Box<Expr>,
        then: Block,
        els: Option<Block>,
    },
    When {
        subject: Option<Box<Expr>>,
        arms: Vec<Arm>,
    },
}

#[derive(Debug, Clone)]
pub enum StrPart {
    Lit(String),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Arg {
    pub name: Option<String>,
    pub value: Expr,
}

#[derive(Debug, Clone)]
pub struct Lambda {
    /// Empty: the lambda takes one argument, `it`.
    pub params: Vec<String>,
    pub body: Block,
}

#[derive(Debug, Clone)]
pub struct Arm {
    /// Empty for `else`.
    pub conds: Vec<Cond>,
    pub body: Block,
}

#[derive(Debug, Clone)]
pub enum Cond {
    Expr(Expr),
    /// `in xs ->`: the subject is an element of `xs`.
    In(Expr),
}
