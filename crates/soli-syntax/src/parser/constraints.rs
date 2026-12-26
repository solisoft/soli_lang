//! `Int(1..12)`, `String(one_of: ["EUR", "USD"])`: what the type of a struct
//! field refuses. Literals only, so the same rule is checked, published in
//! the schema and compared with the saved contract without running anything.

use super::core::{ParseResult, Parser};
use crate::ast::constraint::{Choice, ConstrainedType, Constraint, Number, Sample};
use crate::ast::{Expr, ExprKind, TypeAnnotation, TypeKind, UnaryOp};
use crate::error::ParserError;
use crate::lexer::TokenKind;
use crate::span::Span;

/// What a type can be held to.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Int,
    Float,
    Text,
    List,
}

impl Kind {
    fn of(ty: &TypeAnnotation) -> Option<Self> {
        match &ty.kind {
            TypeKind::Array(_) => Some(Self::List),
            TypeKind::Named(name) => match name.as_str() {
                "Int" => Some(Self::Int),
                "Float" => Some(Self::Float),
                "String" => Some(Self::Text),
                "Array" => Some(Self::List),
                _ => None,
            },
            _ => None,
        }
    }

    /// The names it reads, for the message that refuses another.
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Int | Self::Float => &["min", "max", "one_of"],
            Self::Text => &["min_length", "max_length", "one_of", "format"],
            Self::List => &["min_length", "max_length"],
        }
    }
}

impl Parser {
    /// The constraint written against `base`, when there is one to read here.
    pub(super) fn constrained(&mut self, base: TypeAnnotation) -> ParseResult<TypeAnnotation> {
        if !self.constraints_allowed
            || !self.check(&TokenKind::LeftParen)
            || self.peek().span.start != self.previous_span().end
        {
            return Ok(base);
        }
        let open = self.current_span();
        if let TypeKind::Nullable(inner) = &base.kind {
            return Err(ParserError::general(
                format!("the constraint goes before the `?`: `{inner}(…)?`"),
                open,
            ));
        }
        let Some(kind) = Kind::of(&base) else {
            return Err(ParserError::general(
                format!("{base} takes no constraint: Int, Float, String and lists do"),
                open,
            ));
        };
        self.advance();
        let constraint = self.constraint(kind)?;
        self.expect(&TokenKind::RightParen)?;
        let span = base.span.merge(&self.previous_span());
        let settled = check_bounds(&constraint)
            .map_err(|message| ParserError::general(message, open.merge(&self.previous_span())));
        settled?;
        Ok(TypeAnnotation::new(
            TypeKind::Constrained(Box::new(ConstrainedType { base, constraint })),
            span,
        ))
    }

    fn constraint(&mut self, kind: Kind) -> ParseResult<Constraint> {
        let mut read = Constraint::default();
        let mut seen: Vec<String> = Vec::new();
        loop {
            let at = self.current_span();
            if !matches!(self.peek().kind, TokenKind::Identifier(_)) {
                self.range(kind, &mut read)?;
                seen.extend(["min".into(), "max".into()]);
            } else {
                let name = self.expect_identifier()?;
                if !kind.names().contains(&name.as_str()) {
                    let known = kind.names().join(", ");
                    return Err(ParserError::general(
                        format!("unknown constraint `{name}`: expected {known}"),
                        at,
                    ));
                }
                if seen.contains(&name) {
                    return Err(ParserError::general(format!("`{name}` is given twice"), at));
                }
                self.expect(&TokenKind::Colon)?;
                self.named_constraint(kind, &name, &mut read)?;
                seen.push(name);
            }
            if !self.match_token(&TokenKind::Comma) || self.check(&TokenKind::RightParen) {
                return Ok(read);
            }
        }
    }

    /// `1..12`, `0.0...1.0`.
    fn range(&mut self, kind: Kind, read: &mut Constraint) -> ParseResult<()> {
        let at = self.current_span();
        if !matches!(kind, Kind::Int | Kind::Float) {
            let names = kind.names().join(", ");
            return Err(ParserError::general(
                format!("expected a named constraint: {names}"),
                at,
            ));
        }
        if read.min.is_some() || read.max.is_some() {
            return Err(ParserError::general("the bounds are given twice", at));
        }
        read.min = Some(self.number(kind)?);
        read.below_max = self.check(&TokenKind::Spread);
        if !read.below_max && !self.check(&TokenKind::Range) {
            return Err(ParserError::general(
                "expected a range such as `1..12`, or `min:` or `max:` for one bound",
                self.current_span(),
            ));
        }
        self.advance();
        read.max = Some(self.number(kind)?);
        Ok(())
    }

