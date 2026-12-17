// Ferra formatter — docs/design/LSP-FMT.md §1, §3.1, §3.5.
//
// A token-stream formatter, not an AST pretty-printer: it normalizes
// whitespace, indentation and blank lines between tokens and re-emits
// every token's original spelling. It never parses expressions into a
// tree and never re-prints one, so formatting cannot change what a
// program means — token order and token text are untouched.
//
// Rules implemented (docs/design/LSP-FMT.md §1): 4-space indent, K&R braces,
// the §1.4 spacing table, max 100 columns with all-or-nothing
// breaking of parameter/argument lists (§1.5), trailing commas
// (§1.6), blank-line rules (§1.7), byte-identical comments (§1.8).
// Formatting is idempotent (§1.10): `fmt(fmt(f)) == fmt(f)`.
//
// The formatter requires the file to parse (§1.1): a file that does
// not lex or parse is left untouched and reported as an error. It
// does not typecheck — a file with type errors formats fine.

use crate::lexer::{lex_with_comments, LexError, Token, TokenKind};
use crate::parser::{parse_tokens, ParseError};
use std::collections::HashMap;

/// Formatter options. `max_width` is the soft line limit (§1.5).
pub struct FormatOptions {
    pub max_width: usize,
}

impl Default for FormatOptions {
    fn default() -> Self {
        FormatOptions { max_width: 100 }
    }
}

/// Why a file could not be formatted (§1.1, §3.1).
#[derive(Debug)]
pub enum FormatError {
    Lex(LexError),
    Parse(ParseError),
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FormatError::Lex(e) => write!(f, "{e}"),
            FormatError::Parse(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for FormatError {}

impl FormatError {
    /// (message, line, col) of the failure, for the CLI's error
    /// format `error: <message> at <file>:<line>:<col>` (§4.3).
    pub fn message_and_location(&self) -> (String, usize, usize) {
        match self {
            FormatError::Lex(e) => (e.message.clone(), e.line, e.col),
            FormatError::Parse(e) => (e.message.clone(), e.line, e.col),
        }
    }
}

/// A unified diff (`diff -u` style) of `new` against `old`, with
/// `--- <path>` / `+++ <path>` headers and `@@ -l,c +l,c @@`
/// hunks with 3 lines of context (§4.1). Empty when the texts are
/// identical. The differ is the formatter's own (std only): the
/// compiler spawns no external tools. A hunk's count of 1 is
/// written without `,1`, as `diff -u` does.
pub fn unified_diff(path: &str, old: &str, new: &str) -> String {
    const CONTEXT: usize = 3;
    // A missing final newline is a real change (F4): `str::lines`
    // drops it, so `"a\nb\n"` and `"a\nb"` would compare equal and
    // `--diff` would print nothing while exiting 1. Mark a final
    // line that lacks its newline with a sentinel character that
    // can never appear in formatted output (formatted text always
    // ends with `\n`); the marker is stripped again when the hunk
    // is printed, with the conventional `\ No newline at end of
    // file` line after it.
    const NO_NEWLINE: char = '\u{0}';
    let old_no_nl = !old.is_empty() && !old.ends_with('\n');
    let new_no_nl = !new.is_empty() && !new.ends_with('\n');
    let mut old_lines: Vec<String> = old.lines().map(|l| l.to_string()).collect();
    let mut new_lines: Vec<String> = new.lines().map(|l| l.to_string()).collect();
    if old_no_nl {
        if let Some(last) = old_lines.last_mut() {
            last.push(NO_NEWLINE);
        }
    }
    if new_no_nl {
        if let Some(last) = new_lines.last_mut() {
            last.push(NO_NEWLINE);
        }
    }
    let old_lines: Vec<&str> = old_lines.iter().map(|s| s.as_str()).collect();
    let new_lines: Vec<&str> = new_lines.iter().map(|s| s.as_str()).collect();
    // Common prefix and suffix — the changed middle is usually
    // small, so the LCS table stays small.
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    if old_mid.is_empty() && new_mid.is_empty() {
        return String::new();
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Op {
        Same,
        Del,
        Add,
    }
    // Edit script for the middle, as (op, old index, new index)
    // into the middle slices.
    let mut mid_ops: Vec<(Op, usize, usize)> = Vec::new();
    let n = old_mid.len();
    let m = new_mid.len();
    if n.checked_mul(m).map_or(true, |cells| cells > 4_000_000) {
        // Too large for the LCS table: one coarse change (delete
        // the whole middle, then add the new one). Still a valid
        // unified diff, just less granular.
        for i in 0..n {
            mid_ops.push((Op::Del, i, 0));
        }
        for j in 0..m {
            mid_ops.push((Op::Add, 0, j));
        }
    } else {
        // LCS table: dp[i][j] is the LCS length of old_mid[..i]
        // and new_mid[..j].
        let w = m + 1;
        let mut dp = vec![0u32; (n + 1) * w];
        for i in 1..=n {
            for j in 1..=m {
                dp[i * w + j] = if old_mid[i - 1] == new_mid[j - 1] {
                    dp[(i - 1) * w + j - 1] + 1
                } else {
                    dp[(i - 1) * w + j].max(dp[i * w + j - 1])
                };
            }
        }
        let mut i = n;
        let mut j = m;
        let mut rev: Vec<(Op, usize, usize)> = Vec::new();
        while i > 0 || j > 0 {
            if i > 0 && j > 0 && old_mid[i - 1] == new_mid[j - 1] {
                rev.push((Op::Same, i - 1, j - 1));
                i -= 1;
                j -= 1;
            } else if j > 0 && (i == 0 || dp[i * w + j - 1] >= dp[(i - 1) * w + j]) {
                rev.push((Op::Add, 0, j - 1));
                j -= 1;
            } else {
                rev.push((Op::Del, i - 1, 0));
                i -= 1;
            }
        }
        rev.reverse();
        mid_ops = rev;
    }

    // Full op list over the whole files, as (op, old line, new
    // line) with absolute indices.
    let mut ops: Vec<(Op, usize, usize)> = Vec::new();
    for k in 0..prefix {
        ops.push((Op::Same, k, k));
    }
    for (op, i, j) in mid_ops {
        ops.push((op, prefix + i, prefix + j));
    }
    for k in 0..suffix {
        ops.push((
            Op::Same,
            old_lines.len() - suffix + k,
            new_lines.len() - suffix + k,
        ));
    }

    // Group the changes into hunks with CONTEXT lines around them,
    // merging hunks whose context would overlap.
    let changes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, (op, _, _))| *op != Op::Same)
        .map(|(i, _)| i)
        .collect();
    if changes.is_empty() {
        return String::new();
    }
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    let mut start = changes[0].saturating_sub(CONTEXT);
    let mut end = (changes[0] + CONTEXT + 1).min(ops.len());
    for &c in &changes[1..] {
        let cs = c.saturating_sub(CONTEXT);
        let ce = (c + CONTEXT + 1).min(ops.len());
        if cs <= end {
            end = ce;
        } else {
            hunks.push((start, end));
            start = cs;
            end = ce;
        }
    }
    hunks.push((start, end));

    let mut out = String::new();
    out.push_str(&format!("--- {path}\n+++ {path}\n"));
    for (hs, he) in hunks {
        let hunk = &ops[hs..he];
        let old_len = hunk.iter().filter(|(op, _, _)| *op != Op::Add).count();
        let new_len = hunk.iter().filter(|(op, _, _)| *op != Op::Del).count();
        let old_before = ops[..hs]
            .iter()
            .filter(|(op, _, _)| *op != Op::Add)
            .count();
        let new_before = ops[..hs]
            .iter()
            .filter(|(op, _, _)| *op != Op::Del)
            .count();
        let old_start = if old_len == 0 { old_before } else { old_before + 1 };
        let new_start = if new_len == 0 { new_before } else { new_before + 1 };
        let fmt_range = |start: usize, len: usize| {
            if len == 1 {
                format!("{start}")
            } else {
                format!("{start},{len}")
            }
        };
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            fmt_range(old_start, old_len),
            fmt_range(new_start, new_len)
        ));
        for (op, oi, ni) in hunk {
            match op {
                Op::Same => {
                    let line = old_lines[*oi].trim_end_matches(NO_NEWLINE);
                    out.push_str(&format!(" {line}\n"));
                    if old_lines[*oi].ends_with(NO_NEWLINE) {
                        out.push_str("\\ No newline at end of file\n");
                    }
                }
                Op::Del => {
                    let line = old_lines[*oi].trim_end_matches(NO_NEWLINE);
                    out.push_str(&format!("-{line}\n"));
                    if old_lines[*oi].ends_with(NO_NEWLINE) {
                        out.push_str("\\ No newline at end of file\n");
                    }
                }
                Op::Add => {
                    let line = new_lines[*ni].trim_end_matches(NO_NEWLINE);
                    out.push_str(&format!("+{line}\n"));
                    if new_lines[*ni].ends_with(NO_NEWLINE) {
                        out.push_str("\\ No newline at end of file\n");
                    }
                }
            }
        }
    }
    out
}

/// Format Ferra source text. Returns `Err` (with no output) when the
/// file does not lex or parse; never panics on any input.
pub fn format_source(src: &str, opts: &FormatOptions) -> Result<String, FormatError> {
    let tokens = lex_with_comments(src).map_err(FormatError::Lex)?;
    // The file must parse (§1.1). Strip the comment tokens first —
    // the parser never sees them.
    let bare: Vec<Token> = tokens
        .iter()
        .filter(|t| {
            !matches!(
                t.kind,
                TokenKind::LineComment(_) | TokenKind::BlockComment(_)
            )
        })
        .cloned()
        .collect();
    parse_tokens(bare).map_err(FormatError::Parse)?;
    let mut f = Formatter::new(src, tokens, opts.max_width);
    Ok(f.run())
}

/// What a `{...}` / `(...)` / `[...]` group is, for layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupKind {
    /// `(...)` — call args, params, tuple types/patterns.
    Paren,
    /// `[...]` — array literals, index, array/slice types.
    Bracket,
    /// A multi-line block: fn body, `if`/`while`/`for`/`loop`/
    /// `unsafe` body, bare block, match-arm body.
    Block,
    /// A struct literal `Point { x: 1, y: 2 }` — a breakable list.
    StructLit,
    /// A struct declaration `struct S { ... }` — always multi-line,
    /// one field per line (§1.6).
    StructDecl,
    /// An enum declaration — always multi-line, one variant per line.
    EnumDecl,
    /// A trait declaration — always multi-line, one signature per line.
    Trait,
    /// An `impl` block — always multi-line, methods as items.
    Impl,
    /// A `match` scrutinee block — always multi-line, one arm per line.
    Match,
    /// `{}` with nothing (not even a comment) between the braces.
    Empty,
}

