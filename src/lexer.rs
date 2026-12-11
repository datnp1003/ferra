// Ferra lexer — Phase 1. Produces tokens with line/col for errors.

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    Ident(String),
    Int(String),
    Float(String),
    Str(String),
    Char(char),
    /// `// ...` — only produced by `lex_with_comments` (§6.1 of
    /// docs/design/LSP-FMT.md). The text after `//`, without the `//` and
    /// without the newline. `lex()` keeps discarding comments.
    LineComment(String),
    /// `/* ... */` — only produced by `lex_with_comments`. The
    /// text between the delimiters, without them.
    BlockComment(String),
    // keywords
    KwFn,
    KwLet,
    KwMut,
    KwConst,
    KwStruct,
    KwEnum,
    KwIf,
    KwElse,
    KwMatch,
    KwLoop,
    KwWhile,
    KwFor,
    KwIn,
    KwBreak,
    KwContinue,
    KwReturn,
    KwTrue,
    KwFalse,
    KwAs,
    KwUnsafe,
    KwPub,
    KwMod,
    KwImpl,
    KwTrait,
    // symbols
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    EqEq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    AndAnd,
    OrOr,
    Not,
    Amp,
    Pipe,
    Caret,
    Shl,
    Shr,
    Arrow,
    FatArrow,
    Dot,
    DotDot,
    Comma,
    Colon,
    ColonColon,
    Semi,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Question,
    /// v4.3.1: `#` — only valid as the start of a
    /// `#[cfg(feature = "...")]` attribute (docs/design/V4.3.1.md §5).
    Hash,
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone)]
pub struct LexError {
    pub message: String,
    pub line: usize,
    pub col: usize,
    /// File the error belongs to, when known (LSP §6.5). The
    /// loader sets this; `lex()` itself leaves it `None`.
    /// `Display` keeps printing without a file, so CLI output
    /// is unchanged.
    pub file: Option<std::path::PathBuf>,
}


impl std::fmt::Display for LexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "error: {} at {}:{}", self.message, self.line, self.col)
    }
}
impl std::error::Error for LexError {}

pub fn lex(src: &str) -> Result<Vec<Token>, LexError> {
    lex_inner(src, false)
}

/// Lex, keeping `//` and `/* ... */` comments as tokens (§6.1 of
/// docs/design/LSP-FMT.md). Only the formatter uses this; every other pass
/// calls `lex()` and never sees a comment token.
pub fn lex_with_comments(src: &str) -> Result<Vec<Token>, LexError> {
    lex_inner(src, true)
}

