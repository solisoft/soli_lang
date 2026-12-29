//! The typed form of a kernel, produced by [`super::eligibility`] and
//! consumed by the lowering.
//!
//! Every name is resolved to a slot and every expression carries its type, so
//! the lowering never has to look anything up: it only picks instructions.

use crate::ast::{BinaryOp, TypeKind};

/// The types a kernel can see: three scalars, and arrays of one of them. An
/// array is a handle on the caller's own cells (`jit::ArrayRec`): a kernel
/// reads and writes them in place, and never makes an array.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ty {
    Int,
    Float,
    Bool,
    IntArray,
    FloatArray,
    BoolArray,
}

impl Ty {
    /// The annotation name, as `value_matches_type` reads it (case-insensitive).
    pub fn from_annotation(name: &str) -> Option<Ty> {
        match name.to_ascii_lowercase().as_str() {
            "int" => Some(Ty::Int),
            "float" => Some(Ty::Float),
            "bool" => Some(Ty::Bool),
            _ => None,
        }
    }

    /// The kernel type of an annotation: `Int`, `Float[]`… `None` for any
    /// other.
    pub fn from_type(kind: &TypeKind) -> Option<Ty> {
        match kind {
            TypeKind::Named(name) => Ty::from_annotation(name),
            TypeKind::Array(cell) => match Ty::from_type(&cell.kind)? {
                Ty::Int => Some(Ty::IntArray),
                Ty::Float => Some(Ty::FloatArray),
                Ty::Bool => Some(Ty::BoolArray),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Ty::Int => "Int",
            Ty::Float => "Float",
            Ty::Bool => "Bool",
            Ty::IntArray => "Int[]",
            Ty::FloatArray => "Float[]",
            Ty::BoolArray => "Bool[]",
        }
    }

    /// What the cells of an array type hold; `None` for a scalar.
    pub fn cell(self) -> Option<Ty> {
        match self {
            Ty::IntArray => Some(Ty::Int),
            Ty::FloatArray => Some(Ty::Float),
            Ty::BoolArray => Some(Ty::Bool),
            _ => None,
        }
    }

    pub fn is_array(self) -> bool {
        self.cell().is_some()
    }

    /// The name with its article, for messages: "an Int".
    pub fn a(self) -> &'static str {
        match self {
            Ty::Int => "an Int",
            Ty::Float => "a Float",
            Ty::Bool => "a Bool",
            Ty::IntArray => "an Int[]",
            Ty::FloatArray => "a Float[]",
            Ty::BoolArray => "a Bool[]",
        }
    }

    pub fn is_numeric(self) -> bool {
        matches!(self, Ty::Int | Ty::Float)
    }
}

/// Arithmetic operators. `ty` on [`KExpr::Arith`] says which kind runs: an Int
/// operand of a Float operation is converted first, as both engines do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub fn from_binary(op: BinaryOp) -> Option<CmpOp> {
        Some(match op {
            BinaryOp::Equal => CmpOp::Eq,
            BinaryOp::NotEqual => CmpOp::Ne,
            BinaryOp::Less => CmpOp::Lt,
            BinaryOp::LessEqual => CmpOp::Le,
            BinaryOp::Greater => CmpOp::Gt,
            BinaryOp::GreaterEqual => CmpOp::Ge,
            _ => return None,
        })
    }

    pub fn is_ordering(self) -> bool {
        !matches!(self, CmpOp::Eq | CmpOp::Ne)
    }
}

/// How a comparison is carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpKind {
    /// Both Int: exact signed comparison.
    Int,
    /// At least one Float: both as f64.
    Float,
    /// Both Bool: equality only.
    Bool,
}

