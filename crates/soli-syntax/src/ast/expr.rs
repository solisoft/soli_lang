//! Expression AST nodes.

use crate::ast::stmt::{Body, Parameter, Stmt};
use crate::ast::types::TypeAnnotation;
use crate::span::Span;

/// An expression in the AST.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Self { kind, span }
    }

    /// `Klass.new` / `Billing::Invoice.new` read without parentheses: a
    /// construction with no arguments, on both engines (#655), like any
    /// zero-argument method read bare. Only on a capitalised name or a
    /// qualified one — what names a class — so `factory.new` keeps the
    /// ordinary member read.
    pub fn is_bare_class_new(&self) -> bool {
        match &self.kind {
            ExprKind::Member { object, name } if name == "new" => match &object.kind {
                ExprKind::Variable(class) => class.starts_with(|c: char| c.is_ascii_uppercase()),
                ExprKind::QualifiedName { .. } => true,
                _ => false,
            },
            _ => false,
        }
    }

    /// The expression inside any parentheses around this one: `((a..b))` is
    /// `a..b`. A `Grouping` records the parentheses for the formatter, and
    /// evaluating it evaluates what it holds.
    pub fn without_parens(&self) -> &Expr {
        let mut expr = self;
        while let ExprKind::Grouping(inner) = &expr.kind {
            expr = inner;
        }
        expr
    }
}

/// A named argument in a function call: `name: value`
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NamedArgument {
    pub name: String,
    pub value: Expr,
    pub span: Span,
}

/// An argument in a function call (positional, named, or block)
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Argument {
    Positional(Expr),
    Named(NamedArgument),
    Block(Expr),
}

/// All expression variants.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ExprKind {
    /// Integer literal: 42
    IntLiteral(i64),
    /// Float literal: 3.14
    FloatLiteral(f64),
    /// Decimal literal (exact arithmetic): 19.99D
    DecimalLiteral(String),
    /// String literal: "hello"
    StringLiteral(String),
    /// Interpolated string: "Hello \(name)!"
    InterpolatedString(Vec<InterpolatedPart>),
    /// Command substitution: `ls -l`
    CommandSubstitution(String),

    /// SDBQL query block: @sdbql{ FOR u IN users FILTER u.age >= #{age} RETURN u }
    /// (also accepts the legacy `@sdql{ ... }` form)
    SdqlBlock {
        query: String,
        interpolations: Vec<SdqlInterpolation>,
    },

    /// `Stats = @zeus{ … }`: functions in Zeus, compiled into a class. `name`
    /// is the variable the block is assigned to.
    ZeusBlock {
        name: Option<String>,
        source: String,
    },

    /// Boolean literal: true, false
    BoolLiteral(bool),
    /// Symbol literal: :name
    Symbol(String),
    /// Null literal
    Null,

    /// Variable reference: foo
    Variable(String),

    /// Binary operation: a + b
    Binary {
        left: Box<Expr>,
        operator: BinaryOp,
        right: Box<Expr>,
    },

    /// Unary operation: -x, !x
    Unary {
        operator: UnaryOp,
        operand: Box<Expr>,
    },

    /// Grouping expression: (expr)
    Grouping(Box<Expr>),

    /// Function call: foo(a, b) or foo(named: value)
    Call {
        callee: Box<Expr>,
        arguments: Vec<Argument>,
    },

    /// Pipeline expression: x |> foo()
    Pipeline { left: Box<Expr>, right: Box<Expr> },

    /// Member access: obj.field
    Member { object: Box<Expr>, name: String },

    /// Safe navigation: obj&.field (returns null if obj is null)
    SafeMember { object: Box<Expr>, name: String },

    /// Qualified name: Outer::Inner (for nested class access)
    QualifiedName { qualifier: Box<Expr>, name: String },

    /// Array index: arr[index]
    Index { object: Box<Expr>, index: Box<Expr> },

    /// this reference
    This,

    /// super reference (for method calls)
    Super,

    /// Object instantiation: new ClassName(args) or new Outer::Inner(args)
    /// class_expr can be a Variable or QualifiedName expression
    New {
        class_expr: Box<Expr>,
        arguments: Vec<Argument>,
    },

    /// Array literal: [1, 2, 3]
    Array(Vec<Expr>),

    /// Hash literal: { "key" => "value", ... }
    Hash(Vec<(Expr, Expr)>),

    /// Block expression: { statements }
    Block(Vec<Stmt>),

    /// Assignment expression: x = 5
    Assign { target: Box<Expr>, value: Box<Expr> },

    /// Compound assignment: x += 1, x -= 1, x *= 2, x /= 2, x %= 3
    CompoundAssign {
        target: Box<Expr>,
        operator: CompoundOp,
        value: Box<Expr>,
    },

    /// Postfix increment: x++ (returns old value, then increments)
    PostfixIncrement(Box<Expr>),

    /// Postfix decrement: x-- (returns old value, then decrements)
    PostfixDecrement(Box<Expr>),

    /// Logical and: a && b
    LogicalAnd { left: Box<Expr>, right: Box<Expr> },

    /// Logical or: a || b
    LogicalOr { left: Box<Expr>, right: Box<Expr> },

    /// Nullish coalescing: a ?? b (returns b if a is null, else a)
    NullishCoalescing { left: Box<Expr>, right: Box<Expr> },

    /// Lambda/anonymous function: |x, y| { stmt; }
    /// `return_type` is boxed: an inline `Option<TypeAnnotation>` (~64B) made
    /// `Lambda` the largest `ExprKind` variant and thus set `size_of::<Expr>()`
    /// for every expression node. Boxing it (rare, usually `None`) shrinks Expr.
    Lambda {
        params: Vec<Parameter>,
        return_type: Option<Box<TypeAnnotation>>,
        body: Body,
    },

    /// Ternary/conditional expression: cond ? then_expr : else_expr
    If {
        condition: Box<Expr>,
        then_branch: Box<Expr>,
        else_branch: Option<Box<Expr>>,
    },

    /// Pattern matching: match x { pattern => expr, ... }
    Match {
        expression: Box<Expr>,
        arms: Vec<MatchArm>,
    },

    /// List comprehension: [expr for x in iter if cond]
    ListComprehension {
        element: Box<Expr>,
        variable: String,
        iterable: Box<Expr>,
        condition: Option<Box<Expr>>,
    },

    /// Hash comprehension: {key: expr for x in iter if cond}
    HashComprehension {
        key: Box<Expr>,
        value: Box<Expr>,
        variable: String,
        iterable: Box<Expr>,
        condition: Option<Box<Expr>>,
    },

    /// Spread expression: ...expr (for arrays/hashes)
    Spread(Box<Expr>),

    /// Throw expression: throw expr
    Throw(Box<Expr>),

    /// Postfix rescue: expr rescue fallback
    Rescue {
        expr: Box<Expr>,
        fallback: Box<Expr>,
    },
}

