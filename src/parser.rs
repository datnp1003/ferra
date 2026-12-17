// Ferra parser — Phase 1.
// Recursive-descent parser producing crate::ast::Program.
// Errors are ParseError { message, line, col } — never panics on bad input.

use crate::ast::*;
use crate::lexer::{lex, Token, TokenKind};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub line: usize,
    pub col: usize,
    /// File the error belongs to, when known (LSP §6.5). The
    /// loader sets this; `parse()` itself leaves it `None`.
    pub file: Option<std::path::PathBuf>,
}


impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "error: {} at {}:{}", self.message, self.line, self.col)
    }
}
impl std::error::Error for ParseError {}

/// The `fn name<...>(params) -> Ret` header, shared by free
/// functions, `impl` methods and `trait` method signatures.
struct FnHeader {
    is_unsafe: bool,
    /// v4.0: `async fn`.
    is_async: bool,
    name: String,
    type_params: Vec<TypeParam>,
    params: Vec<Param>,
    ret: Option<Type>,
    line: usize,
    col: usize,
}

/// Parse Ferra source text: lex, then parse the token stream.
/// Kept as the public entry point for tests and embedders; the CLI uses
/// `parse_tokens` via `parse_file` in main.rs.
#[allow(dead_code)]
pub fn parse(src: &str) -> Result<Program, ParseError> {
    let tokens = lex(src).map_err(|e| ParseError {
        message: e.message,
        line: e.line,
        col: e.col,
        file: e.file,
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
        TokenKind::LineComment(_) => "line comment".into(),
        TokenKind::BlockComment(_) => "block comment".into(),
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
        TokenKind::KwImpl => "'impl'".into(),
        TokenKind::KwTrait => "'trait'".into(),
        TokenKind::Plus => "'+'".into(),
        TokenKind::Minus => "'-'".into(),
        TokenKind::Star => "'*'".into(),
        TokenKind::Slash => "'/'".into(),
        TokenKind::Percent => "'%'".into(),
        TokenKind::Eq => "'='".into(),
        TokenKind::PlusEq => "'+='".into(),
        TokenKind::MinusEq => "'-='".into(),
        TokenKind::StarEq => "'*='".into(),
        TokenKind::SlashEq => "'/='".into(),
        TokenKind::PercentEq => "'%='".into(),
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
        TokenKind::Hash => "'#'".into(),
    }
}

/// v4.3.1: one `Program::item_cfgs` entry: `""` for an ungated
/// item, else `<pub-flag><attr-line>:<encoded-predicate>`.
fn cfg_entry(cfg: &Option<(String, usize)>, is_pub: bool) -> String {
    match cfg {
        None => String::new(),
        Some((pred, line)) => format!("{}{line}:{pred}", if is_pub { "1" } else { "0" }),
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
            file: None,
        })
    }

    fn err_at<T>(&self, message: String, tok: &Token) -> Result<T, ParseError> {
        Err(ParseError {
            message,
            line: tok.line,
            col: tok.col,
            file: None,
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
        let mut item_cfgs: Vec<String> = Vec::new();
        let mut visibility = HashMap::new();
        // v4.5: top-level fn names seen in this file, with their
        // #[test] flag, for duplicate/reserved checks (§2.3).
        let mut fn_names: Vec<(String, bool)> = Vec::new();
        while !self.check(&TokenKind::Eof) {
            // v4.3.1: `#[cfg(feature = "...")]` attributes before
            // a top-level item (docs/design/V4.3.1.md §5). The
            // encoded predicate travels in `item_cfgs`, parallel
            // to `items`; the module loader filters by it.
            let (cfg, is_test, _test_line) = self.parse_attrs()?;
            // `pub` is allowed before any item; it is recorded in
            // the program's visibility map (Phase 7 modules).
            let is_pub = if self.check(&TokenKind::KwPub) {
                self.advance();
                true
            } else {
                false
            };
            // v3.1.0: `unsafe fn` at top level.
            if self.check(&TokenKind::KwUnsafe)
                && matches!(self.peek_at(1).kind, TokenKind::KwFn)
            {
                if is_test {
                    return self.err(
                        "#[test] cannot be applied to an `unsafe fn`; write a plain `fn` and use an `unsafe` block inside the body"
                            .to_string(),
                    );
                }
                let f = self.parse_fn()?;
                self.register_fn_name(&mut fn_names, &f.name, false)?;
                visibility.insert(
                    f.name.clone(),
                    ItemVis {
                        module: String::new(),
                        public: is_pub,
                        package: String::new(),
                    },
                );
                items.push(Item::Fn(f));
                item_cfgs.push(cfg_entry(&cfg, is_pub));
                continue;
            }
            // v4.0: `async fn` at top level (`async` is a
            // contextual keyword — an identifier everywhere else).
            if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "async")
                && matches!(self.peek_at(1).kind, TokenKind::KwFn)
            {
                if is_test {
                    return self.err(
                        "#[test] cannot be applied to an `async fn`; write a plain `fn` and use `std::future::block_on` inside the body"
                            .to_string(),
                    );
                }
                self.advance(); // 'async'
                let f = self.parse_fn_async(true)?;
                self.register_fn_name(&mut fn_names, &f.name, false)?;
                visibility.insert(
                    f.name.clone(),
                    ItemVis {
                        module: String::new(),
                        public: is_pub,
                        package: String::new(),
                    },
                );
                items.push(Item::Fn(f));
                item_cfgs.push(cfg_entry(&cfg, is_pub));
                continue;
            }
            match self.peek_kind() {
                TokenKind::KwFn => {
                    let mut f = self.parse_fn()?;
                    self.register_fn_name(&mut fn_names, &f.name, is_test)?;
                    if is_test {
                        self.validate_test_fn(&f)?;
                        f.name = format!("{}{}", crate::ast::TEST_FN_PREFIX, f.name);
                    }
                    visibility.insert(
                        f.name.clone(),
                        ItemVis {
                            module: String::new(),
                            public: is_pub,
                            package: String::new(),
                        },
                    );
                    items.push(Item::Fn(f));
                    item_cfgs.push(cfg_entry(&cfg, is_pub));
                }
                TokenKind::KwStruct => {
                    if is_test {
                        return self.err(
                            "#[test] can only be applied to a free function, not a `struct`"
                                .to_string(),
                        );
                    }
                    let s = self.parse_struct()?;
                    visibility.insert(
                        s.name.clone(),
                        ItemVis {
                            module: String::new(),
                            public: is_pub,
                            package: String::new(),
                        },
                    );
                    items.push(Item::Struct(s));
                    item_cfgs.push(cfg_entry(&cfg, is_pub));
                }
                TokenKind::KwEnum => {
                    if is_test {
                        return self.err(
                            "#[test] can only be applied to a free function, not an `enum`"
                                .to_string(),
                        );
                    }
                    let e = self.parse_enum()?;
                    visibility.insert(
                        e.name.clone(),
                        ItemVis {
                            module: String::new(),
                            public: is_pub,
                            package: String::new(),
                        },
                    );
                    items.push(Item::Enum(e));
                    item_cfgs.push(cfg_entry(&cfg, is_pub));
                }
                TokenKind::KwConst => {
                    if is_test {
                        return self.err(
                            "#[test] can only be applied to a free function, not a `const`"
                                .to_string(),
                        );
                    }
                    let c = self.parse_const()?;
                    visibility.insert(
                        c.name.clone(),
                        ItemVis {
                            module: String::new(),
                            public: is_pub,
                            package: String::new(),
                        },
                    );
                    items.push(Item::Const(c));
                    item_cfgs.push(cfg_entry(&cfg, is_pub));
                }
            TokenKind::KwImpl => {
                    if is_test {
                        return self.err(
                            "#[test] can only be applied to a free function, not an `impl` block"
                                .to_string(),
                        );
                    }
                    // Phase 8: `impl Type { ... }` / `impl Trait for Type`.
                    let imp = self.parse_impl()?;
                    // Visibility is recorded per method, under the
                    // generated free-function name the expansion pass
                    // will use (see `expand.rs` / `method_fn_name`).
                    if let Item::Impl { target, methods, .. } = &imp {
                        for m in methods {
                            visibility.insert(
                                method_fn_name(target, &m.name),
                                ItemVis {
                                    module: String::new(),
                                    public: is_pub,
                                    package: String::new(),
                                },
                            );
                        }
                    }
                    items.push(imp);
                    item_cfgs.push(cfg_entry(&cfg, is_pub));
                }
                TokenKind::KwTrait => {
                    if is_test {
                        return self.err(
                            "#[test] can only be applied to a free function, not a `trait`"
                                .to_string(),
                        );
                    }
                    let tr = self.parse_trait()?;
                    if let Item::Trait { name, .. } = &tr {
                        visibility.insert(
                            name.clone(),
                            ItemVis {
                                module: String::new(),
                                public: is_pub,
                                package: String::new(),
                            },
                        );
                    }
                    items.push(tr);
                    item_cfgs.push(cfg_entry(&cfg, is_pub));
                }
                TokenKind::KwMod => {
                    if is_test {
                        return self.err(
                            "#[test] can only be applied to a free function, not a `mod` declaration"
                                .to_string(),
                        );
                    }
                    // Phase 7: `mod foo;` loads `foo.fer` from the
                    // same directory as the current file (resolved
                    // by the module loader, not here). An inline
                    // module body is not supported.
                    self.advance(); // 'mod'
                    let (name, line, _) = self.expect_ident()?;
                    if self.check(&TokenKind::LBrace) {
                        return self.err(
                            "inline module bodies are not supported; write `mod foo;` and put the code in `foo.fer`"
                                .to_string(),
                        );
                    }
                    self.expect(&TokenKind::Semi, "';'")?;
                    items.push(Item::Mod { name, line });
                    item_cfgs.push(cfg_entry(&cfg, is_pub));
                }
                _ => {
                    let found = describe(self.peek_kind());
                    return self.err(format!("expected item, found {found}"));
                }
            }
        }
        Ok(Program {
            items,
            visibility,
            trait_impls: Vec::new(),
            async_fns: Vec::new(),
            impl_trait_concrete: HashMap::new(),
            display_names: HashMap::new(),
            package_names: HashMap::new(),
            pkg_disabled_deps: HashMap::new(),
            pkg_deps: HashMap::new(),
            item_files: HashMap::new(),
            item_cfgs,
            closures: Vec::new(),
        })
    }

    /// v4.3.1/v4.5: parse the attribute run before a top-level
    /// item: zero or more `#[cfg(...)]` attributes
    /// (docs/design/V4.3.1.md §5.1) and at most one `#[test]`
    /// (docs/design/V4.5.md §2), in any order. Returns the encoded
    /// predicate (`feature=NAME`, `not(...)`, `all(...)`,
    /// `any(...)`; multiple attributes AND together as
    /// `all(...)`) and the line of the first attribute, or
    /// `None` when the next item is ungated. Any other attribute
    /// is a parse error — attributes are never silently ignored.
    fn parse_attrs(
        &mut self,
    ) -> Result<(Option<(String, usize)>, bool, usize), ParseError> {
        let mut preds: Vec<String> = Vec::new();
        let mut first_line = 0usize;
        let mut is_test = false;
        let mut test_line = 0usize;
        while self.check(&TokenKind::Hash) {
            let hash = self.advance().clone();
            if first_line == 0 {
                first_line = hash.line;
            }
            self.expect(&TokenKind::LBracket, "'[' after '#'")?;
            let (attr, attr_line, _) = self.expect_ident()?;
            if attr == "test" {
                if is_test {
                    return self.err(
                        "duplicate #[test] attribute on one item".to_string(),
                    );
                }
                if self.check(&TokenKind::LParen) {
                    return self.err(
                        "#[test] takes no arguments; write plain #[test]"
                            .to_string(),
                    );
                }
                self.expect(&TokenKind::RBracket, "']' to close the #[test] attribute")?;
                is_test = true;
                test_line = attr_line;
                continue;
            }
            if attr != "cfg" {
                return self.err(format!(
                    "unsupported attribute '#[{attr}]': only #[cfg(feature = \"...\")] and #[test] are supported"
                ));
            }
            self.expect(&TokenKind::LParen, "'(' after 'cfg'")?;
            let pred = self.parse_cfg_pred()?;
            self.expect(&TokenKind::RParen, "')' to close 'cfg('")?;
            self.expect(&TokenKind::RBracket, "']' to close the cfg attribute")?;
            preds.push(pred);
        }
        let cfg = match preds.len() {
            0 => None,
            1 => Some((preds.pop().unwrap(), first_line)),
            _ => Some((format!("all({})", preds.join(",")), first_line)),
        };
        Ok((cfg, is_test, test_line))
    }

    /// v4.5 (§2.3): register a top-level fn name in this file.
    /// The `__ferra_test__` prefix is reserved, and a test may
    /// not share a name with another fn (test or normal) in the
    /// same file. Normal/normal duplicates keep the existing
    /// downstream behaviour.
    fn register_fn_name(
        &self,
        seen: &mut Vec<(String, bool)>,
        name: &str,
        is_test: bool,
    ) -> Result<(), ParseError> {
        if name.starts_with(crate::ast::TEST_FN_PREFIX) {
            return self.err(format!(
                "function name `{name}` uses the reserved prefix `__ferra_test__`; rename it"
            ));
        }
        for (prev, prev_test) in seen.iter() {
            // `#[test] fn main` may sit beside a normal `main`
            // (§2.3); two test mains still collide.
            let main_pair = name == "main" && is_test != *prev_test;
            if prev == name && (is_test || *prev_test) && !main_pair {
                return self.err(format!(
                    "duplicate definition of `{name}`: a #[test] function cannot share its name with another function in the same file"
                ));
            }
        }
        seen.push((name.to_string(), is_test));
        Ok(())
    }

    /// v4.5 (§2.2): a test fn is non-generic, parameterless and
    /// unit-returning (`unsafe`/`async` are rejected earlier).
    fn validate_test_fn(&self, f: &FnItem) -> Result<(), ParseError> {
        if !f.type_params.is_empty() {
            return self.err(format!(
                "#[test] function `{}` must not be generic",
                f.name
            ));
        }
        if !f.params.is_empty() {
            return self.err(format!(
                "#[test] function `{}` must take no parameters",
                f.name
            ));
        }
        match &f.ret {
            None | Some(Type::Unit) => Ok(()),
            Some(t) => self.err(format!(
                "#[test] function `{}` must return `()`, not `{}`",
                f.name,
                crate::ast::type_to_string(t)
            )),
        }
    }

    /// One cfg predicate (§5.1), encoded canonically.
    fn parse_cfg_pred(&mut self) -> Result<String, ParseError> {
        let (name, _, _) = self.expect_ident()?;
        match name.as_str() {
            "feature" => {
                self.expect(&TokenKind::Eq, "'=' after 'feature' in cfg")?;
                let tok = self.advance().clone();
                match &tok.kind {
                    TokenKind::Str(fname) => {
                        if !crate::manifest::is_valid_feature_name(fname) {
                            return self.err(format!(
                                "invalid feature name '{fname}' in cfg: feature names must start with a lowercase letter and contain only lowercase letters, digits, '-' and '_'"
                            ));
                        }
                        Ok(format!("feature={fname}"))
                    }
                    _ => self.err(
                        "expected a string feature name in cfg, e.g. #[cfg(feature = \"tls\")]"
                            .to_string(),
                    ),
                }
            }
            "not" | "all" | "any" => {
                self.expect(
                    &TokenKind::LParen,
                    &format!("'(' after '{name}' in cfg"),
                )?;
                let mut args: Vec<String> = Vec::new();
                if !self.check(&TokenKind::RParen) {
                    loop {
                        args.push(self.parse_cfg_pred()?);
                        if self.check(&TokenKind::Comma) {
                            self.advance();
                            if self.check(&TokenKind::RParen) {
                                break; // trailing comma
                            }
                            continue;
                        }
                        break;
                    }
                }
                self.expect(&TokenKind::RParen, "')' in cfg")?;
                if name == "not" && args.len() != 1 {
                    return self.err(
                        "cfg 'not(...)' takes exactly one predicate".to_string(),
                    );
                }
                Ok(format!("{name}({})", args.join(",")))
            }
            other => self.err(format!(
                "unsupported cfg predicate '{other}': only feature = \"...\", not(...), all(...), and any(...) are supported"
            )),
        }
    }

    fn parse_fn(&mut self) -> Result<FnItem, ParseError> {
        self.parse_fn_async(false)
    }

    /// v4.0: parse an `async fn` — the `async` keyword has already
    /// been consumed by the caller (`parse_program`).
    fn parse_fn_async(&mut self, is_async: bool) -> Result<FnItem, ParseError> {
        let h = self.parse_fn_header(None, false, is_async)?;
        let body = self.parse_block()?;
        Ok(FnItem {
            is_unsafe: h.is_unsafe,
            is_async: h.is_async,
            name: h.name,
            type_params: h.type_params,
            params: h.params,
            ret: h.ret,
            body,
            line: h.line,
            col: h.col,
        })
    }

    /// Parse a `fn` header. `self_ty` is `Some(target)` inside an
    /// `impl` block, so `self` / `&self` / `&mut self` get the right
    /// receiver type; `in_trait` is true for a `trait` method
    /// signature (no body, `self` gets a placeholder type — trait
    /// items are dropped by the expansion pass before typechecking).
    /// `is_async` is true for an `async fn` header (the `async`
    /// keyword was consumed by the caller).
    fn parse_fn_header(
        &mut self,
        self_ty: Option<Type>,
        in_trait: bool,
        is_async: bool,
    ) -> Result<FnHeader, ParseError> {
        let is_unsafe = if self.check(&TokenKind::KwUnsafe) {
            if is_async {
                return self.err(
                    "an `async fn` cannot be `unsafe fn`; use an `unsafe` block inside the body instead"
                        .to_string(),
                );
            }
            self.advance();
            true
        } else {
            false
        };
        let fn_tok = self.expect(&TokenKind::KwFn, "'fn'")?;
        let (name, _, _) = self.expect_ident()?;
        // Phase 8: generic parameters `fn id<T>(x: T) -> T`.
        // v1.1: trait bounds `fn f<T: Trait>(x: T)`,
        // `fn f<T: A + B, U: C>(...)`.
        // v4.0: generic trait methods are allowed — the v1.1
        // rejection is removed (see docs/design/V4.0.md §5).
        let mut type_params = Vec::new();
        if self.check(&TokenKind::Lt) {
            self.advance();
            loop {
                let (tp, _, _) = self.expect_ident()?;
                let mut bounds = Vec::new();
                if self.check(&TokenKind::Colon) {
                    self.advance();
                    loop {
                        // v2.0: a bound may be a qualified path
                        // (`T: text_utils::Printable`).
                        let b = self.parse_path()?;
                        bounds.push(b);
                        if self.check(&TokenKind::Plus) {
                            self.advance();
                            continue;
                        }
                        break;
                    }
                }
                type_params.push(TypeParam { name: tp, bounds });
                if self.check(&TokenKind::Comma) {
                    self.advance();
                    continue;
                }
                break;
            }
            self.expect_gt()?;
        }
        self.expect(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        if !self.check(&TokenKind::RParen) {
            loop {
                params.push(self.parse_param(self_ty.as_ref(), in_trait)?);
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
        Ok(FnHeader {
            is_unsafe,
            is_async,
            name,
            type_params,
            params,
            ret,
            line: fn_tok.line,
            col: fn_tok.col,
        })
    }

    /// One parameter. Handles the `self` forms (`self`, `&self`,
    /// `&mut self`, `self: Type`) when inside an `impl` block or a
    /// `trait`; otherwise parses a plain `name: Type` parameter (a
    /// free function may still have a parameter literally named
    /// `self`, parsed the plain way).
    fn parse_param(
        &mut self,
        self_ty: Option<&Type>,
        in_trait: bool,
    ) -> Result<Param, ParseError> {
        // `&self` / `&mut self`.
        let amp_self = self.check(&TokenKind::Amp)
            && (matches!(self.peek_at(1).kind, TokenKind::Ident(ref s) if s == "self")
                || (matches!(self.peek_at(1).kind, TokenKind::KwMut)
                    && matches!(self.peek_at(2).kind, TokenKind::Ident(ref s) if s == "self")));
        if amp_self {
            self.advance(); // '&'
            let mutable = if self.check(&TokenKind::KwMut) {
                self.advance();
                true
            } else {
                false
            };
            let (name, _, _) = self.expect_ident()?;
            let inner = match self_ty {
                Some(t) => t.clone(),
                None => Type::Named("__Self".to_string(), vec![]),
            };
            return Ok(Param {
                name,
                ty: Type::Ref {
                    mutable,
                    inner: Box::new(inner),
                },
            });
        }
        // Bare `self` (or `self: Type`).
        if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "self")
            && (self_ty.is_some() || in_trait)
            && matches!(
                self.peek_at(1).kind,
                TokenKind::Comma | TokenKind::RParen | TokenKind::Colon
            )
        {
            let (name, _, _) = self.expect_ident()?;
            if self.check(&TokenKind::Colon) {
                self.advance();
                let ty = self.parse_type()?;
                return Ok(Param { name, ty });
            }
            let ty = match self_ty {
                Some(t) => t.clone(),
                None => Type::Named("__Self".to_string(), vec![]),
            };
            return Ok(Param { name, ty });
        }
        let (pname, _, _) = self.expect_ident()?;
        self.expect(&TokenKind::Colon, "':'")?;
        let ty = self.parse_type()?;
        Ok(Param { name: pname, ty })
    }

    /// Parse `impl [Trait for] Type { fn ... }` (Phase 8).
    fn parse_impl(&mut self) -> Result<Item, ParseError> {
        let impl_tok = self.expect(&TokenKind::KwImpl, "'impl'")?;
        let first = self.parse_type()?;
        let (trait_name, target) = if self.check(&TokenKind::KwFor) {
            self.advance(); // 'for'
            let name = match &first {
                Type::Named(n, args) if args.is_empty() => n.clone(),
                _ => {
                    return self.err(
                        "a trait name in `impl Trait for Type` must be a plain identifier"
                            .to_string(),
                    )
                }
            };
            let target = self.parse_type()?;
            (Some(name), target)
        } else {
            (None, first)
        };
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut methods = Vec::new();
        // v4.0: associated-type / associated-constant definitions
        // (`type Item = i32;`, `const MAX: i32 = 5;`) — trait impls
        // only; an inherent impl defining one is an expand error.
        let mut assoc_types: Vec<(String, Type)> = Vec::new();
        let mut assoc_consts: Vec<(String, Type, Expr)> = Vec::new();
        while !self.check(&TokenKind::RBrace) {
            if self.check(&TokenKind::Eof) {
                return self.err("expected '}', found end of file".to_string());
            }
            // `pub` is allowed (and ignored) before a method.
            if self.check(&TokenKind::KwPub) {
                self.advance();
            }
            // v4.0: `type Name = T;` — an associated-type definition.
            if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "type")
                && matches!(self.peek_at(1).kind, TokenKind::Ident(_))
            {
                self.advance(); // 'type'
                let (aname, _, _) = self.expect_ident()?;
                self.expect(&TokenKind::Eq, "'='")?;
                let aty = self.parse_type()?;
                self.expect(&TokenKind::Semi, "';'")?;
                assoc_types.push((aname, aty));
                continue;
            }
            // v4.0: `const NAME: T = expr;` — an associated-constant
            // definition.
            if self.check(&TokenKind::KwConst) {
                self.advance(); // 'const'
                let (cname, _, _) = self.expect_ident()?;
                self.expect(&TokenKind::Colon, "':'")?;
                let cty = self.parse_type()?;
                self.expect(&TokenKind::Eq, "'='")?;
                let cval = self.parse_expr()?;
                self.expect(&TokenKind::Semi, "';'")?;
                assoc_consts.push((cname, cty, cval));
                continue;
            }
            if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "async") {
                return self.err(
                    "async methods are not supported in v4.0; only free `async fn` functions exist"
                        .to_string(),
                );
            }
            let h = self.parse_fn_header(Some(target.clone()), false, false)?;
            let body = self.parse_block()?;
            methods.push(FnItem {
                is_unsafe: h.is_unsafe,
                is_async: h.is_async,
                name: h.name,
                type_params: h.type_params,
                params: h.params,
                ret: h.ret,
                body,
                line: h.line,
                col: h.col,
            });
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Item::Impl {
            target,
            trait_name,
            methods,
            assoc_types,
            assoc_consts,
            line: impl_tok.line,
        })
    }

    /// Parse `trait Name { fn sig; ... }` (Phase 8). Method bodies
    /// are not supported in v1.0.
    ///
    /// v4.0: a trait may declare associated types (`type Item;`)
    /// and associated constants (`const MAX: i32;`), and a method
    /// may have a default body (`fn m(...) { ... }` — see
    /// docs/design/V4.0.md §3–§4). Generic trait methods
    /// (`fn m<T>(...)`) are allowed (the v1.1 rejection is gone).
    fn parse_trait(&mut self) -> Result<Item, ParseError> {
        let trait_tok = self.expect(&TokenKind::KwTrait, "'trait'")?;
        let (name, _, _) = self.expect_ident()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut methods = Vec::new();
        let mut assoc_types: Vec<String> = Vec::new();
        let mut assoc_consts: Vec<(String, Type)> = Vec::new();
        while !self.check(&TokenKind::RBrace) {
            if self.check(&TokenKind::Eof) {
                return self.err("expected '}', found end of file".to_string());
            }
            // v4.0: `type Name;` — an associated-type declaration.
            if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "type")
                && matches!(self.peek_at(1).kind, TokenKind::Ident(_))
            {
                self.advance(); // 'type'
                let (aname, _, _) = self.expect_ident()?;
                if self.check(&TokenKind::Eq) {
                    return self.err(
                        "associated-type defaults (`type Name = T;`) are not supported in v4.0; declare `type Name;` and define it in each `impl`"
                            .to_string(),
                    );
                }
                self.expect(&TokenKind::Semi, "';'")?;
                assoc_types.push(aname);
                continue;
            }
            // v4.0: `const NAME: Type;` — an associated-constant
            // declaration (no value in the trait).
            if self.check(&TokenKind::KwConst) {
                self.advance(); // 'const'
                let (cname, _, _) = self.expect_ident()?;
                self.expect(&TokenKind::Colon, "':'")?;
                let cty = self.parse_type()?;
                if self.check(&TokenKind::Eq) {
                    return self.err(
                        "an associated constant has no value in the trait; define it in each `impl`"
                            .to_string(),
                    );
                }
                self.expect(&TokenKind::Semi, "';'")?;
                assoc_consts.push((cname, cty));
                continue;
            }
            if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "async") {
                return self.err(
                    "async trait methods are not supported in v4.0; only free `async fn` functions exist"
                        .to_string(),
                );
            }
            let h = self.parse_fn_header(None, true, false)?;
            // v4.0: a `{ ... }` body is a default method body;
            // otherwise the method is signature-only (`;`).
            let body = if self.check(&TokenKind::LBrace) {
                Some(self.parse_block()?)
            } else {
                self.expect(&TokenKind::Semi, "';'")?;
                None
            };
            methods.push(TraitMethod {
                name: h.name,
                type_params: h.type_params,
                params: h.params,
                ret: h.ret,
                body,
                line: h.line,
            });
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Item::Trait {
            name,
            methods,
            assoc_types,
            assoc_consts,
            line: trait_tok.line,
        })
    }

    fn parse_struct(&mut self) -> Result<StructItem, ParseError> {
        let struct_tok = self.expect(&TokenKind::KwStruct, "'struct'")?;
        let (name, _, _) = self.expect_ident()?;
        // Phase 8: generic parameters `struct Box2<T> { ... }`.
        let mut type_params = Vec::new();
        if self.check(&TokenKind::Lt) {
            self.advance();
            loop {
                let (tp, _, _) = self.expect_ident()?;
                type_params.push(tp);
                if self.check(&TokenKind::Comma) {
                    self.advance();
                    continue;
                }
                break;
            }
            self.expect_gt()?;
        }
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
        Ok(StructItem {
            name,
            type_params,
            fields,
            line: struct_tok.line,
            col: struct_tok.col,
        })
    }

    fn parse_enum(&mut self) -> Result<EnumItem, ParseError> {
        let enum_tok = self.expect(&TokenKind::KwEnum, "'enum'")?;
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
        Ok(EnumItem {
            name,
            variants,
            line: enum_tok.line,
            col: enum_tok.col,
        })
    }

    fn parse_const(&mut self) -> Result<ConstItem, ParseError> {
        let const_tok = self.expect(&TokenKind::KwConst, "'const'")?;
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
        Ok(ConstItem {
            name,
            ty,
            value,
            line: const_tok.line,
            col: const_tok.col,
        })
    }

    // ---------- types ----------

    fn parse_type(&mut self) -> Result<Type, ParseError> {
        match self.peek_kind().clone() {
            // Phase 8: raw pointers are not supported in v1.0, even
            // inside `unsafe` blocks — there is no raw-pointer
            // codegen yet, so `*const T` / `*mut T` is a parse error
            // with a clear message rather than a miscompile.
            TokenKind::Star => {
                // v3.1.0: `*const T` / `*mut T` raw pointer types.
                self.advance(); // '*'
                // `mut` is a keyword token; `const` lexes as an
                // identifier (there is no `KwConst`).
                let mutable = match self.peek_kind().clone() {
                    TokenKind::KwMut => {
                        self.advance();
                        true
                    }
                    TokenKind::KwConst => {
                        self.advance();
                        false
                    }
                    other => {
                        return self.err(format!(
                            "expected `const` or `mut` after `*` in a raw pointer type, found {}",
                            describe(&other)
                        ))
                    }
                };
                let inner = self.parse_type()?;
                Ok(Type::RawPtr {
                    mutable,
                    inner: Box::new(inner),
                })
            }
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
                // v4.0: `dyn Trait` — a trait object type
                // (docs/design/V4.0.md §2). `dyn` is a contextual
                // keyword: an identifier everywhere else.
                if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "dyn") {
                    self.advance(); // 'dyn'
                    let (tname, _, _) = self.expect_ident()?;
                    return Ok(Type::Dyn(tname));
                }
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
                // v4.11: `fn(T, U) -> R` closure/function value type
            // (docs/design/V4.11.md §2.2); `fn(T)` returns `()`.
            TokenKind::KwFn => {
                self.advance(); // 'fn'
                self.expect(&TokenKind::LParen, "'(' after 'fn' in a function type")?;
                let mut params = Vec::new();
                if !self.check(&TokenKind::RParen) {
                    loop {
                        params.push(self.parse_type()?);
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
                    self.parse_type()?
                } else {
                    Type::Unit
                };
                Ok(Type::Fn {
                    params,
                    ret: Box::new(ret),
                })
            }
            // v4.0: `impl Trait` — an opaque return type
            // (docs/design/V4.0.md §8.5). Only valid as a
            // function's return type; the type checker enforces
            // the position.
            TokenKind::KwImpl => {
                self.advance(); // 'impl'
                let (tname, _, _) = self.expect_ident()?;
                Ok(Type::ImplTrait(tname))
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
        // Line of the statement's first token, for located errors.
        let stmt_line = self.peek().line;
        match self.peek_kind().clone() {
            TokenKind::KwLet => {
                let let_tok = self.advance();
                let mutable = if self.check(&TokenKind::KwMut) {
                    self.advance();
                    true
                } else {
                    false
                };
                // v1.3: `let (a, b) = expr;` destructures a tuple
                // (see the `Stmt::LetTuple` doc comment in ast.rs).
                if self.check(&TokenKind::LParen) {
                    self.advance();
                    let mut names = Vec::new();
                    loop {
                        let (n, _, _) = self.expect_ident()?;
                        names.push(n);
                        if self.check(&TokenKind::Comma) {
                            self.advance();
                            if self.check(&TokenKind::RParen) {
                                break;
                            }
                            continue;
                        }
                        break;
                    }
                    self.expect(&TokenKind::RParen, "')'")?;
                    if names.is_empty() {
                        return self.err(
                            "tuple pattern `let () = ...` is empty; bind at least one name"
                                .to_string(),
                        );
                    }
                    let ty = if self.check(&TokenKind::Colon) {
                        self.advance();
                        Some(self.parse_type()?)
                    } else {
                        None
                    };
                    if !self.check(&TokenKind::Eq) {
                        return self.err(
                            "expected '=' in `let (a, b) = ...`".to_string(),
                        );
                    }
                    self.advance();
                    let value = self.parse_expr()?;
                    self.expect(&TokenKind::Semi, "';'")?;
                    return Ok(Stmt::LetTuple {
                        names,
                        mutable,
                        ty,
                        value,
                        line: let_tok.line,
                    });
                }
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
                    return Ok(Stmt::Return(None, stmt_line));
                }
                if self.check(&TokenKind::RBrace) {
                    return Ok(Stmt::Return(None, stmt_line));
                }
                let expr = self.parse_expr()?;
                if self.check(&TokenKind::Semi) {
                    self.advance();
                }
                Ok(Stmt::Return(Some(expr), stmt_line))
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
                // Assignment is a statement, not an expression: after the
                // target expression, `=` or a compound operator (`+=` etc.)
                // starts an assignment. `==` is already consumed by the
                // expression parser as a comparison, so it cannot reach here.
                let assign_op = match self.peek_kind() {
                    TokenKind::Eq => Some(AssignOp::Assign),
                    TokenKind::PlusEq => Some(AssignOp::AddAssign),
                    TokenKind::MinusEq => Some(AssignOp::SubAssign),
                    TokenKind::StarEq => Some(AssignOp::MulAssign),
                    TokenKind::SlashEq => Some(AssignOp::DivAssign),
                    TokenKind::PercentEq => Some(AssignOp::ModAssign),
                    _ => None,
                };
                if let Some(op) = assign_op {
                    self.advance();
                    let value = self.parse_expr()?;
                    self.expect(&TokenKind::Semi, "';'")?;
                    return Ok(Stmt::Assign {
                        target: Box::new(expr),
                        op,
                        value,
                        line: stmt_line,
                    });
                }
                let has_semi = if self.check(&TokenKind::Semi) {
                    self.advance();
                    true
                } else {
                    false
                };
                Ok(Stmt::Expr(expr, has_semi, stmt_line))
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
        self.parse_unary_cast(true)
    }

    /// v3.1.0: a cast (`as`) binds looser than any unary operator,
    /// as in Rust: `&x as *const i32` is `(&x) as *const i32`,
    /// `*p as u8` is `(*p) as u8`. The operand of a unary operator
    /// is therefore parsed with `allow_cast = false`, and the
    /// cast itself is applied here, after the unary expression,
    /// when `allow_cast` is true.
    fn parse_unary_cast(&mut self, allow_cast: bool) -> Result<Expr, ParseError> {
        let mut expr = match self.peek_kind().clone() {
            TokenKind::Minus => {
                self.advance();
                Expr::Unary {
                    op: UnOp::Neg,
                    expr: Box::new(self.parse_unary_cast(false)?),
                }
            }
            TokenKind::Not => {
                self.advance();
                Expr::Unary {
                    op: UnOp::Not,
                    expr: Box::new(self.parse_unary_cast(false)?),
                }
            }
            TokenKind::Star => {
                self.advance();
                Expr::Unary {
                    op: UnOp::Deref,
                    expr: Box::new(self.parse_unary_cast(false)?),
                }
            }
            TokenKind::Amp => {
                self.advance();
                // v3.1.0: `&raw const place` / `&raw mut place`.
                // `raw` is contextual: `&raw` is only a raw-address
                // operator when `const`/`mut` follows it — a
                // variable literally named `raw` still borrows
                // normally (`&raw` == `&(raw)`), as the Ferra-written
                // compiler's own sources do.
                if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "raw")
                    && matches!(
                        self.peek_at(1).kind,
                        TokenKind::KwConst | TokenKind::KwMut
                    )
                {
                    self.advance(); // 'raw'
                    let mutable = match self.peek_kind().clone() {
                        TokenKind::KwMut => {
                            self.advance();
                            true
                        }
                        TokenKind::KwConst => {
                            self.advance();
                            false
                        }
                        other => {
                            return self.err(format!(
                                "expected `const` or `mut` after `&raw`, found {}",
                                describe(&other)
                            ))
                        }
                    };
                    let place = self.parse_unary_cast(false)?;
                    return Ok(Expr::RawAddr {
                        mutable,
                        place: Box::new(place),
                    });
                }
                let op = if self.check(&TokenKind::KwMut) {
                    self.advance();
                    UnOp::RefMut
                } else {
                    UnOp::Ref
                };
                Expr::Unary {
                    op,
                    expr: Box::new(self.parse_unary_cast(false)?),
                }
            }
            _ => self.parse_postfix()?,
        };
        // `as` binds looser than the unary operators: apply it
        // here, after the whole unary expression.
        if allow_cast {
            while self.check(&TokenKind::KwAs) {
                self.advance();
                let ty = self.parse_type()?;
                expr = Expr::Cast {
                    expr: Box::new(expr),
                    ty,
                };
            }
        }
        Ok(expr)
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
                    // Field names are identifiers (`p.x`); tuple indices
                    // are integers (`t.0`), lexed as Int tokens.
                    let name = match self.peek_kind().clone() {
                        TokenKind::Ident(s) => {
                            self.advance();
                            s
                        }
                        TokenKind::Int(s) => {
                            self.advance();
                            s
                        }
                        _ => {
                            let found = describe(self.peek_kind());
                            return self.err(format!(
                                "expected field name, found {found}"
                            ));
                        }
                    };
                    // v4.0: `.await` — await a `Future<T>`
                    // (docs/design/V4.0.md §1). `await` is a
                    // contextual keyword: a field of that name is
                    // not accessible in v4.0 (it always means await).
                    if name == "await" {
                        expr = Expr::Await(Box::new(expr));
                    } else {
                        expr = Expr::Field {
                            base: Box::new(expr),
                            name,
                        };
                    }
                }
                TokenKind::LBrace => {
                    // Struct literal `Point { x: 1, y: 2 }` — only when the
                    // current expression is a bare identifier path and the
                    // brace opens with `field:`. Otherwise the `{` belongs
                    // to the enclosing `if`/`match`/`while`/`for` block, so
                    // leave it alone: `match s { 0 => ... }` and
                    // `if p { ... }` must not be misread as literals.
                    if !matches!(expr, Expr::Ident(_)) {
                        break;
                    }
                    let is_struct_lit = matches!(
                        (
                            self.peek_at(1).kind.clone(),
                            self.peek_at(2).kind.clone()
                        ),
                        (TokenKind::Ident(_), TokenKind::Colon)
                    );
                    if !is_struct_lit {
                        break;
                    }
                    let name = match &expr {
                        Expr::Ident(n) => n.clone(),
                        _ => unreachable!(),
                    };
                    self.advance(); // '{'
                    let mut fields = Vec::new();
                    if !self.check(&TokenKind::RBrace) {
                        loop {
                            let (fname, _, _) = self.expect_ident()?;
                            self.expect(&TokenKind::Colon, "':'")?;
                            let fexpr = self.parse_expr()?;
                            fields.push((fname, fexpr));
                            if self.check(&TokenKind::Comma) {
                                self.advance();
                                if self.check(&TokenKind::RBrace) {
                                    break;
                                }
                                continue;
                            }
                            break;
                        }
                    }
                    self.expect(&TokenKind::RBrace, "'}'")?;
                    expr = Expr::Struct { name, fields };
                }
                TokenKind::Question => {
                    // `?` — error propagation, kept as Expr::Try in Phase 2.
                    self.advance();
                    expr = Expr::Try(Box::new(expr));
                }
                // `as` is NOT consumed here: casts bind looser
                // than unary operators, so `parse_unary_cast`
                // applies them after the unary expression. Break
                // out of the postfix loop and let it see the `as`.
                TokenKind::KwAs => break,
                _ => break,
            }
        }
        Ok(expr)
    }

    /// v4.11: parse a closure literal after seeing `|` or `||`
    /// in operand position: `|x, mut y: i64| expr`,
    /// `|x| -> i64 { ... }`, `|| expr`. The body is a block or
    /// a full expression (greedy, as in Rust).
    fn parse_closure(&mut self) -> Result<Expr, ParseError> {
        let open = self.advance(); // '|' or '||'
        let mut params: Vec<ClosureParam> = Vec::new();
        if matches!(open.kind, TokenKind::Pipe) {
            loop {
                let mutable = if self.check(&TokenKind::KwMut) {
                    self.advance();
                    true
                } else {
                    false
                };
                let (name, _, _) = self.expect_ident().map_err(|_| {
                    ParseError {
                        message: "expected a closure parameter name after '|' (write `|| ...` for a closure with no parameters)".to_string(),
                        line: open.line,
                        col: open.col,
                        file: None,
                    }
                })?;
                let ty = if self.check(&TokenKind::Colon) {
                    self.advance();
                    Some(self.parse_type()?)
                } else {
                    None
                };
                params.push(ClosureParam { name, mutable, ty });
                if self.check(&TokenKind::Comma) {
                    self.advance();
                    if self.check(&TokenKind::Pipe) {
                        break;
                    }
                    continue;
                }
                break;
            }
            self.expect(&TokenKind::Pipe, "'|' after the closure parameters")?;
        }
        let ret = if self.check(&TokenKind::Arrow) {
            self.advance();
            let t = self.parse_type()?;
            if !self.check(&TokenKind::LBrace) {
                return self.err(
                    "a closure with a return type annotation needs a block body: `|x| -> i64 { ... }`"
                        .to_string(),
                );
            }
            Some(t)
        } else {
            None
        };
        let body = if self.check(&TokenKind::LBrace) {
            Expr::Block(self.parse_block()?)
        } else {
            self.parse_expr()?
        };
        Ok(Expr::Closure {
            id: 0,
            params,
            ret,
            body: Box::new(body),
            line: open.line,
        })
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
                // v3.1.0: `asm!` has its own operand grammar
                // (`in("dx") 1021u16`, `out("al") status`,
                // `options(nostack)`), which is not a list of
                // expressions — parse it specially.
                if path == "asm"
                    && self.check(&TokenKind::Not)
                    && matches!(self.peek_at(1).kind, TokenKind::LParen)
                {
                    return self.parse_asm_macro();
                }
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
            // v4.11: closure literal in operand position
            // (docs/design/V4.11.md §1). `|`/`||` in operator
            // position stay bitwise/logical or (parse_binary).
            TokenKind::Pipe | TokenKind::OrOr => self.parse_closure(),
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
                Ok(Expr::UnsafeBlock(stmts))
            }
            _ => {
                let found = describe(self.peek_kind());
                self.err(format!("expected expression, found {found}"))
            }
        }
    }

    /// v3.1.0: parse `asm!(template, operands..., options(...))`.
    /// The `!` and `(` have not been consumed yet (the caller
    /// checked them with `check`/`peek_at`).
    fn parse_asm_macro(&mut self) -> Result<Expr, ParseError> {
        let asm_tok = self.peek().clone();
        self.advance(); // '!'
        self.expect(&TokenKind::LParen, "'('")?;
        // Template: a string literal.
        let template = match self.peek_kind().clone() {
            TokenKind::Str(s) => {
                self.advance();
                s
            }
            _ => {
                let found = describe(self.peek_kind());
                return self.err(format!(
                    "first argument to `asm!` must be a string literal (the assembly template), found {found}"
                ));
            }
        };
        let mut operands = Vec::new();
        let mut options: Vec<String> = Vec::new();
        while self.check(&TokenKind::Comma) {
            self.advance();
            if self.check(&TokenKind::RParen) {
                break;
            }
            // `options(...)` group.
            if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "options") {
                if !options.is_empty() {
                    return self.err(
                        "only one `options(...)` group is allowed in an `asm!`".to_string(),
                    );
                }
                self.advance();
                self.expect(&TokenKind::LParen, "'('")?;
                loop {
                    let (opt, _, _) = self.expect_ident()?;
                    options.push(opt);
                    if self.check(&TokenKind::Comma) {
                        self.advance();
                        continue;
                    }
                    break;
                }
                self.expect(&TokenKind::RParen, "')'")?;
                continue;
            }
            // Operand: `in` / `out` / `inout` / `const`
            // (`const` is a keyword token).
            let kind = match self.peek_kind().clone() {
                // `in` and `const` are keyword tokens.
                TokenKind::KwIn => {
                    self.advance();
                    "in".to_string()
                }
                TokenKind::KwConst => {
                    self.advance();
                    "const".to_string()
                }
                _ => {
                    let (kind, _, _) = self.expect_ident()?;
                    kind
                }
            };
            match kind.as_str() {
                "in" | "out" | "inout" => {
                    self.expect(&TokenKind::LParen, "'('")?;
                    let reg = match self.peek_kind().clone() {
                        TokenKind::Str(r) => {
                            self.advance();
                            Some(r)
                        }
                        TokenKind::Ident(r) if r == "reg" => {
                            self.advance();
                            None
                        }
                        _ => {
                            let found = describe(self.peek_kind());
                            return self.err(format!(
                                "expected a register name (e.g. \"rax\") or `reg` in an `asm!` operand, found {found}"
                            ));
                        }
                    };
                    self.expect(&TokenKind::RParen, "')'")?;
                    let val = self.parse_expr()?;
                    let op = match kind.as_str() {
                        "in" => AsmOperand::In {
                            reg,
                            expr: Box::new(val),
                        },
                        "out" => AsmOperand::Out {
                            reg,
                            place: Box::new(val),
                        },
                        _ => AsmOperand::InOut {
                            reg,
                            place: Box::new(val),
                        },
                    };
                    operands.push(op);
                }
                "const" => {
                    self.expect(&TokenKind::LParen, "'('")?;
                    let val = self.parse_expr()?;
                    self.expect(&TokenKind::RParen, "')'")?;
                    operands.push(AsmOperand::Const(Box::new(val)));
                }
                other => {
                    return self.err(format!(
                        "expected an `asm!` operand (`in`, `out`, `inout` or `const`), found '{other}'"
                    ));
                }
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        Ok(Expr::Asm {
            template,
            operands,
            options,
            line: asm_tok.line,
            col: asm_tok.col,
        })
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
            // v1.1 (DOGFOOD item 7): `return` is allowed as a bare
            // match-arm body (`Ok(code) => return code,`), not only
            // inside a block. It desugars to a block holding the
            // return statement, so the arm's type is `Never` (see
            // `typecheck::check_block_stmts`).
            let body = if self.check(&TokenKind::KwReturn) {
                let ret_tok = self.advance();
                let expr = if self.check(&TokenKind::Comma)
                    || self.check(&TokenKind::RBrace)
                {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                Expr::Block(vec![Stmt::Return(expr, ret_tok.line)])
            } else {
                self.parse_expr()?
            };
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
    fn cfg_attributes_encode_predicates() {
        // v4.3.1 §5: cfg predicates are encoded in the side
        // table parallel to items; the AST itself is unchanged.
        let src = "#[cfg(feature = \"tls\")]\npub fn f() -> i32 { 1 }\n#[cfg(all(feature = \"a\", not(feature = \"b\"), any()))]\nfn g() -> i32 { 2 }\nfn h() -> i32 { 3 }\n";
        let prog = parse(src).unwrap();
        assert_eq!(prog.items.len(), 3);
        assert_eq!(prog.item_cfgs[0], "11:feature=tls");
        assert_eq!(prog.item_cfgs[1], "03:all(feature=a,not(feature=b),any())");
        assert_eq!(prog.item_cfgs[2], "");
    }

    #[test]
    fn cfg_attribute_errors_are_not_ignored() {
        for (src, needle) in [
            ("#[derive(Debug)]\nfn f() {}\n", "unsupported attribute"),
            ("#[cfg(target_os = \"linux\")]\nfn f() {}\n", "unsupported cfg predicate"),
            ("#[cfg(feature = \"Bad\")]\nfn f() {}\n", "invalid feature name"),
            ("#[cfg(not(feature = \"a\", feature = \"b\"))]\nfn f() {}\n", "exactly one"),
            ("fn f() {\n    #[cfg(feature = \"a\")]\n    let x = 1;\n}\n", "expected expression"),
        ] {
            let err = parse(src).unwrap_err();
            assert!(err.message.contains(needle), "{src}: {}", err.message);
        }
    }

    #[test]
    fn test_attribute_renames_and_validates() {
        // v4.5 §2: #[test] renames to the reserved internal
        // name; cfg order and pub are free.
        let prog = parse("#[test]\nfn adds() { assert!(true); }\n#[cfg(feature = \"tls\")]\n#[test]\npub fn tls_works() -> () {}\nfn main() {}\n").unwrap();
        let names: Vec<&str> = prog
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Fn(f) => Some(f.name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["__ferra_test__adds", "__ferra_test__tls_works", "main"]);
        assert!(prog.item_cfgs[1].ends_with("feature=tls"), "{}", prog.item_cfgs[1]);
        // A #[test] fn main coexists with a normal main.
        let prog = parse("#[test]\nfn main() {}\nfn main() {}\n").unwrap();
        assert_eq!(prog.items.len(), 2);
    }

    #[test]
    fn test_attribute_errors_are_not_ignored() {
        for (src, needle) in [
            ("#[test]\n#[test]\nfn f() {}\n", "duplicate #[test]"),
            ("#[test(x)]\nfn f() {}\n", "#[test] takes no arguments"),
            ("#[should_panic]\nfn f() {}\n", "unsupported attribute"),
            ("#[test]\nstruct S { x: i32 }\n", "only be applied to a free function"),
            ("#[test]\nenum E { A }\n", "only be applied to a free function"),
            ("#[test]\nconst C: i32 = 1;\n", "only be applied to a free function"),
            ("#[test]\nmod m;\n", "only be applied to a free function"),
            ("#[test]\nunsafe fn f() {}\n", "cannot be applied to an `unsafe fn`"),
            ("#[test]\nasync fn f() {}\n", "cannot be applied to an `async fn`"),
            ("#[test]\nfn f<T>(x: T) {}\n", "must not be generic"),
            ("#[test]\nfn f(x: i32) {}\n", "must take no parameters"),
            ("#[test]\nfn f() -> i32 { 1 }\n", "must return `()`"),
            ("#[test]\nfn f() {}\nfn f() {}\n", "duplicate definition"),
            ("#[test]\nfn f() {}\n#[test]\nfn f() {}\n", "duplicate definition"),
            ("fn __ferra_test__f() {}\n", "reserved"),
            ("struct S { x: i32 }\nimpl S { #[test] fn m(&self) {} }\n", "expected 'fn'"),
        ] {
            let err = parse(src).unwrap_err();
            assert!(err.message.contains(needle), "{src}: {}", err.message);
        }
    }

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
                    Stmt::Expr(Expr::Match { arms, .. }, _, _) => {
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
        // Assignment (`x = x;`, `*y += 1;`) is a Stmt::Assign since Phase 2;
        // see parse_assign_forms below.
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
    fn parse_let_tuple_destructure() {
        // v1.3: `let (a, b) = expr;` (and the annotated form).
        let prog = parse(
            "fn main() {\n    let (a, b) = (1, 2);\n    let (x, y): (i32, String) = (3, String::from(\"s\"));\n}\n",
        )
        .unwrap();
        match &prog.items[0] {
            Item::Fn(f) => {
                match &f.body[0] {
                    Stmt::LetTuple { names, ty, .. } => {
                        assert_eq!(names, &["a".to_string(), "b".to_string()]);
                        assert!(ty.is_none());
                    }
                    other => panic!("expected LetTuple, got {other:?}"),
                }
                match &f.body[1] {
                    Stmt::LetTuple { names, ty, .. } => {
                        assert_eq!(names, &["x".to_string(), "y".to_string()]);
                        assert!(ty.is_some());
                    }
                    other => panic!("expected LetTuple, got {other:?}"),
                }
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
    fn parse_assign_forms() {
        // Every assignment form from the Phase 2 task: plain and compound,
        // through a variable, a dereference, an index, and a field.
        let src = r#"
fn main() {
    let mut x = 5;
    let mut y = &mut x;
    let mut a = [1, 2, 3];
    x = 1;
    x += 1;
    x -= 1;
    x *= 2;
    x /= 2;
    x %= 2;
    *y = 1;
    *y += 1;
    a[0] = 5;
    p.x = 3;
}
"#;
        let prog = parse(src).unwrap();
        let body = match &prog.items[0] {
            Item::Fn(f) => &f.body,
            _ => panic!("expected fn"),
        };
        // 3 lets + 10 assignments.
        assert_eq!(body.len(), 13);
        let expected_ops = [
            AssignOp::Assign,
            AssignOp::AddAssign,
            AssignOp::SubAssign,
            AssignOp::MulAssign,
            AssignOp::DivAssign,
            AssignOp::ModAssign,
            AssignOp::Assign,
            AssignOp::AddAssign,
            AssignOp::Assign,
            AssignOp::Assign,
        ];
        for (i, op) in expected_ops.iter().enumerate() {
            match &body[3 + i] {
                Stmt::Assign { op: got, .. } => assert_eq!(got, op, "stmt {}", 3 + i),
                other => panic!("expected Assign at stmt {}, got {other:?}", 3 + i),
            }
        }
        // Targets: ident, deref, index, field.
        assert!(matches!(&body[3], Stmt::Assign { target, .. } if matches!(target.as_ref(), Expr::Ident(n) if n == "x")));
        assert!(matches!(&body[9], Stmt::Assign { target, .. } if matches!(target.as_ref(), Expr::Unary { op: UnOp::Deref, .. })));
        assert!(matches!(&body[11], Stmt::Assign { target, .. } if matches!(target.as_ref(), Expr::Index { .. })));
        assert!(matches!(&body[12], Stmt::Assign { target, .. } if matches!(target.as_ref(), Expr::Field { name, .. } if name == "x")));
        // `x = 1` is a statement: the last assignment is not an expression.
        assert!(!matches!(&body[12], Stmt::Expr(..)));
    }

    #[test]
    fn parse_assign_needs_semicolon() {
        let err = parse("fn main() {\n    let mut x = 1;\n    x = 2\n}\n").unwrap_err();
        assert!(err.message.contains("expected ';'"));
    }

    #[test]
    fn parse_struct_literal_and_tuple_field() {
        let prog = parse(
            "struct Point { x: i32, y: i32 }\nfn main() {\n    let p = Point { x: 1, y: 2 };\n    let a = p.x;\n    let t = (1, true);\n    let b = t.0;\n}\n",
        )
        .unwrap();
        match &prog.items[1] {
            Item::Fn(f) => {
                assert!(matches!(&f.body[0], Stmt::Let { value: Some(Expr::Struct { name, fields }), .. } if name == "Point" && fields.len() == 2));
                assert!(matches!(&f.body[3], Stmt::Let { value: Some(Expr::Field { name, .. }), .. } if name == "0"));
            }
            _ => panic!("expected fn"),
        }
        // Not a struct literal: `match` arms and `if` blocks after an
        // identifier must still parse as blocks, not literals.
        parse("fn f(s: i32) -> i32 {\n    match s {\n        0 => 1,\n        _ => 2,\n    }\n}\n").unwrap();
        parse("fn f(p: bool) {\n    if p {\n        println!(\"x\");\n    }\n}\n").unwrap();
        parse("fn f(p: bool) {\n    while p {\n        break;\n    }\n}\n").unwrap();
    }

    #[test]
    fn parse_cast_and_try_kept_in_ast() {
        let prog = parse("fn f(x: i32) -> i64 {\n    let n = x as i64;\n    return n;\n}\n").unwrap();
        match &prog.items[0] {
            Item::Fn(f) => match &f.body[0] {
                Stmt::Let { value: Some(Expr::Cast { ty, .. }), .. } => {
                    assert!(matches!(ty, Type::Named(n, a) if n == "i64" && a.is_empty()));
                }
                other => panic!("expected Cast let, got {other:?}"),
            },
            _ => panic!("expected fn"),
        }
        let prog = parse("fn g() -> Result<i32, String> {\n    let n = read_num(\"42\")?;\n    return Ok(n);\n}\n").unwrap();
        match &prog.items[0] {
            Item::Fn(f) => match &f.body[0] {
                Stmt::Let { value: Some(Expr::Try(_)), .. } => {}
                other => panic!("expected Try let, got {other:?}"),
            },
            _ => panic!("expected fn"),
        }
    }

    #[test]
    fn parse_mod_declaration() {
        // Phase 7: `mod foo;` declares a submodule (loaded from
        // `foo.fer` by the module loader); an inline body is an
        // error.
        let prog = parse("mod foo;\nfn main() {}").unwrap();
        assert_eq!(prog.items.len(), 2);
        assert!(matches!(prog.items[0], Item::Mod { ref name, .. } if name == "foo"));
        let err = parse("mod foo { fn x() {} }").unwrap_err();
        assert!(err.message.contains("mod foo;"));
    }

    #[test]
    fn parse_impl_trait_and_generics() {
        // Phase 8: `impl`, `trait`, generic fns and generic structs
        // parse; v3.1.0: `unsafe { ... }` parses as `UnsafeBlock`
        // (a distinct expression, so the checkers can see it).
        let src = r#"
trait Shout { fn shout(&self) -> i32; }
struct Box2<T> { value: T }
fn id<T>(x: T) -> T { x }
impl i32 {
    fn double(self) -> i32 { self * 2 }
    fn is_zero(&self) -> bool { *self == 0 }
    fn inc(&mut self) { *self += 1; }
}
fn main() {
    let x = unsafe { 40 + 2 };
    println!("{}", x);
}
"#;
        let prog = parse(src).unwrap();
        assert_eq!(prog.items.len(), 5);
        match &prog.items[0] {
            Item::Trait { name, methods, .. } => {
                assert_eq!(name, "Shout");
                assert_eq!(methods.len(), 1);
                assert_eq!(methods[0].name, "shout");
                // `&self` in a trait gets the placeholder type.
                assert!(matches!(
                    &methods[0].params[0].ty,
                    Type::Ref { mutable: false, .. }
                ));
            }
            _ => panic!("expected trait"),
        }
        match &prog.items[1] {
            Item::Struct(s) => {
                assert_eq!(s.name, "Box2");
                assert_eq!(s.type_params, vec!["T"]);
            }
            _ => panic!("expected struct"),
        }
        match &prog.items[2] {
            Item::Fn(f) => {
                assert_eq!(f.name, "id");
                assert_eq!(f.type_params, vec![TypeParam::unbounded("T")]);
            }
            _ => panic!("expected fn"),
        }
        match &prog.items[3] {
            Item::Impl {
                target,
                trait_name,
                methods,
                ..
            } => {
                assert!(trait_name.is_none());
                assert!(matches!(target, Type::Named(n, a) if n == "i32" && a.is_empty()));
                assert_eq!(methods.len(), 3);
                assert_eq!(methods[0].name, "double");
                assert!(matches!(&methods[0].params[0].ty, Type::Named(n, a) if n == "i32" && a.is_empty()));
                assert!(matches!(&methods[1].params[0].ty, Type::Ref { mutable: false, .. }));
                assert!(matches!(&methods[2].params[0].ty, Type::Ref { mutable: true, .. }));
            }
            _ => panic!("expected impl"),
        }
        match &prog.items[4] {
            Item::Fn(f) => {
                assert_eq!(f.name, "main");
                match &f.body[0] {
                    Stmt::Let {
                        value: Some(Expr::UnsafeBlock(_)),
                        ..
                    } => {}
                    other => panic!("expected unsafe block let, got {other:?}"),
                }
            }
            _ => panic!("expected fn"),
        }
        // v3.1.0: raw pointer types parse now (`*const T` /
        // `*mut T`), as do `&raw` and `unsafe fn`.
        let prog = parse("unsafe fn f(p: *mut i32) -> *const i32 { p as *const i32 }").unwrap();
        match &prog.items[0] {
            Item::Fn(f) => assert!(f.is_unsafe),
            _ => panic!("expected fn"),
        }
        let prog = parse("fn main() { let x: i32 = 0; let p: *mut i32 = unsafe { &raw mut x }; }").unwrap();
        assert_eq!(prog.items.len(), 1);
        // A trait impl parses too (it is rejected later, by expansion).
        let prog = parse("impl Shout for i32 { fn shout(&self) -> i32 { 1 } }").unwrap();
        match &prog.items[0] {
            Item::Impl {
                trait_name: Some(t), ..
            } => assert_eq!(t, "Shout"),
            _ => panic!("expected trait impl"),
        }
    }

    #[test]
    fn parse_qualified_trait_bounds_v20() {
        // v2.0: a bound may be a qualified package path, and a
        // trait in `impl Trait for Type` may be one too.
        let prog = parse(
            "fn show_it<T: text_utils::Printable>(x: T) -> i32 { x.show() }\nimpl text_utils::Printable for i32 { fn show(self) -> i32 { self * 2 } }\nfn main() {}",
        )
        .unwrap();
        match &prog.items[0] {
            Item::Fn(f) => {
                assert_eq!(f.type_params[0].bounds, vec!["text_utils::Printable"]);
            }
            _ => panic!("expected fn"),
        }
        match &prog.items[1] {
            Item::Impl { trait_name, .. } => {
                assert_eq!(trait_name.as_deref(), Some("text_utils::Printable"));
            }
            _ => panic!("expected impl"),
        }
    }

    #[test]
    fn parse_trait_bounds_v11() {
        // v1.1: `fn f<T: Trait>`, multiple bounds with `+`, and
        // several bounded parameters.
        let prog = parse(
            "fn show_it<T: Show>(x: T) -> String { x.show() }\nfn both<T: Show + Doubled, U>(a: T, b: U) -> T { a }\nfn plain<T>(x: T) -> T { x }\nfn main() {}",
        )
        .unwrap();
        match &prog.items[0] {
            Item::Fn(f) => {
                assert_eq!(f.type_params.len(), 1);
                assert_eq!(f.type_params[0].name, "T");
                assert_eq!(f.type_params[0].bounds, vec!["Show"]);
            }
            _ => panic!("expected fn"),
        }
        match &prog.items[1] {
            Item::Fn(f) => {
                assert_eq!(f.type_params.len(), 2);
                assert_eq!(f.type_params[0].bounds, vec!["Show", "Doubled"]);
                assert_eq!(f.type_params[1].name, "U");
                assert!(f.type_params[1].bounds.is_empty());
            }
            _ => panic!("expected fn"),
        }
        match &prog.items[2] {
            Item::Fn(f) => {
                assert_eq!(f.type_params, vec![TypeParam::unbounded("T")]);
            }
            _ => panic!("expected fn"),
        }
        // v4.0 (§5): a generic trait method parses — its type
        // parameters are recorded on the method.
        let prog = parse("trait T { fn m<U>(x: U); }").unwrap();
        match &prog.items[0] {
            Item::Trait { methods, .. } => {
                assert_eq!(methods.len(), 1);
                assert_eq!(methods[0].name, "m");
                assert_eq!(
                    methods[0].type_params,
                    vec![TypeParam::unbounded("U")]
                );
            }
            _ => panic!("expected trait"),
        }
    }
}