#[derive(Debug, Clone, Copy)]
struct Group {
    closer: usize,
    kind: GroupKind,
    /// Multi-line by rule (not by width): non-empty blocks and
    /// declarations, groups spanning several input lines, groups
    /// containing a comment that cannot sit on one line, and groups
    /// containing a broken child. Width breaking is decided at emit
    /// time (§1.5) from the single-line rendering.
    broken: bool,
}

/// A top-level item, for the blank-line rules (§1.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopItem {
    Fn,
    Struct,
    Enum,
    Const,
    Impl,
    Trait,
    Mod,
}

fn is_item_keyword(k: &TokenKind) -> Option<TopItem> {
    match k {
        TokenKind::KwFn => Some(TopItem::Fn),
        TokenKind::KwStruct => Some(TopItem::Struct),
        TokenKind::KwEnum => Some(TopItem::Enum),
        TokenKind::KwConst => Some(TopItem::Const),
        TokenKind::KwImpl => Some(TopItem::Impl),
        TokenKind::KwTrait => Some(TopItem::Trait),
        TokenKind::KwMod => Some(TopItem::Mod),
        _ => None,
    }
}

/// Does this token kind end an operand (so a following `-`, `*` or
/// `&` is a binary operator, not a unary one)?
fn ends_operand(k: &TokenKind) -> bool {
    matches!(
        k,
        TokenKind::Ident(_)
            | TokenKind::Int(_)
            | TokenKind::Float(_)
            | TokenKind::Str(_)
            | TokenKind::Char(_)
            | TokenKind::KwTrue
            | TokenKind::KwFalse
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::RBrace
            | TokenKind::Question
    )
}

struct Formatter {
    toks: Vec<Token>,
    /// Source text as chars, for slicing literal spellings.
    chars: Vec<char>,
    /// Char index of each line start (line 1 is at index 0).
    line_starts: Vec<usize>,
    /// Last source line occupied by each token (a multi-line block
    /// comment spans several lines; every other token spans one).
    end_line: Vec<usize>,
    groups: HashMap<usize, Group>,
    opener_of_closer: HashMap<usize, usize>,
    /// Direct child groups, by opener index.
    children: HashMap<usize, Vec<usize>>,
    /// For `-`, `*`, `&` tokens: true when unary (a reference,
    /// dereference or negation, not a binary operator).
    unary: Vec<bool>,
    /// For `<`, `>` and `>>` tokens: true when generic punctuation
    /// (`Vec<i32>`, `fn f<T>`), false when a comparison / shift.
    angle_generic: Vec<bool>,
    /// Generic nesting depth of each token (F2): the number of
    /// enclosing generic `<...>` pairs at that token, from the
    /// same pass as `angle_generic`. A comma inside `<...>`
    /// (e.g. `HashMap<String, Vec<i32>>`) is not a top-level
    /// comma of the enclosing list, so it never becomes a break
    /// point when the list breaks by width.
    angle_depth: Vec<usize>,
    /// For `[` tokens: true when the bracket opens an array/slice
    /// type (`[i32]`, `[i32; 3]`) rather than an array literal or
    /// an index.
    bracket_type: Vec<bool>,
    /// Single-line rendering of each list group that is not
    /// forced-broken (used for the width decision, §1.5).
    oneline: HashMap<usize, String>,
    /// Token indices after which a trailing comma must be inserted
    /// (the last item of a multi-line list, §1.6).
    trailing_comma_after: HashMap<usize, ()>,
    max_width: usize,

    // --- emission state ---
    lines: Vec<String>,
    /// The line currently being built (indent included).
    cur: String,
    /// Open groups, innermost last.
    stack: Vec<usize>,
    prev_idx: Option<usize>,
    /// Kind of the last completed top-level item.
    prev_top_item: Option<TopItem>,
    /// Kind of the top-level item currently being started.
    pending_item: Option<TopItem>,
    /// Top-level item kind by its brace group's opener index.
    item_brace: HashMap<usize, TopItem>,
}

impl Formatter {
    fn new(src: &str, mut tokens: Vec<Token>, max_width: usize) -> Self {
        tokens.retain(|t| t.kind != TokenKind::Eof);
        let chars: Vec<char> = src.chars().collect();
        let mut line_starts = vec![0usize];
        for (i, c) in chars.iter().enumerate() {
            if *c == '\n' {
                line_starts.push(i + 1);
            }
        }
        let mut f = Formatter {
            toks: tokens,
            chars,
            line_starts,
            end_line: Vec::new(),
            groups: HashMap::new(),
            opener_of_closer: HashMap::new(),
            children: HashMap::new(),
            unary: Vec::new(),
            angle_generic: Vec::new(),
            angle_depth: Vec::new(),
            bracket_type: Vec::new(),
            oneline: HashMap::new(),
            trailing_comma_after: HashMap::new(),
            max_width,
            lines: Vec::new(),
            cur: String::new(),
            stack: Vec::new(),
            prev_idx: None,
            prev_top_item: None,
            pending_item: None,
            item_brace: HashMap::new(),
        };
        f.end_line = (0..f.toks.len()).map(|i| f.token_end_line(i)).collect();
        f.match_brackets();
        f.classify_braces();
        f.compute_unary();
        f.compute_angle_generic();
        f.compute_broken();
        f
    }

    // ---------- pre-passes ----------

    fn token_end_line(&self, idx: usize) -> usize {
        match &self.toks[idx].kind {
            TokenKind::BlockComment(text) => {
                self.toks[idx].line + text.matches('\n').count()
            }
            _ => self.toks[idx].line,
        }
    }

    fn is_comment(&self, idx: usize) -> bool {
        matches!(
            self.toks[idx].kind,
            TokenKind::LineComment(_) | TokenKind::BlockComment(_)
        )
    }