#[derive(Debug, Clone)]
pub enum KExpr {
    Int(i64),
    Float(f64),
    Bool(bool),
    Local(u32, Ty),
    Arith {
        op: ArithOp,
        left: Box<KExpr>,
        right: Box<KExpr>,
        ty: Ty,
    },
    Cmp {
        op: CmpOp,
        kind: CmpKind,
        left: Box<KExpr>,
        right: Box<KExpr>,
    },
    Neg(Box<KExpr>, Ty),
    /// `!x`: the negated truthiness of any operand.
    Not(Box<KExpr>),
    /// `a && b` / `a || b`. `ty` is `None` when the operands differ in type,
    /// which is only allowed where the value is read for its truthiness.
    And(Box<KExpr>, Box<KExpr>, Option<Ty>),
    Or(Box<KExpr>, Box<KExpr>, Option<Ty>),
    /// `c ? a : b`, both arms of type `ty`.
    Select {
        cond: Box<KExpr>,
        then: Box<KExpr>,
        otherwise: Box<KExpr>,
        ty: Ty,
    },
    /// A call to another kernel of the same set, by index.
    Call {
        kernel: u32,
        args: Vec<KExpr>,
        ty: Ty,
    },
    /// `x = e` used as a value: stores, then yields the stored value.
    Assign(u32, Box<KExpr>, Ty),
    /// `@x`: field `n` of the receiver (an index into [`KClass::fields`]).
    Field(u32, Ty),
    /// `@x = e`, yielding the stored value.
    SetField(u32, Box<KExpr>, Ty),
    /// `xs.length`.
    Length(Box<KExpr>),
    /// `xs[i]`; `ty` is the cells' type.
    Index {
        array: Box<KExpr>,
        index: Box<KExpr>,
        ty: Ty,
    },
    /// `xs[i] = e`, yielding the stored value.
    SetIndex {
        array: Box<KExpr>,
        index: Box<KExpr>,
        value: Box<KExpr>,
        ty: Ty,
    },
    /// `xs[i] op= e`: the cell is read before `e`. The array and the index have
    /// no effect ([`KExpr::has_no_effect`]).
    UpdateIndex {
        array: Box<KExpr>,
        index: Box<KExpr>,
        op: ArithOp,
        value: Box<KExpr>,
        ty: Ty,
    },
    /// `xs.index_of(e)`: -1 when absent.
    IndexOf {
        array: Box<KExpr>,
        value: Box<KExpr>,
        ty: Ty,
    },
    /// `iter.any? { |x| … }` and `all?`: the block's statements, then the value
    /// whose truthiness decides.
    AnyAll {
        slot: u32,
        iter: Box<KIter>,
        body: Vec<KStmt>,
        cond: Box<KExpr>,
        all: bool,
    },
}

/// What a loop walks.
#[derive(Debug, Clone)]
pub enum KIter {
    /// `from..to`, or `from...to` when `exclusive`.
    Range {
        from: KExpr,
        to: KExpr,
        exclusive: bool,
    },
    /// The cells of an array, read as the loop reaches them.
    Array(KExpr),
}

impl KExpr {
    /// The type of an expression eligibility typed as a value.
    pub fn typed(&self) -> Ty {
        self.ty()
            .expect("eligibility types every expression used as a value")
    }

    /// Whether evaluating it twice is the same as once: it writes nothing and
    /// calls no function, which could.
    pub fn has_no_effect(&self) -> bool {
        match self {
            KExpr::Int(_)
            | KExpr::Float(_)
            | KExpr::Bool(_)
            | KExpr::Local(..)
            | KExpr::Field(..) => true,
            KExpr::Neg(e, _) | KExpr::Not(e) | KExpr::Length(e) => e.has_no_effect(),
            KExpr::Arith { left, right, .. }
            | KExpr::Cmp { left, right, .. }
            | KExpr::And(left, right, _)
            | KExpr::Or(left, right, _) => left.has_no_effect() && right.has_no_effect(),
            KExpr::Select {
                cond,
                then,
                otherwise,
                ..
            } => cond.has_no_effect() && then.has_no_effect() && otherwise.has_no_effect(),
            KExpr::Index { array, index, .. } => array.has_no_effect() && index.has_no_effect(),
            KExpr::IndexOf { array, value, .. } => array.has_no_effect() && value.has_no_effect(),
            KExpr::Call { .. }
            | KExpr::Assign(..)
            | KExpr::SetField(..)
            | KExpr::SetIndex { .. }
            | KExpr::UpdateIndex { .. }
            | KExpr::AnyAll { .. } => false,
        }
    }

