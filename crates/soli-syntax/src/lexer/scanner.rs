//! Lexer/Scanner for Solilang source code.

use crate::error::LexerError;
use crate::lexer::token::{Token, TokenKind};
use crate::metrics_hooks;
use crate::span::Span;
use web_time::Instant;

/// The lexer transforms source code into a stream of tokens.
pub struct Scanner<'a> {
    source: &'a str,
    chars: std::iter::Peekable<std::str::CharIndices<'a>>,
    current_pos: usize,
    line: usize,
    column: usize,
    start_pos: usize,
    start_line: usize,
    start_column: usize,
    /// Whether the previously emitted token can end a value expression. A `:`
    /// starts a symbol only when it can't (prefix position) — otherwise `:` is a
    /// separator (hash `"k":v`, named arg, type annotation, ternary), so
    /// `"key":false` no longer mis-lexes `:false` as the symbol `:false`.
    prev_ends_value: bool,
}

/// True when `kind` can end a value expression, so a following `:` is infix
/// (separator/ternary) rather than the start of a `:symbol`.
fn ends_value(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::IntLiteral(_)
            | TokenKind::FloatLiteral(_)
            | TokenKind::StringLiteral(_)
            | TokenKind::BoolLiteral(_)
            | TokenKind::SymbolLiteral(_)
            | TokenKind::Identifier(_)
            | TokenKind::This
            | TokenKind::SelfKeyword
            | TokenKind::Null
            | TokenKind::RightParen
            | TokenKind::RightBracket
            | TokenKind::RightBrace
    )
}

