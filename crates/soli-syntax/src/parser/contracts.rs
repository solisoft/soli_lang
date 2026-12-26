//! Lower field-only service contracts to the same frozen classes in both engines.
use super::constraints::default_refusal;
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
        while !self.match_token(&TokenKind::End) {
            self.constraints_allowed = true;
            let field = self.parse_field(Visibility::Public, false, false);
            self.constraints_allowed = false;
            let field = field?;
            let id = &field.name;
            if !plain(id) || id.starts_with('_') || !names.insert(id.clone()) {
                return Err(ParserError::general(
                    "expected a unique public struct field",
                    field.span,
                ));
            }
            if let (Some(ty), Some(default)) = (&field.type_annotation, &field.initializer) {
                if let Some(message) = default_refusal(ty, default) {
                    return Err(ParserError::general(
                        format!("the default of {id} must {message}"),
                        default.span,
                    ));
                }
            }
            fields.push(field);
        }
        let span = start.merge(&self.previous_span());
        let schema = contract_schema(&fields)?;
        let source = format!(
            r#"class {name} < ValueObject
static def from_json(payload: String) -> {name}
  data = nil
  try
    data = JSON.parse(payload)
  catch e
    throw MalformedJson.new("{name}: the payload is not valid JSON", {{"reason": e}})
  end
  if type(data) != "hash"
    throw InvariantViolation.new("{name} expects a JSON object", {{"class": "{name}"}})
  end
  return {name}.new(data)
end
static def schema()
  return {schema}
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

/// JSON shared by the generated schema method and the HTTP documentation.
/// Never evaluate application initializers to discover the shape.
pub fn contract_schema(fields: &[FieldDecl]) -> ParseResult<String> {
    let mut required = Vec::new();
    let mut properties = Vec::new();
    for field in fields {
        let id = &field.name;
        let Some(ty) = &field.type_annotation else {
            return Err(ParserError::general(
                "struct fields require a type",
                field.span,
            ));
        };
        let key = format!(r#""{id}""#);
        if !matches!(ty.kind, TypeKind::Nullable(_)) && field.initializer.is_none() {
            required.push(key.clone());
        }
        properties.push(format!("{key}: {}", field_schema(ty, false)?));
    }
    let properties = properties.join(",");
    let required = required.join(",");
    Ok(format!(
        r#"{{"type":"object","additionalProperties":false,"properties":{{{properties}}},"required":[{required}]}}"#
    ))
}

// References keep recursive contracts finite. Only plain type identifiers
// may enter the generated schema method.
fn field_schema(ty: &TypeAnnotation, nullable: bool) -> ParseResult<String> {
    let schema = |kind: &str, extra: String| {
        let tag = if nullable {
            format!(r#"["{kind}","null"]"#)
        } else {
            format!(r#""{kind}""#)
        };
        format!(r#"{{"type":{tag}{extra}}}"#)
    };
    match &ty.kind {
        TypeKind::Nullable(inner) => field_schema(inner, true),
        TypeKind::Constrained(ty) => {
            let base = field_schema(&ty.base, nullable)?;
            let list = !matches!(&ty.base.kind, TypeKind::Named(n) if n != "Array");
            let keywords = ty.constraint.json_schema(list, nullable);
            let open = base.strip_suffix('}').unwrap_or(&base);
            Ok(format!("{open}{keywords}}}"))
        }
        TypeKind::Array(inner) => Ok(schema(
            "array",
            format!(r#","items":{}"#, field_schema(inner, false)?),
        )),
        TypeKind::Hash {
            key_type,
            value_type,
        } => {
            if !matches!(&key_type.kind,TypeKind::Named(n) if n=="String") {
                return Err(ParserError::general(
                    "struct Hash keys must be String",
                    key_type.span,
                ));
            }
            Ok(schema(
                "object",
                format!(
                    r#","additionalProperties":{}"#,
                    field_schema(value_type, false)?
                ),
            ))
        }
        TypeKind::Named(name) => {
            let kind = match name.as_str() {
                "String" => "string",
                "Bool" => "boolean",
                "Int" => "integer",
                "Float" => "number",
                "Array" => "array",
                "Hash" => "object",
                n if n != "Decimal"
                    && n != "Null"
                    && n.split("::").all(|part| {
                        part.starts_with(char::is_uppercase)
                            && part.chars().all(|c| c == '_' || c.is_alphanumeric())
                    }) =>
                {
                    let reference = format!(r##"{{"$ref":"#/components/schemas/{n}"}}"##);
                    return Ok(if nullable {
                        format!(r#"{{"anyOf":[{reference},{{"type":"null"}}]}}"#)
                    } else {
                        reference
                    });
                }
                _ => {
                    return Err(ParserError::general(
                        "unsupported struct field type",
                        ty.span,
                    ))
                }
            };
            Ok(schema(kind, String::new()))
        }
        _ => Err(ParserError::general(
            "unsupported struct field type",
            ty.span,
        )),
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
            matches!(&program.statements[0].kind,StmtKind::Class(c) if c.is_struct && c.fields.len()==3)
        );
        Ok(())
    }
}
