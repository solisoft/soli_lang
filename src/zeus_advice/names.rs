//! The methods and functions of Soli that Zeus has too, from the list in its
//! specification ("Names that come with the language").

use super::types::Ty;

/// What a method is called on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum On {
    Any,
    Text,
    List,
    /// A text or an array.
    Either,
    Number,
    Hash,
}

pub enum Gives {
    Is(Ty),
    /// What the method was called on.
    Same,
    /// An element of it.
    Item,
    /// What its block gives, for each element.
    Mapped,
}

/// A method that Zeus has under this name or under one that `zeus fix` knows.
pub fn method(name: &str) -> Option<(On, Gives)> {
    use Gives::{Is, Item, Mapped, Same};
    let found = match name {
        "to_s" | "to_string" | "inspect" => (On::Any, Is(Ty::Text)),
        "nil?" => (On::Any, Is(Ty::Bool)),

        "length" | "size" | "len" | "index_of" | "count" => (On::Either, Is(Ty::Int)),
        "empty?" | "includes?" | "include?" | "contains?" | "contains" => {
            (On::Either, Is(Ty::Bool))
        }
        "reverse" | "slice" => (On::Either, Same),

        "push" | "pop" | "first" | "last" | "min" | "max" | "find" | "sum" => (On::List, Item),
        "clear" | "take" | "drop" | "sort" | "sort_by" | "each" | "each_with_index" | "filter"
        | "select" => (On::List, Same),
        "join" => (On::List, Is(Ty::Text)),
        "map" => (On::List, Mapped),
        "reduce" => (On::List, Is(Ty::Unknown)),
        "any?" | "all?" => (On::List, Is(Ty::Bool)),

        "bytesize" | "byte" | "ord" => (On::Text, Is(Ty::Int)),
        "bytes" => (On::Text, Is(Ty::Bytes)),
        "split" | "lines" | "chars" => (On::Text, Is(Ty::list(Ty::Text))),
        "byteslice" | "substring" | "trim" | "strip" | "lstrip" | "rstrip" | "delete_prefix"
        | "delete_suffix" | "replace" | "upcase" | "uppercase" | "downcase" | "lowercase"
        | "capitalize" | "lpad" | "rpad" => (On::Text, Is(Ty::Text)),
        "starts_with?" | "starts_with" | "ends_with?" | "ends_with" => (On::Text, Is(Ty::Bool)),

        "to_i" | "to_int" => (On::Any, Is(Ty::Int)),
        "to_f" | "to_float" => (On::Any, Is(Ty::Float)),
        "abs" | "clamp" | "pow" => (On::Number, Same),
        "sqrt" => (On::Number, Is(Ty::Float)),
        "round" | "floor" | "ceil" | "gcd" | "lcm" => (On::Number, Is(Ty::Int)),
        "chr" => (On::Number, Is(Ty::Text)),
        "zero?" | "positive?" | "negative?" | "between?" | "even?" | "odd?" | "nan?"
        | "finite?" | "infinite?" => (On::Number, Is(Ty::Bool)),
        "times" => (On::Number, Same),

        "get" => (On::Hash, Is(Ty::Unknown)),
        "has_key" | "has_key?" | "key?" => (On::Hash, Is(Ty::Bool)),
        "delete" => (On::Hash, Is(Ty::Unknown)),
        "keys" | "values" => (On::Hash, Is(Ty::list(Ty::Unknown))),
        _ => return None,
    };
    Some(found)
}

/// Works on its value alone, and has no equivalent in Zeus: a few lines to
/// write there.
pub fn by_hand(name: &str) -> Option<On> {
    Some(match name {
        "uniq" | "compact" | "flatten" | "zip" | "partition" | "each_slice" | "rotate"
        | "concat" | "insert" | "delete_at" | "shift" | "unshift" | "prepend" | "tally"
        | "group_by" | "max_by" | "min_by" | "sum_by" | "reject" | "flat_map" | "none?"
        | "one?" | "count_by" | "take_while" | "drop_while" | "minmax" | "each_cons"
        | "find_index" => On::List,
        "chomp" | "chop" | "squeeze" | "center" | "swapcase" | "tr" | "each_char" | "each_byte"
        | "ljust" | "rjust" | "insert_at" => On::Text,
        "upto" | "downto" | "step" | "succ" | "pred" | "divmod" | "truncate" => On::Number,
        _ => return None,
    })
}

/// A block that one of these gets runs for each element.
pub fn goes_through(name: &str) -> bool {
    matches!(
        name,
        "each"
            | "each_with_index"
            | "map"
            | "filter"
            | "select"
            | "reduce"
            | "find"
            | "any?"
            | "all?"
            | "sort_by"
            | "sort"
            | "count"
            | "times"
    ) || matches!(by_hand(name), Some(On::List) | Some(On::Text))
        || matches!(name, "upto" | "downto" | "step")
}

/// A function of Soli that has its equivalent in Zeus.
pub fn function(name: &str) -> Option<Ty> {
    Some(match name {
        "len" | "int" | "clock" | "floor" | "ceil" | "round" => Ty::Int,
        "float" | "sqrt" => Ty::Float,
        "str" => Ty::Text,
        "abs" | "min" | "max" | "pow" => Ty::Number,
        "range" => Ty::list(Ty::Int),
        _ => return None,
    })
}
