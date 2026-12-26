//! Declaration parsing: classes, functions, interfaces, variables.

use crate::ast::*;
use crate::error::ParserError;
use crate::lexer::TokenKind;

use super::core::{ParseResult, Parser};

impl Parser {
    pub(crate) fn declaration(&mut self) -> ParseResult<Stmt> {
        if self.check(&TokenKind::Import) {
            self.import_declaration()
        } else if self.check(&TokenKind::Export) {
            self.export_declaration()
        } else if self.check(&TokenKind::Fn) && !self.at_lambda() {
            self.function_declaration()
        } else if self.at_struct()
            || self.check(&TokenKind::Class)
            || self.check(&TokenKind::Module)
            || self.at_abstract_before(&TokenKind::Class)
        {
            self.class_declaration()
        } else if self.check(&TokenKind::Enum) {
            self.enum_declaration()
        } else if self.check(&TokenKind::Interface) {
            self.interface_declaration()
        } else if self.check(&TokenKind::Let) {
            self.let_declaration()
        } else if self.check(&TokenKind::Const) {
            self.const_declaration()
        } else {
            self.statement()
        }
    }

    /// `fn(x) { … }` where a statement starts: a lambda, the value of the
    /// block it ends (`def adder(x) … fn(y) { x + y } … end`), not a
    /// declaration that lacks its name.
    pub(crate) fn at_lambda(&self) -> bool {
        self.check(&TokenKind::Fn) && self.peek_nth(1).kind == TokenKind::LeftParen
    }

    /// Parse an import declaration.
    /// Syntax:
    ///   import "path";                     -- import all exports
    ///   import { foo, bar } from "path";   -- named imports
    ///   import { foo as f } from "path";   -- aliased import
    ///   import * as mod from "path";       -- namespace import
    pub(crate) fn import_declaration(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Import)?;

        // Check what kind of import this is
        let specifier = if self.check(&TokenKind::StringLiteral(String::new())) {
            // import "path";
            ImportSpecifier::All
        } else if self.match_token(&TokenKind::Star) {
            // import * as name from "path";
            self.expect(&TokenKind::As)?;
            let name = self.expect_identifier()?;
            self.expect(&TokenKind::From)?;
            ImportSpecifier::Namespace(name)
        } else if self.match_token(&TokenKind::LeftBrace) {
            // import { items } from "path";
            let mut items = Vec::new();

            if !self.check(&TokenKind::RightBrace) {
                loop {
                    let item_span = self.current_span();
                    let name = self.expect_identifier()?;

                    let alias = if self.match_token(&TokenKind::As) {
                        Some(self.expect_identifier()?)
                    } else {
                        None
                    };

                    items.push(ImportItem {
                        name,
                        alias,
                        span: item_span.merge(&self.previous_span()),
                    });

                    if !self.match_token(&TokenKind::Comma) {
                        break;
                    }
                }
            }

            self.expect(&TokenKind::RightBrace)?;
            self.expect(&TokenKind::From)?;
            ImportSpecifier::Named(items)
        } else {
            return Err(ParserError::general(
                "Expected string path, '{', or '*' after 'import'",
                self.current_span(),
            ));
        };

        // Get the module path
        let path = match &self.peek().kind {
            TokenKind::StringLiteral(s) => {
                let s = s.clone();
                self.advance();
                s
            }
            _ => {
                return Err(ParserError::unexpected_token(
                    "string path",
                    format!("{}", self.peek().kind),
                    self.current_span(),
                ));
            }
        };

