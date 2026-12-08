// Ferra parser — Phase 1.
// Recursive-descent parser producing crate::ast::Program.
// Errors are ParseError { message, line, col } — never panics on bad input.

use crate::ast::*;
use crate::lexer::{lex, Token, TokenKind};

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub line: usize,
    pub col: usize,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "error: {} at {}:{}", self.message, self.line, self.col)
    }
}
impl std::error::Error for ParseError {}

/// Parse Ferra source text: lex, then parse the token stream.
pub fn parse(src: &str) -> Result<Program, ParseError> {
    let tokens = lex(src).map_err(|e| ParseError {
        message: e.message,
        line: e.line,
        col: e.col,
    })?;
    parse_tokens(tokens)
}

/// Parse an already-lexed token stream.
pub fn parse_tokens(tokens: Vec<Token>) -> Result<Program, ParseError> {
    let mut p = Parser::new(tokens);
    p.parse_program()
}

fn describe(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Ident(s) => format!("identifier '{s}'"),
        TokenKind::Int(s) => format!("integer '{s}'"),
        TokenKind::Float(s) => format!("float '{s}'"),
        TokenKind::Str(s) => format!("string \"{s}\""),
        TokenKind::Char(c) => format!("char '{c}'"),
        TokenKind::Eof => "end of file".to_string(),
        TokenKind::KwFn => "'fn'".into(),
        TokenKind::KwLet => "'let'".into(),
        TokenKind::KwMut => "'mut'".into(),
        TokenKind::KwConst => "'const'".into(),
        TokenKind::KwStruct => "'struct'".into(),
        TokenKind::KwEnum => "'enum'".into(),
        TokenKind::KwIf => "'if'".into(),
        TokenKind::KwElse => "'else'".into(),
        TokenKind::KwMatch => "'match'".into(),
        TokenKind::KwLoop => "'loop'".into(),
        TokenKind::KwWhile => "'while'".into(),
        TokenKind::KwFor => "'for'".into(),
        TokenKind::KwIn => "'in'".into(),
        TokenKind::KwBreak => "'break'".into(),
        TokenKind::KwContinue => "'continue'".into(),
        TokenKind::KwReturn => "'return'".into(),
        TokenKind::KwTrue => "'true'".into(),
        TokenKind::KwFalse => "'false'".into(),
        TokenKind::KwAs => "'as'".into(),
        TokenKind::KwUnsafe => "'unsafe'".into(),
        TokenKind::KwPub => "'pub'".into(),
        TokenKind::KwMod => "'mod'".into(),
        TokenKind::Plus => "'+'".into(),
        TokenKind::Minus => "'-'".into(),
        TokenKind::Star => "'*'".into(),
        TokenKind::Slash => "'/'".into(),
        TokenKind::Percent => "'%'".into(),
        TokenKind::Eq => "'='".into(),
        TokenKind::EqEq => "'=='".into(),
        TokenKind::NotEq => "'!='".into(),
        TokenKind::Lt => "'<'".into(),
        TokenKind::LtEq => "'<='".into(),
        TokenKind::Gt => "'>'".into(),
        TokenKind::GtEq => "'>='".into(),
        TokenKind::AndAnd => "'&&'".into(),
        TokenKind::OrOr => "'||'".into(),
        TokenKind::Not => "'!'".into(),
        TokenKind::Amp => "'&'".into(),
        TokenKind::Pipe => "'|'".into(),
        TokenKind::Caret => "'^'".into(),
        TokenKind::Shl => "'<<'".into(),
        TokenKind::Shr => "'>>'".into(),
        TokenKind::Arrow => "'->'".into(),
        TokenKind::FatArrow => "'=>'".into(),
        TokenKind::Dot => "'.'".into(),
        TokenKind::DotDot => "'..'".into(),
        TokenKind::Comma => "','".into(),
        TokenKind::Colon => "':'".into(),
        TokenKind::ColonColon => "'::'".into(),
        TokenKind::Semi => "';'".into(),
        TokenKind::LParen => "'('".into(),
        TokenKind::RParen => "')'".into(),
        TokenKind::LBrace => "'{'".into(),
        TokenKind::RBrace => "'}'".into(),
        TokenKind::LBracket => "'['".into(),
        TokenKind::RBracket => "']'".into(),
        TokenKind::Question => "'?'".into(),
    }
}

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> &Token {
        // Tokens always end with Eof, so this is safe; clamp defensively.
        self.tokens.get(self.pos).unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    fn peek_at(&self, n: usize) -> &Token {
        self.tokens
            .get(self.pos + n)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn check(&self, kind: &TokenKind) -> bool {
        self.peek_kind() == kind
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn err<T>(&self, message: String) -> Result<T, ParseError> {
        let tok = self.peek();
        Err(ParseError {
            message,
            line: tok.line,
            col: tok.col,
        })
    }

    fn err_at<T>(&self, message: String, tok: &Token) -> Result<T, ParseError> {
        Err(ParseError {
            message,
            line: tok.line,
            col: tok.col,
        })
    }

    fn expect(&mut self, kind: &TokenKind, what: &str) -> Result<Token, ParseError> {
        if self.check(kind) {
            Ok(self.advance())
        } else {
            let found = describe(self.peek_kind());
            self.err(format!("expected {what}, found {found}"))
        }
    }

    fn expect_ident(&mut self) -> Result<(String, usize, usize), ParseError> {
        match self.peek_kind().clone() {
            TokenKind::Ident(s) => {
                let tok = self.advance();
                Ok((s, tok.line, tok.col))
            }
            _ => {
                let found = describe(self.peek_kind());
                self.err(format!("expected identifier, found {found}"))
            }
        }
    }

    /// Expect a closing '>' for generic args. A '>>' token is split into
    /// two '>' tokens so nested generics like Vec<Vec<i32>> parse.
    fn expect_gt(&mut self) -> Result<(), ParseError> {
        if self.check(&TokenKind::Gt) {
            self.advance();
            Ok(())
        } else if self.check(&TokenKind::Shr) {
            let tok = self.peek().clone();
            self.tokens[self.pos] = Token {
                kind: TokenKind::Gt,
                line: tok.line,
                col: tok.col,
            };
            self.tokens.insert(
                self.pos + 1,
                Token {
                    kind: TokenKind::Gt,
                    line: tok.line,
                    col: tok.col + 1,
                },
            );
            self.advance();
            Ok(())
        } else {
            let found = describe(self.peek_kind());
            self.err(format!("expected '>', found {found}"))
        }
    }

    // ---------- program / items ----------

    pub fn parse_program(&mut self) -> Result<Program, ParseError> {
        let mut items = Vec::new();
        while !self.check(&TokenKind::Eof) {
            // `pub` is allowed before any item; the AST has no pub field.
            if self.check(&TokenKind::KwPub) {
                self.advance();
            }
            match self.peek_kind() {
                TokenKind::KwFn => items.push(Item::Fn(self.parse_fn()?)),
                TokenKind::KwStruct => items.push(Item::Struct(self.parse_struct()?)),
                TokenKind::KwEnum => items.push(Item::Enum(self.parse_enum()?)),
                TokenKind::KwConst => items.push(Item::Const(self.parse_const()?)),
                TokenKind::KwMod => {
                    let tok = self.peek().clone();
                    return self.err_at(
                        "modules are not implemented until Phase 7".to_string(),
                        &tok,
                    );
                }
                _ => {
                    let found = describe(self.peek_kind());
                    return self.err(format!("expected item, found {found}"));
                }
            }
        }
        Ok(Program { items })
    }

    fn parse_fn(&mut self) -> Result<FnItem, ParseError> {
        let fn_tok = self.expect(&TokenKind::KwFn, "'fn'")?;
        let (name, _, _) = self.expect_ident()?;
        self.expect(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        if !self.check(&TokenKind::RParen) {
            loop {
                let (pname, _, _) = self.expect_ident()?;
                self.expect(&TokenKind::Colon, "':'")?;
                let ty = self.parse_type()?;
                params.push(Param { name: pname, ty });
                if self.check(&TokenKind::Comma) {
                    self.advance();
                    if self.check(&TokenKind::RParen) {
                        break;
                    }
                    continue;
                }
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        let ret = if self.check(&TokenKind::Arrow) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        Ok(FnItem {
            name,
            params,
            ret,
            body,
            line: fn_tok.line,
            col: fn_tok.col,
        })
    }

    fn parse_struct(&mut self) -> Result<StructItem, ParseError> {
        self.expect(&TokenKind::KwStruct, "'struct'")?;
        let (name, _, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut fields = Vec::new();
        while !self.check(&TokenKind::RBrace) {
            if self.check(&TokenKind::Eof) {
                return self.err("expected '}', found end of file".to_string());
            }
            let (fname, _, _) = self.expect_ident()?;
            self.expect(&TokenKind::Colon, "':'")?;
            let ty = self.parse_type()?;
            fields.push((fname, ty));
            if self.check(&TokenKind::Comma) {
                self.advance();
                continue;
            }
            if self.check(&TokenKind::RBrace) {
                break;
            }
            let found = describe(self.peek_kind());
            return self.err(format!("expected ',' or '}}', found {found}"));
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(StructItem { name, fields })
    }

    fn parse_enum(&mut self) -> Result<EnumItem, ParseError> {
        self.expect(&TokenKind::KwEnum, "'enum'")?;
        let (name, _, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut variants = Vec::new();
        while !self.check(&TokenKind::RBrace) {
            if self.check(&TokenKind::Eof) {
                return self.err("expected '}', found end of file".to_string());
            }
            let (vname, _, _) = self.expect_ident()?;
            let mut fields = Vec::new();
            if self.check(&TokenKind::LParen) {
                self.advance();
                if !self.check(&TokenKind::RParen) {
                    loop {
                        fields.push(self.parse_type()?);
                        if self.check(&TokenKind::Comma) {
                            self.advance();
                            if self.check(&TokenKind::RParen) {
                                break;
                            }
                            continue;
                        }
                        break;
                    }
                }
                self.expect(&TokenKind::RParen, "')'")?;
            }
            variants.push(EnumVariant {
                name: vname,
                fields,
            });
            if self.check(&TokenKind::Comma) {
                self.advance();
                continue;
            }
            if self.check(&TokenKind::RBrace) {
                break;
            }
            let found = describe(self.peek_kind());
            return self.err(format!("expected ',' or '}}', found {found}"));
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(EnumItem { name, variants })
    }

    fn parse_const(&mut self) -> Result<ConstItem, ParseError> {
        self.expect(&TokenKind::KwConst, "'const'")?;
        let (name, _, _) = self.expect_ident()?;
        let ty = if self.check(&TokenKind::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(&TokenKind::Eq, "'='")?;
        let value = self.parse_expr()?;
        self.expect(&TokenKind::Semi, "';'")?;
        Ok(ConstItem { name, ty, value })
    }

    // ---------- types ----------

    fn parse_type(&mut self) -> Result<Type, ParseError> {
        match self.peek_kind().clone() {
            TokenKind::Amp => {
                self.advance();
                let mutable = if self.check(&TokenKind::KwMut) {
                    self.advance();
                    true
                } else {
                    false
                };
                let inner = self.parse_type()?;
                Ok(Type::Ref {
                    mutable,
                    inner: Box::new(inner),
                })
            }
            TokenKind::LBracket => {
                self.advance();
                let inner = self.parse_type()?;
                if self.check(&TokenKind::Semi) {
                    self.advance();
                    let size_tok = match self.peek_kind().clone() {
                        TokenKind::Int(s) => {
                            let t = self.advance();
                            (s, t)
                        }
                        _ => {
                            let found = describe(self.peek_kind());
                            return self.err(format!("expected array size, found {found}"));
                        }
                    };
                    let size: usize = match size_tok.0.parse() {
                        Ok(n) => n,
                        Err(_) => {
                            return self.err_at(
                                format!("invalid array size '{}'", size_tok.0),
                                &size_tok.1,
                            )
                        }
                    };
                    self.expect(&TokenKind::RBracket, "']'")?;
                    Ok(Type::Array {
                        inner: Box::new(inner),
                        size: Some(size),
                    })
                } else {
                    self.expect(&TokenKind::RBracket, "']'")?;
                    Ok(Type::Slice(Box::new(inner)))
                }
            }
            TokenKind::LParen => {
                self.advance();
                if self.check(&TokenKind::RParen) {
                    self.advance();
                    return Ok(Type::Unit);
                }
                let mut tys = Vec::new();
                let mut saw_comma = false;
                loop {
                    tys.push(self.parse_type()?);
                    if self.check(&TokenKind::Comma) {
                        self.advance();
                        saw_comma = true;
                        if self.check(&TokenKind::RParen) {
                            break;
                        }
                        continue;
                    }
                    break;
                }
                self.expect(&TokenKind::RParen, "')'")?;
                if tys.len() == 1 && !saw_comma {
                    Ok(tys.into_iter().next().unwrap())
                } else {
                    Ok(Type::Tuple(tys))
                }
            }
            TokenKind::Ident(_) => {
                let path = self.parse_path()?;
                let mut args = Vec::new();
                if self.check(&TokenKind::Lt) {
                    self.advance();
                    if !self.check(&TokenKind::Gt) && !self.check(&TokenKind::Shr) {
                        loop {
                            args.push(self.parse_type()?);
                            if self.check(&TokenKind::Comma) {
                                self.advance();
                                continue;
                            }
                            break;
                        }
                    }
                    self.expect_gt()?;
                }
                Ok(Type::Named(path, args))
            }
            _ => {
                let found = describe(self.peek_kind());
                self.err(format!("expected type, found {found}"))
            }
        }
    }

    /// Parse an identifier path: `name`, `a::b`, `a::b::c`.
    fn parse_path(&mut self) -> Result<String, ParseError> {
        let (first, _, _) = self.expect_ident()?;
        let mut path = first;
        while self.check(&TokenKind::ColonColon) {
            self.advance();
            let (seg, _, _) = self.expect_ident()?;
            path.push_str("::");
            path.push_str(&seg);
        }
        Ok(path)
    }

    // ---------- blocks / statements ----------

    /// Consume '{' ... '}' and return the statements inside.
    fn parse_block(&mut self) -> Result<Vec<Stmt>, ParseError> {
        self.expect(&TokenKind::LBrace, "'{'")?;
        self.parse_block_stmts_after_open()
    }

    /// Parse statements up to (and consuming) the closing '}'.
    /// The opening '{' must already have been consumed.
    fn parse_block_stmts_after_open(&mut self) -> Result<Vec<Stmt>, ParseError> {
        let mut stmts = Vec::new();
        while !self.check(&TokenKind::RBrace) {
            if self.check(&TokenKind::Eof) {
                return self.err("expected '}', found end of file".to_string());
            }
            // Empty statement: a lone ';'.
            if self.check(&TokenKind::Semi) {
                self.advance();
                continue;
            }
            stmts.push(self.parse_stmt()?);
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, ParseError> {
        match self.peek_kind().clone() {
            TokenKind::KwLet => {
                let let_tok = self.advance();
                let mutable = if self.check(&TokenKind::KwMut) {
                    self.advance();
                    true
                } else {
                    false
                };
                let (name, _, _) = self.expect_ident()?;
                let ty = if self.check(&TokenKind::Colon) {
                    self.advance();
                    Some(self.parse_type()?)
                } else {
                    None
                };
                let value = if self.check(&TokenKind::Eq) {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                self.expect(&TokenKind::Semi, "';'")?;
                Ok(Stmt::Let {
                    name,
                    mutable,
                    ty,
                    value,
                    line: let_tok.line,
                })
            }
            TokenKind::KwReturn => {
                self.advance();
                if self.check(&TokenKind::Semi) {
                    self.advance();
                    return Ok(Stmt::Return(None));
                }
                if self.check(&TokenKind::RBrace) {
                    return Ok(Stmt::Return(None));
                }
                let expr = self.parse_expr()?;
                if self.check(&TokenKind::Semi) {
                    self.advance();
                }
                Ok(Stmt::Return(Some(expr)))
            }
            TokenKind::KwBreak => {
                self.advance();
                if self.check(&TokenKind::Semi) {
                    self.advance();
                }
                Ok(Stmt::Break)
            }
            TokenKind::KwContinue => {
                self.advance();
                if self.check(&TokenKind::Semi) {
                    self.advance();
                }
                Ok(Stmt::Continue)
            }
            _ => {
                let expr = self.parse_expr()?;
                let has_semi = if self.check(&TokenKind::Semi) {
                    self.advance();
                    true
                } else {
                    false
                };
                Ok(Stmt::Expr(expr, has_semi))
            }
        }
    }

    // ---------- expressions ----------

    fn can_start_expr(&self) -> bool {
        matches!(
            self.peek_kind(),
            TokenKind::Ident(_)
                | TokenKind::Int(_)
                | TokenKind::Float(_)
                | TokenKind::Str(_)
                | TokenKind::Char(_)
                | TokenKind::KwTrue
                | TokenKind::KwFalse
                | TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::LBrace
                | TokenKind::KwIf
                | TokenKind::KwLoop
                | TokenKind::KwWhile
                | TokenKind::KwFor
                | TokenKind::KwMatch
                | TokenKind::KwUnsafe
                | TokenKind::Minus
                | TokenKind::Not
                | TokenKind::Star
                | TokenKind::Amp
        )
    }

    pub fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        let left = self.parse_binary(0)?;
        if self.check(&TokenKind::DotDot) {
            self.advance();
            let inclusive = if self.check(&TokenKind::Eq) {
                self.advance();
                true
            } else {
                false
            };
            if !self.can_start_expr() {
                return self.err("expected expression after '..'".to_string());
            }
            let right = self.parse_binary(0)?;
            Ok(Expr::Range {
                start: Box::new(left),
                end: Box::new(right),
                inclusive,
            })
        } else {
            Ok(left)
        }
    }

    fn binop_prec(kind: &TokenKind) -> Option<(BinOp, u8)> {
        let (op, prec) = match kind {
            TokenKind::OrOr => (BinOp::Or, 1),
            TokenKind::AndAnd => (BinOp::And, 2),
            TokenKind::EqEq => (BinOp::Eq, 3),
            TokenKind::NotEq => (BinOp::NotEq, 3),
            TokenKind::Lt => (BinOp::Lt, 4),
            TokenKind::LtEq => (BinOp::LtEq, 4),
            TokenKind::Gt => (BinOp::Gt, 4),
            TokenKind::GtEq => (BinOp::GtEq, 4),
            TokenKind::Pipe => (BinOp::BitOr, 5),
            TokenKind::Caret => (BinOp::BitXor, 6),
            TokenKind::Amp => (BinOp::BitAnd, 7),
            TokenKind::Shl => (BinOp::Shl, 8),
            TokenKind::Shr => (BinOp::Shr, 8),
            TokenKind::Plus => (BinOp::Add, 9),
            TokenKind::Minus => (BinOp::Sub, 9),
            TokenKind::Star => (BinOp::Mul, 10),
            TokenKind::Slash => (BinOp::Div, 10),
            TokenKind::Percent => (BinOp::Mod, 10),
            _ => return None,
        };
        Some((op, prec))
    }

    fn parse_binary(&mut self, min_prec: u8) -> Result<Expr, ParseError> {
        let mut left = self.parse_unary()?;
        loop {
            let (op, prec) = match Self::binop_prec(self.peek_kind()) {
                Some(v) => v,
                None => break,
            };
            if prec < min_prec {
                break;
            }
            self.advance();
            let right = self.parse_binary(prec + 1)?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, ParseError> {
        match self.peek_kind().clone() {
            TokenKind::Minus => {
                self.advance();
                Ok(Expr::Unary {
                    op: UnOp::Neg,
                    expr: Box::new(self.parse_unary()?),
                })
            }
            TokenKind::Not => {
                self.advance();
                Ok(Expr::Unary {
                    op: UnOp::Not,
                    expr: Box::new(self.parse_unary()?),
                })
            }
            TokenKind::Star => {
                self.advance();
                Ok(Expr::Unary {
                    op: UnOp::Deref,
                    expr: Box::new(self.parse_unary()?),
                })
            }
            TokenKind::Amp => {
                self.advance();
                let op = if self.check(&TokenKind::KwMut) {
                    self.advance();
                    UnOp::RefMut
                } else {
                    UnOp::Ref
                };
                Ok(Expr::Unary {
                    op,
                    expr: Box::new(self.parse_unary()?),
                })
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, ParseError> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek_kind().clone() {
                TokenKind::LParen => {
                    self.advance();
                    let mut args = Vec::new();
                    if !self.check(&TokenKind::RParen) {
                        loop {
                            args.push(self.parse_expr()?);
                            if self.check(&TokenKind::Comma) {
                                self.advance();
                                if self.check(&TokenKind::RParen) {
                                    break;
                                }
                                continue;
                            }
                            break;
                        }
                    }
                    self.expect(&TokenKind::RParen, "')'")?;
                    expr = Expr::Call {
                        callee: Box::new(expr),
                        args,
                    };
                }
                TokenKind::LBracket => {
                    self.advance();
                    let index = self.parse_expr()?;
                    self.expect(&TokenKind::RBracket, "']'")?;
                    expr = Expr::Index {
                        base: Box::new(expr),
                        index: Box::new(index),
                    };
                }
                TokenKind::Dot => {
                    self.advance();
                    let (name, _, _) = self.expect_ident()?;
                    expr = Expr::Field {
                        base: Box::new(expr),
                        name,
                    };
                }
                TokenKind::Question => {
                    // `?` — no AST node in Phase 1; consume it.
                    self.advance();
                }
                TokenKind::KwAs => {
                    // `as` cast — parse the type, keep the expression.
                    self.advance();
                    let _ty = self.parse_type()?;
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        match self.peek_kind().clone() {
            TokenKind::Int(s) => {
                self.advance();
                Ok(Expr::Int(s))
            }
            TokenKind::Float(s) => {
                self.advance();
                Ok(Expr::Float(s))
            }
            TokenKind::Str(s) => {
                self.advance();
                Ok(Expr::Str(s))
            }
            TokenKind::Char(c) => {
                self.advance();
                Ok(Expr::Char(c))
            }
            TokenKind::KwTrue => {
                self.advance();
                Ok(Expr::Bool(true))
            }
            TokenKind::KwFalse => {
                self.advance();
                Ok(Expr::Bool(false))
            }
            TokenKind::Ident(_) => {
                let path = self.parse_path()?;
                // Macro call: name!(args) — lexer gives Ident + Not + delimiter.
                // Delimiters: `name!(...)`, `name![...]` (e.g. vec![1, 2]),
                // and `name!{...}` (a block becomes the single argument).
                if self.check(&TokenKind::Not)
                    && matches!(
                        self.peek_at(1).kind,
                        TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace
                    )
                {
                    self.advance(); // '!'
                    let open = self.advance(); // delimiter
                    let close = match open.kind {
                        TokenKind::LParen => TokenKind::RParen,
                        TokenKind::LBracket => TokenKind::RBracket,
                        TokenKind::LBrace => TokenKind::RBrace,
                        _ => unreachable!(),
                    };
                    let close_what = match close {
                        TokenKind::RParen => "')'",
                        TokenKind::RBracket => "']'",
                        _ => "'}'",
                    };
                    let mut args = Vec::new();
                    if matches!(open.kind, TokenKind::LBrace) {
                        // Block macro: the block itself consumes its '}'.
                        let stmts = self.parse_block_stmts_after_open()?;
                        args.push(Expr::Block(stmts));
                    } else {
                        if !self.check(&close) {
                            loop {
                                args.push(self.parse_expr()?);
                                if self.check(&TokenKind::Comma) {
                                    self.advance();
                                    if self.check(&close) {
                                        break;
                                    }
                                    continue;
                                }
                                break;
                            }
                        }
                        self.expect(&close, close_what)?;
                    }
                    return Ok(Expr::Call {
                        callee: Box::new(Expr::Ident(format!("{path}!"))),
                        args,
                    });
                }
                Ok(Expr::Ident(path))
            }
            TokenKind::LParen => {
                self.advance();
                if self.check(&TokenKind::RParen) {
                    self.advance();
                    return Ok(Expr::Tuple(vec![]));
                }
                let first = self.parse_expr()?;
                if self.check(&TokenKind::Comma) {
                    let mut elems = vec![first];
                    while self.check(&TokenKind::Comma) {
                        self.advance();
                        if self.check(&TokenKind::RParen) {
                            break;
                        }
                        elems.push(self.parse_expr()?);
                    }
                    self.expect(&TokenKind::RParen, "')'")?;
                    Ok(Expr::Tuple(elems))
                } else {
                    self.expect(&TokenKind::RParen, "')'")?;
                    Ok(first)
                }
            }
            TokenKind::LBracket => {
                self.advance();
                let mut elems = Vec::new();
                if !self.check(&TokenKind::RBracket) {
                    loop {
                        elems.push(self.parse_expr()?);
                        if self.check(&TokenKind::Comma) {
                            self.advance();
                            if self.check(&TokenKind::RBracket) {
                                break;
                            }
                            continue;
                        }
                        break;
                    }
                }
                self.expect(&TokenKind::RBracket, "']'")?;
                Ok(Expr::Array(elems))
            }
            TokenKind::LBrace => {
                let stmts = self.parse_block()?;
                Ok(Expr::Block(stmts))
            }
            TokenKind::KwIf => self.parse_if(),
            TokenKind::KwLoop => {
                self.advance();
                let body = self.parse_block()?;
                Ok(Expr::Loop(body))
            }
            TokenKind::KwWhile => {
                self.advance();
                let cond = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Expr::While {
                    cond: Box::new(cond),
                    body,
                })
            }
            TokenKind::KwFor => {
                self.advance();
                let (var, _, _) = self.expect_ident()?;
                self.expect(&TokenKind::KwIn, "'in'")?;
                let iter = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Expr::For {
                    var,
                    iter: Box::new(iter),
                    body,
                })
            }
            TokenKind::KwMatch => self.parse_match(),
            TokenKind::KwUnsafe => {
                self.advance();
                let stmts = self.parse_block()?;
                Ok(Expr::Block(stmts))
            }
            _ => {
                let found = describe(self.peek_kind());
                self.err(format!("expected expression, found {found}"))
            }
        }
    }

    fn parse_if(&mut self) -> Result<Expr, ParseError> {
        self.expect(&TokenKind::KwIf, "'if'")?;
        let cond = self.parse_expr()?;
        let then_branch = self.parse_block()?;
        let else_branch = if self.check(&TokenKind::KwElse) {
            self.advance();
            if self.check(&TokenKind::KwIf) {
                Some(Box::new(self.parse_if()?))
            } else {
                let stmts = self.parse_block()?;
                Some(Box::new(Expr::Block(stmts)))
            }
        } else {
            None
        };
        Ok(Expr::If {
            cond: Box::new(cond),
            then_branch,
            else_branch,
        })
    }

    fn parse_match(&mut self) -> Result<Expr, ParseError> {
        self.expect(&TokenKind::KwMatch, "'match'")?;
        let scrutinee = self.parse_expr()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut arms = Vec::new();
        while !self.check(&TokenKind::RBrace) {
            if self.check(&TokenKind::Eof) {
                return self.err("expected '}', found end of file".to_string());
            }
            // Allow a trailing comma / empty arm slot.
            if self.check(&TokenKind::Comma) {
                self.advance();
                continue;
            }
            let pattern = self.parse_pattern()?;
            self.expect(&TokenKind::FatArrow, "'=>'")?;
            let body = self.parse_expr()?;
            if self.check(&TokenKind::Comma) {
                self.advance();
            }
            arms.push(MatchArm { pattern, body });
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Expr::Match { scrutinee: Box::new(scrutinee), arms })
    }

    fn parse_pattern(&mut self) -> Result<Pattern, ParseError> {
        match self.peek_kind().clone() {
            TokenKind::Int(s) => {
                self.advance();
                Ok(Pattern::Int(s))
            }
            TokenKind::KwTrue => {
                self.advance();
                Ok(Pattern::Bool(true))
            }
            TokenKind::KwFalse => {
                self.advance();
                Ok(Pattern::Bool(false))
            }
            TokenKind::Ident(_) => {
                let path = self.parse_path()?;
                if self.check(&TokenKind::LParen) {
                    self.advance();
                    let mut args = Vec::new();
                    if !self.check(&TokenKind::RParen) {
                        loop {
                            args.push(self.parse_pattern()?);
                            if self.check(&TokenKind::Comma) {
                                self.advance();
                                if self.check(&TokenKind::RParen) {
                                    break;
                                }
                                continue;
                            }
                            break;
                        }
                    }
                    self.expect(&TokenKind::RParen, "')'")?;
                    Ok(Pattern::EnumVariant { name: path, args })
                } else if path == "_" {
                    Ok(Pattern::Wildcard)
                } else if path.contains("::") {
                    Ok(Pattern::EnumVariant {
                        name: path,
                        args: vec![],
                    })
                } else {
                    Ok(Pattern::Ident(path))
                }
            }
            TokenKind::LParen => {
                self.advance();
                let mut pats = Vec::new();
                if !self.check(&TokenKind::RParen) {
                    loop {
                        pats.push(self.parse_pattern()?);
                        if self.check(&TokenKind::Comma) {
                            self.advance();
                            if self.check(&TokenKind::RParen) {
                                break;
                            }
                            continue;
                        }
                        break;
                    }
                }
                self.expect(&TokenKind::RParen, "')'")?;
                Ok(Pattern::Tuple(pats))
            }
            _ => {
                let found = describe(self.peek_kind());
                self.err(format!("expected pattern, found {found}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hello_and_fib() {
        let hello = parse("fn main() {\n    println!(\"hello, ferra\");\n}\n").unwrap();
        assert_eq!(hello.items.len(), 1);
        match &hello.items[0] {
            Item::Fn(f) => {
                assert_eq!(f.name, "main");
                assert!(f.params.is_empty());
                assert!(f.ret.is_none());
                assert_eq!(f.body.len(), 1);
            }
            _ => panic!("expected fn item"),
        }

        let fib_src = std::fs::read_to_string("tests/fib.fer").unwrap();
        let fib = parse(&fib_src).unwrap();
        assert_eq!(fib.items.len(), 2);
        match &fib.items[0] {
            Item::Fn(f) => {
                assert_eq!(f.name, "fib");
                assert_eq!(f.params.len(), 1);
                assert_eq!(f.params[0].name, "n");
                assert!(matches!(f.ret, Some(Type::Named(ref n, ref a)) if n == "i32" && a.is_empty()));
            }
            _ => panic!("expected fn item"),
        }
        match &fib.items[1] {
            Item::Fn(f) => assert_eq!(f.name, "main"),
            _ => panic!("expected fn item"),
        }
    }

    #[test]
    fn parse_struct_enum_match() {
        let src = r#"
struct Point { x: i32, y: i32 }
enum Shape { Circle(f64), Rect(Point, Point) }
const MAX: i32 = 100;
fn area(s: Shape) -> f64 {
    match s {
        Shape::Circle(r) => r * 2.0,
        Shape::Rect(a, b) => 0.0,
        _ => -1.0,
    }
}
"#;
        let prog = parse(src).unwrap();
        assert_eq!(prog.items.len(), 4);
        match &prog.items[0] {
            Item::Struct(s) => {
                assert_eq!(s.name, "Point");
                assert_eq!(s.fields.len(), 2);
                assert_eq!(s.fields[0].0, "x");
            }
            _ => panic!("expected struct"),
        }
        match &prog.items[1] {
            Item::Enum(e) => {
                assert_eq!(e.name, "Shape");
                assert_eq!(e.variants.len(), 2);
                assert_eq!(e.variants[0].name, "Circle");
                assert_eq!(e.variants[0].fields.len(), 1);
                assert_eq!(e.variants[1].fields.len(), 2);
            }
            _ => panic!("expected enum"),
        }
        match &prog.items[2] {
            Item::Const(c) => assert_eq!(c.name, "MAX"),
            _ => panic!("expected const"),
        }
        match &prog.items[3] {
            Item::Fn(f) => {
                assert_eq!(f.body.len(), 1);
                match &f.body[0] {
                    Stmt::Expr(Expr::Match { arms, .. }, _) => {
                        assert_eq!(arms.len(), 3);
                        assert!(matches!(arms[2].pattern, Pattern::Wildcard));
                        assert!(matches!(arms[0].pattern, Pattern::EnumVariant { .. }));
                    }
                    _ => panic!("expected match statement, got {:?}", f.body[0]),
                }
            }
            _ => panic!("expected fn"),
        }
    }

    #[test]
    fn parse_error_carries_line_number() {
        let err = parse("fn main() {\n    let x = ;\n}\n").unwrap_err();
        assert_eq!(err.line, 2);
        assert!(err.message.contains("expected expression"));
    }

    #[test]
    fn parse_types_ranges_and_borrows() {
        // Note: assignment (`x = x;`) is not in the Phase 1 AST, so it is
        // deliberately not used here.
        let src2 = r#"
pub fn take(s: String, v: Vec<i32>, a: [i32; 3], sl: &[i32]) -> Option<i32> {
    let mut x = 5;
    let y = &mut x;
    let z = &x;
    let n = x as i64;
    for i in 0..=10 {
        if i >= 2 && i < 8 || i == 9 {
            continue;
        }
    }
    while x < 10 {
        break;
    }
    return None;
}
"#;
        let prog = parse(src2).unwrap();
        assert_eq!(prog.items.len(), 1);
        match &prog.items[0] {
            Item::Fn(f) => {
                assert_eq!(f.params.len(), 4);
                // Vec<i32>
                assert!(matches!(&f.params[1].ty, Type::Named(n, a) if n == "Vec" && a.len() == 1));
                // [i32; 3]
                assert!(matches!(&f.params[2].ty, Type::Array { size: Some(3), .. }));
                // &[i32]
                assert!(matches!(&f.params[3].ty, Type::Ref { mutable: false, .. }));
            }
            _ => panic!("expected fn"),
        }
    }

    #[test]
    fn parse_bracket_macro() {
        let prog = parse("fn main() {\n    let v = vec![1, 2, 3];\n}\n").unwrap();
        match &prog.items[0] {
            Item::Fn(f) => match &f.body[0] {
                Stmt::Let { value: Some(Expr::Call { callee, args }), .. } => {
                    assert!(matches!(callee.as_ref(), Expr::Ident(n) if n == "vec!"));
                    assert_eq!(args.len(), 3);
                }
                other => panic!("expected vec! call, got {other:?}"),
            },
            _ => panic!("expected fn"),
        }
    }

    #[test]
    fn parse_mod_is_not_implemented() {
        let err = parse("mod foo;").unwrap_err();
        assert!(err.message.contains("Phase 7"));
    }
}