    fn named_constraint(
        &mut self,
        kind: Kind,
        name: &str,
        read: &mut Constraint,
    ) -> ParseResult<()> {
        match name {
            "min" => read.min = Some(self.number(kind)?),
            "max" => read.max = Some(self.number(kind)?),
            "min_length" => read.min_length = Some(self.length()?),
            "max_length" => read.max_length = Some(self.length()?),
            "format" => read.format = Some(self.text()?),
            _ => {
                let open = self.current_span();
                self.expect(&TokenKind::LeftBracket)?;
                while !self.check(&TokenKind::RightBracket) {
                    let choice = if kind == Kind::Text {
                        Choice::Text(self.text()?)
                    } else {
                        Choice::Number(self.number(kind)?)
                    };
                    read.one_of.push(choice);
                    if !self.match_token(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RightBracket)?;
                if read.one_of.is_empty() {
                    return Err(ParserError::general("`one_of` needs a value", open));
                }
            }
        }
        Ok(())
    }

    fn number(&mut self, kind: Kind) -> ParseResult<Number> {
        let start = self.current_span();
        let negative = self.match_token(&TokenKind::Minus);
        let number = match self.peek().kind {
            TokenKind::IntLiteral(n) => Number::Int(if negative { -n } else { n }),
            TokenKind::FloatLiteral(n) if kind == Kind::Float && n.is_finite() => {
                Number::Float(if negative { -n } else { n })
            }
            _ => {
                let expected = if kind == Kind::Int {
                    "expected a whole number"
                } else {
                    "expected a number"
                };
                return Err(ParserError::general(expected, start));
            }
        };
        self.advance();
        Ok(number)
    }

    fn length(&mut self) -> ParseResult<u64> {
        let at = self.current_span();
        if let TokenKind::IntLiteral(n) = self.peek().kind {
            if let Ok(length) = u64::try_from(n) {
                self.advance();
                return Ok(length);
            }
        }
        Err(ParserError::general(
            "expected a length, a whole number of 0 or more",
            at,
        ))
    }

    fn text(&mut self) -> ParseResult<String> {
        if let TokenKind::StringLiteral(text) = &self.peek().kind {
            let text = text.clone();
            self.advance();
            return Ok(text);
        }
        Err(ParserError::general(
            "expected a text without interpolation",
            self.current_span(),
        ))
    }
}

/// Refuse what no value could meet.
fn check_bounds(constraint: &Constraint) -> Result<(), String> {
    use std::cmp::Ordering;
    if let (Some(min), Some(max)) = (constraint.min, constraint.max) {
        match min.compare(max) {
            Some(Ordering::Less) => {}
            Some(Ordering::Equal) if !constraint.below_max => {}
            _ => return Err(format!("no number is {constraint}")),
        }
    }
    if let (Some(min), Some(max)) = (constraint.min_length, constraint.max_length) {
        if min > max {
            return Err(format!("min_length {min} is over max_length {max}"));
        }
    }
    for choice in &constraint.one_of {
        let sample = match choice {
            Choice::Text(text) => Sample::Text(text),
            Choice::Number(number) => Sample::Number(*number),
        };
        if let Some(message) = constraint.refusal(sample) {
            return Err(format!("{choice} is in one_of but must {message}"));
        }
    }
    Ok(())
}

/// What a literal default breaks. Anything else is checked when the struct is
/// built, as every value is.
pub(super) fn default_refusal(ty: &TypeAnnotation, default: &Expr) -> Option<String> {
    let constrained = match &ty.kind {
        TypeKind::Nullable(inner) => return default_refusal(inner, default),
        TypeKind::Constrained(constrained) => constrained,
        _ => return None,
    };
    let number = |expr: &Expr| match expr.kind {
        ExprKind::IntLiteral(n) => Some(Number::Int(n)),
        ExprKind::FloatLiteral(n) => Some(Number::Float(n)),
        _ => None,
    };
    let sample = match &default.kind {
        ExprKind::StringLiteral(text) => Sample::Text(text),
        ExprKind::Array(items) => Sample::List(items.len()),
        ExprKind::Unary {
            operator: UnaryOp::Negate,
            operand,
        } => Sample::Number(match number(operand)? {
            Number::Int(n) => Number::Int(-n),
            Number::Float(n) => Number::Float(-n),
        }),
        _ => Sample::Number(number(default)?),
    };
    constrained.constraint.refusal(sample)
}

/// Every pattern in a type, with where it is.
pub fn patterns(ty: &TypeAnnotation) -> Vec<(&str, Span)> {
    match &ty.kind {
        TypeKind::Array(inner) | TypeKind::Nullable(inner) => patterns(inner),
        TypeKind::Hash { value_type, .. } => patterns(value_type),
        TypeKind::Constrained(constrained) => {
            let mut found = patterns(&constrained.base);
            found.extend(
                constrained
                    .constraint
                    .format
                    .as_deref()
                    .map(|p| (p, ty.span)),
            );
            found
        }
        _ => Vec::new(),
    }
}