        self.match_token(&TokenKind::Semicolon);
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::Import(ImportDecl {
                path,
                specifier,
                span,
            }),
            span,
            None,
        ))
    }

    /// Parse an export declaration.
    /// Syntax:
    ///   export fn name() { }
    ///   export class Name { }
    ///   export let name = value;
    ///   export const NAME = value
    ///   export enum Name ... end
    ///   export interface Name { }
    pub(crate) fn export_declaration(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Export)?;

        // Parse the declaration being exported
        let inner = if self.check(&TokenKind::Fn) {
            self.function_declaration()?
        } else if self.at_struct()
            || self.check(&TokenKind::Class)
            || self.check(&TokenKind::Module)
            || self.at_abstract_before(&TokenKind::Class)
        {
            self.class_declaration()?
        } else if self.check(&TokenKind::Interface) {
            self.interface_declaration()?
        } else if self.check(&TokenKind::Enum) {
            self.enum_declaration()?
        } else if self.check(&TokenKind::Let) {
            self.let_declaration()?
        } else if self.check(&TokenKind::Const) {
            self.const_declaration()?
        } else {
            return Err(ParserError::general(
                "Expected 'def', 'class', 'module', 'enum', 'interface', 'let' or 'const' after 'export'",
                self.current_span(),
            ));
        };

        let span = start_span.merge(&self.previous_span());
        Ok(Stmt::new(StmtKind::Export(Box::new(inner)), span, None))
    }

    pub(crate) fn function_declaration(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Fn)?;

        let name = self.expect_identifier()?;
        let type_params = self.parse_type_parameters();
        let scope = self.type_params.len();
        self.type_params.extend(type_params.iter().cloned());
        let signature = self.parse_signature_and_body();
        self.type_params.truncate(scope);
        let (params, return_type, body) = signature?;
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::function(FunctionDecl {
                name,
                type_params,
                params,
                return_type,
                body: body.into(),
                span,
            }),
            span,
            None,
        ))
    }

    /// `(params) -> Return` and the body of a `def`, its type parameters in
    /// scope.
    #[allow(clippy::type_complexity)]
    fn parse_signature_and_body(
        &mut self,
    ) -> ParseResult<(Vec<Parameter>, Option<TypeAnnotation>, Vec<Stmt>)> {
        let params = self.parse_parameters()?;
        let return_type = if self.match_token(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let body = self.parse_function_body()?;
        Ok((params, return_type, body))
    }

    pub(crate) fn class_declaration(&mut self) -> ParseResult<Stmt> {
        self.enter_depth("class")?;
        // `abstract class Shape`: `abstract` is contextual, not a keyword, so
        // a variable or method named `abstract` keeps working.
        let is_abstract = self.at_abstract_before(&TokenKind::Class);
        if is_abstract {
            self.advance();
        }
        self.class_nesting += 1;
        let parsed = self.class_declaration_body();
        self.class_nesting -= 1;
        self.exit_depth();
        let mut stmt = parsed?;
        if let StmtKind::Class(decl) = &mut stmt.kind {
            Self::settle_abstract(decl, is_abstract)?;
        }
        if self.class_nesting == 0 && self.resolve_class_constants {
            if let StmtKind::Class(decl) = &mut stmt.kind {
                super::class_constants::resolve(decl);
            }
        }
        Ok(stmt)
    }

    fn class_declaration_body(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        if self.at_struct() {
            return self.contract_declaration();
        }
        let is_module = if self.match_token(&TokenKind::Module) {
            true
        } else {
            self.expect(&TokenKind::Class)?;
            false
        };

        let name = self.expect_identifier()?;
        let type_params = self.parse_type_parameters();
        let scope = self.type_params.len();
        self.type_params.extend(type_params.iter().cloned());
        let parsed = self.class_declaration_rest(start_span, is_module, name, type_params);
        self.type_params.truncate(scope);
        parsed
    }

    fn class_declaration_rest(
        &mut self,
        start_span: crate::span::Span,
        is_module: bool,
        name: String,
        type_params: Vec<String>,
    ) -> ParseResult<Stmt> {
        let superclass =
            if self.match_token(&TokenKind::Extends) || self.match_token(&TokenKind::Less) {
                Some(self.expect_identifier()?)
            } else {
                None
            };

        // `implements Repo<String>, Named`: a generic interface's type
        // arguments are kept apart, its name joins the plain list.
        let mut interface_type_args: Vec<crate::ast::types::GenericType> = Vec::new();
        let interfaces =
            if self.match_token(&TokenKind::Implements) || self.match_token(&TokenKind::Tilde) {
                let mut interfaces = Vec::new();
                loop {
                    let span = self.current_span();
                    let name = self.expect_qualified_name()?;
                    if self.check(&TokenKind::Less) {
                        let applied = self.parse_type_arguments(name.clone(), span)?;
                        if let crate::ast::types::TypeKind::Generic(generic) = applied.kind {
                            interface_type_args.push(*generic);
                        }
                    }
                    interfaces.push(name);
                    if !self.match_token(&TokenKind::Comma) {
                        break;
                    }
                }
                interfaces
            } else {
                Vec::new()
            };

        if self.match_token(&TokenKind::End) {
            let span = start_span.merge(&self.previous_span());
            return Ok(Stmt::new(
                StmtKind::class(ClassDecl {
                    name,
                    type_params,
                    superclass,
                    interfaces,
                    fields: Vec::new(),
                    methods: Vec::new(),
                    constructor: None,
                    static_block: None,
                    class_statements: Vec::new(),
                    nested_classes: Vec::new(),
                    is_module,
                    is_struct: false,
                    is_abstract: false,
                    abstract_methods: Vec::new(),
                    interface_type_args: Vec::new(),
                    includes: Vec::new(),
                    extends: Vec::new(),
                    included_hooks: Vec::new(),
                    extended_hooks: Vec::new(),
                    concern_class_methods: Vec::new(),
                    invariants: Vec::new(),
                    is_private: false,
                    nested_interfaces: Vec::new(),
                    is_interface: false,
                    span,
                }),
                span,
                None,
            ));
        }

        // Allow optional opening brace
        self.match_token(&TokenKind::LeftBrace);

        let mut fields = Vec::new();
        let mut methods = Vec::new();
        let mut abstract_methods: Vec<String> = Vec::new();
        let mut constructor = None;
        let mut static_block = None;
        let mut class_statements = Vec::new();
        let mut nested_classes = Vec::new();
        let mut nested_interfaces = Vec::new();
        let mut includes = Vec::new();
        let mut extends = Vec::new();
        let mut included_hooks = Vec::new();
        let mut extended_hooks = Vec::new();
        let mut concern_class_methods = Vec::new();
        let mut invariants = Vec::new();
        // Ruby-style section: a `private` / `protected` / `public` alone on its
        // line applies to every method declared after it, until the next one.
        let mut section_visibility = Visibility::Public;

        while !self.check(&TokenKind::RightBrace)
            && !self.check(&TokenKind::End)
            && !self.is_at_end()
        {
            if let Some(section) = self.visibility_section() {
                section_visibility = section;
                continue;
            }
            if self.check(&TokenKind::Static) {
                // Check if this is a static block: static { ... }
                if let Some(next) = self.tokens.get(self.current + 1) {
                    if matches!(next.kind, TokenKind::LeftBrace) {
                        // Several blocks run as one, in the order written.
                        let block = self.parse_static_block()?;
                        static_block.get_or_insert_with(Vec::new).extend(block);
                        continue;
                    }
                }
            }

            if self.check(&TokenKind::Class) {
                // Detect Ruby-style singleton-class block: class << self ... end
                let next1 = self.tokens.get(self.current + 1).map(|t| &t.kind);
                let next2 = self.tokens.get(self.current + 2).map(|t| &t.kind);
                if matches!(next1, Some(TokenKind::LessLess))
                    && matches!(next2, Some(TokenKind::SelfKeyword))
                {
                    self.parse_singleton_class_block(&mut methods)?;
                    continue;
                }
            }

            let (explicit_visibility, is_static, is_const) = self.parse_explicit_modifiers();

            if self.check(&TokenKind::New) {
                if is_module {
                    return Err(ParserError::general(
                        "modules cannot have a constructor (`new`); mix them in with `include`",
                        self.current_span(),
                    ));
                }
                if constructor.is_some() {
                    return Err(ParserError::general(
                        "Class already has a constructor",
                        self.current_span(),
                    ));
                }
                constructor = Some(self.parse_constructor()?);
            } else if self.at_abstract_before(&TokenKind::Static) {
                return Err(ParserError::general(
                    "a static method cannot be abstract",
                    self.current_span(),
                ));
            } else if self.at_abstract_before(&TokenKind::Fn) {
                let method_visibility = explicit_visibility.unwrap_or(section_visibility);
                let method = self.parse_abstract_method(method_visibility, is_static)?;
                abstract_methods.push(method.name.clone());
                methods.push(method);
            } else if self.check(&TokenKind::Interface) {
                // A port of this module: `Billing::PaymentGateway`.
                let interface = self.interface_declaration()?;
                if let StmtKind::Interface(decl) = interface.kind {
                    nested_interfaces.push(*decl);
                }
            } else if self.at_struct()
                || self.check(&TokenKind::Class)
                || self.check(&TokenKind::Module)
                || self.at_abstract_before(&TokenKind::Class)
            {
                // Handle nested class / module declaration
                let nested_class = self.class_declaration()?;
                if let StmtKind::Class(mut nested_class_decl) = nested_class.kind {
                    // Only the explicit modifier: a `private` section line keeps
                    // meaning methods, as before.
                    nested_class_decl.is_private = explicit_visibility == Some(Visibility::Private);
                    nested_classes.push(*nested_class_decl);
                }
            } else if self.parse_concern_hook(
                &mut included_hooks,
                &mut extended_hooks,
                &mut concern_class_methods,
            )? {
                // `included do` / `extended do` / `class_methods do`
            } else if self.parse_include_or_extend(&mut includes, &mut extends)? {
                // `include Greetable` / `extend Persistable`
            } else if self.check(&TokenKind::Fn) {
                let method_visibility = explicit_visibility.unwrap_or(section_visibility);
                methods.push(self.parse_method(method_visibility, is_static)?);
            } else if self.is_invariant() {
                invariants.push(self.parse_invariant()?);
            } else if self.is_class_level_statement() {
                // Parse class-level statements like validates(...), before_save(...)
                class_statements.push(self.parse_class_level_statement()?);
            } else {
                let field_visibility = explicit_visibility.unwrap_or(section_visibility);
                fields.push(self.parse_field(field_visibility, is_static, is_const)?);
            }
        }

        if self.match_token(&TokenKind::End) {
            // Class body ends with 'end'
        } else {
            self.expect(&TokenKind::RightBrace)?;
        }
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::class(ClassDecl {
                name,
                type_params,
                superclass,
                interfaces,
                fields,
                methods,
                constructor,
                static_block,
                class_statements,
                nested_classes,
                is_module,
                is_struct: false,
                is_abstract: false,
                abstract_methods,
                interface_type_args,
                includes,
                extends,
                included_hooks,
                extended_hooks,
                concern_class_methods,
                invariants,
                is_private: false,
                nested_interfaces,
                is_interface: false,
                span,
            }),
            span,
            None,
        ))
    }

    /// Parse `include Foo, Bar` / `extend Foo` at class-body level.
    /// Returns `true` when the current token started such a statement.
    fn parse_include_or_extend(
        &mut self,
        includes: &mut Vec<String>,
        extends: &mut Vec<String>,
    ) -> ParseResult<bool> {
        let kind = match &self.peek().kind {
            TokenKind::Identifier(name) if name == "include" || name == "extend" => name.clone(),
            _ => return Ok(false),
        };
        let next = self.tokens.get(self.current + 1).map(|t| &t.kind);
        let starts_list = matches!(
            next,
            Some(TokenKind::Identifier(_)) | Some(TokenKind::LeftParen)
        );
        if !starts_list {
            return Ok(false);
        }
        self.advance(); // include / extend
        let parenthesized = self.match_token(&TokenKind::LeftParen);
        loop {
            let name = self.expect_identifier()?;
            if kind == "include" {
                includes.push(name);
            } else {
                extends.push(name);
            }
            if !self.match_token(&TokenKind::Comma) {
                break;
            }
        }
        if parenthesized {
            self.expect(&TokenKind::RightParen)?;
        }
        self.match_token(&TokenKind::Semicolon);
        Ok(true)
    }

    /// Parse `included do … end`, `extended do … end`, or `class_methods do … end`.
    fn parse_concern_hook(
        &mut self,
        included_hooks: &mut Vec<Vec<Stmt>>,
        extended_hooks: &mut Vec<Vec<Stmt>>,
        concern_class_methods: &mut Vec<MethodDecl>,
    ) -> ParseResult<bool> {
        let kind = match &self.peek().kind {
            TokenKind::Identifier(name)
                if name == "included" || name == "extended" || name == "class_methods" =>
            {
                name.clone()
            }
            _ => return Ok(false),
        };
        let next = self.tokens.get(self.current + 1).map(|t| &t.kind);
        if !matches!(next, Some(TokenKind::Do) | Some(TokenKind::LeftBrace)) {
            return Ok(false);
        }
        self.advance(); // included / extended / class_methods
        let brace = self.match_token(&TokenKind::LeftBrace);
        if !brace {
            self.expect(&TokenKind::Do)?;
        }
        if kind == "class_methods" {
            while !self.check(&TokenKind::End)
                && !self.check(&TokenKind::RightBrace)
                && !self.is_at_end()
            {
                let (visibility, is_static, _is_const) = self.parse_modifiers();
                if self.check(&TokenKind::Fn) {
                    let mut method = self.parse_method(visibility, is_static)?;
                    method.is_static = true;
                    concern_class_methods.push(method);
                } else {
                    return Err(ParserError::general(
                        "class_methods blocks may only contain method declarations",
                        self.current_span(),
                    ));
                }
            }
        } else {
            let mut body = Vec::new();
            while !self.check(&TokenKind::End)
                && !self.check(&TokenKind::RightBrace)
                && !self.is_at_end()
            {
                if self.is_class_level_statement() {
                    body.push(self.parse_class_level_statement()?);
                } else {
                    body.push(self.statement()?);
                }
            }
            if kind == "included" {
                included_hooks.push(body);
            } else {
                extended_hooks.push(body);
            }
        }
        if brace {
            self.expect(&TokenKind::RightBrace)?;
        } else {
            self.expect(&TokenKind::End)?;
        }
        Ok(true)
    }

    /// Parse an enum declaration:
    ///   enum Status { Active, Archived, Pending(reason: String) def label() ... end }
    /// The body is a mix of variant declarations (comma/newline separated) and
    /// instance methods (`def`/`fn`). Closes with `}` or `end`.
    pub(crate) fn enum_declaration(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Enum)?;
        let name = self.expect_identifier()?;

        // Allow optional opening brace (Ruby `end` form also supported).
        self.match_token(&TokenKind::LeftBrace);

        let mut variants = Vec::new();
        let mut methods = Vec::new();

        while !self.check(&TokenKind::RightBrace)
            && !self.check(&TokenKind::End)
            && !self.is_at_end()
        {
            // Allow stray separators between members.
            if self.match_token(&TokenKind::Comma) || self.match_token(&TokenKind::Semicolon) {
                continue;
            }

            let (visibility, is_static, _is_const) = self.parse_modifiers();

            // A method (the "rich" scope): `def`/`fn` or `static def`.
            if self.check(&TokenKind::Fn) {
                methods.push(self.parse_method(visibility, is_static)?);
                continue;
            }

            // Otherwise a variant: Name or Name(field: Type, ...)
            let variant_span = self.current_span();
            let variant_name = self.expect_identifier()?;
            let payload = if self.match_token(&TokenKind::LeftParen) {
                let mut payload = Vec::new();
                if !self.check(&TokenKind::RightParen) {
                    loop {
                        let field_span = self.current_span();
                        let field_name = self.expect_identifier()?;
                        let type_annotation = if self.match_token(&TokenKind::Colon) {
                            Some(self.parse_type()?)
                        } else {
                            None
                        };
                        payload.push(EnumPayloadField {
                            name: field_name,
                            type_annotation,
                            span: field_span.merge(&self.previous_span()),
                        });
                        if !self.match_token(&TokenKind::Comma) {
                            break;
                        }
                        if self.check(&TokenKind::RightParen) {
                            break;
                        }
                    }
                }
                self.expect(&TokenKind::RightParen)?;
                payload
            } else {
                Vec::new()
            };

            variants.push(EnumVariantDecl {
                name: variant_name,
                payload,
                span: variant_span.merge(&self.previous_span()),
            });
        }

        if self.match_token(&TokenKind::End) {
            // Enum body ended with 'end'.
        } else {
            self.expect(&TokenKind::RightBrace)?;
        }
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::enum_decl(EnumDecl {
                name,
                variants,
                methods,
                span,
            }),
            span,
            None,
        ))
    }

    /// `invariant(` / `invariant "…"` / `invariant :field` in a class body.
    /// `invariant: Bool` stays a field declaration.
    fn is_invariant(&self) -> bool {
        matches!(&self.peek().kind, TokenKind::Identifier(name) if name == "invariant")
            && matches!(
                self.tokens.get(self.current + 1).map(|t| &t.kind),
                Some(
                    TokenKind::LeftParen
                        | TokenKind::StringLiteral(_)
                        | TokenKind::SymbolLiteral(_)
                )
            )
    }

    /// `invariant("message") { … }`, `invariant "message" do … end`, or
    /// either with a field first (`invariant(:total, "must be positive") { … }`).
    /// The message is a string literal, the block is required.
    fn parse_invariant(&mut self) -> ParseResult<crate::ast::stmt::InvariantDecl> {
        use crate::ast::expr::Argument;
        let start = self.current_span();
        let stmt = self.parse_class_level_statement()?;
        let span = start.merge(&stmt.span);
        let usage = || {
            ParserError::general(
                "an invariant is `invariant(\"message\") { condition }` — or \
                 `invariant(:field, \"message\") { condition }`, with a string message \
                 and a block",
                span,
            )
        };
        let StmtKind::Expression(expr) = stmt.kind else {
            return Err(usage());
        };
        let ExprKind::Call { arguments, .. } = expr.kind else {
            return Err(usage());
        };
        let mut texts = Vec::new();
        let mut body = None;
        for argument in arguments {
            match argument {
                Argument::Positional(e) => match e.kind {
                    ExprKind::StringLiteral(s) => texts.push((false, s)),
                    ExprKind::Symbol(s) => texts.push((true, s)),
                    _ => return Err(usage()),
                },
                Argument::Block(e) => match e.kind {
                    ExprKind::Lambda { body: stmts, .. } => body = Some(stmts),
                    _ => return Err(usage()),
                },
                Argument::Named(_) => return Err(usage()),
            }
        }
        let body = body.ok_or_else(usage)?;
        let (field, message) = match texts.as_slice() {
            [(false, message)] => (None, message.clone()),
            [(_, field), (false, message)] => (Some(field.clone()), message.clone()),
            _ => return Err(usage()),
        };
        Ok(crate::ast::stmt::InvariantDecl {
            field,
            message,
            body,
            span,
        })
    }

    /// Check if the current token starts a class-level statement (e.g., validates(...))
    fn is_class_level_statement(&self) -> bool {
        // Check for identifier followed by left paren
        if let TokenKind::Identifier(name) = &self.peek().kind {
            // List of recognized class-level function names
            let class_level_names = [
                "validates",
                "before_save",
                "after_save",
                "before_create",
                "after_create",
                "before_update",
                "after_update",
                "before_delete",
                "after_delete",
                "has_many",
                "has_one",
                "belongs_to",
                "has_and_belongs_to_many",
                "uploader",
                "has_one_attached",
                "has_many_attached",
                "scope",
                "attr_accessible",
                "encrypts",
                "translate",
                "translates",
                "enum_field",
                "value_field",
                "part_of",
                // Row-level multi-tenancy: queries must name one tenant.
                "tenant_owned",
                "state_machine",
                "edge",
                "timeseries",
                "columnar",
                "column",
                "index",
                "vector_index",
                "fulltext_index",
                "geo_index",
                // Multi-database routing: bind the model to a named connection
                // and/or an existing physical table (column mode).
                "connection",
                "table",
                // An `Action`'s own route (`post "/invoices/:id/pay"`), #1298.
                "get",
                "post",
                "put",
                "patch",
                "delete",
            ];
            // Bare class-level macros (no parentheses needed). A following
            // `:` means it's really a field declaration (`timeseries: Bool`),
            // so the bare form only wins when no colon follows.
            let bare_class_level_names =
                ["soft_delete", "optimistic_lock", "timeseries", "columnar"];
            if bare_class_level_names.contains(&name.as_str())
                && !matches!(
                    self.tokens.get(self.current + 1).map(|t| &t.kind),
                    Some(TokenKind::Colon)
                )
            {
                return true;
            }

            if class_level_names.contains(&name.as_str()) {
                // Look ahead for left paren, symbol, or string (for no-parens
                // form: belongs_to :user, before_save "method"), an array
                // (`index ["a", "b"], ...`), a `from:`-style keyword label
                // (`edge from: "users"`), or an `ident:` named-arg label
                // (`timeseries retention: "30d"` — colon at +2, which a field
                // declaration never has).
                if let Some(next) = self.tokens.get(self.current + 1) {
                    return match &next.kind {
                        TokenKind::LeftParen
                        | TokenKind::SymbolLiteral(_)
                        | TokenKind::StringLiteral(_)
                        | TokenKind::LeftBracket => true,
                        TokenKind::From | TokenKind::In | TokenKind::Identifier(_) => matches!(
                            self.tokens.get(self.current + 2).map(|t| &t.kind),
                            Some(TokenKind::Colon)
                        ),
                        _ => false,
                    };
                }
            }
        }
        false
    }

    /// Parse a class-level statement like validates(...), before_save(...), or soft_delete
    fn parse_class_level_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();

        // Check for bare class-level macro (no parentheses): e.g., soft_delete
        // or e.g., belongs_to :user, before_save "method_name"
        if let TokenKind::Identifier(name) = &self.peek().kind {
            // Named-arg command form (`edge from: "users", to: "users"`,
            // `timeseries retention: "30d"`) and array-first form
            // (`index ["a", "b"], unique: true`): reuse the command-call
            // argument grammar, which understands `from:`/`in:` keyword
            // labels and `ident:` named args.
            let named_start = matches!(
                self.tokens.get(self.current + 1).map(|t| &t.kind),
                Some(TokenKind::From) | Some(TokenKind::In) | Some(TokenKind::Identifier(_))
            ) && matches!(
                self.tokens.get(self.current + 2).map(|t| &t.kind),
                Some(TokenKind::Colon)
            );
            let array_start = matches!(
                self.tokens.get(self.current + 1).map(|t| &t.kind),
                Some(TokenKind::LeftBracket)
            );
            if named_start || array_start {
                let callee_name = name.clone();
                self.advance(); // consume the identifier
                let mut arguments = Vec::new();
                if array_start {
                    // Arrays aren't command-arg starters (ambiguous with
                    // indexing), so parse the first argument explicitly.
                    arguments.push(crate::ast::expr::Argument::Positional(self.expression()?));
                    if self.match_token(&TokenKind::Comma) {
                        arguments.extend(self.parse_command_arguments()?);
                    }
                } else {
                    arguments = self.parse_command_arguments()?;
                }
                let span = start_span.merge(&self.previous_span());
                let callee = Expr::new(ExprKind::Variable(callee_name), start_span);
                let call = Expr::new(
                    ExprKind::Call {
                        callee: Box::new(callee),
                        arguments,
                    },
                    span,
                );
                self.match_token(&TokenKind::Semicolon);
                return Ok(Stmt::new(StmtKind::Expression(call), span, None));
            }

            let bare_names = ["soft_delete", "optimistic_lock", "timeseries", "columnar"];
            // A following `(` means the parens form — let the expression
            // path below parse the full call instead of a bare zero-arg one.
            if bare_names.contains(&name.as_str())
                && !matches!(
                    self.tokens.get(self.current + 1).map(|t| &t.kind),
                    Some(TokenKind::LeftParen)
                )
            {
                let name = name.clone();
                self.advance(); // consume the identifier
                let span = start_span.merge(&self.previous_span());
                self.match_token(&TokenKind::Semicolon);
                // Wrap as a zero-arg Call so the class executor can process it
                let callee = Expr::new(ExprKind::Variable(name), start_span);
                let call = Expr::new(
                    ExprKind::Call {
                        callee: Box::new(callee),
                        arguments: vec![],
                    },
                    span,
                );
                return Ok(Stmt::new(StmtKind::Expression(call), span, None));
            }

            // Handle no-parens form with symbol argument: belongs_to :user
            // The expression parser can't handle bare-symbol infix, so parse it here.
            if let Some(next) = self.tokens.get(self.current + 1) {
                if matches!(
                    next.kind,
                    TokenKind::SymbolLiteral(_) | TokenKind::StringLiteral(_)
                ) {
                    let callee_name = name.clone();
                    self.advance(); // consume the identifier
                                    // Command-call argument grammar: comma-separated
                                    // positional args (`enum_field :status, Status`) plus
                                    // trailing named args (`column "ms", "int",
                                    // nullable: true`).
                    let mut arguments = self.parse_command_arguments()?;
                    // Trailing `do … end` block for declarative DSLs, e.g.
                    // `state_machine :status do … end`.
                    if self.check(&TokenKind::Do) {
                        let block = self.parse_trailing_do_block()?;
                        arguments.push(crate::ast::expr::Argument::Block(block));
                    }
                    let span = start_span.merge(&self.previous_span());
                    let callee = Expr::new(ExprKind::Variable(callee_name), start_span);
                    let call = Expr::new(
                        ExprKind::Call {
                            callee: Box::new(callee),
                            arguments,
                        },
                        span,
                    );
                    self.match_token(&TokenKind::Semicolon);
                    return Ok(Stmt::new(StmtKind::Expression(call), span, None));
                }
            }
        }

        // Parse as an expression (function call)
        let expr = self.expression()?;
        self.match_token(&TokenKind::Semicolon); // Optional semicolon
        let span = start_span.merge(&self.previous_span());
        Ok(Stmt::new(StmtKind::Expression(expr), span, None))
    }

    /// Parse a static { ... } block inside a class.
    fn parse_static_block(&mut self) -> ParseResult<Vec<Stmt>> {
        let _start_span = self.current_span();
        self.expect(&TokenKind::Static)?;
        self.expect(&TokenKind::LeftBrace)?;

        let mut statements = Vec::new();
        while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
            statements.push(self.statement()?);
        }

        self.expect(&TokenKind::RightBrace)?;
        Ok(statements)
    }

    /// Parse a Ruby-style `class << self ... end` block inside a class body.
    /// Every method declared in the block is marked static; the methods are
    /// pushed straight into the enclosing class's `methods` vector.
    fn parse_singleton_class_block(&mut self, methods: &mut Vec<MethodDecl>) -> ParseResult<()> {
        self.expect(&TokenKind::Class)?;
        self.expect(&TokenKind::LessLess)?;
        self.expect(&TokenKind::SelfKeyword)?;
        // Optional opening brace; matches the rest of the class body grammar.
        self.match_token(&TokenKind::LeftBrace);

        while !self.check(&TokenKind::End)
            && !self.check(&TokenKind::RightBrace)
            && !self.is_at_end()
        {
            // Allow visibility modifiers; an explicit `static` is redundant
            // here but accepted silently — every method is static anyway.
            let (visibility, _is_static, _is_const) = self.parse_modifiers();

            if !self.check(&TokenKind::Fn) {
                return Err(ParserError::general(
                    "`class << self` blocks may only contain method declarations",
                    self.current_span(),
                ));
            }

            methods.push(self.parse_method(visibility, true)?);
        }

        if !self.match_token(&TokenKind::End) {
            self.expect(&TokenKind::RightBrace)?;
        }
        Ok(())
    }

    fn parse_modifiers(&mut self) -> (Visibility, bool, bool) {
        let (visibility, is_static, is_const) = self.parse_explicit_modifiers();
        (
            visibility.unwrap_or(Visibility::Public),
            is_static,
            is_const,
        )
    }

    /// A visibility keyword alone on its line (the next token starts a later
    /// line), consumed as a section marker. `private def x` stays a modifier.
    fn visibility_section(&mut self) -> Option<Visibility> {
        let token = self.tokens.get(self.current)?;
        let visibility = match token.kind {
            TokenKind::Private => Visibility::Private,
            TokenKind::Protected => Visibility::Protected,
            TokenKind::Public => Visibility::Public,
            _ => return None,
        };
        let next = self.tokens.get(self.current + 1)?;
        if next.span.line <= token.span.line {
            return None;
        }
        self.advance();
        Some(visibility)
    }

    /// Modifiers before a member; the visibility is `None` when none was written.
    fn parse_explicit_modifiers(&mut self) -> (Option<Visibility>, bool, bool) {
        let mut visibility = None;
        let mut is_static = false;
        let mut is_const = false;

        loop {
            if self.match_token(&TokenKind::Public) {
                visibility = Some(Visibility::Public);
            } else if self.match_token(&TokenKind::Private) {
                visibility = Some(Visibility::Private);
            } else if self.match_token(&TokenKind::Protected) {
                visibility = Some(Visibility::Protected);
            } else if self.match_token(&TokenKind::Static) {
                is_static = true;
            } else if self.match_token(&TokenKind::Const) {
                is_const = true;
            } else {
                break;
            }
        }

        (visibility, is_static, is_const)
    }

    fn parse_constructor(&mut self) -> ParseResult<ConstructorDecl> {
        let start_span = self.current_span();
        self.expect(&TokenKind::New)?;

        let params = self.parse_parameters()?;
        let body = self.parse_constructor_body()?;
        let span = start_span.merge(&self.previous_span());

        Ok(ConstructorDecl {
            params,
            body: body.into(),
            span,
        })
    }

    fn parse_constructor_body(&mut self) -> ParseResult<Vec<Stmt>> {
        if self.match_token(&TokenKind::End) {
            Ok(Vec::new())
        } else if self.match_token(&TokenKind::Do) {
            let mut statements = Vec::new();
            while !self.check(&TokenKind::End) && !self.is_at_end() {
                statements.push(self.statement()?);
            }
            self.expect(&TokenKind::End)?;
            Ok(statements)
        } else if self.check(&TokenKind::LeftBrace) && !self.looks_like_hash_literal() {
            self.advance(); // consume {
            let mut statements = Vec::new();
            while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
                statements.push(self.statement()?);
            }
            self.expect(&TokenKind::RightBrace)?;
            Ok(statements)
        } else {
            let mut statements = Vec::new();
            while !self.check(&TokenKind::End) && !self.is_at_end() {
                statements.push(self.statement()?);
            }
            if !statements.is_empty() {
                self.expect(&TokenKind::End)?;
            }
            Ok(statements)
        }
    }

    fn parse_method(&mut self, visibility: Visibility, is_static: bool) -> ParseResult<MethodDecl> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Fn)?;

        // Ruby-style `def self.foo(...)`: the `self.` prefix marks the method
        // static. Combines harmlessly with a leading `static` modifier.
        let mut is_static = is_static;
        if self.check(&TokenKind::SelfKeyword)
            && matches!(
                self.tokens.get(self.current + 1).map(|t| &t.kind),
                Some(TokenKind::Dot)
            )
        {
            self.advance();
            self.advance();
            is_static = true;
        }

        let name = self.expect_identifier()?;
        let type_params = self.parse_type_parameters();
        let scope = self.type_params.len();
        self.type_params.extend(type_params.iter().cloned());
        let signature = self.parse_signature_and_body();
        self.type_params.truncate(scope);
        let (params, return_type, body) = signature?;
        let span = start_span.merge(&self.previous_span());

        Ok(MethodDecl {
            visibility,
            is_static,
            name,
            type_params,
            params,
            return_type,
            body: body.into(),
            span,
        })
    }

    pub(super) fn parse_field(
        &mut self,
        visibility: Visibility,
        is_static: bool,
        is_const: bool,
    ) -> ParseResult<FieldDecl> {
        let start_span = self.current_span();
        let name = self.expect_identifier()?;

        // Type annotation: optional for const fields and for a field given
        // its value (`NAME = "k"`, `static LIMIT = 3`, #813), required for a
        // bare declaration.
        let type_annotation = if self.match_token(&TokenKind::Colon) {
            Some(self.parse_type()?)
        } else if !is_const && !self.check(&TokenKind::Equal) {
            return Err(ParserError::general(
                "expected ':' and type annotation for field declaration",
                self.current_span(),
            ));
        } else {
            None
        };

        // Initializer: required for const fields, optional for regular fields
        self.constraints_allowed = false;
        let initializer = if self.match_token(&TokenKind::Equal) {
            Some(self.expression()?)
        } else if is_const {
            return Err(ParserError::general(
                "const field must have an initializer",
                self.current_span(),
            ));
        } else {
            None
        };

        self.match_token(&TokenKind::Semicolon);
        let span = start_span.merge(&self.previous_span());

        // `NAME = "k"` (SCREAMING_CASE, no `static`, no type): a class
        // constant, as Ruby reads it — the same field `const NAME = "k"`
        // declares (#805, #813).
        let is_const = is_const
            || (!is_static
                && type_annotation.is_none()
                && initializer.is_some()
                && is_constant_name(&name));

        Ok(FieldDecl {
            visibility,
            is_static,
            is_const,
            name,
            type_annotation,
            initializer,
            span,
        })
    }

    /// `abstract` (an identifier, not a keyword) directly before `next`.
    pub(crate) fn at_abstract_before(&self, next: &TokenKind) -> bool {
        matches!(&self.peek().kind, TokenKind::Identifier(word) if word == "abstract")
            && self.tokens.get(self.current + 1).map(|t| &t.kind) == Some(next)
    }

    /// `abstract def area -> Float`: a signature with no body. The body is
    /// filled in by [`Self::settle_abstract`], which knows the class.
    fn parse_abstract_method(
        &mut self,
        visibility: Visibility,
        is_static: bool,
    ) -> ParseResult<MethodDecl> {
        let start_span = self.current_span();
        self.advance(); // abstract
        if is_static {
            return Err(ParserError::general(
                "a static method cannot be abstract",
                start_span,
            ));
        }
        self.expect(&TokenKind::Fn)?;
        let name = self.expect_identifier()?;
        let params = if self.check(&TokenKind::LeftParen) {
            self.parse_parameters()?
        } else {
            Vec::new()
        };
        let return_type = if self.match_token(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.match_token(&TokenKind::Semicolon);
        let span = start_span.merge(&self.previous_span());
        Ok(MethodDecl {
            visibility,
            is_static: false,
            name,
            type_params: Vec::new(),
            params,
            return_type,
            body: Vec::new().into(),
            span,
        })
    }

    /// Mark `decl` abstract (or not) and give each `abstract def` its body: a
    /// `throw` naming the method, so a subclass that forgot one fails with
    /// that message on both engines. An `abstract def` is refused in a class
    /// that is not itself abstract, and in a module.
    fn settle_abstract(decl: &mut ClassDecl, is_abstract: bool) -> ParseResult<()> {
        decl.is_abstract = is_abstract;
        if let Some(first) = decl.abstract_methods.first() {
            if !is_abstract || decl.is_module {
                let span = decl
                    .methods
                    .iter()
                    .find(|m| &m.name == first)
                    .map(|m| m.span)
                    .unwrap_or(decl.span);
                return Err(ParserError::general(
                    format!(
                        "`abstract def {first}` in {} '{}', which is not abstract: write `abstract class {}`",
                        if decl.is_module { "module" } else { "class" },
                        decl.name,
                        decl.name
                    ),
                    span,
                ));
            }
        }
        for method in decl.methods.iter_mut() {
            if decl.abstract_methods.contains(&method.name) && method.body.is_empty() {
                let message = format!(
                    "abstract method {}#{} is not implemented: a subclass of {} must define `{}`",
                    decl.name, method.name, decl.name, method.name
                );
                let throw = Stmt::new(
                    StmtKind::Throw(Expr::new(ExprKind::StringLiteral(message), method.span)),
                    method.span,
                    None,
                );
                method.body = vec![throw].into();
            }
        }
        Ok(())
    }

    /// `PaymentGateway` or `Billing::PaymentGateway`: a name, as written.
    pub(crate) fn expect_qualified_name(&mut self) -> ParseResult<String> {
        let mut name = self.expect_identifier()?;
        while self.match_token(&TokenKind::DoubleColon) {
            name.push_str("::");
            name.push_str(&self.expect_identifier()?);
        }
        Ok(name)
    }

    pub(crate) fn interface_declaration(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Interface)?;

        let name = self.expect_identifier()?;
        // `interface Repo<T>`: `T` reads as a type parameter in the
        // signatures, as in a generic class.
        let type_params = self.parse_type_parameters();
        let scope = self.type_params.len();
        self.type_params.extend(type_params.iter().cloned());
        let parsed = self.interface_declaration_rest(start_span, name, type_params);
        self.type_params.truncate(scope);
        parsed
    }

    fn interface_declaration_rest(
        &mut self,
        start_span: crate::span::Span,
        name: String,
        type_params: Vec<String>,
    ) -> ParseResult<Stmt> {
        // `interface Person extends Named, Aged` (or `<`, as for a class).
        let mut extends = Vec::new();
        if self.match_token(&TokenKind::Extends) || self.match_token(&TokenKind::Less) {
            extends.push(self.expect_qualified_name()?);
            while self.match_token(&TokenKind::Comma) {
                extends.push(self.expect_qualified_name()?);
            }
        }
        // Two forms: `interface X { … }` and, like a class, `interface X … end`.
        let close = if self.match_token(&TokenKind::LeftBrace) {
            TokenKind::RightBrace
        } else {
            TokenKind::End
        };

        let mut methods = Vec::new();
        while !self.check(&close) && !self.is_at_end() {
            if !self.check(&TokenKind::Fn) {
                return Err(ParserError::general(
                    format!(
                        "interface '{name}' holds method signatures only (`def name(params) -> Type`, \
                         no body), then `{}`; found '{}'",
                        if close == TokenKind::End { "end" } else { "}" },
                        self.peek().kind
                    ),
                    self.current_span(),
                ));
            }
            methods.push(self.parse_interface_method()?);
        }

        if close == TokenKind::End {
            self.expect(&TokenKind::End)?;
        } else {
            self.expect(&TokenKind::RightBrace)?;
        }
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::interface(InterfaceDecl {
                name,
                type_params,
                extends,
                methods,
                span,
            }),
            span,
            None,
        ))
    }

    fn parse_interface_method(&mut self) -> ParseResult<InterfaceMethod> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Fn)?;

        let name = self.expect_identifier()?;
        // `def count -> Int`: no parentheses, no parameters — as in a class.
        let params = if self.check(&TokenKind::LeftParen) {
            self.parse_parameters()?
        } else {
            Vec::new()
        };

        let return_type = if self.match_token(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };

        self.match_token(&TokenKind::Semicolon);
        let span = start_span.merge(&self.previous_span());

        Ok(InterfaceMethod {
            name,
            params,
            return_type,
            span,
        })
    }

    pub(crate) fn let_declaration(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Let)?;

        let name = self.expect_identifier()?;

        let type_annotation = if self.match_token(&TokenKind::Colon) {
            Some(self.parse_type()?)
        } else {
            None
        };

        let initializer = if self.match_token(&TokenKind::Equal) {
            Some(self.expression()?)
        } else {
            None
        };

        self.match_token(&TokenKind::Semicolon);
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::Let {
                name,
                type_annotation,
                initializer,
            },
            span,
            None,
        ))
    }

    pub(crate) fn const_declaration(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Const)?;

        let name = self.expect_identifier()?;

        let type_annotation = if self.match_token(&TokenKind::Colon) {
            Some(self.parse_type()?)
        } else {
            None
        };

        self.expect(&TokenKind::Equal)?;
        let initializer = self.expression()?;

        self.match_token(&TokenKind::Semicolon);
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::Const {
                name,
                type_annotation,
                initializer,
            },
            span,
            None,
        ))
    }

    pub(crate) fn parse_function_body(&mut self) -> ParseResult<Vec<Stmt>> {
        if self.match_token(&TokenKind::End) {
            Ok(Vec::new())
        } else if self.match_token(&TokenKind::Do) {
            // do...end block
            let mut statements = Vec::new();
            while !self.check(&TokenKind::End) && !self.is_at_end() {
                statements.push(self.statement()?);
            }
            self.expect(&TokenKind::End)?;
            Ok(statements)
        } else if self.check(&TokenKind::LeftBrace) && !self.looks_like_hash_literal() {
            self.advance(); // consume {
            let mut statements = Vec::new();
            while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
                statements.push(self.statement()?);
            }
            self.expect(&TokenKind::RightBrace)?;
            Ok(statements)
        } else {
            let mut statements = Vec::new();
            while !self.check(&TokenKind::End) && !self.is_at_end() {
                statements.push(self.statement()?);
            }
            if !statements.is_empty() {
                self.expect(&TokenKind::End)?;
            }
            Ok(statements)
        }
    }
}

/// `MAX_SIZE`, `NAME`, `V2`: a constant's name — upper-case letters, digits
/// and underscores, starting with a letter, with at least one letter.
fn is_constant_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}