    /// Match every bracket pair. The file parses, so the stack
    /// discipline holds; a mismatch would be a compiler bug, not a
    /// user error, so fall back to ignoring the stray closer.
    fn match_brackets(&mut self) {
        let mut stack: Vec<usize> = Vec::new();
        for i in 0..self.toks.len() {
            match self.toks[i].kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                    if let Some(&parent) = stack.last() {
                        self.children.entry(parent).or_default().push(i);
                    }
                    stack.push(i);
                }
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    if let Some(open) = stack.pop() {
                        self.groups.insert(
                            open,
                            Group {
                                closer: i,
                                kind: GroupKind::Block,
                                broken: false,
                            },
                        );
                        self.opener_of_closer.insert(i, open);
                    }
                }
                _ => {}
            }
        }
    }

    /// Is the content of the brace group at `open` a struct-literal
    /// field list (`Ident : value` items separated by commas, no
    /// top-level `;`)? A block can never match this pattern: no
    /// Ferra statement has the shape `name : ...`.
    fn content_is_field_list(&self, open: usize, close: usize) -> bool {
        let mut i = open + 1;
        if i >= close {
            return false;
        }
        let mut depth = 0usize;
        let mut part_first: Option<usize> = None;
        let mut part_second: Option<usize> = None;
        while i < close {
            // Comments are not code: a comment before the first
            // field must not count as the first token of a field
            // part, or the literal is misclassified as a block
            // and its fields collapse onto one line (F3).
            if matches!(
                self.toks[i].kind,
                TokenKind::LineComment(_) | TokenKind::BlockComment(_)
            ) {
                i += 1;
                continue;
            }
            match self.toks[i].kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    depth = depth.saturating_sub(1);
                }
                TokenKind::Semi if depth == 0 => return false,
                TokenKind::Comma if depth == 0 => {
                    if !self.part_is_field(part_first, part_second) {
                        return false;
                    }
                    part_first = None;
                    part_second = None;
                }
                _ => {
                    if depth == 0 {
                        if part_first.is_none() {
                            part_first = Some(i);
                        } else if part_second.is_none() {
                            part_second = Some(i);
                        }
                    }
                }
            }
            i += 1;
        }
        if part_first.is_some() {
            return self.part_is_field(part_first, part_second);
        }
        true
    }

    fn part_is_field(&self, first: Option<usize>, second: Option<usize>) -> bool {
        match (first, second) {
            (Some(f), Some(s)) => {
                matches!(self.toks[f].kind, TokenKind::Ident(_))
                    && self.toks[s].kind == TokenKind::Colon
            }
            _ => false,
        }
    }

    /// Classify every `{...}` group: declaration / match / block /
    /// struct literal / empty. Keyword context decides the
    /// declaration and block kinds; the field-list pattern decides
    /// struct literals (§1.3, §1.6).
    fn classify_braces(&mut self) {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Pending {
            StructDecl,
            EnumDecl,
            Trait,
            Impl,
            Match,
            Block,
        }
        let mut pending: Option<(Pending, usize)> = None;
        let mut depth = 0usize;
        for i in 0..self.toks.len() {
            let k = self.toks[i].kind.clone();
            match k {
                TokenKind::KwStruct => pending = Some((Pending::StructDecl, depth)),
                TokenKind::KwEnum => pending = Some((Pending::EnumDecl, depth)),
                TokenKind::KwTrait => pending = Some((Pending::Trait, depth)),
                TokenKind::KwImpl => pending = Some((Pending::Impl, depth)),
                TokenKind::KwFn => pending = Some((Pending::Block, depth)),
                TokenKind::KwIf
                | TokenKind::KwWhile
                | TokenKind::KwFor
                | TokenKind::KwLoop
                | TokenKind::KwUnsafe
                | TokenKind::KwElse => pending = Some((Pending::Block, depth)),
                TokenKind::KwMatch => pending = Some((Pending::Match, depth)),
                TokenKind::Semi => {
                    if pending.map_or(false, |(_, d)| d == depth) {
                        pending = None;
                    }
                }
                TokenKind::LBrace => {
                    let close = self.groups[&i].closer;
                    let kind = if close == i + 1 {
                        GroupKind::Empty
                    } else {
                        // A `{` directly after its own keyword is a block
                        // used as a condition/scrutinee (`if { ... } { ... }`,
                        // `match { ... } { ... }`, `loop { ... }`): it is a
                        // block either way, and the pending expectation
                        // belongs to the block that follows it.
                        let directly_after_kw = i > 0
                            && matches!(
                                self.toks[i - 1].kind,
                                TokenKind::KwIf
                                    | TokenKind::KwWhile
                                    | TokenKind::KwFor
                                    | TokenKind::KwLoop
                                    | TokenKind::KwUnsafe
                                    | TokenKind::KwMatch
                                    | TokenKind::KwElse
                            );
                        let is_decl = matches!(
                            pending,
                            Some((Pending::StructDecl | Pending::EnumDecl | Pending::Trait | Pending::Impl, d))
                                if d == depth
                        );
                        if is_decl {
                            let k = match pending.unwrap().0 {
                                Pending::StructDecl => GroupKind::StructDecl,
                                Pending::EnumDecl => GroupKind::EnumDecl,
                                Pending::Trait => GroupKind::Trait,
                                Pending::Impl => GroupKind::Impl,
                                _ => unreachable!(),
                            };
                            pending = None;
                            k
                        } else if directly_after_kw {
                            GroupKind::Block
                        } else if self.prev_is_ident_or_gt(i)
                            && self.content_is_field_list(i, close)
                        {
                            // A struct literal: the pending expectation (if
                            // any) belongs to a later `{`, so keep it.
                            GroupKind::StructLit
                        } else if let Some((kind, d)) = pending {
                            if d == depth {
                                let k = match kind {
                                    Pending::Match => GroupKind::Match,
                                    _ => GroupKind::Block,
                                };
                                pending = None;
                                k
                            } else {
                                GroupKind::Block
                            }
                        } else if self.content_is_field_list(i, close) {
                            GroupKind::StructLit
                        } else {
                            GroupKind::Block
                        }
                    };
                    self.groups.get_mut(&i).unwrap().kind = kind;
                    depth += 1;
                }
                TokenKind::LParen | TokenKind::LBracket => depth += 1,
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    depth = depth.saturating_sub(1);
                    if pending.map_or(false, |(_, d)| d > depth) {
                        pending = None;
                    }
                }
                _ => {}
            }
        }
        // Parens and brackets are lists; braces were classified above.
        for (open, g) in self.groups.iter_mut() {
            if g.kind == GroupKind::Block {
                match self.toks[*open].kind {
                    TokenKind::LParen => g.kind = GroupKind::Paren,
                    TokenKind::LBracket => g.kind = GroupKind::Bracket,
                    _ => {}
                }
            }
        }
    }

    fn prev_is_ident_or_gt(&self, idx: usize) -> bool {
        if idx == 0 {
            return false;
        }
        matches!(
            self.toks[idx - 1].kind,
            TokenKind::Ident(_) | TokenKind::Gt | TokenKind::Shr
        )
    }

    /// Mark `-`, `*`, `&` tokens as unary or binary, from the
    /// previous non-comment token (§1.4).
    fn compute_unary(&mut self) {
        self.unary = vec![false; self.toks.len()];
        let mut prev_code: Option<usize> = None;
        for i in 0..self.toks.len() {
            match self.toks[i].kind {
                TokenKind::Minus | TokenKind::Star | TokenKind::Amp => {
                    self.unary[i] = match prev_code {
                        None => true,
                        Some(p) => !ends_operand(&self.toks[p].kind),
                    };
                    prev_code = Some(i);
                }
                TokenKind::LineComment(_) | TokenKind::BlockComment(_) => {}
                _ => prev_code = Some(i),
            }
        }
    }

    /// Decide for every `<`, `>` and `>>` whether it is generic
    /// punctuation or a comparison/shift (§1.4), and for every `[`
    /// whether it opens an array/slice type. Tracks a small
    /// "in a type" state: types start after `:`, `->`, `as`, `for`
    /// and `impl`, end at `=`, `;`, `=>` and `in`, and do not span
    /// blocks. Type parameters (`fn f<T>`, `struct S<T>`,
    /// `enum E<T>`) are generic by position.
    fn compute_angle_generic(&mut self) {
        #[derive(Clone)]
        struct Frame {
            in_type: bool,
            angle: usize,
            brace_kind: Option<GroupKind>,
        }
        let mut generic = vec![false; self.toks.len()];
        let mut bracket_type = vec![false; self.toks.len()];
        let mut angle_depth = vec![0usize; self.toks.len()];
        let mut stack = vec![Frame {
            in_type: false,
            angle: 0,
            brace_kind: None,
        }];
        for i in 0..self.toks.len() {
            // Depth before this token's own effect: a comma inside
            // `HashMap<String, Vec<i32>>` is at depth 1, the
            // parameter list's own commas are at depth 0 (F2).
            angle_depth[i] = stack.last().unwrap().angle;
            match self.toks[i].kind {
                TokenKind::LParen => {
                    let inh = stack.last().unwrap().in_type;
                    stack.push(Frame {
                        in_type: inh,
                        angle: 0,
                        brace_kind: None,
                    });
                }
                TokenKind::LBracket => {
                    let inh = stack.last().unwrap().in_type;
                    bracket_type[i] = inh;
                    stack.push(Frame {
                        in_type: inh,
                        angle: 0,
                        brace_kind: None,
                    });
                }
                TokenKind::LBrace => {
                    // A type never spans a block.
                    stack.last_mut().unwrap().in_type = false;
                    let gk = self.groups.get(&i).map(|g| g.kind);
                    let in_ty = matches!(
                        gk,
                        Some(GroupKind::StructDecl)
                            | Some(GroupKind::EnumDecl)
                            | Some(GroupKind::Trait)
                    );
                    stack.push(Frame {
                        in_type: in_ty,
                        angle: 0,
                        brace_kind: gk,
                    });
                }
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    stack.pop();
                }
                TokenKind::Colon => {
                    // `:` inside a struct literal is a field colon,
                    // not a type annotation.
                    let top = stack.last_mut().unwrap();
                    if top.brace_kind != Some(GroupKind::StructLit) {
                        top.in_type = true;
                    }
                }
                TokenKind::Arrow | TokenKind::KwAs | TokenKind::KwImpl | TokenKind::KwFor => {
                    stack.last_mut().unwrap().in_type = true;
                }
                TokenKind::KwIn | TokenKind::FatArrow | TokenKind::Semi => {
                    stack.last_mut().unwrap().in_type = false;
                }
                TokenKind::Eq => {
                    // `..=` is not an assignment.
                    if !(i > 0 && self.toks[i - 1].kind == TokenKind::DotDot) {
                        stack.last_mut().unwrap().in_type = false;
                    }
                }
                TokenKind::Lt => {
                    let mut is_generic = stack.last().unwrap().in_type;
                    if !is_generic && i >= 2 {
                        if matches!(self.toks[i - 1].kind, TokenKind::Ident(_))
                            && matches!(
                                self.toks[i - 2].kind,
                                TokenKind::KwFn | TokenKind::KwStruct | TokenKind::KwEnum
                            )
                        {
                            is_generic = true;
                        }
                    }
                    if is_generic {
                        generic[i] = true;
                        let top = stack.last_mut().unwrap();
                        top.angle += 1;
                        top.in_type = true;
                    }
                }
                TokenKind::Gt => {
                    let top = stack.last_mut().unwrap();
                    if top.angle > 0 {
                        generic[i] = true;
                        top.angle -= 1;
                    }
                }
                TokenKind::Shr => {
                    // `>>` closing nested generics (`Vec<Vec<i32>>`).
                    let top = stack.last_mut().unwrap();
                    if top.in_type && top.angle > 0 {
                        generic[i] = true;
                        top.angle = top.angle.saturating_sub(2);
                    }
                }
                _ => {}
            }
        }
        self.angle_generic = generic;
        self.angle_depth = angle_depth;
        self.bracket_type = bracket_type;
    }

    /// Index of the nearest non-comment token before `idx`, if any.
    fn prev_non_comment(&self, idx: usize) -> Option<usize> {
        let mut j = idx;
        while j > 0 {
            j -= 1;
            if !self.is_comment(j) {
                return Some(j);
            }
        }
        None
    }

    /// Does the group `(open, close)` contain `kind` at its own
    /// depth (not inside a nested group)? Comments are skipped.
    fn has_top_level(&self, open: usize, close: usize, kind: &TokenKind) -> bool {
        let mut depth = 0usize;
        let mut i = open + 1;
        while i < close {
            match &self.toks[i].kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    depth = depth.saturating_sub(1)
                }
                k if depth == 0 && k == kind => return true,
                _ => {}
            }
            i += 1;
        }
        false
    }

    /// Is the `(...)` group at `open` a list (call args, params,
    /// tuple) rather than a parenthesised expression? A list has a
    /// top-level comma, or follows a value / a generic close / a
    /// macro `!`. A grouped expression (`(a + b)`, `if (x)`,
    /// `return (y)`) has neither — and must never gain a trailing
    /// comma: `(a + b,)` would be a 1-tuple, a different value.
    fn paren_is_list(&self, open: usize) -> bool {
        let close = self.groups[&open].closer;
        if close == open + 1 {
            return false; // `()` — a unit value, nothing to break.
        }
        if self.has_top_level(open, close, &TokenKind::Comma) {
            return true;
        }
        match self.prev_non_comment(open) {
            Some(p) => match &self.toks[p].kind {
                TokenKind::Ident(_)
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::RBrace
                | TokenKind::Int(_)
                | TokenKind::Float(_)
                | TokenKind::Str(_)
                | TokenKind::Char(_)
                | TokenKind::KwTrue
                | TokenKind::KwFalse
                | TokenKind::Question => true,
                // `fn id<T>(x: T)` — a generic close before `(`.
                TokenKind::Gt | TokenKind::Shr if self.angle_generic[p] => true,
                // A macro call: `println!(...)` — `!` after a name.
                // `!(x)` is a negation, not a call: the `!` there
                // follows an operator or a keyword, not an ident.
                TokenKind::Not => match self.prev_non_comment(p) {
                    Some(q) => matches!(self.toks[q].kind, TokenKind::Ident(_)),
                    None => false,
                },
                _ => false,
            },
            None => false,
        }
    }

    /// Is the `[...]` group at `open` an array literal rather than
    /// an array/slice type (`[i32]`, `[i32; 3]`) or an index
    /// (`a[i]`)? Types and indexes must never gain a trailing
    /// comma: `[i32; 3,]` and `a[i,]` do not parse.
    fn bracket_is_list(&self, open: usize) -> bool {
        if self.bracket_type[open] {
            return false;
        }
        let close = self.groups[&open].closer;
        if self.has_top_level(open, close, &TokenKind::Semi) {
            return false; // `[T; N]` — an array type.
        }
        match self.prev_non_comment(open) {
            Some(p) => !matches!(
                &self.toks[p].kind,
                TokenKind::Ident(_)
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
                    | TokenKind::Int(_)
                    | TokenKind::Float(_)
                    | TokenKind::Str(_)
                    | TokenKind::Char(_)
                    | TokenKind::KwTrue
                    | TokenKind::KwFalse
                    | TokenKind::Question
            ),
            None => true,
        }
    }

    /// Is the `(...)` / `[...]` group at `open` a list? Other
    /// group kinds (struct literals, declarations, match arms) are
    /// lists by construction. Only lists break by width and take a
    /// trailing comma (§1.5, §1.6).
    fn is_list_group(&self, open: usize) -> bool {
        match self.groups[&open].kind {
            GroupKind::Paren => self.paren_is_list(open),
            GroupKind::Bracket => self.bracket_is_list(open),
            _ => true,
        }
    }

    /// Decide which groups are forced multi-line (§1.3, §1.5, §1.6)
    /// and render the single-line form of the rest (§1.5). Also
    /// records where a trailing comma must be inserted (§1.6).
    /// Groups are processed smallest-first so a child is decided
    /// before its parent.
    fn compute_broken(&mut self) {
        let mut opens: Vec<usize> = self.groups.keys().copied().collect();
        opens.sort_by_key(|o| self.groups[o].closer - o);
        for open in opens {
            let close = self.groups[&open].closer;
            let kind = self.groups[&open].kind;
            let is_empty = close == open + 1;
            let mut has_line_comment = false;
            let mut has_multiline_block_comment = false;
            for i in open + 1..close {
                match &self.toks[i].kind {
                    TokenKind::LineComment(_) => has_line_comment = true,
                    TokenKind::BlockComment(t) if t.contains('\n') => {
                        has_multiline_block_comment = true
                    }
                    _ => {}
                }
            }
            let input_multiline = self.toks[open].line != self.toks[close].line;
            let child_broken = self
                .children
                .get(&open)
                .map_or(false, |cs| cs.iter().any(|c| self.groups[c].broken));
            // A parenthesised expression, an index or an array/slice
            // type is not a list, and it never breaks by width
            // (§1.5): a child breaking inside it must not force it
            // to break. In pass 1 the child may break only at emit
            // time (by width), leaving the group single-line; in
            // pass 2 the group then spans several input lines, and
            // `input_multiline` / `child_broken` would force it
            // broken — a different layout, so not idempotent
            // (§1.10). Only a comment inside forces such a group.
            // A list is different: if a child breaks by width, the
            // parent's own single-line form is at least as wide, so
            // the parent breaks by width in pass 1 too, and pass 2
            // agrees.
            let is_list = match kind {
                GroupKind::Paren | GroupKind::Bracket => self.is_list_group(open),
                _ => true,
            };
            let broken = match kind {
                GroupKind::Empty => false,
                GroupKind::Block
                | GroupKind::Trait
                | GroupKind::Impl
                | GroupKind::Match
                | GroupKind::StructDecl
                | GroupKind::EnumDecl => !is_empty,
                GroupKind::Paren | GroupKind::Bracket | GroupKind::StructLit => {
                    !is_empty
                        && (has_line_comment
                            || has_multiline_block_comment
                            || (is_list && (input_multiline || child_broken)))
                }
            };
            self.groups.get_mut(&open).unwrap().broken = broken;
            if matches!(
                kind,
                GroupKind::Paren | GroupKind::Bracket | GroupKind::StructLit
            ) && !broken
            {
                if let Some(text) = self.render_oneline(open, close + 1) {
                    self.oneline.insert(open, text);
                }
            }
            // Trailing comma for a multi-line list (§1.6).
            if broken {
                self.record_trailing_comma(open);
            }
        }
    }

    /// Record a trailing comma after the last non-comment token
    /// inside a multi-line list (§1.6). No-op when the last token
    /// is already a comma, the group is empty, or the group is not
    /// a list kind. Idempotent: safe to call again at emit time for
    /// a group that only becomes multi-line by the width rule.
    fn record_trailing_comma(&mut self, open: usize) {
        let (close, kind) = {
            let g = &self.groups[&open];
            (g.closer, g.kind)
        };
        if !matches!(
            kind,
            GroupKind::Paren
                | GroupKind::Bracket
                | GroupKind::StructLit
                | GroupKind::StructDecl
                | GroupKind::EnumDecl
                | GroupKind::Match
        ) {
            return;
        }
        // A parenthesised expression, an index or an array/slice
        // type never takes a trailing comma (§1.6).
        if matches!(kind, GroupKind::Paren | GroupKind::Bracket) && !self.is_list_group(open) {
            return;
        }
        let mut j = close;
        while j > open + 1 {
            j -= 1;
            if self.is_comment(j) {
                continue;
            }
            if self.toks[j].kind != TokenKind::Comma {
                self.trailing_comma_after.insert(j, ());
            }
            break;
        }
    }

    /// Render tokens `[start, end)` on one line, or `None` when the
    /// range cannot sit on one line (it holds a line comment, a
    /// multi-line block comment, or a group that is multi-line).
    /// Used for the width decision (§1.5) and the tail measurement.
    fn render_oneline(&self, start: usize, end: usize) -> Option<String> {
        let mut out = String::new();
        let mut i = start;
        while i < end {
            if i > start {
                let sp = self.space_before(i);
                out.push_str(&" ".repeat(sp));
            }
            match self.toks[i].kind.clone() {
                TokenKind::LineComment(_) => return None,
                TokenKind::BlockComment(ref text) => {
                    if text.contains('\n') {
                        return None;
                    }
                    out.push_str("/*");
                    out.push_str(text);
                    out.push_str("*/");
                    i += 1;
                }
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                    let g = self.groups.get(&i)?;
                    if g.broken {
                        return None;
                    }
                    match g.kind {
                        GroupKind::Empty => {
                            out.push_str("{}");
                            i = g.closer + 1;
                        }
                        GroupKind::Paren | GroupKind::Bracket | GroupKind::StructLit => {
                            out.push_str(self.opener_text(&self.toks[i].kind));
                            let inner = self.render_oneline(i + 1, g.closer)?;
                            if g.kind == GroupKind::StructLit && !inner.is_empty() {
                                out.push(' ');
                            }
                            out.push_str(&inner);
                            if g.kind == GroupKind::StructLit && !inner.is_empty() {
                                out.push(' ');
                            }
                            out.push_str(self.closer_text_for(g.kind));
                            i = g.closer + 1;
                        }
                        _ => return None,
                    }
                }
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    out.push_str(self.closer_text(&self.toks[i].kind));
                    i += 1;
                }
                TokenKind::DotDot => {
                    if i + 1 < end && self.toks[i + 1].kind == TokenKind::Eq {
                        out.push_str("..=");
                        i += 2;
                    } else {
                        out.push_str("..");
                        i += 1;
                    }
                }
                _ => {
                    out.push_str(&self.token_text(i));
                    i += 1;
                }
            }
        }
        Some(out)
    }

    /// Length of the rest of the current statement after `after_idx`,
    /// rendered on one line, or `None` when it cannot be rendered
    /// single-line (it holds a multi-line group or a line comment).
    /// The tail ends at the next `;`, `,`, `{` or `}` at the same
    /// nesting level — the tokens that would follow the group on its
    /// output line, e.g. ` -> i32 {` after a parameter list.
    fn tail_len(&self, after_idx: usize) -> Option<usize> {
        let mut depth = 0i32;
        let mut j = after_idx;
        while j < self.toks.len() {
            let k = &self.toks[j].kind;
            if depth == 0 {
                match k {
                    TokenKind::Semi
                    | TokenKind::Comma
                    | TokenKind::LBrace
                    | TokenKind::RBrace => break,
                    TokenKind::LParen | TokenKind::LBracket => depth += 1,
                    _ => {}
                }
            } else {
                match k {
                    TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                        depth += 1
                    }
                    TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                        depth -= 1
                    }
                    _ => {}
                }
            }
            j += 1;
        }
        let text = self.render_oneline(after_idx, j)?;
        Some(text.chars().count())
    }

    // ---------- token text ----------

    fn opener_text(&self, k: &TokenKind) -> &'static str {
        match k {
            TokenKind::LParen => "(",
            TokenKind::LBracket => "[",
            TokenKind::LBrace => "{",
            _ => unreachable!(),
        }
    }

    fn closer_text(&self, k: &TokenKind) -> &'static str {
        match k {
            TokenKind::RParen => ")",
            TokenKind::RBracket => "]",
            TokenKind::RBrace => "}",
            _ => unreachable!(),
        }
    }

    fn closer_text_for(&self, kind: GroupKind) -> &'static str {
        match kind {
            GroupKind::Paren => ")",
            GroupKind::Bracket => "]",
            GroupKind::StructLit => "}",
            _ => unreachable!(),
        }
    }

    /// The original spelling of the token at `idx`. String and char
    /// literals are sliced from the source text (§1.9): the lexer
    /// stores decoded values, and re-printing those would change
    /// escapes. Every other token kind has a fixed spelling.
    fn token_text(&self, idx: usize) -> String {
        match &self.toks[idx].kind {
            TokenKind::Ident(s) | TokenKind::Int(s) | TokenKind::Float(s) => s.clone(),
            TokenKind::Str(_) => self.raw_literal(idx, b'"'),
            TokenKind::Char(_) => self.raw_literal(idx, b'\''),
            TokenKind::LineComment(t) => format!("//{t}"),
            TokenKind::BlockComment(t) => format!("/*{t}*/"),
            k => kind_text(k).to_string(),
        }
    }

    /// Slice a string/char literal's raw source spelling (including
    /// quotes and escapes) from its line/col. Falls back to a
    /// re-encoded literal if the slice does not scan (never happens
    /// for lexer output; the fallback keeps the formatter total).
    fn raw_literal(&self, idx: usize, quote: u8) -> String {
        let tok = &self.toks[idx];
        let start = self.line_starts[tok.line - 1] + (tok.col - 1);
        let mut j = start;
        if self.chars.get(j).map(|c| *c as u32) != Some(quote as u32) {
            return self.reencoded_literal(idx, quote);
        }
        j += 1;
        while j < self.chars.len() {
            let c = self.chars[j];
            if c == '\\' {
                j += 2;
                continue;
            }
            if c as u32 == quote as u32 {
                j += 1;
                return self.chars[start..j].iter().collect();
            }
            if c == '\n' {
                break;
            }
            j += 1;
        }
        self.reencoded_literal(idx, quote)
    }

    fn reencoded_literal(&self, idx: usize, quote: u8) -> String {
        match &self.toks[idx].kind {
            TokenKind::Str(s) => {
                let mut out = String::from("\"");
                for c in s.chars() {
                    match c {
                        '\n' => out.push_str("\\n"),
                        '\t' => out.push_str("\\t"),
                        '\r' => out.push_str("\\r"),
                        '\\' => out.push_str("\\\\"),
                        '"' => out.push_str("\\\""),
                        '\0' => out.push_str("\\0"),
                        c => out.push(c),
                    }
                }
                out.push('"');
                out
            }
            TokenKind::Char(c) => {
                let inner = match c {
                    '\n' => "\\n".to_string(),
                    '\t' => "\\t".to_string(),
                    '\r' => "\\r".to_string(),
                    '\\' => "\\\\".to_string(),
                    '\'' => "\\'".to_string(),
                    '\0' => "\\0".to_string(),
                    c => c.to_string(),
                };
                let _ = quote;
                format!("'{inner}'")
            }
            _ => unreachable!(),
        }
    }

    // ---------- spacing (§1.4) ----------

    /// Spaces before the token at `idx` (0 or 1). Consults the
    /// previous token (and, for unary operators, the one before
    /// that) — never the token after, except for the `..=` pair.
    fn space_before(&self, idx: usize) -> usize {
        if idx == 0 {
            return 0;
        }
        let prev = idx - 1;
        let pk = &self.toks[prev].kind;
        let ck = &self.toks[idx].kind;
        // A block comment acts like an operand for spacing: one
        // space on each side, except against punctuation that takes
        // no space before it, and except right after `(`/`[`.
        if matches!(pk, TokenKind::BlockComment(_)) {
            return match ck {
                TokenKind::Comma
                | TokenKind::Semi
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::Dot
                | TokenKind::DotDot
                | TokenKind::ColonColon
                | TokenKind::Question => 0,
                TokenKind::RBrace => {
                    let open = self.opener_of_closer[&idx];
                    if self.groups[&open].kind == GroupKind::StructLit {
                        1
                    } else {
                        0
                    }
                }
                _ => 1,
            };
        }
        if matches!(ck, TokenKind::BlockComment(_)) {
            return match pk {
                TokenKind::LParen | TokenKind::LBracket => 0,
                _ => 1,
            };
        }
        // No space before these.
        match ck {
            TokenKind::Comma
            | TokenKind::Semi
            | TokenKind::Colon
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::Dot
            | TokenKind::DotDot
            | TokenKind::ColonColon
            | TokenKind::Question => return 0,
            TokenKind::RBrace => {
                let open = self.opener_of_closer[&idx];
                if self.groups[&open].kind == GroupKind::StructLit {
                    return 1;
                }
                return 0;
            }
            _ => {}
        }
        // No space after these — except `!` after `!`: `! !x`
        // must not collapse to `!!x` (F1).
        match pk {
            TokenKind::LParen
            | TokenKind::LBracket
            | TokenKind::Dot
            | TokenKind::DotDot
            | TokenKind::ColonColon => return 0,
            TokenKind::Not => {
                if *ck == TokenKind::Not {
                    return 1;
                }
                return 0;
            }
            _ => {}
        }
        // `..=`: no space after the `=` that follows `..`.
        if *pk == TokenKind::Eq && prev > 0 && self.toks[prev - 1].kind == TokenKind::DotDot {
            return 0;
        }
        // No space after a unary operator (`-x`, `*p`, `&x`).
        // Except `& &x`: a space keeps the two `&` from lexing as `&&`.
        // And except a unary operator followed by the same one:
        // `- -x` must not collapse to `--x`, `* *p` not to `**p`
        // (F1) — they still parse, but they read as operators
        // Ferra does not have.
        if matches!(pk, TokenKind::Minus | TokenKind::Star | TokenKind::Amp) && self.unary[prev] {
            if *pk == TokenKind::Amp && *ck == TokenKind::Amp {
                return 1;
            }
            if (*pk == TokenKind::Minus && *ck == TokenKind::Minus)
                || (*pk == TokenKind::Star && *ck == TokenKind::Star)
            {
                return 1;
            }
            return 0;
        }
        // `{`: one space inside a single-line struct literal.
        if *pk == TokenKind::LBrace {
            if self.groups[&prev].kind == GroupKind::StructLit {
                return 1;
            }
            return 0;
        }
        // `<` / `>` / `>>`: generic punctuation takes no space.
        if matches!(ck, TokenKind::Lt | TokenKind::Gt | TokenKind::Shr) && self.angle_generic[idx]
        {
            return 0;
        }
        // No space *after* a generic `<` / `>` / `>>`, but only
        // before a token that continues the type or path. Anything
        // else falls through to its own rule — in particular `=`
        // after `>`: `Vec<i32> = ...` must keep its space, or the
        // pair re-lexes as the `>=` operator and the file stops
        // parsing.
        if matches!(pk, TokenKind::Lt | TokenKind::Gt | TokenKind::Shr)
            && self.angle_generic[prev]
            && matches!(
                ck,
                TokenKind::Ident(_)
                    | TokenKind::Lt
                    | TokenKind::Gt
                    | TokenKind::Shr
                    | TokenKind::Comma
                    | TokenKind::ColonColon
                    | TokenKind::LBracket
                    | TokenKind::RBracket
                    | TokenKind::LParen
                    | TokenKind::RParen
            )
        {
            return 0;
        }
        // `(` after a name or a closer: `f(x)`, `v[0](...)` — no space.
        // v4.11: also after `fn` in a `fn(T) -> R` type (a
        // function declaration always has a name between).
        if *ck == TokenKind::LParen {
            if matches!(
                pk,
                TokenKind::KwFn
                    | TokenKind::Ident(_)
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
                    | TokenKind::Int(_)
                    | TokenKind::Float(_)
                    | TokenKind::Str(_)
                    | TokenKind::Char(_)
                    | TokenKind::KwTrue
                    | TokenKind::KwFalse
                    | TokenKind::Question
            ) {
                return 0;
            }
            return 1;
        }
        // `[` after a value: `v[0]`, `f()[0]` — no space.
        // v4.3.1: also after `#` in a cfg attribute: `#[cfg(...)]`.
        if *ck == TokenKind::LBracket {
            if matches!(
                pk,
                TokenKind::Hash
                    | TokenKind::Ident(_)
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
                    | TokenKind::Int(_)
                    | TokenKind::Float(_)
                    | TokenKind::Str(_)
                    | TokenKind::Char(_)
                    | TokenKind::KwTrue
                    | TokenKind::KwFalse
                    | TokenKind::Question
            ) {
                return 0;
            }
            return 1;
        }
        // `{` after a header or a value: one space, except after `(`/`[`.
        if *ck == TokenKind::LBrace {
            if matches!(pk, TokenKind::LParen | TokenKind::LBracket) {
                return 0;
            }
            return 1;
        }
        // `!` after an identifier is a macro bang: `println!(...)`.
        if *ck == TokenKind::Not && matches!(pk, TokenKind::Ident(_)) {
            return 0;
        }
        // Everything else: one space.
        1
    }

    /// Would this list group break because its one-line form (plus
    /// the rest of its statement) exceeds the width limit (§1.5)?
    /// `cur_col` is the column the opener will be emitted at.
    fn broken_by_width(&self, opener: usize, cur_col: usize) -> bool {
        let g = &self.groups[&opener];
        if g.broken {
            return true;
        }
        // A parenthesised expression, an index or an array/slice
        // type is not a list: it never breaks by width (§1.5) —
        // like a long binary expression, it stays on one line.
        if matches!(g.kind, GroupKind::Paren | GroupKind::Bracket)
            && !self.is_list_group(opener)
        {
            return false;
        }
        let Some(text) = self.oneline.get(&opener) else {
            return true;
        };
        let tail = self.tail_len(g.closer + 1).unwrap_or(0);
        cur_col + text.chars().count() + tail > self.max_width
    }

    /// Column the opener at `idx` will be emitted at (current
    /// column plus the space before it, if any).
    fn opener_col(&self, idx: usize) -> usize {
        let base = self.cur.chars().count();
        if self.cur_blank() {
            base
        } else {
            base + self.space_before(idx)
        }
    }

    // ---------- emission ----------

    fn run(&mut self) -> String {
        let mut i = 0;
        while i < self.toks.len() {
            let idx = i;
            match self.toks[idx].kind.clone() {
                TokenKind::LineComment(text) => {
                    self.emit_line_comment(idx, &text);
                    i += 1;
                }
                TokenKind::BlockComment(text) => {
                    self.emit_block_comment(idx, &text);
                    i += 1;
                }
                TokenKind::LBrace => {
                    let g = self.groups[&idx];
                    if g.kind == GroupKind::Empty {
                        // `{}` exactly (§1.3). The item ends here if
                        // this empty block is a top-level item body.
                        if self.stack.is_empty() {
                            if let Some(kind) = self.pending_item {
                                if matches!(
                                    kind,
                                    TopItem::Fn
                                        | TopItem::Struct
                                        | TopItem::Enum
                                        | TopItem::Impl
                                        | TopItem::Trait
                                ) {
                                    self.prev_top_item = Some(kind);
                                    self.pending_item = None;
                                    self.emit_spaced_text(idx, "{}");
                                    self.set_prev(g.closer);
                                    // End the item's line: the next
                                    // item starts on a new line (§1.7).
                                    self.newline_deferred(g.closer + 1);
                                    i = g.closer + 1;
                                    continue;
                                }
                            }
                        }
                        self.emit_spaced_text(idx, "{}");
                        self.set_prev(g.closer);
                        i = g.closer + 1;
                    } else {
                        self.emit_open_brace(idx, &g);
                        i += 1;
                    }
                }
                TokenKind::RBrace => {
                    self.emit_close_brace(idx);
                    i += 1;
                }
                TokenKind::LParen | TokenKind::LBracket => {
                    self.emit_open_list(idx);
                    i += 1;
                }
                TokenKind::RParen | TokenKind::RBracket => {
                    self.emit_close_list(idx);
                    i += 1;
                }
                TokenKind::Semi => {
                    self.emit_semi(idx);
                    i += 1;
                }
                TokenKind::Comma => {
                    self.emit_comma(idx);
                    i += 1;
                }
                TokenKind::DotDot => {
                    if idx + 1 < self.toks.len()
                        && self.toks[idx + 1].kind == TokenKind::Eq
                    {
                        self.emit_spaced_text(idx, "..=");
                        self.set_prev(idx + 1);
                        i += 2;
                    } else {
                        self.emit_spaced(idx);
                        i += 1;
                    }
                }
                _ => {
                    if self.stack.is_empty() {
                        self.note_item_start(idx);
                    }
                    self.emit_spaced(idx);
                    i += 1;
                }
            }
        }
        let last = self.cur.trim_end().to_string();
        if !last.trim().is_empty() {
            self.lines.push(last);
        }
        if self.lines.is_empty() {
            String::new()
        } else {
            self.lines.join("\n") + "\n"
        }
    }

    fn cur_indent(&self) -> usize {
        self.stack
            .iter()
            .filter(|o| self.groups[o].broken)
            .count()
    }

    fn indent_str(&self) -> String {
        "    ".repeat(self.cur_indent())
    }

    fn cur_blank(&self) -> bool {
        self.cur.trim().is_empty()
    }

    /// End the current line and start a new one at the current
    /// indent, inserting `blanks_before(next)` blank lines first.
    /// A no-op when the current line holds nothing yet (e.g. right
    /// after another newline): blank lines are never doubled.
    fn newline(&mut self, next: Option<usize>) {
        let content = self.cur.trim_end().to_string();
        if content.trim().is_empty() {
            self.cur = self.indent_str();
            return;
        }
        self.lines.push(content);
        self.cur = self.indent_str();
        if let Some(n) = next {
            let b = self.blanks_before(n);
            for _ in 0..b {
                self.lines.push(String::new());
            }
        }
    }

    /// Like `newline`, but defers to a trailing `//` comment: the
    /// comment stays on this line and newlines after itself.
    fn newline_deferred(&mut self, next_idx: usize) {
        if self.next_is_same_line_comment(next_idx) {
            return;
        }
        self.newline(Some(next_idx));
    }

    /// Is the token at `next_idx` a comment on the same input line
    /// as the last emitted token?
    fn next_is_same_line_comment(&self, next_idx: usize) -> bool {
        if next_idx >= self.toks.len() {
            return false;
        }
        if !self.is_comment(next_idx) {
            return false;
        }
        match self.prev_idx {
            Some(p) => self.toks[next_idx].line == self.end_line[p],
            None => false,
        }
    }

    /// Append text to the current line. A multi-line block comment
    /// carries its own newlines: completed lines are pushed as-is
    /// (their inner lines keep their original indentation, §1.8)
    /// and the last segment stays as the current line.
    fn append_text(&mut self, text: &str) {
        if !text.contains('\n') {
            self.cur.push_str(text);
            return;
        }
        let mut parts = text.split('\n');
        let first = parts.next().unwrap();
        self.cur.push_str(first);
        for part in parts {
            let line = std::mem::take(&mut self.cur);
            self.lines.push(line);
            self.cur = part.to_string();
        }
    }

    /// Record a token as the previously emitted one, inserting a
    /// trailing comma first when this token ends the last item of a
    /// multi-line list (§1.6).
    fn set_prev(&mut self, idx: usize) {
        if self.trailing_comma_after.contains_key(&idx) {
            self.cur.push(',');
        }
        self.prev_idx = Some(idx);
    }

    /// Emit a token with the spacing §1.4 requires before it.
    fn emit_spaced(&mut self, idx: usize) {
        if !self.cur_blank() {
            let sp = self.space_before(idx);
            for _ in 0..sp {
                self.cur.push(' ');
            }
        }
        let text = self.token_text(idx);
        self.append_text(&text);
        self.set_prev(idx);
    }

    /// Emit fixed text (for `{}` and `..=`) with the spacing the
    /// token at `idx` requires before it.
    fn emit_spaced_text(&mut self, idx: usize, text: &str) {
        if !self.cur_blank() {
            let sp = self.space_before(idx);
            for _ in 0..sp {
                self.cur.push(' ');
            }
        }
        self.append_text(text);
    }

    fn emit_open_brace(&mut self, idx: usize, g: &Group) {
        // A top-level item's own brace: remember its kind so the
        // item's end can set the blank-line state. `mod`/`const`
        // have no brace; their `;` ends them instead.
        if self.stack.is_empty() {
            if let Some(kind) = self.pending_item {
                if matches!(
                    kind,
                    TopItem::Fn | TopItem::Struct | TopItem::Enum | TopItem::Impl | TopItem::Trait
                ) {
                    self.item_brace.insert(idx, kind);
                    self.pending_item = None;
                }
            }
        }
        let broken = match g.kind {
            GroupKind::StructLit => self.broken_by_width(idx, self.opener_col(idx)),
            _ => g.broken,
        };
        if broken {
            // Record a width-broken group so the `,` and closer
            // handlers treat it as multi-line (§1.5), and give it
            // its trailing comma (§1.6).
            self.groups.get_mut(&idx).unwrap().broken = true;
            self.record_trailing_comma(idx);
        }
        self.emit_spaced(idx);
        self.stack.push(idx);
        if broken {
            self.newline_deferred(idx + 1);
        }
    }

    fn emit_close_brace(&mut self, idx: usize) {
        let open = self.opener_of_closer[&idx];
        let g = self.groups[&open];
        self.pop_to(open);
        if g.broken {
            self.newline(Some(idx));
            self.append_text("}");
            self.set_prev(idx);
            if self.stack.is_empty() {
                if let Some(kind) = self.item_brace.remove(&open) {
                    self.prev_top_item = Some(kind);
                }
            }
            // Newline after `}` unless the next token continues on
            // this line (`} else {`, `},`, `};`, `} + 1`, ...) or a
            // comment on this line takes the newline with it.
            let next = idx + 1;
            if next < self.toks.len()
                && !self.next_is_same_line_comment(next)
                && !self.continues_after_rbrace(next)
            {
                self.newline(Some(next));
            }
        } else {
            // Single-line struct literal: one space inside (`{ x: 1 }`).
            if !self.cur_blank() {
                self.cur.push(' ');
            }
            self.append_text("}");
            self.set_prev(idx);
        }
    }

    /// Does the token after a `}` continue the same line?
    fn continues_after_rbrace(&self, next_idx: usize) -> bool {
        matches!(
            self.toks[next_idx].kind,
            TokenKind::KwElse
                | TokenKind::Comma
                | TokenKind::Semi
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::Dot
                | TokenKind::Question
                | TokenKind::KwAs
                | TokenKind::LBracket
                | TokenKind::LParen
                | TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Percent
                | TokenKind::EqEq
                | TokenKind::NotEq
                | TokenKind::Lt
                | TokenKind::LtEq
                | TokenKind::Gt
                | TokenKind::GtEq
                | TokenKind::AndAnd
                | TokenKind::OrOr
                | TokenKind::Amp
                | TokenKind::Pipe
                | TokenKind::Caret
                | TokenKind::Shl
                | TokenKind::Shr
        )
    }

    fn emit_open_list(&mut self, idx: usize) {
        let broken = self.broken_by_width(idx, self.opener_col(idx));
        if broken {
            // Record a width-broken group so the `,` and closer
            // handlers treat it as multi-line (§1.5), and give it
            // its trailing comma (§1.6).
            self.groups.get_mut(&idx).unwrap().broken = true;
            self.record_trailing_comma(idx);
        }
        self.emit_spaced(idx);
        self.stack.push(idx);
        if broken {
            self.newline_deferred(idx + 1);
        }
    }

    fn emit_close_list(&mut self, idx: usize) {
        let open = self.opener_of_closer[&idx];
        let g = self.groups[&open];
        self.pop_to(open);
        if g.broken {
            self.newline(Some(idx));
            self.append_text(self.closer_text(&self.toks[idx].kind));
            self.set_prev(idx);
        } else {
            self.emit_spaced(idx);
        }
        // v4.3.1: a cfg attribute (`#[cfg(...)]`) sits on its own
        // line directly above its item (§5.3 of V4.3.1).
        if self.stack.is_empty() && self.is_cfg_close(idx) {
            self.newline_deferred(idx + 1);
        }
    }

    /// Is token `idx` the `]` closing a `#[cfg(...)]` attribute?
    fn is_cfg_close(&self, idx: usize) -> bool {
        if self.toks[idx].kind != TokenKind::RBracket {
            return false;
        }
        match self.opener_of_closer.get(&idx) {
            Some(&open) => {
                open > 0 && self.toks[open - 1].kind == TokenKind::Hash
            }
            None => false,
        }
    }

    fn pop_to(&mut self, open: usize) {
        while let Some(&top) = self.stack.last() {
            self.stack.pop();
            if top == open {
                break;
            }
        }
    }

    fn emit_semi(&mut self, idx: usize) {
        self.emit_spaced(idx);
        // `;` inside parens/brackets is an array-type separator
        // (`[i32; 3]`), not a statement end: no newline.
        let in_list = match self.stack.last() {
            Some(&open) => matches!(
                self.groups[&open].kind,
                GroupKind::Paren | GroupKind::Bracket
            ),
            None => false,
        };
        if in_list {
            return;
        }
        if self.stack.is_empty() {
            if let Some(kind) = self.pending_item.take() {
                self.prev_top_item = Some(kind);
            }
        }
        self.newline_deferred(idx + 1);
    }

    fn emit_comma(&mut self, idx: usize) {
        // A trailing comma in a single-line list is removed (§1.6).
        if let Some(&open) = self.stack.last() {
            let g = &self.groups[&open];
            if !g.broken
                && matches!(
                    g.kind,
                    GroupKind::Paren | GroupKind::Bracket | GroupKind::StructLit
                )
            {
                let mut j = idx + 1;
                while j < self.toks.len() && self.is_comment(j) {
                    j += 1;
                }
                if j == g.closer {
                    return;
                }
            }
        }
        self.emit_spaced(idx);
        if let Some(&open) = self.stack.last() {
            let g = &self.groups[&open];
            // A comma ends an item only at the broken group's own
            // level: a comma nested inside `<...>` (a generic
            // argument, F2) or inside a nested group never breaks
            // the enclosing list — the list breaks between its own
            // items, never inside one item's type.
            let top_level = self.angle_depth[idx] == self.angle_depth[open];
            if top_level
                && g.broken
                && matches!(
                    g.kind,
                    GroupKind::Paren
                        | GroupKind::Bracket
                        | GroupKind::StructLit
                        | GroupKind::StructDecl
                        | GroupKind::EnumDecl
                        | GroupKind::Match
                )
            {
                self.newline_deferred(idx + 1);
            }
        }
    }

    fn emit_line_comment(&mut self, idx: usize, text: &str) {
        let trailing = match self.prev_idx {
            Some(p) => self.toks[idx].line == self.end_line[p],
            None => false,
        };
        if trailing && !self.cur_blank() {
            self.cur.push(' ');
        }
        self.append_text("//");
        self.append_text(text);
        self.prev_idx = Some(idx);
        self.newline(Some(idx + 1));
    }

    fn emit_block_comment(&mut self, idx: usize, text: &str) {
        let starts_line = self.cur_blank();
        if !starts_line {
            let sp = match self.prev_idx {
                Some(p) => match self.toks[p].kind {
                    TokenKind::LParen | TokenKind::LBracket => 0,
                    _ => 1,
                },
                None => 0,
            };
            for _ in 0..sp {
                self.cur.push(' ');
            }
        }
        // A block comment that starts a line is re-indented: its
        // first line moves to the current indent, and the inner
        // lines keep their original *relative* indentation (§1.8),
        // so they shift by the same delta as the first line.
        let text = if starts_line && text.contains('\n') {
            let old_indent = self.toks[idx].col - 1;
            let new_indent = self.cur_indent() * 4;
            reindent_comment_inner(text, new_indent as isize - old_indent as isize)
        } else {
            text.to_string()
        };
        self.append_text("/*");
        self.append_text(&text);
        self.append_text("*/");
        self.prev_idx = Some(idx);
        // A block comment that starts a line is followed by a newline
        // when the next token is on a later line (§1.8) — unless the
        // next token is a closer (its handler newlines before it) or
        // a trailing line comment (which newlines after itself).
        let next = idx + 1;
        if next >= self.toks.len() {
            return;
        }
        let prev_end = self.prev_code_end_line(idx);
        let started_line = prev_end.map_or(true, |e| e < self.toks[idx].line);
        let nk = &self.toks[next].kind;
        let is_closer = matches!(
            nk,
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace
        );
        let next_same_line = self.toks[next].line <= self.end_line[idx];
        let next_is_trailing_line_comment =
            matches!(nk, TokenKind::LineComment(_)) && self.toks[next].line == self.end_line[idx];
        if started_line && !next_same_line && !is_closer && !next_is_trailing_line_comment {
            self.newline(Some(next));
        }
    }

    /// End line of the previous non-comment token before `idx`
    /// (used to tell whether a block comment starts a line).
    fn prev_code_end_line(&self, idx: usize) -> Option<usize> {
        let mut j = idx;
        while j > 0 {
            j -= 1;
            if !self.is_comment(j) {
                return Some(self.end_line[j]);
            }
        }
        None
    }

    // ---------- blank lines (§1.7) ----------

    fn input_blanks(&self, next_idx: usize) -> usize {
        match self.prev_idx {
            Some(p) => {
                let gap =
                    self.toks[next_idx].line as isize - self.end_line[p] as isize - 1;
                gap.max(0) as usize
            }
            None => 0,
        }
    }

    fn blanks_before(&self, next_idx: usize) -> usize {
        if self.lines.is_empty() || next_idx >= self.toks.len() {
            // Start of file, or past the last token (a trailing
            // comment at end of file): no blank lines.
            return 0;
        }
        let next_kind = &self.toks[next_idx].kind;
        if matches!(
            next_kind,
            TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket
        ) {
            return 0;
        }
        if let Some(p) = self.prev_idx {
            if matches!(
                self.toks[p].kind,
                TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket
            ) {
                return 0;
            }
        }
        // v4.3.1: never a blank line between a cfg attribute and
        // the item it gates.
        if let Some(p) = self.prev_idx {
            if self.is_cfg_close(p) {
                return 0;
            }
        }
        if self.stack.is_empty() {
            return self.top_level_blanks(next_idx);
        }
        self.input_blanks(next_idx).min(1)
    }

    fn top_level_blanks(&self, next_idx: usize) -> usize {
        let prev_is_comment = self
            .prev_idx
            .map_or(false, |p| self.is_comment(p));
        if self.is_comment(next_idx) {
            if prev_is_comment {
                // Inside a comment run: keep the author's spacing.
                return self.input_blanks(next_idx).min(1);
            }
            // Start of a comment run: if it leads (with no blank
            // gap) to an item, the item-boundary rule applies.
            if let Some(nk) = self.comment_run_leads_to_item(next_idx) {
                return self.item_boundary_blanks(nk);
            }
            return self.input_blanks(next_idx).min(1);
        }
        if let Some(nk) = self.item_kind_at(next_idx) {
            if prev_is_comment {
                // After a comment: no extra blank when the comment
                // was attached to this item; otherwise keep the
                // author's blank line.
                let p = self.prev_idx.unwrap();
                let gap =
                    self.toks[next_idx].line as isize - self.end_line[p] as isize - 1;
                if gap == 0 {
                    return 0;
                }
                return self.input_blanks(next_idx).min(1);
            }
            return self.item_boundary_blanks(nk);
        }
        self.input_blanks(next_idx).min(1)
    }

    /// Blank lines between two top-level items: exactly one, except
    /// consecutive `mod` declarations, which stay adjacent (§1.7).
    fn item_boundary_blanks(&self, next_kind: TopItem) -> usize {
        match (self.prev_top_item, next_kind) {
            (Some(TopItem::Mod), TopItem::Mod) => 0,
            (Some(_), _) => 1,
            (None, _) => 0,
        }
    }

    /// The item kind starting at `idx` (`pub` / `unsafe` prefixes
    /// skipped, in any combination — `unsafe fn` is an item just
    /// like `fn`, and needs the same blank-line rule, F6), if any.
    fn item_kind_at(&self, mut idx: usize) -> Option<TopItem> {
        loop {
            // v4.3.1: skip `#[cfg(...)]` attributes — the item
            // starts at its first attribute for blank-line rules.
            if idx + 1 < self.toks.len()
                && self.toks[idx].kind == TokenKind::Hash
                && self.toks[idx + 1].kind == TokenKind::LBracket
            {
                if let Some(g) = self.groups.get(&(idx + 1)) {
                    idx = g.closer + 1;
                    while idx < self.toks.len() && self.is_comment(idx) {
                        idx += 1;
                    }
                    continue;
                }
            }
            if idx < self.toks.len()
                && matches!(
                    self.toks[idx].kind,
                    TokenKind::KwPub | TokenKind::KwUnsafe
                )
            {
                idx += 1;
                while idx < self.toks.len() && self.is_comment(idx) {
                    idx += 1;
                }
                continue;
            }
            break;
        }
        if idx < self.toks.len() {
            is_item_keyword(&self.toks[idx].kind)
        } else {
            None
        }
    }

    /// If the comment run starting at `idx` leads (with no blank
    /// line between its last comment and the item) to a top-level
    /// item, return that item's kind.
    fn comment_run_leads_to_item(&self, mut idx: usize) -> Option<TopItem> {
        let mut last_comment = idx;
        while idx < self.toks.len() && self.is_comment(idx) {
            last_comment = idx;
            idx += 1;
        }
        let kind = self.item_kind_at(idx)?;
        let gap = self.toks[idx].line as isize - self.end_line[last_comment] as isize - 1;
        if gap == 0 {
            Some(kind)
        } else {
            None
        }
    }

    fn note_item_start(&mut self, idx: usize) {
        // `item_kind_at` skips `pub` / `unsafe` prefixes, so an
        // `unsafe fn` (or `pub unsafe fn`) registers as an item
        // for the blank-line rule (F6), like a plain `fn` does.
        if let Some(kind) = self.item_kind_at(idx) {
            self.pending_item = Some(kind);
        }
    }
}