/// Size guard — an `Expr` is allocated per parsed expression (and embedded
/// inline in `Argument`/`InterpolatedPart` and every `Expr`-holding `StmtKind`),
/// so its size multiplies across the whole AST. Keep fat payloads boxed.
/// See the `size_guards` test in `interpreter::value` for the live numbers.
const _: () = assert!(std::mem::size_of::<Expr>() <= 72);

/// Part of an interpolated string.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum InterpolatedPart {
    /// Literal text
    Literal(String),
    /// Expression to interpolate: \(expr)
    Expression(Expr),
}

/// Interpolation in SDBQL query block: #{expression}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SdqlInterpolation {
    pub expr: String,
    pub start: usize,
    pub end: usize,
}

/// A single arm in a match expression.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MatchArm {
    pub pattern: MatchPattern,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

/// Patterns for match expressions.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum MatchPattern {
    /// Wildcard: _
    Wildcard,
    /// Variable binding: name
    Variable(String),
    /// Type-annotated variable: name: Type
    Typed { name: String, type_name: String },
    /// Literal pattern: 42, "hello", true, null
    Literal(ExprKind),
    /// Array pattern: [a, b, ...rest]
    Array {
        elements: Vec<MatchPattern>,
        rest: Option<String>,
    },
    /// Hash/object pattern: {field: pattern, ...rest}
    Hash {
        fields: Vec<(String, MatchPattern)>,
        rest: Option<String>,
    },
    /// Type test: `v: Type`. The pattern tests the value's class and binds
    /// nothing; `name` is kept only so the formatter can print the pattern
    /// back as written (`_: Type` does not parse).
    ///
    /// It once carried `fields`, for a `Type { field1, field2 }` spelling that
    /// no parser path could reach: the branch that built it sat behind a guard
    /// requiring the identifier to be followed by `:`, so the `{` it then
    /// looked for was never there. The field was therefore always empty, and
    /// four modules carried loops over it.
    Destructuring { name: String, type_name: String },
    /// Enum-variant pattern: `Status.Active` or `Status.Pending(r)`.
    /// `bindings` are matched positionally against the variant's payload fields.
    EnumVariant {
        enum_name: String,
        variant_name: String,
        bindings: Vec<MatchPattern>,
    },
}

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BinaryOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    /// `a..b`: from `a` to `b`, which it includes.
    Range,
    /// `<<` — array push / HABTM mutator. Always returns the LHS.
    Shovel,
    /// `a...b`: from `a` to `b`, which it leaves out.
    RangeExclusive,
}

impl BinaryOp {
    /// For `..` and `...`, whether the end is left out; `None` for any other
    /// operator.
    pub fn range_excludes_end(self) -> Option<bool> {
        match self {
            BinaryOp::Range => Some(false),
            BinaryOp::RangeExclusive => Some(true),
            _ => None,
        }
    }
}

impl std::fmt::Display for BinaryOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BinaryOp::Add => write!(f, "+"),
            BinaryOp::Subtract => write!(f, "-"),
            BinaryOp::Multiply => write!(f, "*"),
            BinaryOp::Divide => write!(f, "/"),
            BinaryOp::Modulo => write!(f, "%"),
            BinaryOp::Equal => write!(f, "=="),
            BinaryOp::NotEqual => write!(f, "!="),
            BinaryOp::Less => write!(f, "<"),
            BinaryOp::LessEqual => write!(f, "<="),
            BinaryOp::Greater => write!(f, ">"),
            BinaryOp::GreaterEqual => write!(f, ">="),
            BinaryOp::Range => write!(f, ".."),
            BinaryOp::RangeExclusive => write!(f, "..."),
            BinaryOp::Shovel => write!(f, "<<"),
        }
    }
}

/// Compound assignment operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CompoundOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    Or,       // ||= : assign if current value is falsy
    And,      // &&= : assign if current value is truthy
    Coalesce, // ??= : assign if current value is null
}

impl std::fmt::Display for CompoundOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompoundOp::Add => write!(f, "+="),
            CompoundOp::Subtract => write!(f, "-="),
            CompoundOp::Multiply => write!(f, "*="),
            CompoundOp::Divide => write!(f, "/="),
            CompoundOp::Modulo => write!(f, "%="),
            CompoundOp::Or => write!(f, "||="),
            CompoundOp::And => write!(f, "&&="),
            CompoundOp::Coalesce => write!(f, "??="),
        }
    }
}

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum UnaryOp {
    Negate,
    Not,
}

impl std::fmt::Display for UnaryOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UnaryOp::Negate => write!(f, "-"),
            UnaryOp::Not => write!(f, "!"),
        }
    }
}