    /// `None` for an `&&`/`||` whose operands differ: it has no single type.
    pub fn ty(&self) -> Option<Ty> {
        Some(match self {
            KExpr::Int(_) | KExpr::Length(_) | KExpr::IndexOf { .. } => Ty::Int,
            KExpr::Float(_) => Ty::Float,
            KExpr::Bool(_) | KExpr::Cmp { .. } | KExpr::Not(_) | KExpr::AnyAll { .. } => Ty::Bool,
            KExpr::Local(_, ty)
            | KExpr::Arith { ty, .. }
            | KExpr::Neg(_, ty)
            | KExpr::Select { ty, .. }
            | KExpr::Call { ty, .. }
            | KExpr::Field(_, ty)
            | KExpr::SetField(_, _, ty)
            | KExpr::Index { ty, .. }
            | KExpr::SetIndex { ty, .. }
            | KExpr::UpdateIndex { ty, .. }
            | KExpr::Assign(_, _, ty) => *ty,
            KExpr::And(_, _, ty) | KExpr::Or(_, _, ty) => return *ty,
        })
    }
}

#[derive(Debug, Clone)]
pub enum KStmt {
    /// Evaluated for its effects (an assignment, a call that may decline).
    Expr(KExpr),
    If {
        cond: KExpr,
        then: Vec<KStmt>,
        otherwise: Vec<KStmt>,
        /// `false` when the source had no `else`: as the function's last
        /// statement, the missing branch is a fall-through, not an empty body.
        has_else: bool,
    },
    While {
        cond: KExpr,
        body: Vec<KStmt>,
    },
    /// `for x in iter` (with `x, i`, the position too), and the same loop
    /// written `iter.each do |x|`.
    For {
        slot: u32,
        index_slot: Option<u32>,
        iter: KIter,
        body: Vec<KStmt>,
        /// Written as a block: its body runs a frame deeper, and its range is
        /// held to `SOLI_MAX_RANGE_LEN`.
        block: bool,
    },
    Break,
    /// `next`: on to the loop's next turn.
    Next,
    Return(KExpr),
    /// A statement whose value is `null` (`let`, a loop): fine in the middle
    /// of a body, a fall-through at its end.
    Nothing(Box<KStmt>),
}

/// A class whose methods became kernels: the fields they may read or write.
#[derive(Debug, Clone)]
pub struct KClass {
    pub name: String,
    pub fields: Vec<KField>,
}

#[derive(Debug, Clone)]
pub struct KField {
    pub name: String,
    pub ty: Ty,
}

/// Where a kernel's `def` is written, and so how a call reaches it. A class is
/// an index into `Analysis::classes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Home {
    TopLevel,
    /// A method of the instances of a class.
    Instance(u32),
    /// A `static def`, called on the class.
    Static(u32),
}

/// One kernel, typed and resolved.
#[derive(Debug, Clone)]
pub struct KFunc {
    /// `fib`, `Sudoku#solve` for a method, `Price.of` for a static.
    pub name: String,
    pub home: Home,
    pub params: Vec<Ty>,
    pub ret: Ty,
    /// Type of every slot; the parameters come first.
    pub slots: Vec<Ty>,
    pub body: Vec<KStmt>,
    /// Kernels this one calls directly (indices into the set).
    pub callees: Vec<u32>,
    /// Fields it reads or writes itself, and those it writes.
    pub reads: Vec<u32>,
    pub writes: Vec<u32>,
    /// Methods it calls without `@`: a global of the name would win.
    pub implicit: Vec<String>,
    /// Whether it calls a method of its class as its own (`@other(x)`), which
    /// a subclass it is called on may have replaced.
    pub calls_own: bool,
    /// Whether it loops: a method that does not, and calls nothing that does,
    /// is not worth entering from the VM.
    pub has_loop: bool,
    /// Whether it uses a builtin method of Array, Int or Range, which a
    /// program can redefine.
    pub uses_builtins: bool,
    /// Source line of the `def`, for the log.
    pub line: u32,
}

impl KFunc {
    /// The class whose fields the kernel takes before its parameters: an
    /// instance method's.
    pub fn class(&self) -> Option<u32> {
        match self.home {
            Home::Instance(class) => Some(class),
            Home::TopLevel | Home::Static(_) => None,
        }
    }
}