/// Shift the inner lines of a multi-line block comment by `delta`
/// columns (positive: add spaces; negative: strip up to that many
/// leading whitespace characters), preserving each line's indentation
/// relative to the comment's first line (§1.8). The first line is
/// untouched: it is the line being re-indented, not an inner line.
fn reindent_comment_inner(text: &str, delta: isize) -> String {
    if delta == 0 {
        return text.to_string();
    }
    let mut out = String::new();
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        if n == 0 || delta == 0 {
            out.push_str(line);
            continue;
        }
        if delta > 0 {
            for _ in 0..delta {
                out.push(' ');
            }
            out.push_str(line);
        } else {
            let strip = (-delta) as usize;
            let mut removed = 0;
            let mut chars = line.chars();
            let mut rest = line;
            while removed < strip {
                match chars.next() {
                    Some(c) if c == ' ' || c == '\t' => {
                        removed += 1;
                        rest = chars.as_str();
                    }
                    _ => break,
                }
            }
            out.push_str(rest);
        }
    }
    out
}

/// Fixed spelling of a token kind (literals and comments are handled
/// by `Formatter::token_text`).
fn kind_text(k: &TokenKind) -> &'static str {
    match k {
        TokenKind::KwFn => "fn",
        TokenKind::KwLet => "let",
        TokenKind::KwMut => "mut",
        TokenKind::KwConst => "const",
        TokenKind::KwStruct => "struct",
        TokenKind::KwEnum => "enum",
        TokenKind::KwIf => "if",
        TokenKind::KwElse => "else",
        TokenKind::KwMatch => "match",
        TokenKind::KwLoop => "loop",
        TokenKind::KwWhile => "while",
        TokenKind::KwFor => "for",
        TokenKind::KwIn => "in",
        TokenKind::KwBreak => "break",
        TokenKind::KwContinue => "continue",
        TokenKind::KwReturn => "return",
        TokenKind::KwTrue => "true",
        TokenKind::KwFalse => "false",
        TokenKind::KwAs => "as",
        TokenKind::KwUnsafe => "unsafe",
        TokenKind::KwPub => "pub",
        TokenKind::KwMod => "mod",
        TokenKind::KwImpl => "impl",
        TokenKind::KwTrait => "trait",
        TokenKind::Plus => "+",
        TokenKind::Minus => "-",
        TokenKind::Star => "*",
        TokenKind::Slash => "/",
        TokenKind::Percent => "%",
        TokenKind::Eq => "=",
        TokenKind::PlusEq => "+=",
        TokenKind::MinusEq => "-=",
        TokenKind::StarEq => "*=",
        TokenKind::SlashEq => "/=",
        TokenKind::PercentEq => "%=",
        TokenKind::EqEq => "==",
        TokenKind::NotEq => "!=",
        TokenKind::Lt => "<",
        TokenKind::LtEq => "<=",
        TokenKind::Gt => ">",
        TokenKind::GtEq => ">=",
        TokenKind::AndAnd => "&&",
        TokenKind::OrOr => "||",
        TokenKind::Not => "!",
        TokenKind::Amp => "&",
        TokenKind::Pipe => "|",
        TokenKind::Caret => "^",
        TokenKind::Shl => "<<",
        TokenKind::Shr => ">>",
        TokenKind::Arrow => "->",
        TokenKind::FatArrow => "=>",
        TokenKind::Dot => ".",
        TokenKind::DotDot => "..",
        TokenKind::Comma => ",",
        TokenKind::Colon => ":",
        TokenKind::ColonColon => "::",
        TokenKind::Semi => ";",
        TokenKind::LParen => "(",
        TokenKind::RParen => ")",
        TokenKind::LBrace => "{",
        TokenKind::RBrace => "}",
        TokenKind::LBracket => "[",
        TokenKind::RBracket => "]",
        TokenKind::Question => "?",
        TokenKind::Hash => "#",
        TokenKind::Eof => "",
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(src: &str) -> Result<String, FormatError> {
        format_source(src, &FormatOptions::default())
    }

    fn golden(name: &str) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fmt");
        let input = std::fs::read_to_string(dir.join(format!("{name}.fer"))).unwrap();
        let expected =
            std::fs::read_to_string(dir.join(format!("{name}.expected.fer"))).unwrap();
        let got = fmt(&input).unwrap_or_else(|e| panic!("{name}.fer: format failed: {e}"));
        assert_eq!(got, expected, "{name}.fer: formatted output differs from expected");
        // A golden output is a fixed point (§1.10).
        let twice = fmt(&got).unwrap();
        assert_eq!(twice, got, "{name}.fer: not idempotent");
    }

    #[test]
    fn golden_test_attr() {
        golden("test_attr");
    }

    #[test]
    fn golden_indent() {
        golden("indent");
    }

    #[test]
    fn golden_spacing() {
        golden("spacing");
    }

    #[test]
    fn golden_blank_lines() {
        golden("blank_lines");
    }

    #[test]
    fn golden_trailing_commas() {
        golden("trailing_commas");
    }

    #[test]
    fn golden_line_length() {
        golden("line_length");
    }

    #[test]
    fn golden_comments() {
        golden("comments");
    }

    #[test]
    fn golden_macros() {
        golden("macros");
    }

    #[test]
    fn golden_structs_enums() {
        golden("structs_enums");
    }

    #[test]
    fn golden_no_reformat() {
        golden("no_reformat");
    }

    #[test]
    fn golden_already_formatted() {
        golden("already_formatted");
    }

    #[test]
    fn golden_unary_spacing() {
        golden("unary_spacing");
    }

    #[test]
    fn golden_generic_break() {
        golden("generic_break");
    }

    #[test]
    fn golden_comment_struct_literal() {
        golden("comment_struct_literal");
    }

    #[test]
    fn golden_v4_syntax() {
        golden("v4_syntax");
    }

    #[test]
    fn worked_example_from_spec() {
        // docs/design/LSP-FMT.md §1.11.
        let input = "fn fib(n:i32)->i32{\n    if n<=1{return n;}\n    return fib(n-1)+fib(n-2);\n}\n\n\nfn main(){\n    println!(\"{}\",fib(10));\n    let xs = vec![1,2,3,];\n    let p = Point{x:1,y:2};\n    match fib(3){ 2=>println!(\"two\"), _=>println!(\"other\"), }\n}\n";
        let expected = "fn fib(n: i32) -> i32 {\n    if n <= 1 {\n        return n;\n    }\n    return fib(n - 1) + fib(n - 2);\n}\n\nfn main() {\n    println!(\"{}\", fib(10));\n    let xs = vec![1, 2, 3];\n    let p = Point { x: 1, y: 2 };\n    match fib(3) {\n        2 => println!(\"two\"),\n        _ => println!(\"other\"),\n    }\n}\n";
        assert_eq!(fmt(input).unwrap(), expected);
    }

    #[test]
    fn format_rejects_unparseable() {
        // Unterminated string, unbalanced brace, bad token: Err, never
        // a partial formatting and never a panic (§1.1, §5.1).
        for bad in [
            "fn main() { let s = \"abc; }",
            "fn main() { let x = 1; ",
            "fn main() { let x = @; }",
            "fn main() { /* never closed",
            "fn main() { let x = 1 } garbage @@@",
        ] {
            assert!(fmt(bad).is_err(), "expected Err for {bad:?}");
        }
    }

    #[test]
    fn format_type_errors_are_fine() {
        // The formatter does not typecheck (§1.1): a file with a type
        // error formats as long as it parses.
        let src = "fn main() {\n    let x: i32 = \"hi\";\n}\n";
        assert_eq!(fmt(src).unwrap(), src);
    }

    #[test]
    fn format_array_type_and_index_no_trailing_comma() {
        // `[i32; 3]`, `[i32]` and `a[i]` are not lists: no trailing
        // comma, no width break (§1.5, §1.6).
        let src = "fn f(a: [i32; 3], b: [i32]) -> i32 {\n    let x = a[0];\n    return x + b[1];\n}\n";
        assert_eq!(fmt(src).unwrap(), src);
        // A long array type stays on one line, like a long binary
        // expression (§1.5).
        let long_ty = "fn f(x: [VeryLongTypeName; 100]) -> [VeryLongTypeName; 100] {\n    return x;\n}\n";
        assert_eq!(fmt(long_ty).unwrap(), long_ty);
        // An array literal is a list: it breaks and takes a comma.
        let lit = "fn main() {\n    let a = [1111111111, 2222222222, 3333333333, 4444444444, 5555555555, 6666666666, 7777777777, 8888888888];\n}\n";
        let lit_expected = "fn main() {\n    let a = [\n        1111111111,\n        2222222222,\n        3333333333,\n        4444444444,\n        5555555555,\n        6666666666,\n        7777777777,\n        8888888888,\n    ];\n}\n";
        assert_eq!(fmt(lit).unwrap(), lit_expected);
    }

    #[test]
    fn format_grouped_expr_no_trailing_comma() {
        // `(a + b)` is not a list: no trailing comma (that would
        // make it a 1-tuple) and no width break.
        let src = "fn main() {\n    let x = (a + b);\n    let y = !(a && b);\n    if (x > 0) {\n        println!(\"{}\", x);\n    }\n}\n";
        assert_eq!(fmt(src).unwrap(), src);
        // A tuple is a list: it breaks and takes a comma.
        let tup = "fn main() {\n    let t = (1111111111, 2222222222, 3333333333, 4444444444, 5555555555, 6666666666, 7777777777, 8888888888);\n}\n";
        let tup_expected = "fn main() {\n    let t = (\n        1111111111,\n        2222222222,\n        3333333333,\n        4444444444,\n        5555555555,\n        6666666666,\n        7777777777,\n        8888888888,\n    );\n}\n";
        assert_eq!(fmt(tup).unwrap(), tup_expected);
    }

    #[test]
    fn format_generic_type_assign_keeps_space() {
        // `Vec<i32> = ...` must keep the space: `>=` would re-lex
        // as the comparison operator and stop parsing.
        let src = "fn main() {\n    let v: Vec<i32> = Vec::new();\n    let m: HashMap<String, Vec<i32>> = HashMap::new();\n}\n";
        assert_eq!(fmt(src).unwrap(), src);
    }

    #[test]
    fn diff_missing_trailing_newline() {
        // F4: a missing final newline is a change, and the diff
        // must show it (with the `\ No newline at end of file`
        // marker) instead of printing nothing while exiting 1.
        assert_eq!(
            unified_diff("a.fer", "fn main() {\n    println!(\"hi\");\n}", "fn main() {\n    println!(\"hi\");\n}\n"),
            "--- a.fer\n+++ a.fer\n@@ -1,3 +1,3 @@\n fn main() {\n     println!(\"hi\");\n-}\n\\ No newline at end of file\n+}\n"
        );
        // The reverse direction: the new text lacks the newline.
        assert_eq!(
            unified_diff("a.fer", "fn main() {\n}\n", "fn main() {\n}"),
            "--- a.fer\n+++ a.fer\n@@ -1,2 +1,2 @@\n fn main() {\n-}\n+}\n\\ No newline at end of file\n"
        );
        // Both sides lack it: no change at all.
        assert_eq!(unified_diff("a.fer", "fn main() {\n}", "fn main() {\n}"), "");
    }

    #[test]
    fn diff_identical_is_empty() {
        assert_eq!(unified_diff("a.fer", "x\n", "x\n"), "");
    }

    #[test]
    fn diff_single_line_change() {
        let old = "a\nb\nc\nd\ne\nf\ng\n";
        let new = "a\nb\nc\nD\ne\nf\ng\n";
        assert_eq!(
            unified_diff("a.fer", old, new),
            "--- a.fer\n+++ a.fer\n@@ -1,7 +1,7 @@\n a\n b\n c\n-d\n+D\n e\n f\n g\n"
        );
    }

    #[test]
    fn diff_insertion_at_start() {
        assert_eq!(
            unified_diff("a.fer", "b\nc\n", "a\nb\nc\n"),
            "--- a.fer\n+++ a.fer\n@@ -1,2 +1,3 @@\n+a\n b\n c\n"
        );
        // A pure insertion into an empty file has no old lines.
        assert_eq!(
            unified_diff("a.fer", "", "a\n"),
            "--- a.fer\n+++ a.fer\n@@ -0,0 +1 @@\n+a\n"
        );
    }

    #[test]
    fn diff_two_separate_hunks() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
        let new = "1\nX\n3\n4\n5\n6\n7\n8\n9\n10\n11\nY\n";
        let got = unified_diff("a.fer", old, new);
        assert!(got.starts_with("--- a.fer\n+++ a.fer\n@@ -1,5 +1,5 @@\n"));
        assert!(got.contains("@@ -9,4 +9,4 @@\n"));
        assert!(got.contains("-2\n+X\n"));
        assert!(got.contains("-12\n+Y\n"));
    }

    #[test]
    fn format_empty_and_comment_only() {
        assert_eq!(fmt("").unwrap(), "");
        assert_eq!(fmt("// only a comment\n").unwrap(), "// only a comment\n");
        assert_eq!(fmt("   \n\n").unwrap(), "");
    }

    #[test]
    fn format_ref_of_ref_keeps_space() {
        // `& &x` must not collapse to `&&x`: that would lex as the
        // binary `&&` operator and change the program (§1.4).
        let src = "fn main() {\n    let r = & &x;\n}\n";
        assert_eq!(fmt(src).unwrap(), src);
    }

    #[test]
    fn format_inclusive_range() {
        let src = "fn main() {\n    for i in 0..=10 {\n        println!(\"{}\", i);\n    }\n}\n";
        assert_eq!(fmt(src).unwrap(), src);
    }

    #[test]
    fn format_unsafe_blocks() {
        let src = "fn main() {\n    let x = unsafe { 40 + 2 };\n    println!(\"{}\", x);\n}\n";
        let expected = "fn main() {\n    let x = unsafe {\n        40 + 2\n    };\n    println!(\"{}\", x);\n}\n";
        assert_eq!(fmt(src).unwrap(), expected);
    }

    /// Every `.fer` file under `dir` (recursively, skipping `target`
    /// and hidden directories): formatting is idempotent, and the
    /// file on disk is already in canonical form (§5.1). Directory
    /// names in `skip_dirs` are not descended into.
    fn check_tree_self_formatted(dir: &std::path::Path, skip_dirs: &[&str]) {
        let mut files = Vec::new();
        collect_fer(dir, skip_dirs, &mut files);
        assert!(!files.is_empty(), "no .fer files under {}", dir.display());
        for path in files {
            let src = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            let once = match fmt(&src) {
                Ok(f) => f,
                Err(e) => panic!("{} does not format: {e}", path.display()),
            };
            let twice = fmt(&once).unwrap();
            assert_eq!(
                twice, once,
                "{}: not idempotent",
                path.display()
            );
            assert_eq!(
                once, src,
                "{}: not in canonical form (run `ferra fmt` on it)",
                path.display()
            );
        }
    }

    fn collect_fer(
        dir: &std::path::Path,
        skip_dirs: &[&str],
        out: &mut Vec<std::path::PathBuf>,
    ) {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        let mut entries: Vec<_> = entries.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.path());
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if name.starts_with('.') || name == "target" || skip_dirs.contains(&name.as_str())
                {
                    continue;
                }
                collect_fer(&path, skip_dirs, out);
            } else if path.extension().map_or(false, |e| e == "fer") {
                out.push(path);
            }
        }
    }

    #[test]
    fn idempotent_and_self_formatted_examples() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        check_tree_self_formatted(&root, &[]);
    }

    #[test]
    fn idempotent_and_self_formatted_tests() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        // tests/fmt holds the golden inputs, which are deliberately
        // messy; the golden tests cover them instead.
        check_tree_self_formatted(&root, &["fmt"]);
    }

    #[test]
    fn idempotent_ferra_written_compiler() {
        // §5.1 fuzz-ish check: the Ferra-written compiler sources
        // (~33,500 lines) must format to a fixed point. They are NOT
        // required to be in canonical form (docs/design/LSP-FMT.md §8 Q7), so
        // only idempotency is asserted here — and the sources are
        // never rewritten by this test.
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ferra-src-clean");
        let mut files = Vec::new();
        collect_fer(&root, &[], &mut files);
        assert!(!files.is_empty(), "no .fer files under ferra-src-clean");
        for path in files {
            let src = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            let once = match fmt(&src) {
                Ok(f) => f,
                Err(e) => panic!("{} does not format: {e}", path.display()),
            };
            let twice = match fmt(&once) {
                Ok(f) => f,
                Err(e) => panic!("{}: formatted output does not parse: {e}", path.display()),
            };
            assert_eq!(twice, once, "{}: not idempotent", path.display());
        }
    }
}
