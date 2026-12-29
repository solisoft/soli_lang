//! `@zeus{ … }`: where a block of Zeus source ends.
//!
//! The lexer keeps the source as it is written and Zeus reads it, so only what
//! can hold a brace that closes nothing is known here: a string, with its
//! `#{…}`, and a comment. And, for those that call it from Soli, the functions
//! it declares.

/// The offset of the `}` that closes a block, in the text that follows its `{`.
pub fn zeus_block_end(text: &str) -> Option<usize> {
    /// What the braces met now belong to.
    enum In {
        Code(usize),
        Text,
    }
    let bytes = text.as_bytes();
    let mut inside = vec![In::Code(0)];
    let mut i = 0;
    while i < bytes.len() {
        match (inside.last_mut()?, bytes[i]) {
            (In::Text, b'\\') => i += 1,
            (In::Text, b'"') => {
                inside.pop();
            }
            (In::Text, b'#') if bytes.get(i + 1) == Some(&b'{') => {
                inside.push(In::Code(0));
                i += 1;
            }
            (In::Text, _) => {}
            (In::Code(_), b'"') => inside.push(In::Text),
            (In::Code(_), b'#') => {
                i += text[i..].find('\n')?;
                continue;
            }
            (In::Code(depth), b'{') => *depth += 1,
            (In::Code(0), b'}') => {
                inside.pop();
                if inside.is_empty() {
                    return Some(i);
                }
            }
            (In::Code(depth), b'}') => *depth -= 1,
            (In::Code(_), _) => {}
        }
        i += 1;
    }
    None
}

/// A function that a block gives to Soli.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZeusFunction<'a> {
    /// Where its `def` starts in the block, when `export` is not written.
    pub to_export: Option<usize>,
    pub name: &'a str,
    /// The parameters with their types, as they are written.
    pub params: Vec<(&'a str, &'a str)>,
    pub returns: Option<&'a str>,
}

/// The functions of a block that Soli can call: the ones at its top level, but
/// for `_helper`, private by its name, and `biggest<T>`, whose types are only
/// known where Zeus calls it.
pub fn zeus_functions(source: &str) -> Vec<ZeusFunction<'_>> {
    let margin = |line: &str| line.len() - line.trim_start().len();
    // What follows the `{` on its line is at the top level, whatever its margin.
    let below = source.lines().skip(1);
    let below = below.filter(|line| !line.trim().is_empty());
    let least = below.map(margin).min();
    let mut found = Vec::new();
    let mut at = 0;
    for line in source.split_inclusive('\n') {
        let start = at + margin(line);
        let is_top = at == 0 || Some(margin(line)) == least;
        at += line.len();
        if !is_top {
            continue;
        }
        let code = &source[start..];
        let exported = code.strip_prefix("export ").map(str::trim_start);
        let Some(code) = exported.unwrap_or(code).strip_prefix("def ") else {
            continue;
        };
        let code = code.trim_start();
        let end = code.find(|c: char| !(c.is_alphanumeric() || c == '_'));
        let (name, rest) = code.split_at(end.unwrap_or(code.len()));
        if name.is_empty() || name.starts_with('_') || rest.starts_with('<') {
            continue;
        }
        let (params, rest) = match rest.trim_start_matches(' ').strip_prefix('(') {
            Some(inner) => {
                let end = inner.find(')').unwrap_or(inner.len());
                (&inner[..end], inner[end..].trim_start_matches(')'))
            }
            None => ("", rest),
        };
        found.push(ZeusFunction {
            to_export: exported.is_none().then_some(start),
            name,
            params: params_of(params),
            returns: without_comment(rest.lines().next().unwrap_or(""))
                .strip_prefix("->")
                .map(str::trim),
        });
    }
    found
}

fn without_comment(line: &str) -> &str {
    line.split('#').next().unwrap_or(line).trim()
}

/// `a: Int, b: Float[]`, on one line or on several with their comments.
fn params_of(text: &str) -> Vec<(&str, &str)> {
    text.lines()
        .flat_map(|line| without_comment(line).split(','))
        .filter_map(|param| param.split_once(':'))
        .map(|(name, ty)| (name.trim(), ty.trim()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_functions_that_soli_can_call() {
        let source = "\n  def f(x: Int, xs: Float[]) -> Float[] # it's } fine\n    x\n  end\n\n  struct P\n    def inner\n  end\n  def _g\n  end\n  def h<T>(x: T)\n  end\n  export def i\n  end\n  def j(\n    a: Byte[], # b: Int\n    c: Bool,\n  ) -> Bool\n  end\n";
        let found = zeus_functions(source);
        let names: Vec<_> = found.iter().map(|f| f.name).collect();
        assert_eq!(names, ["f", "i", "j"]);
        assert_eq!(found[0].params, [("x", "Int"), ("xs", "Float[]")]);
        assert_eq!(found[0].returns, Some("Float[]"));
        assert_eq!(found[0].to_export, Some(3));
        assert_eq!((found[1].to_export, found[1].returns), (None, None));
        assert_eq!(found[2].params, [("a", "Byte[]"), ("c", "Bool")]);
        assert_eq!(found[2].returns, Some("Bool"));
        for end in ["end", "  end ", "      end"] {
            let short = format!(" def twice(x: Int) -> Int\n    x * 2\n{end}");
            assert_eq!(zeus_functions(&short).len(), 1, "{short}");
        }
        assert_eq!(zeus_functions(" \n"), []);
    }

    #[test]
    fn a_brace_in_a_text_or_a_comment_closes_nothing() {
        for source in [
            "",
            "def f -> Int\n  1\nend",
            "x = \"}\"",
            "x = \"\\\"}\"",
            "# a } and a \" here\nx = 1",
            "print(\"#{f(\"}\")} }\")",
            "x = { y }",
            "x = \"é}\" # ü }\n",
        ] {
            let text = format!("{source}}} rest }}");
            assert_eq!(zeus_block_end(&text), Some(source.len()), "{source}");
        }
        for source in ["", "x = {", "x = \"}", "# }"] {
            assert_eq!(zeus_block_end(source), None, "{source}");
        }
    }
}