fn lex_inner(src: &str, keep_comments: bool) -> Result<Vec<Token>, LexError> {
    let chars: Vec<char> = src.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;

    let advance = |i: &mut usize, line: &mut usize, col: &mut usize| -> Option<char> {
        if *i >= chars.len() {
            return None;
        }
        let c = chars[*i];
        *i += 1;
        if c == '\n' {
            *line += 1;
            *col = 1;
        } else {
            *col += 1;
        }
        Some(c)
    };
    let peek = |i: usize| -> Option<char> { chars.get(i).copied() };
    let peek2 = |i: usize| -> Option<char> { chars.get(i + 1).copied() };

    while i < chars.len() {
        let c = chars[i];
        let start_line = line;
        let start_col = col;

        // whitespace
        if c.is_whitespace() {
            advance(&mut i, &mut line, &mut col);
            continue;
        }
        // line comment //
        if c == '/' && peek(i + 1) == Some('/') {
            advance(&mut i, &mut line, &mut col);
            advance(&mut i, &mut line, &mut col);
            let mut text = String::new();
            while i < chars.len() && chars[i] != '\n' {
                text.push(chars[i]);
                advance(&mut i, &mut line, &mut col);
            }
            if keep_comments {
                tokens.push(Token {
                    kind: TokenKind::LineComment(text),
                    line: start_line,
                    col: start_col,
                });
            }
            continue;
        }
        // block comment /* */
        if c == '/' && peek(i + 1) == Some('*') {
            advance(&mut i, &mut line, &mut col);
            advance(&mut i, &mut line, &mut col);
            let mut text = String::new();
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '*' && peek(i + 1) == Some('/') {
                    advance(&mut i, &mut line, &mut col);
                    advance(&mut i, &mut line, &mut col);
                    closed = true;
                    break;
                }
                text.push(chars[i]);
                advance(&mut i, &mut line, &mut col);
            }
            if !closed {
                return Err(LexError {
                    message: "unterminated block comment".into(),
                    line: start_line,
                    col: start_col,
                    file: None
                });
            }
            if keep_comments {
                tokens.push(Token {
                    kind: TokenKind::BlockComment(text),
                    line: start_line,
                    col: start_col,
                });
            }
            continue;
        }

        let mut push = |kind: TokenKind| {
            tokens.push(Token {
                kind,
                line: start_line,
                col: start_col,
            });
        };

        // identifier / keyword
        if c.is_ascii_alphabetic() || c == '_' {
            let mut s = String::new();
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                s.push(chars[i]);
                advance(&mut i, &mut line, &mut col);
            }
            let kind = match s.as_str() {
                "fn" => TokenKind::KwFn,
                "let" => TokenKind::KwLet,
                "mut" => TokenKind::KwMut,
                "const" => TokenKind::KwConst,
                "struct" => TokenKind::KwStruct,
                "enum" => TokenKind::KwEnum,
                "if" => TokenKind::KwIf,
                "else" => TokenKind::KwElse,
                "match" => TokenKind::KwMatch,
                "loop" => TokenKind::KwLoop,
                "while" => TokenKind::KwWhile,
                "for" => TokenKind::KwFor,
                "in" => TokenKind::KwIn,
                "break" => TokenKind::KwBreak,
                "continue" => TokenKind::KwContinue,
                "return" => TokenKind::KwReturn,
                "true" => TokenKind::KwTrue,
                "false" => TokenKind::KwFalse,
                "as" => TokenKind::KwAs,
                "unsafe" => TokenKind::KwUnsafe,
                "pub" => TokenKind::KwPub,
                "mod" => TokenKind::KwMod,
                "impl" => TokenKind::KwImpl,
                "trait" => TokenKind::KwTrait,
                _ => TokenKind::Ident(s),
            };
            push(kind);
            continue;
        }

        // number
        if c.is_ascii_digit() {
            let mut s = String::new();
            let mut is_float = false;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
                s.push(chars[i]);
                advance(&mut i, &mut line, &mut col);
            }
            if peek(i) == Some('.') && peek2(i).map(|d| d.is_ascii_digit()).unwrap_or(false) {
                is_float = true;
                s.push('.');
                advance(&mut i, &mut line, &mut col);
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
                    s.push(chars[i]);
                    advance(&mut i, &mut line, &mut col);
                }
            }
            // Suffix like i32 / u64 / f64 — consume a leading alphabetic
            // run plus any following digits, so `5u64` is one token.
            // (Phase 1 only consumed the letters, splitting `5u64` into
            // `5u` + `64`.)
            let mut suffix = String::new();
            if i < chars.len() && chars[i].is_ascii_alphabetic() {
                while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                    suffix.push(chars[i]);
                    advance(&mut i, &mut line, &mut col);
                }
            }
            if !suffix.is_empty() {
                s.push_str(&suffix);
            }
            if is_float {
                push(TokenKind::Float(s));
            } else {
                push(TokenKind::Int(s));
            }
            continue;
        }

        // string
        if c == '"' {
            advance(&mut i, &mut line, &mut col);
            let mut s = String::new();
            let mut closed = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch == '"' {
                    advance(&mut i, &mut line, &mut col);
                    closed = true;
                    break;
                }
                if ch == '\\' {
                    advance(&mut i, &mut line, &mut col);
                    match peek(i) {
                        Some('n') => {
                            s.push('\n');
                            advance(&mut i, &mut line, &mut col);
                        }
                        Some('t') => {
                            s.push('\t');
                            advance(&mut i, &mut line, &mut col);
                        }
                        Some('r') => {
                            s.push('\r');
                            advance(&mut i, &mut line, &mut col);
                        }
                        Some('\\') => {
                            s.push('\\');
                            advance(&mut i, &mut line, &mut col);
                        }
                        Some('"') => {
                            s.push('"');
                            advance(&mut i, &mut line, &mut col);
                        }
                        Some('0') => {
                            s.push('\0');
                            advance(&mut i, &mut line, &mut col);
                        }
                        _ => {
                            return Err(LexError {
                                message: "invalid escape in string".into(),
                                line,
                                col,
                    file: None
                            })
                        }
                    }
                    continue;
                }
                if ch == '\n' {
                    return Err(LexError {
                        message: "unterminated string".into(),
                        line: start_line,
                        col: start_col,
                    file: None
                    });
                }
                s.push(ch);
                advance(&mut i, &mut line, &mut col);
            }
            if !closed {
                return Err(LexError {
                    message: "unterminated string".into(),
                    line: start_line,
                    col: start_col,
                    file: None
                });
            }
            push(TokenKind::Str(s));
            continue;
        }

        // char: 'a' — but a lone ' is also used for lifetimes in Rust; Ferra v1 has no
        // lifetimes, so ' always starts a char literal here.
        if c == '\'' {
            advance(&mut i, &mut line, &mut col);
            let ch = match peek(i) {
                Some('\\') => {
                    advance(&mut i, &mut line, &mut col);
                    let esc = match peek(i) {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some('r') => '\r',
                        Some('\\') => '\\',
                        Some('\'') => '\'',
                        Some('0') => '\0',
                        _ => {
                            return Err(LexError {
                                message: "invalid escape in char".into(),
                                line,
                                col,
                    file: None
                            })
                        }
                    };
                    advance(&mut i, &mut line, &mut col);
                    esc
                }
                Some(ch) => {
                    advance(&mut i, &mut line, &mut col);
                    ch
                }
                None => {
                    return Err(LexError {
                        message: "unterminated char".into(),
                        line: start_line,
                        col: start_col,
                    file: None
                    })
                }
            };
            if peek(i) != Some('\'') {
                return Err(LexError {
                    message: "unterminated char".into(),
                    line: start_line,
                    col: start_col,
                    file: None
                });
            }
            advance(&mut i, &mut line, &mut col);
            push(TokenKind::Char(ch));
            continue;
        }

        // two-char operators first
        let two = (c, peek(i + 1));
        let two_kind = match two {
            ('=', Some('=')) => Some(TokenKind::EqEq),
            ('+', Some('=')) => Some(TokenKind::PlusEq),
            ('-', Some('=')) => Some(TokenKind::MinusEq),
            ('*', Some('=')) => Some(TokenKind::StarEq),
            ('/', Some('=')) => Some(TokenKind::SlashEq),
            ('%', Some('=')) => Some(TokenKind::PercentEq),
            ('!', Some('=')) => Some(TokenKind::NotEq),
            ('<', Some('=')) => Some(TokenKind::LtEq),
            ('>', Some('=')) => Some(TokenKind::GtEq),
            ('&', Some('&')) => Some(TokenKind::AndAnd),
            ('|', Some('|')) => Some(TokenKind::OrOr),
            ('<', Some('<')) => Some(TokenKind::Shl),
            ('>', Some('>')) => Some(TokenKind::Shr),
            ('-', Some('>')) => Some(TokenKind::Arrow),
            ('=', Some('>')) => Some(TokenKind::FatArrow),
            (':', Some(':')) => Some(TokenKind::ColonColon),
            ('.', Some('.')) => Some(TokenKind::DotDot),
            _ => None,
        };
        if let Some(kind) = two_kind {
            advance(&mut i, &mut line, &mut col);
            advance(&mut i, &mut line, &mut col);
            push(kind);
            continue;
        }

        let kind = match c {
            '+' => TokenKind::Plus,
            '-' => TokenKind::Minus,
            '*' => TokenKind::Star,
            '/' => TokenKind::Slash,
            '%' => TokenKind::Percent,
            '=' => TokenKind::Eq,
            '<' => TokenKind::Lt,
            '>' => TokenKind::Gt,
            '!' => TokenKind::Not,
            '&' => TokenKind::Amp,
            '|' => TokenKind::Pipe,
            '^' => TokenKind::Caret,
            '.' => TokenKind::Dot,
            ',' => TokenKind::Comma,
            ':' => TokenKind::Colon,
            ';' => TokenKind::Semi,
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            '?' => TokenKind::Question,
            '#' => TokenKind::Hash,
            _ => {
                return Err(LexError {
                    message: format!("unexpected character '{c}'"),
                    line: start_line,
                    col: start_col,
                    file: None,
                })
            }
        };
        advance(&mut i, &mut line, &mut col);
        push(kind);
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        line,
        col,
    });
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<TokenKind> {
        lex(src).unwrap().into_iter().map(|t| t.kind).collect()
    }

    #[test]
    fn lex_fn_and_numbers() {
        let k = kinds("fn main() { let x = 42; }");
        assert!(k.contains(&TokenKind::KwFn));
        assert!(k.contains(&TokenKind::Int("42".into())));
    }

    #[test]
    fn lex_string_and_comment() {
        let k = kinds("// hi\nlet s = \"a\\n\"; /* x */");
        assert!(k.contains(&TokenKind::Str("a\n".into())));
    }

    #[test]
    fn lex_number_suffixes() {
        let k = kinds("5u64 5i32 2.0f32 42");
        assert!(k.contains(&TokenKind::Int("5u64".into())));
        assert!(k.contains(&TokenKind::Int("5i32".into())));
        assert!(k.contains(&TokenKind::Float("2.0f32".into())));
        assert!(k.contains(&TokenKind::Int("42".into())));
    }

    #[test]
    fn lex_compound_assign() {
        let k = kinds("x += 1; y -= 2; z *= 3; a /= 4; b %= 5;");
        assert!(k.contains(&TokenKind::PlusEq));
        assert!(k.contains(&TokenKind::MinusEq));
        assert!(k.contains(&TokenKind::StarEq));
        assert!(k.contains(&TokenKind::SlashEq));
        assert!(k.contains(&TokenKind::PercentEq));
    }

    #[test]
    fn lex_unterminated_string_errors() {
        assert!(lex("\"abc").is_err());
    }

    #[test]
    fn lex_with_comments_keeps_comments() {
        let toks = lex_with_comments("// hi\nlet s = 1; /* multi\nline */").unwrap();
        let kinds: Vec<&TokenKind> = toks.iter().map(|t| &t.kind).collect();
        assert!(matches!(kinds[0], TokenKind::LineComment(t) if t == " hi"));
        assert!(matches!(kinds[6], TokenKind::BlockComment(t) if t == " multi\nline "));
        // ... and plain lex() still drops them, with identical
        // positions for the surviving tokens.
        let plain = lex("// hi\nlet s = 1; /* multi\nline */").unwrap();
        let kept: Vec<&Token> = toks
            .iter()
            .filter(|t| {
                !matches!(
                    t.kind,
                    TokenKind::LineComment(_) | TokenKind::BlockComment(_)
                )
            })
            .collect();
        assert_eq!(plain.len(), kept.len());
        for (a, b) in plain.iter().zip(kept.iter()) {
            assert_eq!(a.kind, b.kind);
            assert_eq!(a.line, b.line);
            assert_eq!(a.col, b.col);
        }
    }

    #[test]
    fn lex_with_comments_unterminated_block_errors() {
        assert!(lex_with_comments("/* never closed").is_err());
        assert!(lex("/* never closed").is_err());
    }
}
