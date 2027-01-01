//! What a value is, as far as its uses tell. Soli code says few types, so this
//! is a guess to check, never a proof: it writes the signature of a suggestion
//! and sees the hashes and objects that cannot be given to Zeus.

use crate::ast::{TypeAnnotation, TypeKind};

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Ty {
    #[default]
    Unknown,
    Nil,
    Bool,
    Int,
    Float,
    /// One of the two.
    Number,
    Text,
    Bytes,
    List(Box<Ty>),
    Hash,
    /// An object, or a value that is sometimes one thing and sometimes another.
    Other,
}

/// Whether a value can go to a function in Zeus, or come back.
pub enum Crossing {
    Yes,
    /// In another shape, which the text names.
    Reshaped(&'static str),
    No(&'static str),
}

impl Ty {
    pub fn list(item: Ty) -> Ty {
        Ty::List(Box::new(item))
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Ty::Int | Ty::Float | Ty::Number)
    }

    pub fn item(&self) -> Ty {
        match self {
            Ty::List(item) => (**item).clone(),
            Ty::Text => Ty::Text,
            Ty::Bytes => Ty::Int,
            _ => Ty::Unknown,
        }
    }

    pub fn from_annotation(annotation: &TypeAnnotation) -> Ty {
        match &annotation.kind {
            TypeKind::Named(name) => match name.as_str() {
                "Int" => Ty::Int,
                "Float" => Ty::Float,
                "Bool" => Ty::Bool,
                "String" => Ty::Text,
                "Bytes" => Ty::Bytes,
                "Array" => Ty::list(Ty::Unknown),
                "Floats" => Ty::list(Ty::Float),
                "Hash" => Ty::Hash,
                "Null" => Ty::Nil,
                "Any" => Ty::Unknown,
                _ => Ty::Other,
            },
            TypeKind::Array(item) => Ty::list(Ty::from_annotation(item)),
            TypeKind::Hash { .. } => Ty::Hash,
            TypeKind::Nullable(inner) => Ty::from_annotation(inner),
            TypeKind::Constrained(ty) => Ty::from_annotation(&ty.base),
            TypeKind::Param(_) => Ty::Unknown,
            _ => Ty::Other,
        }
    }

    /// What a variable holds when both are given to it.
    pub fn or(self, other: Ty) -> Ty {
        match (self, other) {
            (a, b) if a == b => a,
            (Ty::Unknown | Ty::Nil, b) => b,
            (a, Ty::Unknown | Ty::Nil) => a,
            (Ty::Float, b) if b.is_number() => Ty::Float,
            (a, Ty::Float) if a.is_number() => Ty::Float,
            (a, b) if a.is_number() && b.is_number() => Ty::Number,
            (Ty::List(a), Ty::List(b)) => Ty::list(a.or(*b)),
            _ => Ty::Other,
        }
    }

    /// The same value, now that one of its uses says more.
    pub fn used_as(self, usage: &Ty) -> Ty {
        match (self, usage) {
            (Ty::Unknown, usage) => usage.clone(),
            (Ty::Number, Ty::Int | Ty::Float) => usage.clone(),
            (Ty::List(a), Ty::List(b)) => Ty::list(a.used_as(b)),
            (known, _) => known,
        }
    }

    /// As in a signature. A number that nothing tells more about is an `Int`,
    /// as most are: see [`Ty::is_any_number`].
    pub fn written(&self) -> String {
        match self {
            Ty::Unknown | Ty::Nil | Ty::Other => "?".into(),
            Ty::Bool => "Bool".into(),
            Ty::Int | Ty::Number => "Int".into(),
            Ty::Float => "Float".into(),
            Ty::Text => "String".into(),
            Ty::Bytes => "Byte[]".into(),
            Ty::Hash => "Hash".into(),
            Ty::List(item) => format!("{}[]", item.written()),
        }
    }

    /// A number, or numbers, that could have decimals.
    pub fn is_any_number(&self) -> bool {
        match self {
            Ty::Number => true,
            Ty::List(item) => item.is_any_number(),
            _ => false,
        }
    }

    pub fn crossing(&self) -> Crossing {
        match self {
            Ty::Hash => Crossing::No("is a hash"),
            Ty::Other => Crossing::No("is an object, or not always the same kind of value"),
            Ty::List(item) => match &**item {
                Ty::Hash => Crossing::No("holds hashes"),
                Ty::Other => Crossing::No("holds objects, or values of several kinds"),
                Ty::Text => Crossing::Reshaped("as one text, cut again on the other side"),
                Ty::Bytes => Crossing::Reshaped("as one array of bytes"),
                Ty::List(inner) => match &**inner {
                    Ty::Hash | Ty::Other | Ty::List(_) => Crossing::No("holds arrays of arrays"),
                    _ => Crossing::Reshaped("as one array, its rows one after the other"),
                },
                _ => Crossing::Yes,
            },
            _ => Crossing::Yes,
        }
    }

    /// As a kernel takes it: the types that Soli compiles without Zeus.
    pub fn for_kernel(&self) -> Option<TypeKind> {
        let named = |name: &str| Some(TypeKind::Named(name.into()));
        match self {
            Ty::Int | Ty::Number => named("Int"),
            Ty::Float => named("Float"),
            Ty::Bool => named("Bool"),
            Ty::List(item) if matches!(**item, Ty::Int | Ty::Float | Ty::Number | Ty::Bool) => {
                let span = crate::span::Span::default();
                let item = TypeAnnotation::new(item.for_kernel()?, span);
                Some(TypeKind::Array(Box::new(item)))
            }
            _ => None,
        }
    }
}
