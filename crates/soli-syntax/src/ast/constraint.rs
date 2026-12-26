//! What the type of a struct field refuses beyond the type itself:
//! `Int(1..12)`, `String(max_length: 80)`. The names are those of a model's
//! `validates`, and each has its JSON Schema keyword.

use std::cmp::Ordering;
use std::fmt;

use super::TypeAnnotation;

/// `Int(1..12)`: a type and what it refuses.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ConstrainedType {
    pub base: TypeAnnotation,
    pub constraint: Constraint,
}

/// A number as it was written, so `1.0` is not printed back as `1`.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Number {
    Int(i64),
    Float(f64),
}

impl Number {
    /// `None` for a NaN. Two whole numbers are compared as such: past 2^53
    /// an `f64` no longer tells them apart.
    pub fn compare(self, other: Self) -> Option<Ordering> {
        let float = |n| match n {
            Number::Int(i) => i as f64,
            Number::Float(f) => f,
        };
        match (self, other) {
            (Number::Int(a), Number::Int(b)) => Some(a.cmp(&b)),
            _ => float(self).partial_cmp(&float(other)),
        }
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Number::Int(n) => write!(f, "{n}"),
            // Neither Soli nor this text has an exponent: `{}` writes none.
            Number::Float(n) if n.fract() == 0.0 => write!(f, "{n}.0"),
            Number::Float(n) => write!(f, "{n}"),
        }
    }
}

/// One of the values `one_of` admits.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Choice {
    Text(String),
    Number(Number),
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Choice::Text(text) => write!(f, "{}", soli_text(text)),
            Choice::Number(number) => write!(f, "{number}"),
        }
    }
}

/// A value as a constraint sees it.
#[derive(Debug, Clone, Copy)]
pub enum Sample<'a> {
    Number(Number),
    Text(&'a str),
    /// A list, by its length.
    List(usize),
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Constraint {
    pub min: Option<Number>,
    pub max: Option<Number>,
    /// `0...1`: `max` itself is refused.
    pub below_max: bool,
    pub min_length: Option<u64>,
    pub max_length: Option<u64>,
    pub one_of: Vec<Choice>,
    pub format: Option<String>,
}

impl Constraint {
    /// What `sample` breaks, to follow "<field> must", or `None`. A `format`
    /// is left to the caller: this crate has no regex engine.
    pub fn refusal(&self, sample: Sample) -> Option<String> {
        match sample {
            Sample::Number(number) => {
                let above = self.min.is_none_or(|min| {
                    matches!(
                        number.compare(min),
                        Some(Ordering::Equal | Ordering::Greater)
                    )
                });
                let below = self.max.is_none_or(|max| match number.compare(max) {
                    Some(Ordering::Less) => true,
                    Some(Ordering::Equal) => !self.below_max,
                    _ => false,
                });
                if !(above && below) {
                    return self.range_message();
                }
                let same = |choice: &Choice| matches!(choice, Choice::Number(n) if n.compare(number) == Some(Ordering::Equal));
                self.unlisted(same)
            }
            Sample::Text(text) => self
                .wrong_length(text.chars().count(), "character")
                .or_else(|| self.unlisted(|c| matches!(c, Choice::Text(t) if t == text))),
            Sample::List(length) => self.wrong_length(length, "item"),
        }
    }

    fn range_message(&self) -> Option<String> {
        Some(match (self.min, self.max) {
            (Some(min), Some(max)) if self.below_max => {
                format!("be at least {min} and less than {max}")
            }
            (Some(min), Some(max)) => format!("be between {min} and {max}"),
            (Some(min), None) => format!("be at least {min}"),
            (None, Some(max)) => format!("be at most {max}"),
            (None, None) => return None,
        })
    }

    fn unlisted(&self, same: impl Fn(&Choice) -> bool) -> Option<String> {
        if self.one_of.is_empty() || self.one_of.iter().any(same) {
            return None;
        }
        Some(format!("be one of {}", joined(&self.one_of)))
    }

    fn wrong_length(&self, length: usize, unit: &str) -> Option<String> {
        let length = length as u64;
        if self.min_length.is_none_or(|min| length >= min)
            && self.max_length.is_none_or(|max| length <= max)
        {
            return None;
        }
        let counted = |n: u64| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
        Some(match (self.min_length, self.max_length) {
            (Some(min), Some(max)) if min == max => format!("have {}", counted(min)),
            (Some(min), Some(max)) => format!("have between {min} and {}", counted(max)),
            (Some(min), None) => format!("have at least {}", counted(min)),
            (None, Some(max)) => format!("have at most {}", counted(max)),
            (None, None) => return None,
        })
    }

    /// The JSON Schema keywords, each after a comma. `list` is for the
    /// length of an array; `nullable` keeps `null` among the listed values.
    pub fn json_schema(&self, list: bool, nullable: bool) -> String {
        let mut out = String::new();
        let mut add = |key: &str, value: String| out.push_str(&format!(r#","{key}":{value}"#));
        if let Some(min) = self.min {
            add("minimum", min.to_string());
        }
        if let Some(max) = self.max {
            let key = if self.below_max {
                "exclusiveMaximum"
            } else {
                "maximum"
            };
            add(key, max.to_string());
        }
        let unit = if list { "Items" } else { "Length" };
        if let Some(min) = self.min_length {
            add(&format!("min{unit}"), min.to_string());
        }
        if let Some(max) = self.max_length {
            add(&format!("max{unit}"), max.to_string());
        }
        if let Some(pattern) = &self.format {
            add("pattern", json_text(pattern));
        }
        if !self.one_of.is_empty() {
            let mut values: Vec<_> = self
                .one_of
                .iter()
                .map(|choice| match choice {
                    Choice::Text(text) => json_text(text),
                    Choice::Number(number) => number.to_string(),
                })
                .collect();
            if nullable {
                values.push("null".into());
            }
            add("enum", format!("[{}]", values.join(",")));
        }
        out
    }
}

/// As it is written, in one form: a range when both ends are known.
impl fmt::Display for Constraint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        match (self.min, self.max) {
            (Some(min), Some(max)) => {
                let dots = if self.below_max { "..." } else { ".." };
                parts.push(format!("{min}{dots}{max}"));
            }
            (min, max) => {
                parts.extend(min.map(|n| format!("min: {n}")));
                parts.extend(max.map(|n| format!("max: {n}")));
            }
        }
        parts.extend(self.min_length.map(|n| format!("min_length: {n}")));
        parts.extend(self.max_length.map(|n| format!("max_length: {n}")));
        if !self.one_of.is_empty() {
            parts.push(format!("one_of: [{}]", joined(&self.one_of)));
        }
        parts.extend(
            self.format
                .iter()
                .map(|p| format!("format: {}", soli_text(p))),
        );
        write!(f, "({})", parts.join(", "))
    }
}

fn joined(choices: &[Choice]) -> String {
    let texts: Vec<_> = choices.iter().map(ToString::to_string).collect();
    texts.join(", ")
}

/// A Soli literal that reads back as `text`: raw for a pattern, whose
/// backslashes would each be doubled.
fn soli_text(text: &str) -> String {
    if text.contains('\\') && !text.contains(|c: char| c == '"' || c.is_control()) {
        return format!("r\"{text}\"");
    }
    let mut out = String::from("\"");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '#' if chars.peek() == Some(&'{') => out.push_str("\\u{23}"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `text` as a JSON string that is also a Soli one: the schema of a struct is
/// compiled as the body of its `schema` method, where `#{` would interpolate.
fn json_text(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c == '#' || c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
#[path = "constraint_tests.rs"]
mod tests;