impl<'a> Scanner<'a> {
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            chars: source.char_indices().peekable(),
            current_pos: 0,
            line: 1,
            column: 1,
            start_pos: 0,
            start_line: 1,
            start_column: 1,
            prev_ends_value: false,
        }
    }

    /// Scan all tokens from the source.
    pub fn scan_tokens(&mut self) -> Result<Vec<Token>, LexerError> {
        let start = metrics_hooks::enabled().then(Instant::now);
        let mut tokens = Vec::new();

        loop {
            let token = self.scan_token()?;
            let is_eof = token.kind == TokenKind::Eof;
            tokens.push(token);
            if is_eof {
                break;
            }
        }

        if let Some(start) = start {
            metrics_hooks::record_lexing(start.elapsed());
        }
        Ok(tokens)
    }

    /// Scan the next token, tracking whether it can end a value (so the next
    /// `:` disambiguates between a separator and a `:symbol`).
    pub fn scan_token(&mut self) -> Result<Token, LexerError> {
        let token = self.scan_token_inner()?;
        if token.kind != TokenKind::Eof {
            self.prev_ends_value = ends_value(&token.kind);
        }
        Ok(token)
    }

    fn scan_token_inner(&mut self) -> Result<Token, LexerError> {
        let before_ws = self.current_pos;
        self.skip_whitespace_and_comments();
        // A `:` glued to the preceding value (no space) is a separator
        // (`"k":v`, `x:Int`); one with a leading space keeps symbol semantics
        // (`cmd :sym`, `x = :sym`).
        let had_leading_space = self.current_pos != before_ws;
        self.mark_start();

        let Some((_, c)) = self.advance() else {
            return Ok(Token::eof(self.current_pos, self.line, self.column));
        };

        match c {
            // Single-character tokens
            '(' => Ok(self.make_token(TokenKind::LeftParen)),
            ')' => Ok(self.make_token(TokenKind::RightParen)),
            '{' => Ok(self.make_token(TokenKind::LeftBrace)),
            '}' => Ok(self.make_token(TokenKind::RightBrace)),
            // `[` is always a bracket. `[[ … ]]` used to open a Lua-style raw
            // string unless a digit, `-` or `[` followed, so `[["a", 1]]` and
            // `[[x, y]]` — arrays of arrays — lexed as strings. Raw multi-line
            // strings are `"""…"""`; the parser points a leftover `[[ … ]]`
            // string there.
            '[' => Ok(self.make_token(TokenKind::LeftBracket)),
            ']' => Ok(self.make_token(TokenKind::RightBracket)),
            ',' => Ok(self.make_token(TokenKind::Comma)),
            '.' => {
                if self.match_char('.') {
                    if self.match_char('.') {
                        Ok(self.make_token(TokenKind::Spread)) // ...
                    } else {
                        Ok(self.make_token(TokenKind::Range)) // ..
                    }
                } else {
                    Ok(self.make_token(TokenKind::Dot)) // .
                }
            }
            ':' => {
                if self.match_char(':') {
                    Ok(self.make_token(TokenKind::DoubleColon))
                } else if (!self.prev_ends_value || had_leading_space)
                    && self.peek().is_some_and(|c| c.is_alphabetic() || c == '_')
                {
                    // A `:` starts a symbol in prefix position, or when it has a
                    // leading space (`cmd :sym`). A `:` glued to a value
                    // (`"key":false`, `x:Int`) is a separator, not `:false`.
                    self.scan_symbol()
                } else {
                    Ok(self.make_token(TokenKind::Colon))
                }
            }
            ';' => Ok(self.make_token(TokenKind::Semicolon)),
            '?' => {
                if self.match_char('?') {
                    if self.match_char('=') {
                        Ok(self.make_token(TokenKind::NullishEqual))
                    } else {
                        Ok(self.make_token(TokenKind::NullishCoalescing))
                    }
                } else {
                    Ok(self.make_token(TokenKind::Question))
                }
            }
            '+' => {
                if self.match_char('+') {
                    Ok(self.make_token(TokenKind::PlusPlus))
                } else if self.match_char('=') {
                    Ok(self.make_token(TokenKind::PlusEqual))
                } else {
                    Ok(self.make_token(TokenKind::Plus))
                }
            }
            '*' => {
                if self.match_char('=') {
                    Ok(self.make_token(TokenKind::StarEqual))
                } else {
                    Ok(self.make_token(TokenKind::Star))
                }
            }
            '/' => {
                if self.match_char('=') {
                    Ok(self.make_token(TokenKind::SlashEqual))
                } else {
                    Ok(self.make_token(TokenKind::Slash))
                }
            }
            '%' => {
                if self.match_char('=') {
                    Ok(self.make_token(TokenKind::PercentEqual))
                } else if self.peek() == Some('w') && self.peek_at(1) == Some('[') {
                    self.advance(); // consume 'w'
                    self.advance(); // consume '['
                    self.scan_literal_array(true)
                } else if self.peek() == Some('i') && self.peek_at(1) == Some('[') {
                    self.advance(); // consume 'i'
                    self.advance(); // consume '['
                    self.scan_literal_array(false)
                } else if self.peek() == Some('n') && self.peek_at(1) == Some('[') {
                    self.advance(); // consume 'n'
                    self.advance(); // consume '['
                    self.scan_number_array()
                } else {
                    Ok(self.make_token(TokenKind::Percent))
                }
            }

            // Two-character tokens
            '-' => {
                if self.match_char('>') {
                    Ok(self.make_token(TokenKind::Arrow))
                } else if self.match_char('-') {
                    Ok(self.make_token(TokenKind::MinusMinus))
                } else if self.match_char('=') {
                    Ok(self.make_token(TokenKind::MinusEqual))
                } else {
                    Ok(self.make_token(TokenKind::Minus))
                }
            }
            '=' => {
                if self.match_char('=') {
                    Ok(self.make_token(TokenKind::EqualEqual))
                } else if self.match_char('>') {
                    Ok(self.make_token(TokenKind::FatArrow))
                } else {
                    Ok(self.make_token(TokenKind::Equal))
                }
            }
            '!' => {
                if self.match_char('=') {
                    Ok(self.make_token(TokenKind::BangEqual))
                } else {
                    Ok(self.make_token(TokenKind::Bang))
                }
            }
            '<' => {
                if self.match_char('=') {
                    Ok(self.make_token(TokenKind::LessEqual))
                } else if self.match_char('<') {
                    Ok(self.make_token(TokenKind::LessLess))
                } else {
                    Ok(self.make_token(TokenKind::Less))
                }
            }
            '>' => {
                if self.match_char('=') {
                    Ok(self.make_token(TokenKind::GreaterEqual))
                } else {
                    Ok(self.make_token(TokenKind::Greater))
                }
            }
            '&' => {
                if self.match_char('&') {
                    if self.match_char('=') {
                        Ok(self.make_token(TokenKind::AndEqual))
                    } else {
                        Ok(self.make_token(TokenKind::And))
                    }
                } else if self.match_char('.') {
                    Ok(self.make_token(TokenKind::SafeNavigation))
                } else {
                    Ok(self.make_token(TokenKind::Ampersand))
                }
            }
            '|' => {
                if self.match_char('>') {
                    Ok(self.make_token(TokenKind::Pipeline))
                } else if self.match_char('|') {
                    if self.match_char('=') {
                        Ok(self.make_token(TokenKind::OrEqual))
                    } else {
                        Ok(self.make_token(TokenKind::Or))
                    }
                } else {
                    Ok(self.make_token(TokenKind::Pipe))
                }
            }

            // String literals
            '"' => {
                if self.peek() == Some('"') && self.peek_at(1) == Some('"') {
                    // We already advanced past the first " (in advance() call at start of scan_token)
                    // So peek() is at second ", peek_at(1) is at third "
                    // Advance twice more to get past the second and third quotes
                    self.advance(); // consume second "
                    self.advance(); // consume third "
                    self.scan_triple_quote_string()
                } else {
                    self.scan_string()
                }
            }
            '\'' => self.scan_string(),

            // Raw string literals: r"..." or r'...'
            'r' => {
                match self.peek() {
                    Some('"') => {
                        self.advance(); // consume "
                        self.scan_raw_string('"')
                    }
                    Some('\'') => {
                        self.advance(); // consume '
                        self.scan_raw_string('\'')
                    }
                    _ => self.scan_identifier('r'),
                }
            }

            // Backtick command substitution: `command`
            '`' => self.scan_backtick_string(),

            '~' => Ok(self.make_token(TokenKind::Tilde)),

            // Numbers
            c if c.is_ascii_digit() => self.scan_number(c),

            // Identifiers and keywords
            c if c.is_alphabetic() || c == '_' => self.scan_identifier(c),

            // SDBQL query block: @sdbql{ ... } (preferred) or @sdql{ ... } (legacy alias)
            '@' => {
                if self.source[self.current_pos..].starts_with("zeus{") {
                    self.scan_zeus_block()
                } else if self.peek() == Some('s') && self.peek_at(1) == Some('d') {
                    if self.peek_at(2) == Some('b')
                        && self.peek_at(3) == Some('q')
                        && self.peek_at(4) == Some('l')
                        && self.peek_at(5) == Some('{')
                    {
                        self.scan_sdql_block(true)
                    } else if self.peek_at(2) == Some('q')
                        && self.peek_at(3) == Some('l')
                        && self.peek_at(4) == Some('{')
                    {
                        self.scan_sdql_block(false)
                    } else {
                        self.scan_identifier('@')
                    }
                } else {
                    // Regular identifier starting with @
                    self.scan_identifier('@')
                }
            }

            _ => Err(LexerError::unexpected_char(c, self.current_span())),
        }
    }

    fn skip_whitespace_and_comments(&mut self) {
        loop {
            match self.peek() {
                Some(' ' | '\t' | '\r') => {
                    self.advance();
                }
                Some('\n') => {
                    self.advance();
                    self.line += 1;
                    self.column = 1;
                }
                Some('#') => {
                    // # line comment (Ruby-style alias for //)
                    while self.peek().is_some() && self.peek() != Some('\n') {
                        self.advance();
                    }
                }
                Some('/') => {
                    if self.peek_next() == Some('/') {
                        // Line comment
                        while self.peek().is_some() && self.peek() != Some('\n') {
                            self.advance();
                        }
                    } else if self.peek_next() == Some('*') {
                        // Block comment
                        self.advance(); // consume /
                        self.advance(); // consume *
                        let mut depth = 1;
                        while depth > 0 {
                            match self.peek() {
                                None => break,
                                Some('*') if self.peek_next() == Some('/') => {
                                    self.advance();
                                    self.advance();
                                    depth -= 1;
                                }
                                Some('/') if self.peek_next() == Some('*') => {
                                    self.advance();
                                    self.advance();
                                    depth += 1;
                                }
                                Some('\n') => {
                                    self.advance();
                                    self.line += 1;
                                    self.column = 1;
                                }
                                _ => {
                                    self.advance();
                                }
                            }
                        }
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
    }

    fn scan_string(&mut self) -> Result<Token, LexerError> {
        let start_position = self.current_pos;
        let start_line = self.line;
        let _start_column = self.column;
        let quote_char = if self.current_pos > 0 {
            self.source[self.current_pos - 1..].chars().next().unwrap()
        } else {
            '"'
        };
        let mut value = String::new();
        let mut has_interpolation = false;
        let mut paren_depth = 0; // Track depth when inside interpolation

        loop {
            match self.peek() {
                None | Some('\n') => {
                    return Err(LexerError::unterminated_string(self.current_span()));
                }
                // A string inside the code of an interpolation is a string of
                // its own, nested `#{…}` and escapes included: copy it as
                // written, for the parser to lex again. It used to be read a
                // character at a time, so `"#{"#{a}.#{b}"}"` ended at the
                // inner string's closing quote ("Unterminated string").
                Some(q @ ('"' | '\'')) if has_interpolation && paren_depth > 0 => {
                    self.copy_nested_string(q, &mut value)?;
                }
                Some('"') => {
                    if quote_char == '"' {
                        // Not inside interpolation or paren_depth is 0 - this is the closing "
                        self.advance();
                        break;
                    } else {
                        // This is a " inside a single-quoted string - just a character
                        self.advance();
                        value.push('"');
                    }
                }
                Some('\'') => {
                    if quote_char == '\'' {
                        // Not inside interpolation or paren_depth is 0 - this is the closing '
                        self.advance();
                        break;
                    } else {
                        // This is a ' inside a double-quoted string - just a character
                        self.advance();
                        value.push('\'');
                    }
                }
                Some('#') => {
                    // Check for #{ interpolation start (in the string's own
                    // text: inside the code of one, `{` only counts a brace)
                    if self.peek_next() == Some('{') && paren_depth == 0 {
                        // Start of interpolation
                        has_interpolation = true;
                        paren_depth = 1; // Start counting braces
                        value.push_str("#{");
                        self.advance(); // #
                        self.advance(); // {
                    } else {
                        value.push('#');
                        self.advance();
                    }
                }
                Some('\\') => {
                    self.advance();
                    match self.peek() {
                        Some('n') => {
                            self.advance();
                            value.push('\n');
                        }
                        Some('t') => {
                            self.advance();
                            value.push('\t');
                        }
                        Some('r') => {
                            self.advance();
                            value.push('\r');
                        }
                        Some('\\') => {
                            self.advance();
                            value.push('\\');
                        }
                        Some('"') => {
                            self.advance();
                            value.push('"');
                        }
                        Some('\'') => {
                            self.advance();
                            value.push('\'');
                        }
                        Some('0') => {
                            self.advance();
                            value.push('\0');
                        }
                        // ESC, for ANSI sequences: "\e[1m".
                        Some('e') => {
                            self.advance();
                            value.push('\u{1b}');
                        }
                        Some('u') => {
                            self.advance();
                            value.push(self.scan_unicode_escape()?);
                        }
                        Some(c) => {
                            return Err(LexerError::invalid_escape(c, self.current_span()));
                        }
                        None => {
                            return Err(LexerError::unterminated_string(self.current_span()));
                        }
                    }
                }
                Some('{') => {
                    // Only in the code of an interpolation: in the text after
                    // one, a brace is a character like any other.
                    if paren_depth > 0 {
                        paren_depth += 1;
                    }
                    self.advance();
                    value.push('{');
                }
                Some('}') => {
                    if has_interpolation && paren_depth > 0 {
                        paren_depth -= 1;
                    }
                    // Don't break here - the " will break the loop when we see it
                    self.advance();
                    value.push('}');
                }
                Some(c) => {
                    self.advance();
                    value.push(c);
                }
            }
        }

        let end_position = self.current_pos;
        let _end_line = self.line;
        let end_column = self.column;
        let span = Span::new(start_position, end_position, start_line, end_column);

        if has_interpolation {
            // Parse the string for interpolation markers
            let parts = Self::parse_interpolation_parts(&value);
            Ok(Token::new(TokenKind::InterpolatedString(parts), span))
        } else {
            Ok(Token::new(TokenKind::StringLiteral(value), span))
        }
    }

    /// Copy a string literal met inside the code of an interpolation, from its
    /// opening `quote` (at the cursor) to its closing one, into `out` exactly
    /// as written: escapes stay escapes and its own `#{…}` are copied whole, so
    /// the expression's parser lexes it as the author wrote it. The nesting is
    /// kept in a list rather than on the stack: how deep it goes is the
    /// source's to choose.
    fn copy_nested_string(&mut self, quote: char, out: &mut String) -> Result<(), LexerError> {
        /// What the cursor is in.
        enum In {
            /// The text of a string, up to this quote.
            Text(char),
            /// The code of a `#{…}`, with this many braces open.
            Code(usize),
        }

        self.advance();
        out.push(quote);
        let mut open = vec![In::Text(quote)];
        while let Some(inside) = open.last_mut() {
            let c = match self.peek() {
                None | Some('\n') => {
                    return Err(LexerError::unterminated_string(self.current_span()));
                }
                Some(c) => c,
            };
            self.advance();
            out.push(c);
            match inside {
                In::Text(_) if c == '\\' => {
                    if let Some(escaped) = self.peek().filter(|&c| c != '\n') {
                        self.advance();
                        out.push(escaped);
                    }
                }
                In::Text(quote) if c == *quote => {
                    open.pop();
                }
                In::Text(_) if c == '#' && self.peek() == Some('{') => {
                    self.advance();
                    out.push('{');
                    open.push(In::Code(1));
                }
                In::Text(_) => {}
                In::Code(_) if matches!(c, '"' | '\'') => open.push(In::Text(c)),
                In::Code(braces) if c == '{' => *braces += 1,
                In::Code(braces) if c == '}' => {
                    *braces -= 1;
                    if *braces == 0 {
                        open.pop();
                    }
                }
                In::Code(_) => {}
            }
        }
        Ok(())
    }

    /// Scan a backtick command substitution: `command`
    fn scan_backtick_string(&mut self) -> Result<Token, LexerError> {
        let start_position = self.start_pos;
        let start_line = self.line;
        let mut value = String::new();

        loop {
            match self.peek() {
                None => {
                    return Err(LexerError::unterminated_string(self.current_span()));
                }
                Some('`') => {
                    self.advance(); // consume closing backtick
                    break;
                }
                Some('\n') => {
                    return Err(LexerError::unterminated_string(self.current_span()));
                }
                Some(c) => {
                    value.push(c);
                    self.advance();
                }
            }
        }

        let end_position = self.current_pos;
        let end_column = self.column;
        let span = Span::new(start_position, end_position, start_line, end_column);

        Ok(Token::new(TokenKind::BacktickString(value), span))
    }

    /// Scan a triple-quoted multiline string delimited by """ and """.
    /// Content is raw (no escape sequences processed).
    ///
    /// A run of three or more quotes closes it, and the quotes beyond the
    /// last three belong to the content — `"""say "hi""""` is `say "hi"`, as
    /// in Kotlin and Swift. A shorter run is content. The old rule closed only
    /// on a quote run at the end of the file: `"""…"""` followed by `)` or a
    /// newline and more code swallowed the rest of the file, so the syntax
    /// was unusable anywhere but last.
    fn scan_triple_quote_string(&mut self) -> Result<Token, LexerError> {
        let start_position = self.start_pos;
        let start_line = self.start_line;
        let mut value = String::new();

        loop {
            match self.peek() {
                None => {
                    return Err(LexerError::unterminated_string(self.current_span()));
                }
                Some('"') => {
                    let mut run = 0;
                    while self.peek() == Some('"') {
                        self.advance();
                        run += 1;
                    }
                    if run >= 3 {
                        value.extend(std::iter::repeat_n('"', run - 3));
                        break;
                    }
                    value.extend(std::iter::repeat_n('"', run));
                }
                Some('\n') => {
                    value.push('\n');
                    self.advance();
                    self.line += 1;
                    self.column = 1;
                }
                Some(c) => {
                    value.push(c);
                    self.advance();
                }
            }
        }

        let end_position = self.current_pos;
        let end_column = self.column;
        let span = Span::new(start_position, end_position, start_line, end_column);

        Ok(Token::new(TokenKind::StringLiteral(value), span))
    }

    /// The character a `\u` escape names, the `\u` already consumed:
    /// `\u{1F600}` (1 to 6 hex digits, as in Ruby and Rust) or `\u00e9`
    /// (exactly 4, as in JSON and JavaScript — a UTF-16 surrogate pair
    /// `\uD83D\uDE00` combines into one character). A surrogate on its own,
    /// or a value that is no Unicode scalar, is an invalid escape.
    fn scan_unicode_escape(&mut self) -> Result<char, LexerError> {
        let invalid = |scanner: &Self| LexerError::invalid_escape('u', scanner.current_span());
        let code = if self.peek() == Some('{') {
            self.advance();
            let mut digits = String::new();
            while let Some(c) = self.peek() {
                if c == '}' {
                    break;
                }
                if !c.is_ascii_hexdigit() || digits.len() == 6 {
                    return Err(invalid(self));
                }
                digits.push(c);
                self.advance();
            }
            if self.peek() != Some('}') || digits.is_empty() {
                return Err(invalid(self));
            }
            self.advance();
            u32::from_str_radix(&digits, 16).map_err(|_| invalid(self))?
        } else {
            let high = self.scan_hex4().ok_or_else(|| invalid(self))?;
            if (0xD800..0xDC00).contains(&high) {
                // A high surrogate needs its low half: `\uD83D\uDE00`.
                if self.peek() != Some('\\') || self.peek_next() != Some('u') {
                    return Err(invalid(self));
                }
                self.advance();
                self.advance();
                let low = self.scan_hex4().ok_or_else(|| invalid(self))?;
                if !(0xDC00..0xE000).contains(&low) {
                    return Err(invalid(self));
                }
                0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
            } else {
                high
            }
        };
        char::from_u32(code).ok_or_else(|| invalid(self))
    }

    /// Exactly four hex digits, consumed.
    fn scan_hex4(&mut self) -> Option<u32> {
        let mut code = 0u32;
        for _ in 0..4 {
            let digit = self.peek()?.to_digit(16)?;
            self.advance();
            code = code * 16 + digit;
        }
        Some(code)
    }

    /// Scan a raw string: r"..." - no escape sequences processed.
    fn scan_raw_string(&mut self, terminator: char) -> Result<Token, LexerError> {
        let start_position = self.current_pos;
        let start_line = self.line;
        let mut value = String::new();

        loop {
            match self.peek() {
                None => {
                    return Err(LexerError::unterminated_string(self.current_span()));
                }
                Some(c) if c == terminator => {
                    self.advance();
                    break;
                }
                Some('\n') => {
                    value.push('\n');
                    self.advance();
                    self.line += 1;
                    self.column = 1;
                }
                Some(c) => {
                    value.push(c);
                    self.advance();
                }
            }
        }

        let end_position = self.current_pos;
        let end_column = self.column;
        let span = Span::new(start_position, end_position, start_line, end_column);

        Ok(Token::new(TokenKind::StringLiteral(value), span))
    }

    /// Scan a %w[...] or %i[...] literal array.
    /// %w[...] produces an array of strings: %w[foo bar] → ["foo", "bar"]
    /// %i[...] produces an array of symbols: %i[foo bar] → [:foo, :bar]
    /// Elements are separated by whitespace.
    fn scan_literal_array(&mut self, is_string: bool) -> Result<Token, LexerError> {
        let start_position = self.start_pos;
        let start_line = self.start_line;
        let mut elements = Vec::new();
        let mut current_element = String::new();

        loop {
            match self.peek() {
                None => {
                    return Err(LexerError::unterminated_string(self.current_span()));
                }
                Some(']') => {
                    if !current_element.is_empty() {
                        elements.push(current_element);
                    }
                    self.advance(); // consume ]
                    break;
                }
                Some(c) if c.is_whitespace() => {
                    if !current_element.is_empty() {
                        elements.push(std::mem::take(&mut current_element));
                    }
                    self.advance();
                    if c == '\n' {
                        self.line += 1;
                        self.column = 1;
                    }
                }
                Some(c) => {
                    current_element.push(c);
                    self.advance();
                }
            }
        }

        let end_position = self.current_pos;
        let end_column = self.column;
        let span = Span::new(start_position, end_position, start_line, end_column);

        if is_string {
            Ok(Token::new(TokenKind::StringArrayLiteral(elements), span))
        } else {
            Ok(Token::new(TokenKind::SymbolArrayLiteral(elements), span))
        }
    }

    /// Scan a %n[...] number array literal: %n[1 2.5 3.5D] → [1, 2.5, 3.5D]
    /// Elements are separated by whitespace and can be integers, floats, or decimals (with D suffix).
    fn scan_number_array(&mut self) -> Result<Token, LexerError> {
        let start_position = self.start_pos;
        let start_line = self.start_line;
        let mut elements = Vec::new();
        let mut current_element = String::new();

        loop {
            match self.peek() {
                None => {
                    return Err(LexerError::unterminated_string(self.current_span()));
                }
                Some(']') => {
                    if !current_element.is_empty() {
                        elements.push(current_element);
                    }
                    self.advance(); // consume ]
                    break;
                }
                Some(c) if c.is_whitespace() => {
                    if !current_element.is_empty() {
                        elements.push(std::mem::take(&mut current_element));
                    }
                    self.advance();
                    if c == '\n' {
                        self.line += 1;
                        self.column = 1;
                    }
                }
                Some(c) => {
                    current_element.push(c);
                    self.advance();
                }
            }
        }

        let end_position = self.current_pos;
        let end_column = self.column;
        let span = Span::new(start_position, end_position, start_line, end_column);

        Ok(Token::new(TokenKind::NumberArrayLiteral(elements), span))
    }

    /// Scan an SDBQL query block: `@sdbql{ ... #{interpolation} ... }` (preferred)
    /// or `@sdql{ ... }` (legacy alias). `with_b` is true for the `@sdbql` form.
    fn scan_sdql_block(&mut self, with_b: bool) -> Result<Token, LexerError> {
        let start_position = self.start_pos;
        let start_line = self.start_line;

        // The leading '@' was already consumed by the dispatcher in scan_token.
        // Consume the remaining keyword chars and the opening '{'.
        self.advance(); // s
        self.advance(); // d
        if with_b {
            self.advance(); // b
        }
        self.advance(); // q
        self.advance(); // l
        self.advance(); // {

        let mut value = String::new();
        let mut brace_depth = 1;
        let mut hash_brace_depth = 0;
        let mut in_hash_brace = false;

        loop {
            match self.peek() {
                None => {
                    return Err(LexerError::unterminated_string(self.current_span()));
                }
                Some('#') => {
                    if self.peek_next() == Some('{') {
                        // Start of interpolation #{...
                        in_hash_brace = true;
                        hash_brace_depth = 1;
                        value.push_str("#{");
                        self.advance(); // #
                        self.advance(); // {
                    } else {
                        value.push('#');
                        self.advance();
                    }
                }
                Some('{') => {
                    if in_hash_brace {
                        hash_brace_depth += 1;
                    } else {
                        brace_depth += 1;
                    }
                    value.push('{');
                    self.advance();
                }
                Some('}') => {
                    if in_hash_brace {
                        hash_brace_depth -= 1;
                        if hash_brace_depth == 0 {
                            in_hash_brace = false;
                        }
                    } else {
                        brace_depth -= 1;
                        if brace_depth == 0 {
                            self.advance(); // consume final }
                            break;
                        }
                    }
                    value.push('}');
                    self.advance();
                }
                Some('\n') => {
                    value.push('\n');
                    self.advance();
                    self.line += 1;
                    self.column = 1;
                }
                Some(c) => {
                    value.push(c);
                    self.advance();
                }
            }
        }

        let end_position = self.current_pos;
        let end_column = self.column;
        let span = Span::new(start_position, end_position, start_line, end_column);

        // Parse interpolations from the query
        let interpolations = Self::parse_sdql_interpolations(&value);

        Ok(Token::new(
            TokenKind::SdqlBlock {
                query: value,
                interpolations,
            },
            span,
        ))
    }

    /// `@zeus{ … }`, whose `@` is behind.
    fn scan_zeus_block(&mut self) -> Result<Token, LexerError> {
        let (start, line, column) = (self.start_pos, self.start_line, self.start_column);
        let from = self.current_pos + "zeus{".len();
        let Some(length) = super::zeus_block::zeus_block_end(&self.source[from..]) else {
            return Err(LexerError::unterminated_string(self.current_span()));
        };
        let source = self.source[from..from + length].to_string();
        while self.current_pos <= from + length {
            if let Some((_, '\n')) = self.advance() {
                self.line += 1;
                self.column = 1;
            }
        }
        let span = Span::new(start, self.current_pos, line, column);
        Ok(Token::new(TokenKind::ZeusBlock(source), span))
    }

    /// Parse #{...} interpolations from SDBQL query
    fn parse_sdql_interpolations(query: &str) -> Vec<crate::lexer::token::SdqlInterpolation> {
        let mut interpolations = Vec::new();
        let mut chars = query.char_indices().peekable();
        let mut in_hash_brace = false;
        let mut expr_start = 0;
        let mut brace_depth = 0;
        let mut current_expr = String::new();

        while let Some((i, c)) = chars.next() {
            if c == '#' && chars.peek().map(|(_, c)| *c) == Some('{') {
                // Start of new interpolation
                if !current_expr.is_empty() {
                    current_expr.clear();
                }
                in_hash_brace = true;
                brace_depth = 1;
                chars.next(); // consume {
                expr_start = i + 2; // position after #{
                current_expr.push('{'); // Start the expression with brace
            } else if in_hash_brace {
                match c {
                    '{' => {
                        brace_depth += 1;
                        current_expr.push(c);
                    }
                    '}' => {
                        brace_depth -= 1;
                        if brace_depth == 0 {
                            // End of interpolation
                            in_hash_brace = false;
                            interpolations.push(crate::lexer::token::SdqlInterpolation {
                                expr: std::mem::take(&mut current_expr),
                                start: expr_start,
                                end: i,
                            });
                        } else {
                            current_expr.push(c);
                        }
                    }
                    _ => {
                        current_expr.push(c);
                    }
                }
            }
        }

        interpolations
    }

    fn parse_interpolation_parts(s: &str) -> Vec<String> {
        let mut parts = Vec::new();
        let mut current = String::new();
        let mut chars = s.chars().peekable();

        while let Some(c) = chars.next() {
            if c == '#' {
                if chars.peek() == Some(&'{') {
                    // Start of interpolation #{
                    if !current.is_empty() {
                        parts.push(std::mem::take(&mut current));
                    }
                    chars.next(); // consume {
                    let mut brace_depth = 1;
                    // A string inside the expression (copied as written by
                    // `copy_nested_string`) may hold braces of its own.
                    let mut in_string: Option<char> = None;
                    let mut escaped = false;
                    // Read until matching }
                    for c2 in chars.by_ref() {
                        if let Some(q) = in_string {
                            current.push(c2);
                            if escaped {
                                escaped = false;
                            } else if c2 == '\\' {
                                escaped = true;
                            } else if c2 == q {
                                in_string = None;
                            }
                            continue;
                        }
                        if c2 == '"' || c2 == '\'' {
                            in_string = Some(c2);
                            current.push(c2);
                        } else if c2 == '{' {
                            brace_depth += 1;
                            current.push(c2);
                        } else if c2 == '}' {
                            brace_depth -= 1;
                            if brace_depth == 0 {
                                break;
                            }
                            current.push(c2);
                        } else {
                            current.push(c2);
                        }
                    }
                    // The expression is in current - push it as-is for parser to handle
                    // Add a special marker to indicate this is an expression
                    parts.push(format!("#{{{}}}", current));
                    current.clear();
                } else {
                    current.push(c);
                }
            } else {
                current.push(c);
            }
        }

        if !current.is_empty() {
            parts.push(current);
        }

        parts
    }

    fn scan_number(&mut self, first: char) -> Result<Token, LexerError> {
        let mut value = String::from(first);
        let mut is_float = false;
        let mut has_decimal_point = false;

        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                value.push(c);
                self.advance();
            } else if c == '.' && !has_decimal_point {
                // Check if next char is a digit (to distinguish from method calls)
                if let Some(next) = self.peek_next() {
                    if next.is_ascii_digit() {
                        has_decimal_point = true;
                        is_float = true;
                        value.push(c);
                        self.advance();
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            } else if c == '_' {
                // Allow underscores in numbers for readability
                self.advance();
            } else {
                break;
            }
        }

        // Check for D suffix (Decimal literal)
        if self.peek() == Some('D') {
            // Decimal literal must have a decimal point
            if !has_decimal_point {
                return Err(LexerError::invalid_number(
                    format!(
                        "{}D - Decimal literals require decimal places (e.g., 19.99D)",
                        value
                    ),
                    self.current_span(),
                ));
            }
            self.advance(); // consume D
                            // Normalize decimal: remove trailing zeros after decimal point but keep at least one digit
            let decimal_value = if let Some(dot_pos) = value.find('.') {
                let before_dot = &value[..dot_pos];
                let after_dot = &value[dot_pos + 1..];
                // Remove trailing zeros from fractional part
                let trimmed = after_dot.trim_end_matches('0');
                if trimmed.is_empty() {
                    // All zeros after decimal, keep just the integer part with ".00"
                    format!("{}.00", before_dot)
                } else {
                    // Keep the fractional part with at least one digit
                    format!("{}.{}", before_dot, trimmed)
                }
            } else {
                value.clone()
            };
            Ok(self.make_token(TokenKind::DecimalLiteral(decimal_value)))
        } else if is_float {
            let n: f64 = value
                .parse()
                .map_err(|_| LexerError::invalid_number(value.clone(), self.current_span()))?;
            Ok(self.make_token(TokenKind::FloatLiteral(n)))
        } else {
            let n: i64 = value
                .parse()
                .map_err(|_| LexerError::invalid_number(value.clone(), self.current_span()))?;
            Ok(self.make_token(TokenKind::IntLiteral(n)))
        }
    }

    fn scan_symbol(&mut self) -> Result<Token, LexerError> {
        let mut name = String::new();
        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '_' {
                name.push(c);
                self.advance();
            } else {
                break;
            }
        }
        // Allow trailing ? or !
        if let Some(c) = self.peek() {
            if c == '?' || c == '!' {
                name.push(c);
                self.advance();
            }
        }
        Ok(self.make_token(TokenKind::SymbolLiteral(name)))
    }

    /// At the `!=` of `x!=1`, which compares: a name does not take that `!`.
    /// `save!==x` and the key `{insert!=>1}` keep theirs.
    fn at_not_equal(&self) -> bool {
        let mut ahead = self.source[self.current_pos..].chars();
        ahead.next() == Some('!')
            && ahead.next() == Some('=')
            && !matches!(ahead.next(), Some('=' | '>' | '~'))
    }

    fn scan_identifier(&mut self, first: char) -> Result<Token, LexerError> {
        let mut value = String::from(first);

        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '_' {
                value.push(c);
                self.advance();
            } else {
                break;
            }
        }

        // Check for trailing ? (for predicate methods like empty?, include?, etc.)
        // and trailing ! (for bang methods like insert!, delete!). No keyword
        // carries such a suffix, so when present we skip the keyword lookup
        // entirely — the token is unconditionally an identifier.
        let mut has_suffix = false;
        if self.peek() == Some('?') {
            value.push('?');
            self.advance();
            has_suffix = true;
        }
        if self.peek() == Some('!') && !self.at_not_equal() {
            value.push('!');
            self.advance();
            has_suffix = true;
        }

        let kind = if has_suffix {
            TokenKind::Identifier(value)
        } else {
            TokenKind::keyword(&value).unwrap_or(TokenKind::Identifier(value))
        };
        Ok(self.make_token(kind))
    }

    fn advance(&mut self) -> Option<(usize, char)> {
        if let Some((pos, c)) = self.chars.next() {
            self.current_pos = pos + c.len_utf8();
            self.column += 1;
            Some((pos, c))
        } else {
            None
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.chars.peek().map(|(_, c)| *c)
    }

    fn peek_next(&self) -> Option<char> {
        let mut iter = self.source[self.current_pos..].chars();
        iter.next();
        iter.next()
    }

    /// Peek at character n positions ahead (0 = current peek position)
    fn peek_at(&self, n: usize) -> Option<char> {
        self.source[self.current_pos..].chars().nth(n)
    }

    fn match_char(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn mark_start(&mut self) {
        self.start_pos = self.current_pos;
        self.start_line = self.line;
        self.start_column = self.column;
    }

    fn current_span(&self) -> Span {
        Span::new(
            self.start_pos,
            self.current_pos,
            self.start_line,
            self.start_column,
        )
    }

    fn make_token(&self, kind: TokenKind) -> Token {
        Token::new(kind, self.current_span())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(source: &str) -> Vec<TokenKind> {
        Scanner::new(source)
            .scan_tokens()
            .unwrap()
            .into_iter()
            .map(|t| t.kind)
            .collect()
    }

    fn string_of(source: &str) -> Result<String, LexerError> {
        let tokens = Scanner::new(source).scan_tokens()?;
        match &tokens[0].kind {
            TokenKind::StringLiteral(s) => Ok(s.to_string()),
            other => panic!("expected a string literal, got {other:?}"),
        }
    }

    #[test]
    fn unicode_and_control_escapes() {
        assert_eq!(string_of(r#""café""#).ok().as_deref(), Some("café"));
        assert_eq!(string_of(r#""\u{1F600}!""#).ok().as_deref(), Some("😀!"));
        assert_eq!(string_of(r#""\u{e9}""#).ok().as_deref(), Some("é"));
        assert_eq!(string_of(r#""😀""#).ok().as_deref(), Some("😀"));
        assert_eq!(string_of(r#"'é'"#).ok().as_deref(), Some("é"));
        assert_eq!(
            string_of(r#""\e[1m\0""#).ok().as_deref(),
            Some("\u{1b}[1m\0")
        );
        for bad in [
            r#""\u12""#,
            r#""\u{}""#,
            r#""\u{1234567}""#,
            r#""\u{110000}""#,
            r#""\uD83D""#,
            r#""\uD83Dx""#,
            r#""\uDE00""#,
            r#""\u{zz}""#,
        ] {
            assert!(string_of(bad).is_err(), "{bad} should be an invalid escape");
        }
    }

    #[test]
    fn colon_after_a_value_is_a_separator_not_a_symbol() {
        // Regression: `"key":false` (no space) used to lex `:false` as the
        // symbol `:false`, breaking hash literals. A `:` right after a value
        // (string / ident / `}` / literal) is a separator now.
        use TokenKind::*;
        assert_eq!(
            scan(r#"{ "k":false }"#),
            vec![
                LeftBrace,
                StringLiteral("k".into()),
                Colon,
                BoolLiteral(false),
                RightBrace,
                Eof,
            ]
        );
        // Colon after an identifier key, and a nested hash closing `}` then `:`.
        assert_eq!(
            scan("a:b"),
            vec![Identifier("a".into()), Colon, Identifier("b".into()), Eof]
        );

        // But a `:` in prefix position still starts a symbol.
        assert_eq!(
            scan("x = :foo"),
            vec![
                Identifier("x".into()),
                Equal,
                SymbolLiteral("foo".into()),
                Eof,
            ]
        );
        assert_eq!(
            scan("[:a, :b]"),
            vec![
                LeftBracket,
                SymbolLiteral("a".into()),
                Comma,
                SymbolLiteral("b".into()),
                RightBracket,
                Eof,
            ]
        );
        // A command call passes a symbol arg — the space before `:` keeps it a
        // symbol even though the preceding identifier ends a value.
        assert_eq!(
            scan("notify :event"),
            vec![
                Identifier("notify".into()),
                SymbolLiteral("event".into()),
                Eof,
            ]
        );
    }

    #[test]
    fn test_basic_tokens() {
        assert_eq!(
            scan("(){}"),
            vec![
                TokenKind::LeftParen,
                TokenKind::RightParen,
                TokenKind::LeftBrace,
                TokenKind::RightBrace,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    #[allow(clippy::approx_constant)]
    fn test_numbers() {
        assert_eq!(
            scan("42 3.14"),
            vec![
                TokenKind::IntLiteral(42),
                TokenKind::FloatLiteral(3.14),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_string() {
        assert_eq!(
            scan(r#""hello""#),
            vec![
                TokenKind::StringLiteral("hello".to_string()),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn test_keywords() {
        assert_eq!(
            scan("let fn if else while"),
            vec![
                TokenKind::Let,
                TokenKind::Fn,
                TokenKind::If,
                TokenKind::Else,
                TokenKind::While,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_operators() {
        assert_eq!(
            scan("+ - * / == != |>"),
            vec![
                TokenKind::Plus,
                TokenKind::Minus,
                TokenKind::Star,
                TokenKind::Slash,
                TokenKind::EqualEqual,
                TokenKind::BangEqual,
                TokenKind::Pipeline,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_pipeline() {
        assert_eq!(
            scan("x |> foo()"),
            vec![
                TokenKind::Identifier("x".to_string()),
                TokenKind::Pipeline,
                TokenKind::Identifier("foo".to_string()),
                TokenKind::LeftParen,
                TokenKind::RightParen,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_comments() {
        assert_eq!(
            scan("1 // comment\n2"),
            vec![
                TokenKind::IntLiteral(1),
                TokenKind::IntLiteral(2),
                TokenKind::Eof
            ]
        );
        // # as line comment alias
        assert_eq!(
            scan("1 # comment\n2"),
            vec![
                TokenKind::IntLiteral(1),
                TokenKind::IntLiteral(2),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn test_interpolated_string() {
        let tokens = scan(r#" "Hello #{name}!" "#);
        assert_eq!(
            tokens,
            vec![
                TokenKind::InterpolatedString(vec!["Hello ".into(), "#{name}".into(), "!".into()]),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn double_bracket_is_two_brackets() {
        // `[[ … ]]` is no longer a raw string: an array of arrays of strings
        // (`[["a", 1]]`) or variables lexes as brackets like any other.
        use TokenKind::*;
        assert_eq!(
            scan(r#"[["a", x]]"#),
            vec![
                LeftBracket,
                LeftBracket,
                StringLiteral("a".into()),
                Comma,
                Identifier("x".into()),
                RightBracket,
                RightBracket,
                Eof,
            ]
        );
        assert_eq!(
            scan("[[]]"),
            vec![LeftBracket, LeftBracket, RightBracket, RightBracket, Eof]
        );
    }

    #[test]
    fn test_triple_quote_string() {
        assert_eq!(
            scan("\"\"\"hello\"\"\""),
            vec![
                TokenKind::StringLiteral("hello".to_string()),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn test_triple_quote_string_with_newlines() {
        assert_eq!(
            scan("\"\"\"line1\nline2\"\"\""),
            vec![
                TokenKind::StringLiteral("line1\nline2".to_string()),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn test_triple_quote_string_raw() {
        // Backslash-n should be literal, not a newline (triple quotes are raw)
        assert_eq!(
            scan("\"\"\"hello\\nworld\"\"\""),
            vec![
                TokenKind::StringLiteral("hello\\nworld".to_string()),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn triple_quote_closes_mid_file() {
        use TokenKind::*;
        assert_eq!(
            scan("q(\"\"\"\nFOR p IN posts\n\"\"\")\nx"),
            vec![
                Identifier("q".into()),
                LeftParen,
                StringLiteral("\nFOR p IN posts\n".into()),
                RightParen,
                Identifier("x".into()),
                Eof,
            ]
        );
        // Quotes beyond the closing three are content; a shorter run is too.
        assert_eq!(
            scan("\"\"\"say \"hi\" \"\"twice\"\"\"\"\""),
            vec![StringLiteral("say \"hi\" \"\"twice\"\"".into()), Eof]
        );
    }

    #[test]
    fn test_empty_triple_quote_string() {
        assert_eq!(
            scan("\"\"\"\"\"\""),
            vec![TokenKind::StringLiteral("".to_string()), TokenKind::Eof]
        );
    }

    #[test]
    fn test_single_bracket_still_works() {
        // Single [ should still produce LeftBracket
        assert_eq!(
            scan("[1]"),
            vec![
                TokenKind::LeftBracket,
                TokenKind::IntLiteral(1),
                TokenKind::RightBracket,
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn test_bang_suffix() {
        // Methods ending with ! should be valid identifiers
        assert_eq!(
            scan("insert! delete! fail!"),
            vec![
                TokenKind::Identifier("insert!".to_string()),
                TokenKind::Identifier("delete!".to_string()),
                TokenKind::Identifier("fail!".to_string()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_bang_suffix_with_operators() {
        // Ensure ! followed by = is still != operator
        assert_eq!(
            scan("x! = y"),
            vec![
                TokenKind::Identifier("x!".to_string()),
                TokenKind::Equal,
                TokenKind::Identifier("y".to_string()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_compound_assignment_operators() {
        assert_eq!(
            scan("+= -= *= /= %="),
            vec![
                TokenKind::PlusEqual,
                TokenKind::MinusEqual,
                TokenKind::StarEqual,
                TokenKind::SlashEqual,
                TokenKind::PercentEqual,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_increment_decrement_operators() {
        assert_eq!(
            scan("++ --"),
            vec![TokenKind::PlusPlus, TokenKind::MinusMinus, TokenKind::Eof,]
        );
    }

    #[test]
    fn test_compound_vs_simple_operators() {
        // Ensure single operators still work after adding compound variants
        assert_eq!(
            scan("+ - * / %"),
            vec![
                TokenKind::Plus,
                TokenKind::Minus,
                TokenKind::Star,
                TokenKind::Slash,
                TokenKind::Percent,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_compound_in_context() {
        assert_eq!(
            scan("a += 1"),
            vec![
                TokenKind::Identifier("a".to_string()),
                TokenKind::PlusEqual,
                TokenKind::IntLiteral(1),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_arrow_still_works() {
        // Ensure -> is not broken by -= addition
        assert_eq!(scan("->"), vec![TokenKind::Arrow, TokenKind::Eof]);
    }

    #[test]
    fn test_percent_literal_arrays() {
        // %w[] produces string array
        assert_eq!(
            scan("%w[demo test]"),
            vec![
                TokenKind::StringArrayLiteral(vec!["demo".to_string(), "test".to_string(),]),
                TokenKind::Eof,
            ]
        );

        // %i[] produces symbol array
        assert_eq!(
            scan("%i[demo test]"),
            vec![
                TokenKind::SymbolArrayLiteral(vec!["demo".to_string(), "test".to_string(),]),
                TokenKind::Eof,
            ]
        );

        // %n[] produces number array
        assert_eq!(
            scan("%n[1 2 3]"),
            vec![
                TokenKind::NumberArrayLiteral(vec![
                    "1".to_string(),
                    "2".to_string(),
                    "3".to_string()
                ]),
                TokenKind::Eof,
            ]
        );

        // %n[] with floats
        assert_eq!(
            scan("%n[1.5 2.5 3.5]"),
            vec![
                TokenKind::NumberArrayLiteral(vec![
                    "1.5".to_string(),
                    "2.5".to_string(),
                    "3.5".to_string()
                ]),
                TokenKind::Eof,
            ]
        );

        // %n[] with mixed integers and floats
        assert_eq!(
            scan("%n[1 2.5 3]"),
            vec![
                TokenKind::NumberArrayLiteral(vec![
                    "1".to_string(),
                    "2.5".to_string(),
                    "3".to_string()
                ]),
                TokenKind::Eof,
            ]
        );

        // Empty arrays
        assert_eq!(
            scan("%w[]"),
            vec![TokenKind::StringArrayLiteral(vec![]), TokenKind::Eof,]
        );

        assert_eq!(
            scan("%i[]"),
            vec![TokenKind::SymbolArrayLiteral(vec![]), TokenKind::Eof,]
        );

        assert_eq!(
            scan("%n[]"),
            vec![TokenKind::NumberArrayLiteral(vec![]), TokenKind::Eof,]
        );

        // Single element
        assert_eq!(
            scan("%w[foo]"),
            vec![
                TokenKind::StringArrayLiteral(vec!["foo".to_string()]),
                TokenKind::Eof,
            ]
        );

        assert_eq!(
            scan("%n[42]"),
            vec![
                TokenKind::NumberArrayLiteral(vec!["42".to_string()]),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn test_sdbql_block_preserves_first_body_char() {
        // Regression: scan_sdql_block previously consumed one extra char before
        // entering the body loop, silently dropping the first body character.
        // Real-world queries always started with whitespace so the bug went
        // unnoticed — but `@sdbql{ABC}` should lex to "ABC", not "BC".
        for src in ["@sdbql{ABC}", "@sdql{ABC}"] {
            let tokens = scan(src);
            match &tokens[0] {
                TokenKind::SdqlBlock { query, .. } => {
                    assert_eq!(query, "ABC", "input {src:?} produced query {query:?}");
                }
                other => panic!("expected SdqlBlock for {src:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_zeus_block_keeps_its_source_and_the_lines_after_it() {
        let tokens = scan("Stats = @zeus{\n  # a }\n  def f\n  end\n}\nx");
        assert_eq!(
            tokens[2],
            TokenKind::ZeusBlock("\n  # a }\n  def f\n  end\n".to_string())
        );
        let tokens = Scanner::new("\n  @zeus{\n}\nx").scan_tokens();
        let places = tokens.map(|t| t.iter().map(|t| (t.span.line, t.span.column)).collect());
        assert_eq!(places.ok(), Some(vec![(2, 3), (4, 1), (4, 2)]));
        assert!(Scanner::new("@zeus{ x = \"}\"").scan_tokens().is_err());
        // An instance variable, as before.
        assert_eq!(scan("@zeus")[0], TokenKind::Identifier("@zeus".to_string()));
    }

    #[test]
    fn test_sdbql_block_alias_equivalence() {
        // `@sdql{ ... }` and `@sdbql{ ... }` must produce identical tokens.
        let a = scan("@sdql{ FOR x IN y RETURN x }");
        let b = scan("@sdbql{ FOR x IN y RETURN x }");
        assert_eq!(a, b);
    }

    /// A string with its own `#{…}`, inside an interpolation, is one token:
    /// `"outer #{"#{a}.#{b}"}"` ended at the inner closing quote.
    #[test]
    fn a_string_nested_in_an_interpolation_is_part_of_the_literal() {
        for src in [
            r##""outer #{"#{a}.#{b}"}""##,
            r##""#{"}"} tail""##,
            r##""#{xs.map { |y| "#{y}!" }.join(",")}""##,
            r##""#{"say \"hi\""}""##,
            r##"'single #{"#{a}"}'"##,
        ] {
            let tokens = Scanner::new(src)
                .scan_tokens()
                .unwrap_or_else(|e| panic!("{src}: {e:?}"));
            let strings = tokens
                .iter()
                .filter(|t| matches!(t.kind, TokenKind::InterpolatedString(_)))
                .count();
            assert_eq!(strings, 1, "{src}: {tokens:?}");
        }
    }

    /// Every token after a literal over several lines says its own line.
    #[test]
    fn a_literal_over_lines_counts_them() -> Result<(), LexerError> {
        for literal in ["%w[a\nb\nc]", "%i[a\nb\nc]", "%n[1\n2\n3]", "r\"a\nb\nc\""] {
            let tokens = Scanner::new(&format!("x = {literal}\nafter")).scan_tokens()?;
            let after = tokens
                .iter()
                .find(|t| matches!(&t.kind, TokenKind::Identifier(name) if name == "after"));
            assert_eq!(after.map(|t| t.span.line), Some(4), "{literal}");
        }
        Ok(())
    }

    #[test]
    fn strings_nested_without_end_are_scanned() {
        let source = "\"#{".repeat(100_000);
        assert!(Scanner::new(&source).scan_tokens().is_err());
    }
}
