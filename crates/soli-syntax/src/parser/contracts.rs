//! Lower field-only service contracts to the same frozen classes in both engines.
use super::core::{ParseResult, Parser};
use crate::ast::*;
use crate::error::ParserError;
use crate::lexer::{Scanner, TokenKind};

impl Parser {
    pub(super) fn at_struct(&self) -> bool {
        matches!(&self.peek().kind,TokenKind::Identifier(id) if id=="struct")
            && matches!(self.peek_nth(1).kind, TokenKind::Identifier(_))
            && self.peek_nth(1).span.line == self.current_span().line
    }

    pub(super) fn contract_declaration(&mut self) -> ParseResult<Stmt> {
        let start = self.advance().span;
        let name = self.expect_identifier()?;
        // Only plain identifiers enter generated code. Initializers stay in the
        // original field AST, with their own source locations.
        let plain = |s: &str| s.chars().all(|c| c == '_' || c.is_alphanumeric());
        if !plain(&name) || !name.starts_with(char::is_uppercase) {
            return Err(ParserError::general(
                "expected a capitalized struct name",
                start,
            ));
        }
        let mut fields = Vec::new();
        let mut names = std::collections::HashSet::new();
        let mut checks = String::new();
        let mut required = Vec::new();
        let mut properties = Vec::new();
        while !self.match_token(&TokenKind::End) {
            let field = self.parse_field(Visibility::Public, false, false)?;
            let id = &field.name;
            if !plain(id) || id.starts_with('_') || !names.insert(id.clone()) {
                return Err(ParserError::general(
                    "expected a unique public struct field",
                    field.span,
                ));
            }
            let Some(ty) = &field.type_annotation else {
                return Err(ParserError::general(
                    "struct fields require a type",
                    field.span,
                ));
            };
            let (base, nullable) = match &ty.kind {
                TypeKind::Nullable(inner) => (&inner.kind, true),
                kind => (kind, false),
            };
            let (json, guard) = match base {
                TypeKind::Named(n) if n == "String" => {
                    ("string", format!(r#"type(@{id}) == "string""#))
                }
                TypeKind::Named(n) if n == "Bool" => {
                    ("boolean", format!(r#"type(@{id}) == "bool""#))
                }
                TypeKind::Named(n) if n == "Int" => ("integer", format!(r#"type(@{id}) == "int""#)),
                TypeKind::Named(n) if n == "Float" => (
                    "number",
                    format!(r#"type(@{id}) == "float" || type(@{id}) == "int""#),
                ),
                _ => {
                    return Err(ParserError::general(
                        "struct fields support String, Bool, Int, Float and their nullable forms",
                        ty.span,
                    ))
                }
            };
            let key = format!(r#""{id}""#);
            if !nullable && field.initializer.is_none() {
                required.push(key.clone());
            }
            let kind = if nullable {
                format!(r#"["{json}","null"]"#)
            } else {
                format!(r#""{json}""#)
            };
            properties.push(format!(r#"{key}: {{"type":{kind}}}"#));
            let allow_null = if nullable {
                format!("@{id} == null || ")
            } else {
                String::new()
            };
            checks.push_str(&format!(
                "invariant(\"{id} must be {ty}\") {{ {allow_null}{guard} }}\n"
            ));
            fields.push(field);
        }
        let span = start.merge(&self.previous_span());
        let properties = properties.join(",");
        let required = required.join(",");
        let source = format!(
            r#"class {name} < ValueObject
{checks}
static def from_json(payload: String) -> {name}
  data = JSON.parse(payload)
  if type(data) != "hash"
    throw "{name} expects a JSON object"
  end
  return {name}.new(data)
end
static def schema()
  return {{"type":"object","additionalProperties":false,"properties":{{{properties}}},"required":[{required}]}}
end
end"#
        );
        let mut tokens = Scanner::new(&source)
            .scan_tokens()
            .map_err(|e| ParserError::general(e.to_string(), span))?;
        for token in &mut tokens {
            let line = token.span.line;
            token.span = start;
            token.span.line = start.line + line - 1;
        }
        let mut stmt = Parser::new(tokens).class_declaration()?;
        stmt.span = span;
        if let StmtKind::Class(decl) = &mut stmt.kind {
            decl.fields = fields;
            decl.is_struct = true;
            decl.span = span;
        }
        Ok(stmt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn contract_syntax() -> Result<(), Box<dyn std::error::Error>> {
        let src = "struct Order\n id: Int\n currency: String = \"EUR\"\n notes: String?\nend";
        let tokens = Scanner::new(src).scan_tokens()?;
        let program = Parser::new(tokens).parse()?;
        assert!(
            matches!(&program.statements[0].kind,StmtKind::Class(c) if c.is_struct && c.fields.len()==3 && c.invariants.len()==3)
        );
        Ok(())
    }
}
