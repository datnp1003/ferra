// Ferra borrow checker — Phase 4.
//
// Runs after the type checker and before codegen, on the AST, using the
// type checker's `ProgramInfo` (function signatures, struct/enum
// definitions, and the resolved type of every variable declaration) so it
// never re-derives types from scratch. It only needs Copy-vs-Move
// classification (`typecheck::is_copy`) plus a shallow `expr_ty` helper
// for the Copy-ness of composite values (tuples, fields, derefs, calls);
// the type checker has already validated every type.
//
// Model (SPEC §5, simplified v1):
// - One owner; assignment, argument passing and returning MOVE a value,
//   except `Copy` types (integers, floats, bool, char, `&T`, and tuples/
//   arrays of `Copy` types). `&mut T` is NOT `Copy`.
// - A borrow is live from its creation until the last use of the variable
//   holding it (non-lexical-style liveness, computed by a use-analysis
//   pass over each function before the checking pass). A borrow whose
//   holder is never used ends immediately after its creation statement.
// - `&T`: many may coexist. `&mut T`: exactly one, exclusive.
// - A borrow must not outlive its owner: returning or storing a reference
//   to a local is an error; returning a reference to a parameter is
//   allowed (simple elision rule, SPEC §5.5).
// - Moving out of borrowed content (`*r`, `a[i]`) is an error. Moving a
//   field out of an owned struct is approximated as moving the whole
//   struct (conservative: Rust allows the partial move).
// - Deref assignment (`*y = 1`, `*y += 1`) through a `&mut` is allowed
//   and does not move the referent. Moving a `Copy` value out of a deref
//   is allowed.
// - v1.1: moves are flow-sensitive across `if`/`match` branches: each
//   branch starts from the moved-state before the branch, so a move in
//   one branch does not poison a use in the other branch; after the
//   merge a value moved in any branch counts as moved (maybe-moved),
//   like Rust.
//
// Approximations / deliberate limitations (v1):
// - Liveness is computed at *statement* granularity: a use inside an
//   `if`/`match` branch is attributed to the enclosing statement, except
//   that uses inside a loop body are treated as live until the end of the
//   loop (a use in one iteration may run after a later statement in the
//   same body, on the next iteration). Verified against rustc: a borrow
//   used in one `if` branch does not block a conflicting borrow in the
//   other branch, but a borrow used in a loop body does block one created
//   later in the same body.
// - Places are tracked as (root variable, path of field/index/deref
//   steps). Two borrows conflict when their paths overlap (one is a
//   prefix of the other). Array indices are not distinguished: `&a[0]`
//   and `&mut a[1]` conservatively conflict; different struct fields do
//   not (`&p.x` vs `&mut p.y` is allowed).
// - Reborrowing through a `&mut` freezes the original reference (it
//   cannot be moved/copied while the reborrow is live); reborrowing
//   through a shared `&T` does not (verified against rustc).
// - A reference returned by a call is assumed to borrow from the call's
//   reference-typed arguments (their origins are unioned). A call
//   returning a reference with no reference-typed argument is assumed to
//   borrow a constant.
// - Storing a reference through a deref (`*r = &x;`) into a slot whose
//   owner cannot be determined is not lifetime-checked (documented gap).
// - Borrowing a `const` (`&N`) is rejected as a borrow of a temporary;
//   only literals get constant promotion (`&5` is allowed).
// - No definite-assignment analysis: `let x: T;` then using `x` before
//   any assignment is allowed (codegen zero-initialises it).
// - Error locations carry an accurate line but column 1: the Phase 1 AST
//   stores no per-expression columns, only per-statement lines.

use crate::ast::*;
use crate::typecheck::{contains_ref, is_copy, strip_refs, FnSigInfo, ProgramInfo, Ty};
use std::collections::{HashMap, HashSet};
use std::fmt;

/// A borrow error with the line it was found on (column is 1: see the
/// header note — the Phase 1 AST stores no per-expression columns).
#[derive(Debug, Clone, PartialEq)]
pub struct BorrowError {
    pub message: String,
    pub line: usize,
    pub col: usize,
    /// File the error belongs to, when known (LSP §6.5). The
    /// checker sets this from the item→file map for the function
    /// being checked; `None` means "not yet attributed".
    pub file: Option<std::path::PathBuf>,
}

impl BorrowError {
    pub fn new(message: impl Into<String>, line: usize) -> Self {
        BorrowError {
            message: message.into(),
            line,
            col: 1,
            file: None,
        }
    }

}

impl fmt::Display for BorrowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error: {} at {}:{}", self.message, self.line, self.col)
    }
}
impl std::error::Error for BorrowError {}

/// Run the borrow checker on a program that already passed the type
/// checker. Returns the first borrow error found.
pub fn check(prog: &Program, info: &ProgramInfo) -> Result<(), BorrowError> {
    let mut ck = BChecker::new(prog, info);
    match ck.check_program() {
        Ok(()) => Ok(()),
        Err(mut e) => {
            // Attribute the error to the file of the function
            // being checked, when it carries no file (§6.5).
            if e.file.is_none() {
                e.file = ck.cur_file.clone();
            }
            Err(e)
        }
    }
}

type VarId = u32;

/// One step in a place path: a struct/tuple field, an array index, or a
/// dereference. A place is a root variable plus a path; two places
/// conflict when one path is a prefix of the other.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PathElem {
    Field(String),
    Index,
    Deref,
}

/// Where a reference value may point. Used to decide whether a reference
/// may escape its owner's scope (dangling return / borrow outliving its
/// owner) and to resolve places through derefs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Origin {
    /// A borrow of the place (root variable, path within it).
    Local(VarId, Vec<PathElem>),
    /// A borrow of a temporary value (e.g. `&String::from("x")` passed
    /// to a function whose result is stored). The temporary dies at the
    /// end of the statement.
    Temp,
    /// The reference came from somewhere the checker cannot track (a call
    /// returning a reference with no usable origin, a double deref, ...).
    /// Treated conservatively wherever it escapes.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Use analysis: walk the function, record last uses, declare
    /// variables — no enforcement, never errors.
    Analyze,
    /// Enforcement: walk the function again and report borrow errors.
    Check,
}

/// How an expression's value is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctx {
    /// The value is moved out and used elsewhere (stored, returned, or
    /// passed to a function).
    Move,
    /// The value is only read (condition, binary operand, `println!`
    /// argument, ...).
    Read,
    /// The value is evaluated and then dropped at the end of the
    /// statement (an expression statement). Moves still happen, but
    /// borrows created in it do not escape anywhere.
    Drop,
}

/// Where a checked value ends up. Controls what happens to the loans of a
/// reference moved or copied into the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dest {
    /// Consumed within the statement (call argument, condition, ...): a
    /// moved borrower's loan lives only until the end of the statement.
    Transient,
    /// Stored into this variable: a moved borrower's loan is transferred
    /// to it, a copied borrower's loan is duplicated into it.
    Var(VarId),
    /// Stored through a deref into a slot whose owner is unknown: the
    /// loan is kept alive for the rest of the function (conservative).
    Escaped,
}

/// Who a loan is borrowed by; decides when the loan ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Borrower {
    Var(VarId),
    /// Ends at the end of the current statement.
    Transient,
    /// Never ends (until the function ends).
    Escaped,
}

/// One active borrow: the place it borrows, whether it is mutable, and
/// who holds it.
#[derive(Debug, Clone)]
struct Loan {
    root: VarId,
    path: Vec<PathElem>,
    mutable: bool,
    borrower: Borrower,
    /// The variable this loan was created by reborrowing through, if
    /// any. A loan derived from `v` does not conflict with a new borrow
    /// created by reborrowing through `v` (or through a variable derived
    /// from `v`) — the new borrow is derived from it, not competing
    /// with it.
    derived_from: Option<VarId>,
    /// A "freeze" loan: created when reborrowing through a `&mut` to
    /// stop the original reference from being moved/copied while the
    /// reborrow is live. It borrows the reference variable itself, not
    /// its referent.
    freeze: bool,
    line: usize,
}

impl Loan {
    fn borrower_as_var(&self) -> Option<VarId> {
        match self.borrower {
            Borrower::Var(v) => Some(v),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct VarState {
    name: String,
    ty: Ty,
    /// Scope depth at declaration (`scopes.len()` then): parameters are
    /// depth 1, the function body is depth 2, each nested block one more.
    depth: usize,
    moved: bool,
    moved_line: usize,
    /// Whether this variable is a `for`-loop variable iterating
    /// over non-`Copy` elements by value: the variable borrows an
    /// element owned by the collection, so moving it out of the
    /// loop would leave the collection owning a moved value
    /// (double free on drop). `for x in v` over `Vec<String>` is
    /// the case that needs this (Phase 7).
    no_move: bool,
    /// v4.11: a closure capture binding inside the closure body:
    /// borrowed from the environment, read-only, never moved
    /// out (docs/design/V4.11.md §2.1).
    capture: bool,
    /// Origins of the reference(s) this variable may hold. Only
    /// meaningful when the type contains a reference; empty means "holds
    /// no reference to a local" (a plain value, or a reference to a
    /// constant). Unknown origins are listed explicitly as
    /// `Origin::Unknown`.
    borrow_of: Vec<Origin>,
}

/// The resolution of a place expression: the variable(s) it may refer to
/// (usually one), the path within each, and the variables dereferenced
/// along the way (whose own uses must be checked).
#[derive(Debug, Clone, Default)]
struct PlaceRes {
    /// (root variable, path within it) pairs; empty when the place is
    /// not trackable (a temporary, a call result, a constant, ...).
    roots: Vec<(VarId, Vec<PathElem>)>,
    /// Variables dereferenced while resolving the place.
    intermediates: Vec<VarId>,
}

struct BChecker<'a> {
    prog: &'a Program,
    info: &'a ProgramInfo,
    /// Trait declarations of the program, by trait name (v1.1).
    traits: HashMap<String, Vec<TraitMethod>>,
    /// Type parameters of the function currently being checked, and
    /// their bounds (v1.1) — for resolving trait calls on a `T`
    /// receiver.
    cur_type_params: Vec<String>,
    cur_bounds: HashMap<String, Vec<String>>,
    mode: Mode,
    scopes: Vec<HashMap<String, VarId>>,
    vars: HashMap<VarId, VarState>,
    next_var: VarId,
    /// Statement sequence number, incremented per statement in walk
    /// order. Identical in both passes, so `last_use` (computed in the
    /// Analyze pass) lines up with the Check pass.
    seq: usize,
    /// Scope depth at the start of the innermost statement being checked
    /// (used for the "borrow of a temporary must not outlive the
    /// statement" rule).
    stmt_depth: usize,
    cur_line: usize,
    cur_fn: String,
    /// LSP (§6.5): file of the function currently being checked,
    /// from `Program::item_files`.
    cur_file: Option<std::path::PathBuf>,
    /// Last statement sequence number at which each variable was used
    /// (Analyze pass). A variable never used has no entry.
    last_use: HashMap<VarId, usize>,
    /// v1.2: variables holding a `MutexGuard` (or a value a guard
    /// flowed into, e.g. a struct holding one). Their loans are
    /// extended to the end of their scope in the Analyze pass (see
    /// `pop_scope`): the IR unlocks a guard when its scope ends,
    /// not at its last use, so expiring the loan any earlier would
    /// let a second `lock()` compile while the first guard still
    /// holds the runtime lock (a deadlock, not a borrow error).
    guard_vars: HashSet<VarId>,
    loans: Vec<Loan>,
    /// One set per enclosing loop, collecting the variables used inside
    /// that loop's body so their last use can be bumped to the end of the
    /// loop (see the header note).
    loop_stack: Vec<HashSet<VarId>>,
}

fn stmt_line(stmt: &Stmt) -> Option<usize> {
    match stmt {
        Stmt::Let { line, .. } => Some(*line),
        Stmt::LetTuple { line, .. } => Some(*line),
        Stmt::Return(_, line) => Some(*line),
        Stmt::Expr(_, _, line) => Some(*line),
        Stmt::Assign { line, .. } => Some(*line),
        Stmt::Break | Stmt::Continue => None,
    }
}

impl<'a> BChecker<'a> {
    fn new(prog: &'a Program, info: &'a ProgramInfo) -> Self {
        // v1.1: collect the trait declarations (kept in the
        // program by the expansion pass) for trait-call
        // resolution.
        let mut traits: HashMap<String, Vec<TraitMethod>> = HashMap::new();
        for item in &prog.items {
            if let Item::Trait { name, methods, .. } = item {
                traits.insert(name.clone(), methods.clone());
            }
        }
        BChecker {
            prog,
            info,
            traits,
            cur_type_params: Vec::new(),
            cur_bounds: HashMap::new(),
            mode: Mode::Analyze,
            scopes: Vec::new(),
            vars: HashMap::new(),
            next_var: 0,
            seq: 0,
            stmt_depth: 1,
            cur_line: 1,
            cur_fn: String::new(),
            cur_file: None,
            last_use: HashMap::new(),
            guard_vars: HashSet::new(),
            loans: Vec::new(),
            loop_stack: Vec::new(),
        }
    }

    fn err<T>(&self, message: String) -> Result<T, BorrowError> {
        let mut e = BorrowError::new(message, self.cur_line);
        e.file = self.cur_file.clone();
        Err(e)
    }

    // ---------- program / functions ----------

    fn check_program(&mut self) -> Result<(), BorrowError> {
        for item in &self.prog.items {
            if let Item::Fn(f) = item {
                self.check_fn(f)?;
            }
        }
        Ok(())
    }

    /// Check one function: first a use-analysis pass (computes `last_use`
    /// for every variable), then the enforcement pass. Both passes walk
    /// the function in exactly the same order, so variable ids and
    /// statement sequence numbers line up.
    fn check_fn(&mut self, f: &FnItem) -> Result<(), BorrowError> {
        self.last_use = HashMap::new();
        self.reset_fn(f);
        self.mode = Mode::Analyze;
        self.walk_fn_body(f)?;
        let last_use = std::mem::take(&mut self.last_use);
        self.reset_fn(f);
        self.last_use = last_use;
        self.mode = Mode::Check;
        self.walk_fn_body(f)
    }

    fn reset_fn(&mut self, f: &FnItem) {
        self.scopes = vec![HashMap::new()];
        self.vars = HashMap::new();
        self.next_var = 0;
        self.seq = 0;
        self.stmt_depth = 1;
        self.cur_line = f.line;
        self.cur_fn = f.name.clone();
        self.cur_file = self.prog.item_files.get(&f.name).cloned();
        // v1.1: the type parameters (and their bounds) of the
        // function being checked, for trait calls on a `T` receiver.
        self.cur_type_params =
            crate::ast::type_param_names(&f.type_params);
        self.cur_bounds = f
            .type_params
            .iter()
            .map(|tp| (tp.name.clone(), tp.bounds.clone()))
            .collect();
        self.loans = Vec::new();
        self.guard_vars = HashSet::new();
        self.loop_stack = Vec::new();
    }

    /// Walk a function body, mirroring the type checker's scope
    /// discipline: parameters are declared in the function scope (depth
    /// 1), then the body block pushes one more level.
    fn walk_fn_body(&mut self, f: &FnItem) -> Result<(), BorrowError> {
        let sig = self
            .info
            .fns
            .get(&f.name)
            .cloned()
            .unwrap_or(FnSigInfo {
                params: vec![],
                ret: Ty::Error,
            });
        for (pname, _) in &sig.params {
            let id = self.declare(pname);
            // A parameter of reference type borrows its referent from
            // the caller; a parameter whose type merely contains a
            // reference borrows (conservatively) from itself.
            if let Some(state) = self.vars.get_mut(&id) {
                if matches!(state.ty, Ty::Ref { .. }) {
                    state.borrow_of =
                        vec![Origin::Local(id, vec![PathElem::Deref])];
                } else if contains_ref(&state.ty) {
                    state.borrow_of = vec![Origin::Local(id, vec![])];
                }
            }
        }
        // The body block's value is the function's return value.
        self.check_block_ctx(&f.body, Dest::Transient, Some(Ctx::Move), EscapeCtx::Return)
    }

    // ---------- scopes / variables ----------

    /// Declare a variable (assigning it a fresh id) without binding its
    /// name yet. `let` uses this so the initializer is checked before the
    /// new name comes into scope (shadowing: `let x = x + 1;` reads the
    /// outer `x`).
    fn declare_unbound(&mut self, name: &str) -> VarId {
        let depth = self.scopes.len();
        let ty = self.lookup_var_type(name, depth);
        let id = self.next_var;
        self.next_var += 1;
        // A reference-typed variable starts with an unknown origin; the
        // initializer / binding overwrites it with the real origins.
        let borrow_of = if contains_ref(&ty) {
            vec![Origin::Unknown]
        } else {
            vec![]
        };
        self.vars.insert(
            id,
            VarState {
                name: name.to_string(),
                ty,
                depth,
                moved: false,
                moved_line: 0,
                no_move: false,
                capture: false,
                borrow_of,
            },
        );
        id
    }

    fn bind(&mut self, name: &str, id: VarId) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), id);
        }
    }

    /// Declare and bind immediately (parameters, `for` variables, match
    /// bindings).
    fn declare(&mut self, name: &str) -> VarId {
        let id = self.declare_unbound(name);
        self.bind(name, id);
        id
    }

    fn lookup_var(&self, name: &str) -> Option<VarId> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name).copied())
    }

    /// The type checker's recorded type for a declaration, by (function,
    /// name, scope depth). Falls back to the deepest declaration of the
    /// name at or above the depth, so a small drift in scope discipline
    /// degrades gracefully instead of failing the lookup outright.
    fn lookup_var_type(&self, name: &str, depth: usize) -> Ty {
        if let Some(ty) = self.info.var_types.get(&(self.cur_fn.clone(), name.to_string(), depth)) {
            return ty.clone();
        }
        let mut best: Option<(usize, Ty)> = None;
        for ((f, n, d), ty) in &self.info.var_types {
            if f == &self.cur_fn && n == name && *d <= depth {
                if best.as_ref().map_or(true, |(bd, _)| *d > *bd) {
                    best = Some((*d, ty.clone()));
                }
            }
        }
        if let Some((_, ty)) = best {
            return ty;
        }
        for ((f, n, _), ty) in &self.info.var_types {
            if f == &self.cur_fn && n == name {
                return ty.clone();
            }
        }
        Ty::Error
    }

    // ---------- liveness ----------

    /// Record a use of a variable (Analyze pass only). The use counts
    /// towards the enclosing loops too, so a use inside a loop body keeps
    /// the variable live until the end of the loop.
    fn record_use(&mut self, id: VarId) {
        if self.mode != Mode::Analyze {
            return;
        }
        let entry = self.last_use.entry(id).or_insert(0);
        if self.seq > *entry {
            *entry = self.seq;
        }
        if let Some(ctx) = self.loop_stack.last_mut() {
            ctx.insert(id);
        }
    }

    /// Drop every loan whose holder is no longer live at the current
    /// statement (its last use is behind us, or it was never used), and
    /// every transient loan from a previous statement. Runs at the start
    /// of each statement, in the Check pass only.
    fn kill_dead_loans(&mut self) {
        if self.mode != Mode::Check {
            return;
        }
        let seq = self.seq;
        let last_use = &self.last_use;
        self.loans.retain(|loan| match loan.borrower {
            Borrower::Var(v) => last_use.get(&v).map_or(false, |&lu| lu >= seq),
            Borrower::Transient => false,
            Borrower::Escaped => true,
        });
    }

    /// Snapshot of the moved-state of every variable: (moved, the
    /// line it was moved at). v1.1 (DOGFOOD item 1): `if`/`match`
    /// are flow-sensitive — each branch starts from the state
    /// before the branch, so a move in one branch does not poison
    /// a use in the other.
    fn snapshot_moved(&self) -> HashMap<VarId, (bool, usize)> {
        self.vars
            .iter()
            .map(|(id, v)| (*id, (v.moved, v.moved_line)))
            .collect()
    }

    fn restore_moved(&mut self, snap: &HashMap<VarId, (bool, usize)>) {
        for (id, (moved, line)) in snap {
            if let Some(v) = self.vars.get_mut(id) {
                v.moved = *moved;
                v.moved_line = *line;
            }
        }
    }

    /// Join the moved-states after a branch: a variable is moved
    /// after the merge when it was moved before the branch or in
    /// ANY branch — a maybe-moved value counts as moved, like
    /// Rust, so a use after the `if`/`match` still errors. The
    /// reported move line is the earliest one.
    fn join_moved(
        &mut self,
        before: &HashMap<VarId, (bool, usize)>,
        branches: &[HashMap<VarId, (bool, usize)>],
    ) {
        for (id, (was_moved, was_line)) in before {
            let mut moved = *was_moved;
            let mut line = *was_line;
            for b in branches {
                if let Some((bm, bl)) = b.get(id) {
                    if *bm && (!moved || *bl < line) {
                        moved = true;
                        line = *bl;
                    }
                }
            }
            if let Some(v) = self.vars.get_mut(id) {
                v.moved = moved;
                v.moved_line = line;
            }
        }
    }

    /// Pop the innermost scope. In the Check pass, a loan whose borrowed
    /// place dies with this scope while its holder lives on is an error
    /// ("borrowed value does not live long enough"); loans that die with
    /// the scope are dropped.
    fn pop_scope(&mut self) -> Result<(), BorrowError> {
        let scope_depth = self.scopes.len();
        let dying: HashSet<VarId> = self
            .scopes
            .last()
            .map(|s| s.values().copied().collect())
            .unwrap_or_default();
        if self.mode == Mode::Check {
            for loan in &self.loans {
                if dying.contains(&loan.root) {
                    if let Borrower::Var(b) = loan.borrower {
                        if let Some(bstate) = self.vars.get(&b) {
                            if bstate.depth < scope_depth {
                                let name = self
                                    .vars
                                    .get(&loan.root)
                                    .map(|v| v.name.clone())
                                    .unwrap_or_default();
                                return self.err(format!(
                                    "borrowed value `{name}` does not live long enough"
                                ));
                            }
                        }
                    }
                }
            }
        }
        if self.mode == Mode::Analyze {
            // v1.2: a guard variable's loan must survive until its
            // scope ends (the IR unlocks a guard at scope end, not
            // at its last use). Extend its last use to the current
            // statement, so `kill_dead_loans` keeps the loan alive
            // through the rest of the scope.
            for v in &dying {
                if self.guard_vars.contains(v) {
                    let seq = self.seq;
                    self.last_use
                        .entry(*v)
                        .and_modify(|lu| *lu = (*lu).max(seq))
                        .or_insert(seq);
                }
            }
        }
        self.loans.retain(|l| {
            !dying.contains(&l.root)
                && !matches!(l.borrower, Borrower::Var(b) if dying.contains(&b))
        });
        self.scopes.pop();
        Ok(())
    }
}

impl<'a> BChecker<'a> {
    // ---------- type helpers ----------

    /// Shallow type of an expression, from the type checker's tables
    /// (variable types, function signatures, struct definitions) plus the
    /// expression's own shape. Only used for Copy-vs-Move classification
    /// and for field/index/deref element types; the type checker has
    /// already validated every type, so `Ty::Error` here just means
    /// "unknown, be lenient".
    fn expr_ty(&self, e: &Expr) -> Ty {
        match e {
            Expr::Int(s) => {
                let (_, suffix) = split_suffix(s);
                match suffix {
                    Some(suf) => match crate::typecheck::IntTy::from_name(suf) {
                        Some(t) => Ty::Int(t),
                        None => Ty::Error,
                    },
                    None => Ty::Int(crate::typecheck::IntTy::I32),
                }
            }
            Expr::Float(s) => {
                let (_, suffix) = split_suffix(s);
                match suffix {
                    Some(suf) => match crate::typecheck::FloatTy::from_name(suf) {
                        Some(t) => Ty::Float(t),
                        None => Ty::Error,
                    },
                    None => Ty::Float(crate::typecheck::FloatTy::F64),
                }
            }
            Expr::Str(_) => Ty::Ref {
                mutable: false,
                inner: Box::new(Ty::Str),
            },
            Expr::Char(_) => Ty::Char,
            Expr::Bool(_) => Ty::Bool,
            Expr::Ident(name) => {
                if let Some(id) = self.lookup_var(name) {
                    return self.vars.get(&id).map(|v| v.ty.clone()).unwrap_or(Ty::Error);
                }
                self.info.consts.get(name).cloned().unwrap_or(Ty::Error)
            }
            Expr::Tuple(elems) => {
                Ty::Tuple(elems.iter().map(|e| self.expr_ty(e)).collect())
            }
            Expr::Array(elems) => {
                let t = elems
                    .first()
                    .map(|e| self.expr_ty(e))
                    .unwrap_or(Ty::Error);
                Ty::Array(Box::new(t), Some(elems.len()))
            }
            Expr::Unary { op, expr } => match op {
                UnOp::Neg | UnOp::Not => self.expr_ty(expr),
                UnOp::Deref => match self.expr_ty(expr) {
                    Ty::Ref { inner, .. } | Ty::Box(inner) => *inner,
                    // v1.2: `*guard` is the mutex's protected value.
                    Ty::Named(n, a) if n == "MutexGuard" && a.len() == 1 => {
                        a[0].clone()
                    }
                    _ => Ty::Error,
                },
                // Phase 5b: `&v` / `&arr` is a slice `&[T]`, and
                // reborrowing a reference is the reference itself
                // (v1.1 — mirrors the type checker's `&` collapse).
                UnOp::Ref => {
                    let inner = self.expr_ty(expr);
                    match inner {
                        Ty::Vec(elem) | Ty::Array(elem, _) => Ty::Ref {
                            mutable: false,
                            inner: Box::new(Ty::Slice(elem)),
                        },
                        Ty::Ref { inner, .. } => Ty::Ref {
                            mutable: false,
                            inner,
                        },
                        _ => Ty::Ref {
                            mutable: false,
                            inner: Box::new(inner),
                        },
                    }
                }
                UnOp::RefMut => {
                    let inner = self.expr_ty(expr);
                    let inner = match inner {
                        Ty::Vec(elem) | Ty::Array(elem, _) => Ty::Slice(elem),
                        // v1.1: reborrowing a `&mut T` is the
                        // reference itself (mirrors the type checker).
                        Ty::Ref { inner, .. } => *inner,
                        _ => inner,
                    };
                    Ty::Ref {
                        mutable: true,
                        inner: Box::new(inner),
                    }
                }
            },
            Expr::Binary { op, left, .. } => match op {
                BinOp::And
                | BinOp::Or
                | BinOp::Eq
                | BinOp::NotEq
                | BinOp::Lt
                | BinOp::LtEq
                | BinOp::Gt
                | BinOp::GtEq => Ty::Bool,
                _ => self.expr_ty(left),
            },
            Expr::Call { callee, args } => {
                if let Expr::Ident(name) = callee.as_ref() {
                    match name.as_str() {
                        "println!" | "print!" | "eprintln!" | "eprint!" => return Ty::Unit,
                        "panic!" => return Ty::Never,
                        // v4.5: assert macros return `()`;
                        // run_capture returns an exit code.
                        "assert!" | "assert_eq!" => return Ty::Unit,
                        "std::process::run_capture"
                        | "std::process::exit" => {
                            return Ty::Int(crate::typecheck::IntTy::I32);
                        }
                        "std::process::id" | "__ferra_io_open" => {
                            return Ty::Int(crate::typecheck::IntTy::I64);
                        }
                        "std::process::spawn" | "std::process::wait" => {
                            return Ty::Named(
                                "Result".to_string(),
                                vec![
                                    Ty::Int(crate::typecheck::IntTy::I64),
                                    Ty::String,
                                ],
                            );
                        }
                        "std::process::spawn_pipe" => {
                            return Ty::Named(
                                "Result".to_string(),
                                vec![
                                    Ty::Tuple(vec![
                                        Ty::Int(crate::typecheck::IntTy::I64),
                                        Ty::Int(crate::typecheck::IntTy::I32),
                                    ]),
                                    Ty::String,
                                ],
                            );
                        }
                        "std::io::write_fd" | "std::io::close_fd" => {
                            return Ty::Named(
                                "Result".to_string(),
                                vec![Ty::Unit, Ty::String],
                            );
                        }
                        // B0b: `format!` builds a `String`; the
                        // `std::fs` builtins return `Result`s (and
                        // `std::env::args` a `Vec<String>`).
                        "format!" => return Ty::String,
                        "std::env::args" => {
                            return Ty::Vec(Box::new(Ty::String));
                        }
                        "std::fs::read_to_string"
                        | "std::env::current_dir"
                        | "std::io::read_stdin_line"
                        | "std::io::read_stdin_bytes"
                        | "std::io::read_fd" => {
                            return Ty::Named(
                                "Result".to_string(),
                                vec![Ty::String, Ty::String],
                            );
                        }
                        // `std::net` (docs/design/NET.md §1.1): the socket
                        // associated functions return `Result`s
                        // over the handle types (all `Move`, so
                        // the exact inner type matters for
                        // move tracking — a stream moved into
                        // `spawn` must be marked moved).
                        "std::net::TcpListener::bind" => {
                            return Ty::Named(
                                "Result".to_string(),
                                vec![
                                    Ty::Named("TcpListener".to_string(), vec![]),
                                    Ty::String,
                                ],
                            );
                        }
                        "std::net::TcpStream::connect" => {
                            return Ty::Named(
                                "Result".to_string(),
                                vec![
                                    Ty::Named("TcpStream".to_string(), vec![]),
                                    Ty::String,
                                ],
                            );
                        }
                        "std::net::UdpSocket::bind" => {
                            return Ty::Named(
                                "Result".to_string(),
                                vec![
                                    Ty::Named("UdpSocket".to_string(), vec![]),
                                    Ty::String,
                                ],
                            );
                        }
                        // `std::net` (docs/design/NET.md §1.7):
                        // `String::from_utf8` moves the bytes in
                        // and returns `Result<String, String>`.
                        "String::from_utf8" => {
                            return Ty::Named(
                                "Result".to_string(),
                                vec![Ty::String, Ty::String],
                            );
                        }
                        // v2.0 port (P0): `read_dir` lists entry names.
                        "std::fs::read_dir" => {
                            return Ty::Named(
                                "Result".to_string(),
                                vec![Ty::Vec(Box::new(Ty::String)), Ty::String],
                            );
                        }
                        "std::fs::write"
                        | "std::fs::write_bytes"
                        | "std::fs::append"
                        | "std::fs::append_bytes"
                        | "std::fs::set_executable"
                        | "std::fs::create_dir_all"
                        | "std::fs::remove_file"
                        | "std::fs::remove_dir" => {
                            return Ty::Named(
                                "Result".to_string(),
                                vec![Ty::Unit, Ty::String],
                            );
                        }
                        "vec!" => {
                            let t = args
                                .first()
                                .map(|a| self.expr_ty(a))
                                .unwrap_or(Ty::Error);
                            return Ty::Vec(Box::new(t));
                        }
                        "String::from" | "String::new" | "String::with_capacity" => return Ty::String,
                        // Phase 5b: `Vec::new()` has type `Vec<T>` with
                        // an unknown element type (the type checker
                        // knows the real one); `Vec<_>` is never Copy,
                        // so a moved Vec is still tracked as moved.
                        "Vec::new" => {
                            return Ty::Vec(Box::new(Ty::Error));
                        }
                        // B0c (G-10): `HashMap::new()` has type
                        // `HashMap<String, V>` with an unknown value
                        // type (the type checker knows the real one).
                        "HashMap::new" => {
                            return Ty::Named(
                                "HashMap".to_string(),
                                vec![Ty::String, Ty::Error],
                            );
                        }
                        // Phase 5a: `Box::new(v)` has type `Box<T>`.
                        "Box::new" => {
                            let t = args
                                .first()
                                .map(|a| self.expr_ty(a))
                                .unwrap_or(Ty::Error);
                            return Ty::Box(Box::new(t));
                        }
                        // v1.2: `Mutex::new(v)` has type `Mutex<T>`.
                        "Mutex::new" => {
                            let t = args
                                .first()
                                .map(|a| self.expr_ty(a))
                                .unwrap_or(Ty::Error);
                            return Ty::Named("Mutex".to_string(), vec![t]);
                        }
                        // v1.2: `std::thread::spawn(f, arg)` returns
                        // `JoinHandle<T>` where `T` is `f`'s return
                        // type (from the type checker's signatures).
                        "std::thread::spawn" => {
                            let fname = match args.first() {
                                Some(Expr::Ident(n)) => n.clone(),
                                _ => return Ty::Error,
                            };
                            return match self.info.fns.get(&fname) {
                                Some(sig) => Ty::Named(
                                    "JoinHandle".to_string(),
                                    vec![sig.ret.clone()],
                                ),
                                None => Ty::Error,
                            };
                        }
                        // v1.3: `std::sync::mpsc::channel(cap)` —
                        // the payload type is unknowable here (it
                        // comes from the expected type, which the
                        // borrow checker does not track), so the
                        // element is `Ty::Error`, like `Vec::new`
                        // above. Both handles are `Move`, so the
                        // placeholder never affects move tracking.
                        "std::sync::mpsc::channel" => {
                            return Ty::Tuple(vec![
                                Ty::Named(
                                    "Sender".to_string(),
                                    vec![Ty::Error],
                                ),
                                Ty::Named(
                                    "Receiver".to_string(),
                                    vec![Ty::Error],
                                ),
                            ]);
                        }
                        // v3.2: `std::thread::scope(f, &x)` returns
                        // `T`, the thread function's return type.
                        "std::thread::scope" => {
                            let fname = match args.first() {
                                Some(Expr::Ident(n)) => n.clone(),
                                _ => return Ty::Error,
                            };
                            return match self.info.fns.get(&fname) {
                                Some(sig) => sig.ret.clone(),
                                None => Ty::Error,
                            };
                        }
                        // v3.2: the atomic constructors return the
                        // atomic type; `sleep` / `yield_now` return
                        // `()`; `unbounded_channel` is the
                        // `channel()` shape; `select` returns
                        // `(i32, Option<T>)` with an unknowable `T`
                        // (like `channel()`'s `Ty::Error` above).
                        "std::sync::atomic::AtomicBool::new" => {
                            return Ty::Named(
                                "AtomicBool".to_string(),
                                vec![],
                            );
                        }
                        "std::sync::atomic::AtomicI32::new" => {
                            return Ty::Named(
                                "AtomicI32".to_string(),
                                vec![],
                            );
                        }
                        "std::sync::atomic::AtomicUsize::new" => {
                            return Ty::Named(
                                "AtomicUsize".to_string(),
                                vec![],
                            );
                        }
                        "std::thread::sleep" | "std::thread::yield_now" => {
                            return Ty::Unit;
                        }
                        // v4.6: `std::time` returns plain integers
                        // (and one integer tuple) — all Copy.
                        "std::time::unix_now"
                        | "std::time::unix_now_millis"
                        | "std::time::monotonic_nanos"
                        | "std::time::elapsed_nanos"
                        | "std::time::elapsed_millis" => {
                            return Ty::Int(crate::typecheck::IntTy::I64);
                        }
                        "std::time::unix_now_parts" => {
                            return Ty::Tuple(vec![
                                Ty::Int(crate::typecheck::IntTy::I64),
                                Ty::Int(crate::typecheck::IntTy::I32),
                            ]);
                        }
                        "std::sync::mpsc::unbounded_channel" => {
                            return Ty::Tuple(vec![
                                Ty::Named(
                                    "Sender".to_string(),
                                    vec![Ty::Error],
                                ),
                                Ty::Named(
                                    "Receiver".to_string(),
                                    vec![Ty::Error],
                                ),
                            ]);
                        }
                        "std::sync::mpsc::select" => {
                            return Ty::Tuple(vec![
                                Ty::Int(crate::typecheck::IntTy::I32),
                                Ty::Named(
                                    "Option".to_string(),
                                    vec![Ty::Error],
                                ),
                            ]);
                        }
                        "Some" => {
                            let t = args
                                .first()
                                .map(|a| self.expr_ty(a))
                                .unwrap_or(Ty::Error);
                            return Ty::Named("Option".to_string(), vec![t]);
                        }
                        "Ok" => {
                            let t = args
                                .first()
                                .map(|a| self.expr_ty(a))
                                .unwrap_or(Ty::Error);
                            return Ty::Named("Result".to_string(), vec![t, Ty::Error]);
                        }
                        "Err" => {
                            let t = args
                                .first()
                                .map(|a| self.expr_ty(a))
                                .unwrap_or(Ty::Error);
                            return Ty::Named("Result".to_string(), vec![Ty::Error, t]);
                        }
                        _ => {}
                    }
                    if let Some((enum_name, _)) = name.split_once("::") {
                        if self.info.enums.contains_key(enum_name) {
                            return Ty::Named(enum_name.to_string(), vec![]);
                        }
                    }
                    // v4.11: calling a closure variable.
                    if let Some(id) = self.lookup_var(name) {
                        if let Some(Ty::Fn(_, ret)) =
                            self.vars.get(&id).map(|v| &v.ty)
                        {
                            return (**ret).clone();
                        }
                    }
                    if let Some(sig) = self.info.fns.get(name) {
                        return sig.ret.clone();
                    }
                }
                // Phase 5a: `.len()` on an array/String returns i32.
                // Phase 5b: `.push()` on a Vec returns `()`.
                // B0b: the `String` methods' return types.
                // B0c: the `HashMap` methods' return types.
                if let Expr::Field { base, name } = callee.as_ref() {
                    if name == "len" {
                        return Ty::Int(crate::typecheck::IntTy::I32);
                    }
                    if name == "push" || name == "push_str" || name == "insert" {
                        return Ty::Unit;
                    }
                    // v4.10 stdlib batch return types.
                    if name == "capacity" {
                        return Ty::Int(crate::typecheck::IntTy::I32);
                    }
                    if matches!(
                        name.as_str(),
                        "truncate" | "clear" | "reserve" | "push_byte"
                            | "sort_by"
                    ) {
                        return Ty::Unit;
                    }
                    if name == "pop" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Vec(e) => {
                                Ty::Named("Option".to_string(), vec![*e])
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "swap_remove" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Vec(e) => *e,
                            _ => Ty::Error,
                        };
                    }
                    // v1.2: `m.lock()` returns the guard holding the
                    // mutex's protected value; `h.join()` returns
                    // the thread's return value.
                    if name == "lock" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, a) if n == "Mutex" && a.len() == 1 => {
                                Ty::Named("MutexGuard".to_string(), vec![a[0].clone()])
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "join" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, a)
                                if n == "JoinHandle" && a.len() == 1 =>
                            {
                                a[0].clone()
                            }
                            _ => Ty::Error,
                        };
                    }
                    // v1.3: `tx.send(v)` returns `()`; `rx.recv()`
                    // returns `Option<T>`; `tx.clone()` returns a
                    // second `Sender<T>`. v3.2: `tx.try_send(v)`
                    // returns `bool`; `rx.try_recv()` returns
                    // `Option<T>`.
                    if name == "send" {
                        return Ty::Unit;
                    }
                    if name == "try_send" {
                        return Ty::Bool;
                    }
                    if name == "recv" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, a)
                                if n == "Receiver" && a.len() == 1 =>
                            {
                                Ty::Named(
                                    "Option".to_string(),
                                    vec![a[0].clone()],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "try_recv" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, a)
                                if n == "Receiver" && a.len() == 1 =>
                            {
                                Ty::Named(
                                    "Option".to_string(),
                                    vec![a[0].clone()],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    // v3.2: `m.try_lock()` returns
                    // `Option<MutexGuard<T>>` (the `lock` shape
                    // above); `m.is_poisoned()` returns `bool`;
                    // the atomic methods return the payload type
                    // (`load`), `()` (`store`) or `bool`
                    // (`compare_exchange`).
                    if name == "try_lock" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, a) if n == "Mutex" && a.len() == 1 => {
                                Ty::Named(
                                    "Option".to_string(),
                                    vec![Ty::Named(
                                        "MutexGuard".to_string(),
                                        vec![a[0].clone()],
                                    )],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "is_poisoned" {
                        return Ty::Bool;
                    }
                    if name == "load" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _) if n == "AtomicBool" => Ty::Bool,
                            Ty::Named(n, _) if n == "AtomicI32" => {
                                Ty::Int(crate::typecheck::IntTy::I32)
                            }
                            Ty::Named(n, _) if n == "AtomicUsize" => {
                                Ty::Int(crate::typecheck::IntTy::I64)
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "store" {
                        return Ty::Unit;
                    }
                    if name == "compare_exchange" {
                        return Ty::Bool;
                    }
                    // `std::net` (docs/design/NET.md §1.1): the socket
                    // methods. `accept` / `read_up_to` return
                    // `Result`s (unwrapped by `?` via the
                    // `Expr::Try` arm above); `write_all` /
                    // `write_all_str` return `Result<(), String>`;
                    // `send_to` returns `Result<i32, String>`;
                    // `recv_from` returns
                    // `Result<(Vec<u8>, String), String>`.
                    if name == "accept" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _)
                                if n == "TcpListener" =>
                            {
                                Ty::Named(
                                    "Result".to_string(),
                                    vec![
                                        Ty::Named(
                                            "TcpStream".to_string(),
                                            vec![],
                                        ),
                                        Ty::String,
                                    ],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "read_up_to" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _)
                                if n == "TcpStream" =>
                            {
                                Ty::Named(
                                    "Result".to_string(),
                                    vec![
                                        Ty::Vec(Box::new(Ty::Int(
                                            crate::typecheck::IntTy::U8,
                                        ))),
                                        Ty::String,
                                    ],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "write_all" || name == "write_all_str" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _)
                                if n == "TcpStream" =>
                            {
                                Ty::Named(
                                    "Result".to_string(),
                                    vec![Ty::Unit, Ty::String],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "send_to" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _)
                                if n == "UdpSocket" =>
                            {
                                Ty::Named(
                                    "Result".to_string(),
                                    vec![
                                        Ty::Int(
                                            crate::typecheck::IntTy::I32,
                                        ),
                                        Ty::String,
                                    ],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "recv_from" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _)
                                if n == "UdpSocket" =>
                            {
                                Ty::Named(
                                    "Result".to_string(),
                                    vec![
                                        Ty::Tuple(vec![
                                            Ty::Vec(Box::new(Ty::Int(
                                                crate::typecheck::IntTy::U8,
                                            ))),
                                            Ty::String,
                                        ]),
                                        Ty::String,
                                    ],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    // v4.2 (docs/design/V4.2.md §1.5/§4.1): the
                    // socket extensions. `try_clone` returns the
                    // receiver's own socket type; `local_addr`
                    // returns `Result<String, String>`; the rest
                    // return `Result<(), String>`.
                    if name == "shutdown" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _)
                                if n == "TcpStream" =>
                            {
                                Ty::Named(
                                    "Result".to_string(),
                                    vec![Ty::Unit, Ty::String],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "try_clone" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _)
                                if n == "TcpListener"
                                    || n == "TcpStream"
                                    || n == "UdpSocket" =>
                            {
                                Ty::Named(
                                    "Result".to_string(),
                                    vec![
                                        Ty::Named(n.to_string(), vec![]),
                                        Ty::String,
                                    ],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "set_read_timeout"
                        || name == "set_write_timeout"
                    {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _)
                                if n == "TcpStream"
                                    || n == "UdpSocket" =>
                            {
                                Ty::Named(
                                    "Result".to_string(),
                                    vec![Ty::Unit, Ty::String],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "set_nonblocking" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _)
                                if n == "TcpListener"
                                    || n == "TcpStream"
                                    || n == "UdpSocket" =>
                            {
                                Ty::Named(
                                    "Result".to_string(),
                                    vec![Ty::Unit, Ty::String],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "local_addr" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, _)
                                if n == "TcpListener"
                                    || n == "TcpStream"
                                    || n == "UdpSocket" =>
                            {
                                Ty::Named(
                                    "Result".to_string(),
                                    vec![Ty::String, Ty::String],
                                )
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "clone" {
                        // v1.3: `tx.clone()` returns a second
                        // `Sender<T>`; any other base falls through
                        // to the `String::clone` arm below.
                        if let Ty::Named(n, a) = strip_refs(self.expr_ty(base))
                        {
                            if n == "Sender" && a.len() == 1 {
                                return Ty::Named(
                                    "Sender".to_string(),
                                    vec![a[0].clone()],
                                );
                            }
                        }
                    }
                    if name == "remove" {
                        // v4.10: Vec::remove returns the element;
                        // HashMap::remove returns bool.
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Vec(e) => *e,
                            _ => Ty::Bool,
                        };
                    }
                    if name == "get" {
                        let bt = strip_refs(self.expr_ty(base));
                        return match bt {
                            Ty::Named(n, a)
                                if n == "HashMap" && a.len() == 2 =>
                            {
                                Ty::Named("Option".to_string(), vec![a[1].clone()])
                            }
                            _ => Ty::Error,
                        };
                    }
                    if matches!(
                        name.as_str(),
                        "is_empty" | "starts_with" | "ends_with" | "contains"
                    ) {
                        return Ty::Bool;
                    }
                    if name == "find" {
                        return Ty::Int(crate::typecheck::IntTy::I32);
                    }
                    if matches!(name.as_str(), "trim" | "trim_start" | "trim_end")
                        || name == "to_string"
                        || matches!(name.as_str(), "to_lowercase" | "to_uppercase")
                        || name == "clone"
                    {
                        return Ty::String;
                    }
                    if matches!(
                        name.as_str(),
                        "to_ascii_lowercase" | "to_ascii_uppercase"
                    ) {
                        return Ty::Char;
                    }
                    if name == "split" || name == "lines" || name == "keys" {
                        return Ty::Vec(Box::new(Ty::String));
                    }
                    if name == "entries" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, a)
                                if n == "HashMap" && a.len() == 2 =>
                            {
                                Ty::Vec(Box::new(Ty::Tuple(vec![
                                    Ty::String,
                                    a[1].clone(),
                                ])))
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "values" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Named(n, a)
                                if n == "HashMap" && a.len() == 2 =>
                            {
                                Ty::Vec(Box::new(a[1].clone()))
                            }
                            _ => Ty::Error,
                        };
                    }
                    if name == "sort" {
                        return Ty::Unit;
                    }
                    if name == "read_line" || name == "read_bytes" {
                        return Ty::Named(
                            "Result".to_string(),
                            vec![Ty::String, Ty::String],
                        );
                    }
                    if name == "write_line" || name == "flush" {
                        return Ty::Named(
                            "Result".to_string(),
                            vec![Ty::Unit, Ty::String],
                        );
                    }
                    if name == "map" || name == "filter" || name == "collect" {
                        return match strip_refs(self.expr_ty(base)) {
                            Ty::Vec(e) => Ty::Vec(e),
                            _ => Ty::Error,
                        };
                    }
                    if name == "fold" {
                        return args
                            .first()
                            .map(|a| self.expr_ty(a))
                            .unwrap_or(Ty::Error);
                    }
                    // v4.11: calling a struct field that holds
                    // a closure (`s.f(args)`).
                    if let Ty::Fn(_, ret) = self.field_ty(base, name) {
                        return *ret;
                    }
                    // v1.1: a trait method call — its return type,
                    // with `Self` replaced by the receiver type (or
                    // the type parameter, for a bound call on `T`).
                    // Needed so chained trait calls
                    // (`x.doubled().show()`) resolve in the borrow
                    // checker too.
                    if let Some((method, _kind, recv_ast)) =
                        self.resolve_trait_call(base, name)
                    {
                        let (_, ret) = crate::traits::subst_trait_sig(
                            &method, &recv_ast,
                        );
                        return match ret {
                            Some(t) => self.resolve_ast_ty(&t),
                            None => Ty::Unit,
                        };
                    }
                }
                Ty::Error
            }
            Expr::Index { base, index } => match strip_refs(self.expr_ty(base)) {
                // v4.10: string slicing yields an owned String.
                Ty::String | Ty::Str => {
                    if matches!(index.as_ref(), Expr::Range { .. }) {
                        Ty::String
                    } else {
                        Ty::Char
                    }
                }
                Ty::Array(t, _) | Ty::Slice(t) | Ty::Vec(t) => {
                    // Phase 5b: `v[a..b]` is a slice of the elements.
                    if matches!(index.as_ref(), Expr::Range { .. }) {
                        Ty::Slice(t)
                    } else {
                        *t
                    }
                }
                _ => Ty::Error,
            },
            Expr::Struct { name, .. } => Ty::Named(name.clone(), vec![]),
            Expr::Field { base, name } => self.field_ty(base, name),
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => match self.block_tail_ty(then_branch) {
                Some(t) => t,
                None => match else_branch {
                    Some(e) => self.expr_ty(e),
                    None => Ty::Unit,
                },
            },
            Expr::Block(stmts) | Expr::UnsafeBlock(stmts) => {
                self.block_tail_ty(stmts).unwrap_or(Ty::Unit)
            }
            Expr::RawAddr { mutable, place } => Ty::RawPtr {
                mutable: *mutable,
                inner: Box::new(self.expr_ty(place)),
            },
            Expr::Asm { .. } => Ty::Unit,
            Expr::Loop(_) | Expr::While { .. } | Expr::For { .. } => Ty::Unit,
            Expr::Match { arms, .. } => arms
                .first()
                .map(|a| self.expr_ty(&a.body))
                .unwrap_or(Ty::Error),
            Expr::Range { start, .. } => Ty::Range(Box::new(self.expr_ty(start))),
            Expr::Cast { ty, .. } => self.resolve_ast_ty(ty),
            Expr::Try(expr) => match self.expr_ty(expr) {
                Ty::Named(n, args) if n == "Option" && args.len() == 1 => args[0].clone(),
                Ty::Named(n, args) if n == "Result" && args.len() == 2 => args[0].clone(),
                _ => Ty::Error,
            },
            // v4.0: `.await` unwraps a `Future<T>` to its `T`.
            Expr::Await(expr) => match self.expr_ty(expr) {
                Ty::Named(n, args) if n == "Future" && args.len() == 1 => args[0].clone(),
                _ => Ty::Error,
            },
            // v4.11: a closure literal's type, from the type
            // checker's record (only Copy-vs-Move matters here:
            // a closure value is always Move).
            Expr::Closure { id, .. } => match self
                .info
                .check_info
                .closures
                .iter()
                .find(|c| c.id == *id)
            {
                Some(info) => Ty::Fn(
                    info.params
                        .iter()
                        .map(|(_, t, _)| self.resolve_ast_ty(t))
                        .collect(),
                    Box::new(self.resolve_ast_ty(&info.ret)),
                ),
                None => Ty::Fn(vec![], Box::new(Ty::Error)),
            },
        }
    }

    /// Resolve a trait method call on `base` (v1.1): the trait
    /// method, its self kind, and the receiver type in AST form.
    /// Returns `None` when the call is not a trait call at all (an
    /// inherent method, a builtin, or a receiver the resolver cannot
    /// type) — the caller then falls through to its usual
    /// treatment — and on ambiguity, which the type checker has
    /// already rejected before the borrow checker runs.
    fn resolve_trait_call(
        &self,
        base: &Expr,
        name: &str,
    ) -> Option<(TraitMethod, SelfKind, Type)> {
        let bt = self.expr_ty(base);
        if bt == Ty::Error {
            return None;
        }
        let recv_ty = match &bt {
            Ty::Ref { inner, .. } => (**inner).clone(),
            _ => bt.clone(),
        };
        let recv_ast = crate::traits::ty_to_ast(&recv_ty)?;
        let resolved = match &recv_ty {
            Ty::Named(t, a)
                if a.is_empty() && self.cur_type_params.contains(t) =>
            {
                let bounds = self
                    .cur_bounds
                    .get(t)
                    .cloned()
                    .unwrap_or_default();
                crate::traits::resolve_trait_method_for_param(
                    &self.traits, name, &bounds,
                )
                .ok()?
            }
            _ => crate::traits::resolve_trait_method(
                &self.traits,
                &self.prog.trait_impls,
                name,
                &recv_ast,
            )
            .ok()?,
        };
        let (_trait_name, method) = resolved?;
        let kind = crate::traits::trait_self_kind(&method)?;
        Some((method, kind, recv_ast))
    }

    /// Resolve an AST type to a resolved type, using the type checker's
    /// struct/enum tables. Only needed for `as` casts.
    fn resolve_ast_ty(&self, t: &Type) -> Ty {
        match t {
            Type::Unit => Ty::Unit,
            Type::Ref { mutable, inner } => Ty::Ref {
                mutable: *mutable,
                inner: Box::new(self.resolve_ast_ty(inner)),
            },
            Type::RawPtr { mutable, inner } => Ty::RawPtr {
                mutable: *mutable,
                inner: Box::new(self.resolve_ast_ty(inner)),
            },
            Type::Array { inner, size } => {
                Ty::Array(Box::new(self.resolve_ast_ty(inner)), *size)
            }
            Type::Slice(inner) => Ty::Slice(Box::new(self.resolve_ast_ty(inner))),
            Type::Tuple(tys) => {
                Ty::Tuple(tys.iter().map(|t| self.resolve_ast_ty(t)).collect())
            }
            Type::Named(name, args) => {
                if let Some(it) = crate::typecheck::IntTy::from_name(name) {
                    return Ty::Int(it);
                }
                if let Some(ft) = crate::typecheck::FloatTy::from_name(name) {
                    return Ty::Float(ft);
                }
                match name.as_str() {
                    "bool" => Ty::Bool,
                    "char" => Ty::Char,
                    "str" => Ty::Str,
                    "String" => Ty::String,
                    "Vec" if args.len() == 1 => {
                        Ty::Vec(Box::new(self.resolve_ast_ty(&args[0])))
                    }
                    "Box" if args.len() == 1 => {
                        Ty::Box(Box::new(self.resolve_ast_ty(&args[0])))
                    }
                    "Option" if args.len() == 1 => Ty::Named(
                        "Option".to_string(),
                        vec![self.resolve_ast_ty(&args[0])],
                    ),
                    "Result" if args.len() == 2 => Ty::Named(
                        "Result".to_string(),
                        vec![self.resolve_ast_ty(&args[0]), self.resolve_ast_ty(&args[1])],
                    ),
                    // B0c (G-10): `HashMap<String, V>` (only used
                    // for `as` casts, like the other arms here).
                    "HashMap" if args.len() == 2 => Ty::Named(
                        "HashMap".to_string(),
                        vec![Ty::String, self.resolve_ast_ty(&args[1])],
                    ),
                    _ => {
                        // v1.1: a type parameter of the function
                        // being checked is its own type (so the
                        // return type of a trait call on a `T`
                        // receiver round-trips).
                        if args.is_empty()
                            && self.cur_type_params.contains(name)
                        {
                            return Ty::Named(name.clone(), vec![]);
                        }
                        if self.info.structs.contains_key(name)
                            || self.info.enums.contains_key(name)
                        {
                            Ty::Named(name.clone(), vec![])
                        } else {
                            Ty::Error
                        }
                    }
                }
            }
            // v4.0: `dyn Trait` / `impl Trait` never appear in an
            // `as` cast; the borrow checker has nothing to resolve
            // here (the type checker has already validated them).
            Type::Dyn(_) | Type::ImplTrait(_) => Ty::Error,
            // v4.11: closure/function value type.
            Type::Fn { params, ret } => Ty::Fn(
                params.iter().map(|t| self.resolve_ast_ty(t)).collect(),
                Box::new(self.resolve_ast_ty(ret)),
            ),
        }
    }

    /// Type of a block's tail value, if it has one.
    fn block_tail_ty(&self, stmts: &[Stmt]) -> Option<Ty> {
        match stmts.last() {
            Some(Stmt::Expr(e, false, _)) => Some(self.expr_ty(e)),
            _ => None,
        }
    }

    /// A bare unit variant name (e.g. `Red` for `enum Color { Red }`)
    /// that unambiguously names one variant — mirroring the type
    /// checker's `bare_unit_variant`. Used to tell a variant pattern
    /// from a binding pattern.
    fn bare_unit_variant(&self, name: &str) -> Option<String> {
        let mut found: Option<String> = None;
        for (enum_name, variants) in &self.info.enums {
            for (vname, fields) in variants {
                if vname == name && fields.is_empty() {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(enum_name.clone());
                }
            }
        }
        found
    }

    // ---------- places ----------

    /// Resolve a place expression to the variable(s) it may refer to.
    /// Pure: reads `vars`/`scopes` only, changes no state. A deref of a
    /// variable follows that variable's recorded borrow origins; a deref
    /// of anything else tracks the place holding the reference (its
    /// ultimate referent is untracked — see the header note).
    fn resolve_place(&self, e: &Expr) -> PlaceRes {
        match e {
            Expr::Ident(name) => match self.lookup_var(name) {
                Some(id) => PlaceRes {
                    roots: vec![(id, vec![])],
                    intermediates: vec![],
                },
                None => PlaceRes::default(), // a const: not a trackable place
            },
            Expr::Field { base, name } => {
                let mut res = self.resolve_place(base);
                for (_, path) in &mut res.roots {
                    path.push(PathElem::Field(name.clone()));
                }
                res
            }
            Expr::Index { base, .. } => {
                let mut res = self.resolve_place(base);
                for (_, path) in &mut res.roots {
                    path.push(PathElem::Index);
                }
                res
            }
            Expr::Unary {
                op: UnOp::Deref,
                expr,
            } => match expr.as_ref() {
                Expr::Ident(name) => match self.lookup_var(name) {
                    Some(id) => {
                        let mut res = PlaceRes::default();
                        // Reborrowing through a `&mut` freezes the
                        // original reference (verified against rustc);
                        // through a shared `&` it does not.
                        let freezes = matches!(
                            self.vars.get(&id).map(|v| &v.ty),
                            Some(Ty::Ref {
                                mutable: true,
                                ..
                            })
                        );
                        if freezes {
                            res.intermediates.push(id);
                        }
                        let origins = self
                            .vars
                            .get(&id)
                            .map(|v| v.borrow_of.clone())
                            .unwrap_or_default();
                        let locals: Vec<(VarId, Vec<PathElem>)> = origins
                            .iter()
                            .filter_map(|o| match o {
                                Origin::Local(root, path) => {
                                    Some((*root, path.clone()))
                                }
                                _ => None,
                            })
                            .collect();
                        if locals.is_empty() {
                            // The referent is not a tracked local (a
                            // constant, an unknown origin, or a
                            // parameter's referent): track the reference
                            // variable itself.
                            res.roots.push((id, vec![PathElem::Deref]));
                        } else {
                            res.roots = locals;
                        }
                        res
                    }
                    None => PlaceRes::default(),
                },
                _ => {
                    // `*(<place>)`: the referent is untracked, but the
                    // place holding the reference is.
                    let mut res = self.resolve_place(expr);
                    for (_, path) in &mut res.roots {
                        path.push(PathElem::Deref);
                    }
                    res
                }
            },
            _ => PlaceRes::default(),
        }
    }

    /// Walk the value sub-expressions of a place (array indices) and
    /// record a use of the place's root variable (Analyze pass). In the
    /// Check pass this only walks index expressions; the root itself is
    /// checked by the caller from the `PlaceRes`.
    fn walk_place_parts(&mut self, e: &Expr) -> Result<(), BorrowError> {
        match e {
            Expr::Ident(name) => {
                if let Some(id) = self.lookup_var(name) {
                    self.record_use(id);
                }
                Ok(())
            }
            Expr::Field { base, .. } => self.walk_place_parts(base),
            Expr::Index { base, index } => {
                self.walk_place_parts(base)?;
                self.check_expr(index, Ctx::Read, Dest::Transient)
            }
            Expr::Unary {
                op: UnOp::Deref,
                expr,
            } => match expr.as_ref() {
                Expr::Ident(name) => {
                    if let Some(id) = self.lookup_var(name) {
                        self.record_use(id);
                    }
                    Ok(())
                }
                _ => self.check_expr(expr, Ctx::Read, Dest::Transient),
            },
            _ => self.check_expr(e, Ctx::Read, Dest::Transient),
        }
    }

    fn format_place(&self, root: VarId, path: &[PathElem]) -> String {
        let mut s = self
            .vars
            .get(&root)
            .map(|v| v.name.clone())
            .unwrap_or_default();
        for elem in path {
            match elem {
                PathElem::Field(n) => {
                    s.push('.');
                    s.push_str(n);
                }
                PathElem::Index => s.push_str("[_]"),
                PathElem::Deref => {
                    s = format!("*({s})");
                }
            }
        }
        s
    }

    // ---------- loans ----------

    /// Check a use of a place's roots: the root must not have been moved,
    /// and no conflicting loan may be live. A read is blocked only by a
    /// mutable loan; a move or a write is blocked by any loan.
    fn check_place_roots(
        &self,
        roots: &[(VarId, Vec<PathElem>)],
        kind: UseKind,
    ) -> Result<(), BorrowError> {
        for (root, path) in roots {
            let Some(state) = self.vars.get(root) else {
                continue;
            };
            if state.moved {
                return self.err(format!(
                    "use of moved value `{}` (moved at line {})",
                    state.name, state.moved_line
                ));
            }
            for loan in &self.loans {
                if loan.root == *root && paths_overlap(&loan.path, path) {
                    let place = self.format_place(*root, path);
                    match kind {
                        UseKind::Read if loan.mutable => {
                            return self.err(format!(
                                "cannot use `{place}` because it is mutably borrowed"
                            ));
                        }
                        UseKind::Move => {
                            return self.err(format!(
                                "cannot move out of `{place}` because it is borrowed"
                            ));
                        }
                        UseKind::Write => {
                            return self.err(format!(
                                "cannot assign to `{place}` because it is borrowed"
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }

    /// Check the intermediate variables of a place (variables
    /// dereferenced on the way to it): each is read, so it must not have
    /// been moved and must not be mutably borrowed.
    fn check_place_intermediates(&self, res: &PlaceRes) -> Result<(), BorrowError> {
        for id in &res.intermediates {
            let Some(state) = self.vars.get(id) else {
                continue;
            };
            if state.moved {
                return self.err(format!(
                    "use of moved value `{}` (moved at line {})",
                    state.name, state.moved_line
                ));
            }
            for loan in &self.loans {
                if loan.root == *id && loan.mutable && paths_overlap(&loan.path, &[]) {
                    return self.err(format!(
                        "cannot use `{}` because it is mutably borrowed",
                        state.name
                    ));
                }
            }
        }
        Ok(())
    }

    /// Borrowers whose loans are shadowed by a reborrow through
    /// `intermediates`: the intermediates themselves, plus (transitively)
    /// any variable whose loan was itself created by reborrowing through
    /// a shadowed variable. A shadowed loan does not conflict with the
    /// new borrow — the new borrow is derived from it.
    fn shadowed_borrowers(&self, intermediates: &[VarId]) -> HashSet<VarId> {
        let mut set: HashSet<VarId> = intermediates.iter().copied().collect();
        loop {
            let mut changed = false;
            for loan in &self.loans {
                if let Some(v) = loan.derived_from {
                    if set.contains(&loan.borrower_as_var().unwrap_or(u32::MAX))
                        && !set.contains(&v)
                    {
                        // The loan's borrower is shadowed, and the loan
                        // was created by reborrowing through `v`: `v`
                        // is shadowed too.
                        set.insert(v);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        set
    }

    /// Create the loan(s) for `&place` / `&mut place`, after the caller
    /// has checked that the place itself may be borrowed. `dest` is who
    /// holds the new borrow. Also creates "freeze" loans on the
    /// intermediate variables (reborrowing through a `&mut` freezes it)
    /// and propagates freezes held by those intermediates, so a reborrow
    /// chain keeps the whole chain frozen.
    fn create_borrow(
        &mut self,
        res: &PlaceRes,
        mutable: bool,
        dest: Dest,
        line: usize,
    ) -> Result<(), BorrowError> {
        // Conflict check, ignoring loans shadowed by this reborrow.
        let shadowed = self.shadowed_borrowers(&res.intermediates);
        for (root, path) in &res.roots {
            for loan in &self.loans {
                if loan.root != *root || !paths_overlap(&loan.path, path) {
                    continue;
                }
                if let Some(b) = loan.borrower_as_var() {
                    if shadowed.contains(&b) {
                        continue;
                    }
                }
                let name = self
                    .vars
                    .get(root)
                    .map(|v| v.name.clone())
                    .unwrap_or_default();
                if mutable {
                    if loan.mutable {
                        return self.err(format!(
                            "cannot borrow `{name}` as mutable more than once at a time (first borrowed at line {})",
                            loan.line
                        ));
                    }
                    return self.err(format!(
                        "cannot borrow `{name}` as mutable because it is also borrowed as immutable (borrowed at line {})",
                        loan.line
                    ));
                } else if loan.mutable {
                    return self.err(format!(
                        "cannot borrow `{name}` as immutable because it is also borrowed as mutable (borrowed at line {})",
                        loan.line
                    ));
                }
            }
        }
        // Liveness rule: the borrowed place must outlive the holder.
        let borrower = match dest {
            Dest::Var(v) => Borrower::Var(v),
            Dest::Transient => Borrower::Transient,
            Dest::Escaped => Borrower::Escaped,
        };
        if let Dest::Var(d) = dest {
            let ddepth = self.vars.get(&d).map(|v| v.depth).unwrap_or(0);
            for (root, _) in &res.roots {
                if let Some(rstate) = self.vars.get(root) {
                    if rstate.depth > ddepth {
                        return self.err(format!(
                            "borrowed value `{}` does not live long enough",
                            rstate.name
                        ));
                    }
                }
            }
        } else if dest == Dest::Transient {
            for (root, _) in &res.roots {
                if let Some(rstate) = self.vars.get(root) {
                    if rstate.depth > self.stmt_depth {
                        return self.err(format!(
                            "borrowed value `{}` does not live long enough",
                            rstate.name
                        ));
                    }
                }
            }
        }
        let derived_from = res.intermediates.first().copied();
        for (root, path) in &res.roots {
            self.loans.push(Loan {
                root: *root,
                path: path.clone(),
                mutable,
                borrower,
                derived_from,
                freeze: false,
                line,
            });
        }
        // Freeze the intermediates, and propagate any freeze they hold.
        let mut extra_freezes: Vec<Loan> = Vec::new();
        for id in &res.intermediates {
            extra_freezes.push(Loan {
                root: *id,
                path: vec![],
                mutable: false,
                borrower,
                derived_from: Some(*id),
                freeze: true,
                line,
            });
            for loan in &self.loans {
                if loan.freeze && loan.borrower_as_var() == Some(*id) {
                    extra_freezes.push(Loan {
                        root: loan.root,
                        path: loan.path.clone(),
                        mutable: false,
                        borrower,
                        derived_from: Some(*id),
                        freeze: true,
                        line,
                    });
                }
            }
        }
        self.loans.extend(extra_freezes);
        Ok(())
    }

    /// A variable holding a reference was moved/copied into `dest`:
    /// move its loans to the destination (for a `&mut`, which is `Move`)
    /// or duplicate them there (for a `&T`, which is `Copy` and stays
    /// live in the source too).
    fn transfer_loans(&mut self, from: VarId, dest: Dest, copy: bool) {
        let borrower = match dest {
            Dest::Var(v) => Borrower::Var(v),
            Dest::Transient => Borrower::Transient,
            Dest::Escaped => Borrower::Escaped,
        };
        if copy {
            if let Dest::Var(_) | Dest::Escaped = dest {
                let mut dupes: Vec<Loan> = Vec::new();
                for loan in &self.loans {
                    if loan.borrower_as_var() == Some(from) {
                        let mut l = loan.clone();
                        l.borrower = borrower;
                        dupes.push(l);
                    }
                }
                self.loans.extend(dupes);
            }
        } else {
            for loan in &mut self.loans {
                if loan.borrower_as_var() == Some(from) {
                    loan.borrower = borrower;
                }
            }
        }
    }

    /// Drop every loan held by `var` (its old value is replaced).
    fn kill_loans_of(&mut self, var: VarId) {
        self.loans
            .retain(|l| l.borrower_as_var() != Some(var));
    }

    // ---------- origin analysis ----------

    /// Origins of the reference(s) a value expression may hold. Empty
    /// means "holds no reference to a local" (a plain value, or a
    /// reference to a constant). `Origin::Unknown` is listed explicitly
    /// when the origin cannot be determined.
    fn expr_borrow_of(&self, e: &Expr) -> Vec<Origin> {
        match e {
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Char(_)
            | Expr::Bool(_) => vec![],
            Expr::Ident(name) => match self.lookup_var(name) {
                Some(id) => self
                    .vars
                    .get(&id)
                    .map(|v| v.borrow_of.clone())
                    .unwrap_or(vec![Origin::Unknown]),
                None => vec![], // a const: borrows nothing local
            },
            Expr::Tuple(elems) | Expr::Array(elems) => {
                union_origins(elems.iter().map(|e| self.expr_borrow_of(e)))
            }
            Expr::Unary { op, expr } => match op {
                UnOp::Ref | UnOp::RefMut => {
                    // v4.10: `&s[a..b]` is an owned String copy,
                    // not a borrow of `s`.
                    if let Expr::Index { base, index } = expr.as_ref() {
                        if matches!(index.as_ref(), Expr::Range { .. })
                            && matches!(
                                strip_refs(self.expr_ty(base)),
                                Ty::String | Ty::Str
                            )
                        {
                            return vec![];
                        }
                    }
                    let res = self.resolve_place(expr);
                    if res.roots.is_empty() {
                        if is_literal_expr(expr) {
                            vec![]
                        } else if is_place_shaped(expr) {
                            // A place that does not resolve (yet): the
                            // variable is declared inside the value
                            // being inspected (e.g. a block tail `&x`)
                            // and has not been walked yet, or it is a
                            // const. Its origin is unknown here; the
                            // real check runs when the value is walked.
                            vec![Origin::Unknown]
                        } else {
                            vec![Origin::Temp]
                        }
                    } else {
                        res.roots
                            .into_iter()
                            .map(|(r, p)| Origin::Local(r, p))
                            .collect()
                    }
                }
                UnOp::Deref => {
                    if matches!(self.expr_ty(expr), Ty::Ref { .. }) {
                        // A reference obtained by dereferencing: its
                        // origin is untracked (`&&T`).
                        vec![Origin::Unknown]
                    } else {
                        vec![]
                    }
                }
                UnOp::Neg | UnOp::Not => vec![],
            },
            Expr::Binary { .. } | Expr::Range { .. } | Expr::Cast { .. } => vec![],
            Expr::Call { callee, args } => {
                if let Expr::Ident(name) = callee.as_ref() {
                    match name.as_str() {
                        "println!" | "print!" | "panic!" | "String::from"
                        | "format!" | "assert!" | "assert_eq!"
                        | "std::process::run_capture" => {
                            return vec![];
                        }
                        "std::env::args"
                        | "std::fs::read_to_string"
                        | "std::fs::write"
                        | "std::fs::write_bytes"
                        | "std::fs::append"
                        | "std::fs::append_bytes"
                        | "std::time::unix_now"
                        | "std::time::unix_now_parts"
                        | "std::time::unix_now_millis"
                        | "std::time::monotonic_nanos"
                        | "std::time::elapsed_nanos"
                        | "std::time::elapsed_millis"
                        | "std::fs::set_executable"
                        | "std::fs::create_dir_all"
                        | "std::fs::remove_file"
                        | "std::fs::remove_dir"
                        | "std::fs::read_dir"
                        | "std::env::current_dir"
                        | "std::io::read_stdin_line"
                        | "std::io::read_stdin_bytes"
                        | "std::io::read_fd"
                        | "std::io::write_fd"
                        | "std::io::close_fd"
                        | "__ferra_io_open"
                        | "std::process::spawn"
                        | "std::process::spawn_pipe"
                        | "std::process::wait"
                        | "std::process::id"
                        | "std::process::exit" => {
                            // B0b: these return owned values (or
                            // `()`) that borrow from nothing local;
                            // their arguments are only read.
                            return vec![];
                        }
                        // v1.2: a `Mutex` / `JoinHandle` borrows from
                        // nothing local — the mutex box and the handle
                        // box are heap values, and the spawn argument
                        // is moved into the thread.
                        "Mutex::new" | "std::thread::spawn" => {
                            return vec![];
                        }
                        "vec!" => {
                            return union_origins(
                                args.iter().map(|a| self.expr_borrow_of(a)),
                            );
                        }
                        "Some" | "Ok" | "Err" => {
                            return union_origins(
                                args.iter().map(|a| self.expr_borrow_of(a)),
                            );
                        }
                        _ => {}
                    }
                    if name.contains("::") {
                        return union_origins(
                            args.iter().map(|a| self.expr_borrow_of(a)),
                        );
                    }
                }
                // A call returning a reference is assumed to borrow from
                // its reference-typed arguments; with no such argument
                // it borrows a constant.
                let ret = self.expr_ty(e);
                if !contains_ref(&ret) {
                    return vec![];
                }
                let mut origins: Vec<Origin> = Vec::new();
                let mut saw_ref_arg = false;
                for arg in args {
                    if contains_ref(&self.expr_ty(arg)) {
                        saw_ref_arg = true;
                        for o in self.expr_borrow_of(arg) {
                            if !origins.contains(&o) {
                                origins.push(o);
                            }
                        }
                    }
                }
                if !saw_ref_arg {
                    vec![]
                } else {
                    origins
                }
            }
            Expr::Index { base, .. } | Expr::Field { base, .. } => {
                self.expr_borrow_of(base)
            }
            Expr::Struct { fields, .. } => union_origins(
                fields.iter().map(|(_, v)| self.expr_borrow_of(v)),
            ),
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => {
                let mut origins = match self.block_tail_origins(then_branch) {
                    Some(o) => o,
                    None => vec![],
                };
                if let Some(e) = else_branch {
                    for o in self.expr_borrow_of(e) {
                        if !origins.contains(&o) {
                            origins.push(o);
                        }
                    }
                }
                origins
            }
            Expr::Block(stmts) | Expr::UnsafeBlock(stmts) => {
                self.block_tail_origins(stmts).unwrap_or_default()
            }
            Expr::RawAddr { .. } => vec![],
            Expr::Asm { operands, .. } => union_origins(operands.iter().map(|o| match o {
                AsmOperand::In { expr, .. } => self.expr_borrow_of(expr),
                AsmOperand::InOut { place, .. } => self.expr_borrow_of(place),
                _ => vec![],
            })),
            Expr::Loop(_) | Expr::While { .. } | Expr::For { .. } => vec![],
            Expr::Match { arms, .. } => union_origins(
                arms.iter().map(|a| self.expr_borrow_of(&a.body)),
            ),
            Expr::Try(expr) => self.expr_borrow_of(expr),
            Expr::Await(expr) => self.expr_borrow_of(expr),
            // v4.11: a closure value borrows nothing (captures
            // are owned by its environment).
            Expr::Closure { .. } => vec![],
        }
    }

    /// Origins of a block's tail value, if it has one.
    fn block_tail_origins(&self, stmts: &[Stmt]) -> Option<Vec<Origin>> {
        match stmts.last() {
            Some(Stmt::Expr(e, false, _)) => Some(self.expr_borrow_of(e)),
            _ => None,
        }
    }

    /// A value with these origins is stored into a variable at
    /// `dest_depth`: every borrowed place must outlive that variable,
    /// and no temporary may be stored at all.
    fn check_origins_store(
        &self,
        origins: &[Origin],
        dest_depth: usize,
    ) -> Result<(), BorrowError> {
        for o in origins {
            match o {
                Origin::Temp => {
                    return self.err(
                        "cannot store a reference to a temporary value; \
                         the temporary is dropped at the end of this statement"
                            .to_string(),
                    );
                }
                Origin::Local(root, _) => {
                    if let Some(state) = self.vars.get(root) {
                        if state.depth > dest_depth {
                            return self.err(format!(
                                "borrowed value `{}` does not live long enough",
                                state.name
                            ));
                        }
                    }
                }
                Origin::Unknown => {}
            }
        }
        Ok(())
    }

    // ---------- escaping values ----------

    /// Check that no borrow inside a value that escapes (a `return`, or
    /// a block tail flowing into a transient position) dangles: every
    /// borrowed place must be declared at depth `<= max_depth` (for a
    /// return that means a parameter, depth 1).
    fn check_escaped_value(
        &self,
        e: &Expr,
        max_depth: usize,
        ctx: EscapeCtx,
    ) -> Result<(), BorrowError> {
        if self.mode != Mode::Check {
            return Ok(());
        }
        match e {
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Char(_)
            | Expr::Bool(_)
            | Expr::Binary { .. }
            | Expr::Range { .. }
            | Expr::Cast { .. }
            | Expr::Loop(_)
            | Expr::While { .. }
            | Expr::For { .. } => Ok(()),
            Expr::Ident(name) => {
                if let Some(id) = self.lookup_var(name) {
                    let origins = self
                        .vars
                        .get(&id)
                        .map(|v| v.borrow_of.clone())
                        .unwrap_or_default();
                    self.check_origins_escape(&origins, max_depth, ctx)
                } else {
                    Ok(())
                }
            }
            Expr::Tuple(elems) | Expr::Array(elems) => {
                for elem in elems {
                    self.check_escaped_value(elem, max_depth, ctx)?;
                }
                Ok(())
            }
            Expr::Unary { op, expr } => match op {
                UnOp::Ref | UnOp::RefMut => {
                    let res = self.resolve_place(expr);
                    if res.roots.is_empty() {
                        if is_literal_expr(expr) {
                            Ok(())
                        } else {
                            self.err(match ctx {
                                EscapeCtx::Return => {
                                    "cannot return a reference to a temporary value"
                                        .to_string()
                                }
                                EscapeCtx::BlockTail => {
                                    "borrowed value does not live long enough"
                                        .to_string()
                                }
                            })
                        }
                    } else {
                        let origins: Vec<Origin> = res
                            .roots
                            .into_iter()
                            .map(|(r, p)| Origin::Local(r, p))
                            .collect();
                        self.check_origins_escape(&origins, max_depth, ctx)
                    }
                }
                UnOp::Deref => {
                    if matches!(self.expr_ty(expr), Ty::Ref { .. }) {
                        self.err(match ctx {
                            EscapeCtx::Return => {
                                "cannot return a reference with unknown origin; \
                                 only references to function parameters may be returned"
                                    .to_string()
                            }
                            EscapeCtx::BlockTail => {
                                "borrowed value does not live long enough".to_string()
                            }
                        })
                    } else {
                        Ok(())
                    }
                }
                UnOp::Neg | UnOp::Not => Ok(()),
            },
            Expr::Call { callee, args } => {
                // The result may borrow from the call's reference-typed
                // arguments; check those. (Calls returning a plain value
                // or `()` carry no borrow out.)
                let ret = self.expr_ty(e);
                if !contains_ref(&ret) {
                    return Ok(());
                }
                if let Expr::Ident(name) = callee.as_ref() {
                    if matches!(name.as_str(), "println!" | "print!" | "panic!" | "String::from" | "vec!" | "assert!" | "assert_eq!" | "std::process::run_capture") {
                        return Ok(());
                    }
                }
                for arg in args {
                    if contains_ref(&self.expr_ty(arg)) {
                        self.check_escaped_value(arg, max_depth, ctx)?;
                    }
                }
                Ok(())
            }
            Expr::Index { base, .. } | Expr::Field { base, .. } => {
                self.check_escaped_value(base, max_depth, ctx)
            }
            Expr::Struct { fields, .. } => {
                for (_, v) in fields {
                    self.check_escaped_value(v, max_depth, ctx)?;
                }
                Ok(())
            }
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => {
                if let Some(Stmt::Expr(e, false, _)) = then_branch.last() {
                    self.check_escaped_value(e, max_depth, ctx)?;
                }
                if let Some(e) = else_branch {
                    self.check_escaped_value(e, max_depth, ctx)?;
                }
                Ok(())
            }
            Expr::Block(stmts) | Expr::UnsafeBlock(stmts) => {
                if let Some(Stmt::Expr(e, false, _)) = stmts.last() {
                    self.check_escaped_value(e, max_depth, ctx)?;
                }
                Ok(())
            }
            Expr::RawAddr { .. } | Expr::Asm { .. } => Ok(()),
            Expr::Match { arms, .. } => {
                for arm in arms {
                    self.check_escaped_value(&arm.body, max_depth, ctx)?;
                }
                Ok(())
            }
            Expr::Try(expr) => self.check_escaped_value(expr, max_depth, ctx),
            Expr::Await(expr) => self.check_escaped_value(expr, max_depth, ctx),
            // v4.11: a closure value itself carries no borrow
            // (captures are owned by its environment).
            Expr::Closure { .. } => Ok(()),
        }
    }

    fn check_origins_escape(
        &self,
        origins: &[Origin],
        max_depth: usize,
        ctx: EscapeCtx,
    ) -> Result<(), BorrowError> {
        for o in origins {
            match o {
                Origin::Temp => {
                    return self.err(match ctx {
                        EscapeCtx::Return => {
                            "cannot return a reference to a temporary value".to_string()
                        }
                        EscapeCtx::BlockTail => {
                            "borrowed value does not live long enough".to_string()
                        }
                    });
                }
                Origin::Local(root, _) => {
                    if let Some(state) = self.vars.get(root) {
                        // v4.11: a reference to a capture would
                        // dangle when the closure environment is
                        // dropped; captures are not parameters.
                        if ctx == EscapeCtx::Return && state.capture {
                            return self.err(format!(
                                "cannot return a reference to captured variable `{}`: the capture is owned by the closure environment; return an owned value (clone it) instead",
                                state.name
                            ));
                        }
                        // Phase 5b: a reference into a Vec/array owned
                        // by this function must not escape it — the
                        // Vec's buffer is freed (and a stack array's
                        // frame is popped) when the function returns,
                        // so a returned slice into it would dangle. (A
                        // slice borrowed from a slice parameter is
                        // fine: its data is owned by the caller.)
                        if ctx == EscapeCtx::Return
                            && matches!(state.ty, Ty::Vec(_) | Ty::Array(..))
                        {
                            return self.err(format!(
                                "cannot return a reference into `{}` because it is owned by this function and dropped when the function returns; return an owned value instead",
                                state.name
                            ));
                        }
                        if state.depth > max_depth {
                            return self.err(match ctx {
                                EscapeCtx::Return => format!(
                                    "cannot return a reference to local variable `{}`",
                                    state.name
                                ),
                                EscapeCtx::BlockTail => format!(
                                    "borrowed value `{}` does not live long enough",
                                    state.name
                                ),
                            });
                        }
                    }
                }
                Origin::Unknown => {
                    return self.err(match ctx {
                        EscapeCtx::Return => {
                            "cannot return a reference with unknown origin; \
                             only references to function parameters may be returned"
                                .to_string()
                        }
                        EscapeCtx::BlockTail => {
                            "borrowed value does not live long enough".to_string()
                        }
                    });
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UseKind {
    Read,
    Move,
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscapeCtx {
    Return,
    BlockTail,
}

/// Two place paths overlap when one is a prefix of the other — except
/// across a dereference: a reference value and its referent are different
/// storage, so `[]` and `[Deref]` do not overlap (copying a reference
/// while its referent is borrowed is fine, verified against rustc).
fn paths_overlap(a: &[PathElem], b: &[PathElem]) -> bool {
    let n = a
        .iter()
        .zip(b.iter())
        .take_while(|(x, y)| x == y)
        .count();
    if n == a.len() && n == b.len() {
        return true;
    }
    if n == a.len() {
        return !matches!(b[n], PathElem::Deref);
    }
    if n == b.len() {
        return !matches!(a[n], PathElem::Deref);
    }
    false
}

fn union_origins<I>(iters: I) -> Vec<Origin>
where
    I: Iterator<Item = Vec<Origin>>,
{
    let mut out: Vec<Origin> = Vec::new();
    for origins in iters {
        for o in origins {
            if !out.contains(&o) {
                out.push(o);
            }
        }
    }
    out
}

/// True for a literal value: borrowing one is constant promotion
/// (`&5`, `&"s"`), not a borrow of a temporary.
fn is_literal_expr(e: &Expr) -> bool {
    matches!(
        e,
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Char(_) | Expr::Bool(_)
    )
}

/// Is `e` shaped like a place (a variable, a field/index of a place, or
/// a dereference)? Used to tell "a borrow of a place that does not
/// resolve (yet)" apart from "a borrow of a temporary".
fn is_place_shaped(e: &Expr) -> bool {
    matches!(
        e,
        Expr::Ident(_)
            | Expr::Field { .. }
            | Expr::Index { .. }
            | Expr::Unary {
                op: UnOp::Deref,
                ..
            }
    )
}

/// Split a numeric literal into (digits, suffix), mirroring the type
/// checker.
fn split_suffix(s: &str) -> (&str, Option<&str>) {
    let idx = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
    let (digits, suffix) = s.split_at(idx);
    (digits, if suffix.is_empty() { None } else { Some(suffix) })
}

impl<'a> BChecker<'a> {
    // ---------- blocks / statements ----------

    fn check_block(
        &mut self,
        stmts: &[Stmt],
        dest: Dest,
        value_ctx: Option<Ctx>,
    ) -> Result<(), BorrowError> {
        self.check_block_ctx(stmts, dest, value_ctx, EscapeCtx::BlockTail)
    }

    /// Like `check_block`, but the block's tail value escapes with the
    /// given meaning (a function body's tail is its return value).
    fn check_block_ctx(
        &mut self,
        stmts: &[Stmt],
        dest: Dest,
        value_ctx: Option<Ctx>,
        escape_ctx: EscapeCtx,
    ) -> Result<(), BorrowError> {
        self.scopes.push(HashMap::new());
        let result = self.check_block_stmts(stmts, dest, value_ctx, escape_ctx);
        let pop = self.pop_scope();
        result.and(pop)
    }

    fn check_block_stmts(
        &mut self,
        stmts: &[Stmt],
        dest: Dest,
        value_ctx: Option<Ctx>,
        escape_ctx: EscapeCtx,
    ) -> Result<(), BorrowError> {
        let n = stmts.len();
        for (i, stmt) in stmts.iter().enumerate() {
            if i + 1 == n {
                if let Stmt::Expr(e, false, _) = stmt {
                    if let Some(ctx) = value_ctx {
                        // Tail value: it flows out of the block.
                        self.stmt_preamble(stmt);
                        if !matches!(dest, Dest::Var(_)) {
                            // It escapes into a transient/escaped
                            // position: no borrow of a block-local may
                            // escape.
                            let max_depth = self.scopes.len() - 1;
                            self.check_escaped_value(e, max_depth, escape_ctx)?;
                        }
                        self.check_expr(e, ctx, dest)?;
                        continue;
                    }
                }
            }
            self.check_stmt(stmt)?;
        }
        Ok(())
    }

    /// Start-of-statement bookkeeping: a fresh sequence number, the
    /// current line, the statement's scope depth, and (Check pass) dropping
    /// loans whose holder is no longer live.
    fn stmt_preamble(&mut self, stmt: &Stmt) {
        self.seq += 1;
        if let Some(line) = stmt_line(stmt) {
            self.cur_line = line;
        }
        self.stmt_depth = self.scopes.len();
        if self.mode == Mode::Check {
            self.kill_dead_loans();
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt) -> Result<(), BorrowError> {
        self.stmt_preamble(stmt);
        match stmt {
            Stmt::Let {
                name,
                value,
                ..
            } => {
                // Declare first (unbound) so the initializer is checked
                // before the new name comes into scope.
                let id = self.declare_unbound(name);
                let depth = self.vars.get(&id).map(|v| v.depth).unwrap_or(0);
                if let Some(v) = value {
                    // The new variable's borrow origins come from the
                    // initializer; they must outlive the new variable.
                    let origins = self.expr_borrow_of(v);
                    if self.mode == Mode::Check {
                        self.check_origins_store(&origins, depth)?;
                    }
                    if let Some(state) = self.vars.get_mut(&id) {
                        state.borrow_of = origins;
                    }
                    self.check_expr(v, Ctx::Move, Dest::Var(id))?;
                }
                self.bind(name, id);
                Ok(())
            }
            // v1.3: `let (a, b) = expr;` — declare every name
            // first (unbound, so the initializer cannot see them),
            // then move the whole tuple value in. Each name takes
            // the value's borrow origins (a conservative whole:
            // the tuple holds no per-element origin tracking, and
            // channel tuples hold no references at all).
            Stmt::LetTuple { names, value, .. } => {
                let ids: Vec<_> =
                    names.iter().map(|n| self.declare_unbound(n)).collect();
                let depth = ids
                    .first()
                    .and_then(|id| self.vars.get(id).map(|v| v.depth))
                    .unwrap_or(0);
                let origins = self.expr_borrow_of(value);
                if self.mode == Mode::Check {
                    self.check_origins_store(&origins, depth)?;
                }
                for id in &ids {
                    if let Some(state) = self.vars.get_mut(id) {
                        state.borrow_of = origins.clone();
                    }
                }
                self.check_expr(value, Ctx::Move, Dest::Transient)?;
                for (name, id) in names.iter().zip(ids.iter()) {
                    self.bind(name, *id);
                }
                Ok(())
            }
            Stmt::Return(expr, _) => {
                if let Some(e) = expr {
                    // The returned value escapes the function: only
                    // references to parameters may escape.
                    self.check_escaped_value(e, 1, EscapeCtx::Return)?;
                    self.check_expr(e, Ctx::Move, Dest::Transient)?;
                }
                Ok(())
            }
            Stmt::Break | Stmt::Continue => Ok(()),
            Stmt::Expr(e, _, _) => {
                // An expression statement's value is evaluated and then
                // dropped: moves still happen, but borrows in it do not
                // escape anywhere.
                self.check_expr(e, Ctx::Drop, Dest::Transient)
            }
            Stmt::Assign {
                target,
                op,
                value,
                ..
            } => self.check_assign(target, *op, value),
        }
    }

    // ---------- assignment ----------

    fn check_assign(
        &mut self,
        target: &Expr,
        op: AssignOp,
        value: &Expr,
    ) -> Result<(), BorrowError> {
        match op {
            AssignOp::Assign => {
                // Check the target first (and, for a plain variable
                // target, end its old borrow: the old value is dropped).
                let dest = self.check_assign_target(target, true)?;
                self.check_expr(value, Ctx::Move, dest)?;
                if self.mode == Mode::Check {
                    let origins = self.expr_borrow_of(value);
                    self.finish_assign(target, &origins)?;
                }
                Ok(())
            }
            _ => {
                // Compound assignment reads the target's old value and
                // writes it back in place: no loan is ended, and the RHS
                // is only read.
                let _ = self.check_assign_target(target, false)?;
                self.check_expr(value, Ctx::Read, Dest::Transient)?;
                Ok(())
            }
        }
    }

    /// Check an assignment target place. `replacing` is true for plain
    /// `=` (the old value is dropped, so its borrow ends) and false for
    /// compound assignment (the old value is read and mutated in place).
    /// Returns the `Dest` the assigned value flows into.
    fn check_assign_target(
        &mut self,
        target: &Expr,
        replacing: bool,
    ) -> Result<Dest, BorrowError> {
        match target {
            Expr::Ident(name) => {
                let Some(id) = self.lookup_var(name) else {
                    return Ok(Dest::Transient);
                };
                self.record_use(id);
                if self.mode != Mode::Check {
                    return Ok(Dest::Var(id));
                }
                for loan in &self.loans {
                    if loan.root == id && paths_overlap(&loan.path, &[]) {
                        return self.err(format!(
                            "cannot assign to `{}` because it is borrowed",
                            self.vars
                                .get(&id)
                                .map(|v| v.name.clone())
                                .unwrap_or_default()
                        ));
                    }
                }
                if !replacing {
                    if let Some(state) = self.vars.get(&id) {
                        if state.moved {
                            return self.err(format!(
                                "use of moved value `{}` (moved at line {})",
                                state.name, state.moved_line
                            ));
                        }
                    }
                }
                if replacing {
                    self.kill_loans_of(id);
                }
                Ok(Dest::Var(id))
            }
            Expr::Field { base, .. } | Expr::Index { base, .. } => {
                if let Expr::Index { index, .. } = target {
                    self.check_expr(index, Ctx::Read, Dest::Transient)?;
                }
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                let res = self.resolve_place(target);
                if self.mode != Mode::Check {
                    return Ok(res
                        .roots
                        .first()
                        .map(|(r, _)| Dest::Var(*r))
                        .unwrap_or(Dest::Transient));
                }
                self.check_place_intermediates(&res)?;
                self.check_place_roots(&res.roots, UseKind::Write)?;
                Ok(res
                    .roots
                    .first()
                    .map(|(r, _)| Dest::Var(*r))
                    .unwrap_or(Dest::Transient))
            }
            Expr::Unary {
                op: UnOp::Deref,
                expr,
            } => {
                self.check_expr(expr, Ctx::Read, Dest::Transient)?;
                if self.mode != Mode::Check {
                    return Ok(Dest::Transient);
                }
                // The value is stored into the referent. If the
                // reference's owner is a single local variable, the
                // borrow flows into it; otherwise it escapes into an
                // untracked slot.
                if let Expr::Ident(name) = expr.as_ref() {
                    if let Some(id) = self.lookup_var(name) {
                        let origins = self
                            .vars
                            .get(&id)
                            .map(|v| v.borrow_of.clone())
                            .unwrap_or_default();
                        let locals: Vec<(VarId, Vec<PathElem>)> = origins
                            .into_iter()
                            .filter_map(|o| match o {
                                Origin::Local(r, p) => Some((r, p)),
                                _ => None,
                            })
                            .collect();
                        if locals.len() == 1 && locals[0].1.is_empty() {
                            return Ok(Dest::Var(locals[0].0));
                        }
                    }
                }
                Ok(Dest::Escaped)
            }
            _ => Ok(Dest::Transient),
        }
    }

    /// Record a completed plain assignment: the target's borrow origins
    /// become the assigned value's, and a moved variable is live again.
    fn finish_assign(&mut self, target: &Expr, origins: &[Origin]) -> Result<(), BorrowError> {
        match target {
            Expr::Ident(name) => {
                if let Some(id) = self.lookup_var(name) {
                    let depth = self.vars.get(&id).map(|v| v.depth).unwrap_or(0);
                    self.check_origins_store(origins, depth)?;
                    if let Some(state) = self.vars.get_mut(&id) {
                        state.borrow_of = origins.to_vec();
                        state.moved = false;
                    }
                }
                Ok(())
            }
            Expr::Field { .. } | Expr::Index { .. } | Expr::Unary { .. } => {
                let res = self.resolve_place(target);
                if res.roots.len() == 1 {
                    let (root, path) = res.roots[0].clone();
                    if path.is_empty() || matches!(target, Expr::Field { .. } | Expr::Index { .. }) {
                        let depth =
                            self.vars.get(&root).map(|v| v.depth).unwrap_or(0);
                        self.check_origins_store(origins, depth)?;
                        if let Some(state) = self.vars.get_mut(&root) {
                            for o in origins {
                                if !state.borrow_of.contains(o) {
                                    state.borrow_of.push(o.clone());
                                }
                            }
                        }
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    // ---------- patterns ----------

    /// Types of the bindings a pattern introduces, given the scrutinee's
    /// type (mirrors the type checker's `bind_pattern` type computation).
    fn collect_pattern_tys(&self, pat: &Pattern, scrut: &Ty, out: &mut Vec<Ty>) {
        match pat {
            Pattern::Wildcard | Pattern::Int(_) | Pattern::Bool(_) => {}
            Pattern::Ident(name) => {
                if name == "None" {
                    return;
                }
                if let Some(enum_name) = self.bare_unit_variant(name) {
                    if let Ty::Named(n, _) = scrut {
                        if n == &enum_name {
                            return;
                        }
                    }
                }
                out.push(scrut.clone());
            }
            Pattern::Tuple(pats) => {
                if let Ty::Tuple(elems) = scrut {
                    for (p, t) in pats.iter().zip(elems.iter()) {
                        self.collect_pattern_tys(p, t, out);
                    }
                }
            }
            Pattern::EnumVariant { name, args } => {
                let fields = self.variant_field_tys(name, scrut);
                for (p, t) in args.iter().zip(fields.iter()) {
                    self.collect_pattern_tys(p, t, out);
                }
            }
        }
    }

    /// Field types of an enum variant pattern, given the scrutinee type.
    fn variant_field_tys(&self, name: &str, scrut: &Ty) -> Vec<Ty> {
        match name {
            "Some" => match scrut {
                Ty::Named(n, a) if n == "Option" && a.len() == 1 => vec![a[0].clone()],
                _ => vec![],
            },
            "Ok" => match scrut {
                Ty::Named(n, a) if n == "Result" && a.len() == 2 => vec![a[0].clone()],
                _ => vec![],
            },
            "Err" => match scrut {
                Ty::Named(n, a) if n == "Result" && a.len() == 2 => vec![a[1].clone()],
                _ => vec![],
            },
            _ => match name.split_once("::") {
                Some((enum_name, variant)) => self
                    .info
                    .enums
                    .get(enum_name)
                    .and_then(|vs| vs.iter().find(|(n, _)| n == variant))
                    .map(|(_, f)| f.clone())
                    .unwrap_or_default(),
                None => vec![],
            },
        }
    }

    /// Declare the variables a pattern binds. `origins` are the borrow
    /// origins of the scrutinee's value (a binding takes part of it, so
    /// it conservatively inherits all of them).
    fn bind_pattern(
        &mut self,
        pat: &Pattern,
        scrut: &Ty,
        origins: &[Origin],
    ) -> Result<(), BorrowError> {
        match pat {
            Pattern::Wildcard | Pattern::Int(_) | Pattern::Bool(_) => Ok(()),
            Pattern::Ident(name) => {
                if name == "None" {
                    return Ok(());
                }
                if let Some(enum_name) = self.bare_unit_variant(name) {
                    if let Ty::Named(n, _) = scrut {
                        if n == &enum_name {
                            return Ok(());
                        }
                    }
                }
                let id = self.declare(name);
                if let Some(state) = self.vars.get_mut(&id) {
                    state.borrow_of = origins.to_vec();
                }
                Ok(())
            }
            Pattern::Tuple(pats) => {
                if let Ty::Tuple(elems) = scrut {
                    for (p, t) in pats.iter().zip(elems.iter()) {
                        self.bind_pattern(p, t, origins)?;
                    }
                }
                Ok(())
            }
            Pattern::EnumVariant { name, args } => {
                let fields = self.variant_field_tys(name, scrut);
                for (p, t) in args.iter().zip(fields.iter()) {
                    self.bind_pattern(p, t, origins)?;
                }
                Ok(())
            }
        }
    }

    /// A non-`Copy` binding in a `match` moves (part of) the scrutinee:
    /// mark a plain-variable scrutinee moved, error for a borrowed one.
    fn check_match_bindings(
        &mut self,
        scrutinee: &Expr,
        arms: &[MatchArm],
    ) -> Result<(), BorrowError> {
        let scrut_ty = self.expr_ty(scrutinee);
        let mut moves = false;
        for arm in arms {
            let mut bindings: Vec<Ty> = Vec::new();
            self.collect_pattern_tys(&arm.pattern, &scrut_ty, &mut bindings);
            if bindings.iter().any(|t| !is_copy(t)) {
                moves = true;
            }
        }
        if !moves {
            return Ok(());
        }
        match scrutinee {
            Expr::Ident(name) => {
                if let Some(id) = self.lookup_var(name) {
                    if self.vars.get(&id).map(|v| v.capture).unwrap_or(false) {
                        return self.err(format!(
                            "cannot move out of captured variable `{name}`: captures are borrowed inside the closure; clone it before matching to move the payload out"
                        ));
                    }
                    self.check_place_roots(&[(id, vec![])], UseKind::Move)?;
                    if let Some(state) = self.vars.get_mut(&id) {
                        state.moved = true;
                        state.moved_line = self.cur_line;
                    }
                }
                Ok(())
            }
            Expr::Unary {
                op: UnOp::Deref, ..
            } => self.err("cannot move out of borrowed content".to_string()),
            Expr::Field { .. } | Expr::Index { .. } => {
                let res = self.resolve_place(scrutinee);
                for (root, _) in &res.roots {
                    self.check_place_roots(&[(*root, vec![])], UseKind::Move)?;
                    if let Some(state) = self.vars.get_mut(root) {
                        state.moved = true;
                        state.moved_line = self.cur_line;
                    }
                }
                Ok(())
            }
            _ => Ok(()), // a temporary scrutinee: moving out of it is fine
        }
    }

    // ---------- loops ----------

    fn enter_loop(&mut self) {
        self.loop_stack.push(HashSet::new());
    }

    fn exit_loop(&mut self) {
        if let Some(used) = self.loop_stack.pop() {
            if self.mode == Mode::Analyze {
                // A use inside a loop body may run again on the next
                // iteration, after a later statement in the same body:
                // keep the variable live until the end of the loop.
                for v in &used {
                    let entry = self.last_use.entry(*v).or_insert(0);
                    if self.seq > *entry {
                        *entry = self.seq;
                    }
                }
                if let Some(outer) = self.loop_stack.last_mut() {
                    outer.extend(used);
                }
            }
        }
    }

    /// Check a `for` iterator: by-value iteration moves a non-`Copy`
    /// iterator; iterating over a reference does not move it.
    fn check_for_iter(&mut self, iter: &Expr) -> Result<(), BorrowError> {
        if let Expr::Ident(name) = iter {
            if let Some(id) = self.lookup_var(name) {
                let ty = self.vars.get(&id).map(|v| v.ty.clone()).unwrap_or(Ty::Error);
                self.record_use(id);
                if self.mode == Mode::Check
                    && self.vars.get(&id).map(|v| v.capture).unwrap_or(false)
                    && !is_copy(&ty)
                {
                    return self.err(format!(
                        "cannot move out of captured variable `{name}`: captures are borrowed inside the closure; iterate over a clone or by reference"
                    ));
                }
                if self.mode == Mode::Check
                    && !is_copy(&ty)
                    && !matches!(ty, Ty::Ref { .. })
                {
                    self.check_place_roots(&[(id, vec![])], UseKind::Move)?;
                    if let Some(state) = self.vars.get_mut(&id) {
                        state.moved = true;
                        state.moved_line = self.cur_line;
                    }
                }
                return Ok(());
            }
            return Ok(());
        }
        self.check_expr(iter, Ctx::Read, Dest::Transient)?;
        if self.mode == Mode::Check {
            // `for v in &vec` with a non-`Copy` element type would move
            // the element out of borrowed content.
            if matches!(
                iter,
                Expr::Unary {
                    op: UnOp::Ref | UnOp::RefMut,
                    ..
                }
            ) {
                let elem = match self.expr_ty(iter) {
                    Ty::Ref { inner, .. } => match *inner {
                        Ty::Array(t, _) | Ty::Slice(t) | Ty::Vec(t) => *t,
                        _ => Ty::Error,
                    },
                    _ => Ty::Error,
                };
                if !is_copy(&elem) {
                    return self.err("cannot move out of borrowed content".to_string());
                }
            }
        }
        Ok(())
    }
}

impl<'a> BChecker<'a> {
    // ---------- expressions ----------

    fn check_expr(&mut self, e: &Expr, ctx: Ctx, dest: Dest) -> Result<(), BorrowError> {
        match e {
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Char(_)
            | Expr::Bool(_) => Ok(()),
            Expr::Ident(name) => self.check_ident(name, ctx, dest),
            Expr::Tuple(elems) | Expr::Array(elems) => {
                for elem in elems {
                    self.check_expr(elem, ctx, dest)?;
                }
                Ok(())
            }
            Expr::Unary { op, expr } => match op {
                UnOp::Neg | UnOp::Not => {
                    self.check_expr(expr, Ctx::Read, Dest::Transient)
                }
                UnOp::Ref | UnOp::RefMut => {
                    self.check_borrow(expr, *op == UnOp::RefMut, dest)
                }
                UnOp::Deref => self.check_deref(expr, ctx, dest),
            },
            Expr::Binary { left, right, .. } => {
                self.check_expr(left, Ctx::Read, Dest::Transient)?;
                self.check_expr(right, Ctx::Read, Dest::Transient)
            }
            Expr::RawAddr { place, .. } => {
                // `&raw` creates no borrow: just check the place reads.
                self.check_expr(place, Ctx::Read, Dest::Transient)
            }
            Expr::Asm { operands, .. } => {
                for op in operands {
                    match op {
                        AsmOperand::In { expr, .. } => {
                            self.check_expr(expr, Ctx::Read, Dest::Transient)?
                        }
                        AsmOperand::Out { place, .. }
                        | AsmOperand::InOut { place, .. } => {
                            self.check_expr(place, Ctx::Read, Dest::Transient)?
                        }
                        AsmOperand::Const(e) => {
                            self.check_expr(e, Ctx::Read, Dest::Transient)?
                        }
                    }
                }
                Ok(())
            }
            Expr::Call { callee, args } => self.check_call(callee, args, dest),
            Expr::Index { base, index } => self.check_index(base, index, ctx, dest),
            Expr::Struct { fields, .. } => {
                for (_, v) in fields {
                    self.check_expr(v, ctx, dest)?;
                }
                Ok(())
            }
            Expr::Field { base, name } => self.check_field(base, name, ctx, dest),
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_expr(cond, Ctx::Read, Dest::Transient)?;
                // v1.1 (DOGFOOD item 1): flow-sensitive moves —
                // each branch starts from the state before the
                // `if`, so a move in one branch does not poison a
                // use in the other. After the merge a maybe-moved
                // value still counts as moved (see `join_moved`).
                let before = self.snapshot_moved();
                let mut branches = Vec::new();
                if ctx == Ctx::Drop {
                    self.check_block(then_branch, Dest::Transient, None)?;
                } else {
                    self.check_block(then_branch, dest, Some(ctx))?;
                }
                branches.push(self.snapshot_moved());
                self.restore_moved(&before);
                if let Some(e) = else_branch {
                    if ctx == Ctx::Drop {
                        self.check_expr(e, Ctx::Drop, Dest::Transient)?;
                    } else {
                        self.check_expr(e, ctx, dest)?;
                    }
                    branches.push(self.snapshot_moved());
                } else {
                    // No `else`: the other path moves nothing.
                    branches.push(before.clone());
                }
                self.join_moved(&before, &branches);
                Ok(())
            }
            Expr::Block(stmts) | Expr::UnsafeBlock(stmts) => {
                if ctx == Ctx::Drop {
                    // The block's value is discarded inside the block.
                    self.check_block(stmts, Dest::Transient, None)
                } else {
                    self.check_block(stmts, dest, Some(ctx))
                }
            }
            Expr::Loop(body) => {
                self.enter_loop();
                let r = self.check_block(body, Dest::Transient, None);
                self.exit_loop();
                r
            }
            Expr::While { cond, body } => {
                self.enter_loop();
                self.check_expr(cond, Ctx::Read, Dest::Transient)?;
                let r = self.check_block(body, Dest::Transient, None);
                self.exit_loop();
                r
            }
            Expr::For { var, iter, body } => {
                // The iterator is evaluated once, before the loop.
                let origins = self.expr_borrow_of(iter);
                self.check_for_iter(iter)?;
                // The loop variable lives in its own scope (mirroring
                // the type checker: a scope for the variable, then the
                // body block).
                self.scopes.push(HashMap::new());
                let id = self.declare(var);
                if let Some(state) = self.vars.get_mut(&id) {
                    state.borrow_of = origins;
                }
                // Phase 7: iterating by value over a collection of
                // non-`Copy` elements (`for x in v` over
                // `Vec<String>`) borrows each element: the loop
                // variable must not be moved out of the loop, or
                // the collection would drop an already-moved
                // element. Mark it so `check_ident` rejects moves.
                let elem_ty = match self.expr_ty(iter) {
                    Ty::Vec(e) | Ty::Array(e, _) | Ty::Slice(e) => Some(*e),
                    Ty::Ref { inner, .. } => match inner.as_ref() {
                        Ty::Vec(e) | Ty::Array(e, _) | Ty::Slice(e) => {
                            Some((**e).clone())
                        }
                        _ => None,
                    },
                    _ => None,
                };
                if elem_ty.map(|e| !is_copy(&e)).unwrap_or(false) {
                    if let Some(state) = self.vars.get_mut(&id) {
                        state.no_move = true;
                    }
                }
                self.enter_loop();
                // Phase 5b: a borrow created by the iterator (`for x
                // in &v`, or an argument borrow of a call that returns
                // the iterator) must stay live for the whole loop, not
                // just the iterator expression. Reassign its
                // (transient) loans to the loop variable, and keep the
                // loop variable live until the end of the loop even if
                // the body never uses it — the iteration itself reads
                // the borrowed value every time round. Without this a
                // `push` inside the body could realloc the Vec under
                // the running loop. (Conservative corner: `for x in
                // f(&v)` with `f` returning an owned Vec also freezes
                // `v` for the loop; bind the result first instead.)
                if self.mode == Mode::Check {
                    for loan in &mut self.loans {
                        if matches!(loan.borrower, Borrower::Transient) {
                            loan.borrower = Borrower::Var(id);
                        }
                    }
                }
                self.record_use(id);
                let r = self.check_block(body, Dest::Transient, None);
                self.exit_loop();
                let pop = self.pop_scope();
                r.and(pop)
            }
            Expr::Match { scrutinee, arms } => {
                let scrut_origins = self.expr_borrow_of(scrutinee);
                self.check_expr(scrutinee, Ctx::Read, Dest::Transient)?;
                if self.mode == Mode::Check {
                    self.check_match_bindings(scrutinee, arms)?;
                }
                let scrut_ty = self.expr_ty(scrutinee);
                // v1.1 (DOGFOOD item 1): like `if` — each arm
                // starts from the state before the `match`.
                let before = self.snapshot_moved();
                let mut branches = Vec::new();
                for arm in arms {
                    self.restore_moved(&before);
                    self.scopes.push(HashMap::new());
                    self.bind_pattern(&arm.pattern, &scrut_ty, &scrut_origins)?;
                    let r = if ctx == Ctx::Drop {
                        self.check_expr(&arm.body, Ctx::Drop, Dest::Transient)
                    } else {
                        self.check_expr(&arm.body, ctx, dest)
                    };
                    let pop = self.pop_scope();
                    r.and(pop)?;
                    branches.push(self.snapshot_moved());
                }
                self.join_moved(&before, &branches);
                Ok(())
            }
            Expr::Range { start, end, .. } => {
                self.check_expr(start, Ctx::Read, Dest::Transient)?;
                self.check_expr(end, Ctx::Read, Dest::Transient)
            }
            Expr::Cast { expr, .. } => {
                self.check_expr(expr, Ctx::Read, Dest::Transient)
            }
            Expr::Try(expr) => {
                // Phase 7: `?` unwraps the value and frees the
                // `Option`/`Result` box on success, so the operand
                // is always moved, even in a `Read` context — the
                // variable must be marked moved here, or the IR
                // would free a box the borrow checker still thinks
                // is live.
                self.check_expr(expr, Ctx::Move, Dest::Transient)
            }
            // v4.0: `.await` consumes the future (a second await
            // on the same future is a use-after-move error).
            Expr::Await(expr) => self.check_expr(expr, Ctx::Move, Dest::Transient),
            // v4.11: closure literal — captures are uses here,
            // the body is its own unit (see check_closure_expr).
            Expr::Closure { id, body, line, .. } => {
                self.check_closure_expr(*id, body, *line)
            }
        }
    }

    /// Use a variable as a value. A read is blocked only by a mutable
    /// loan; a move/copy is blocked by any loan. A `Move` value is
    /// marked moved and its loans transfer to the destination; a `Copy`
    /// value stays live and its loans are duplicated there.
    fn check_ident(&mut self, name: &str, ctx: Ctx, dest: Dest) -> Result<(), BorrowError> {
        let Some(id) = self.lookup_var(name) else {
            return Ok(()); // a const or an unknown name: no tracking
        };
        self.record_use(id);
        if self.mode != Mode::Check {
            return Ok(());
        }
        // Phase 7: a `for`-loop variable over non-`Copy` elements
        // borrows its element from the collection — it may be read
        // (and copied out when `Copy`), but never moved.
        if matches!(ctx, Ctx::Move | Ctx::Drop) {
            if let Some(state) = self.vars.get(&id) {
                if state.capture && !is_copy(&state.ty) {
                    return self.err(format!(
                        "cannot move out of captured variable `{name}`: captures are borrowed inside the closure and it may be called again; clone it (`{name}.clone()`) to get an owned copy"
                    ));
                }
                if state.no_move {
                    return self.err(format!(
                        "cannot move the loop variable `{name}` out of the `for` loop; it borrows an element of the collection"
                    ));
                }
            }
        }
        match ctx {
            Ctx::Read => self.check_place_roots(&[(id, vec![])], UseKind::Read),
            Ctx::Move | Ctx::Drop => {
                let copy = self
                    .vars
                    .get(&id)
                    .map(|v| is_copy(&v.ty))
                    .unwrap_or(true);
                self.check_place_roots(&[(id, vec![])], UseKind::Move)?;
                if copy {
                    self.transfer_loans(id, dest, true);
                } else {
                    if let Some(state) = self.vars.get_mut(&id) {
                        state.moved = true;
                        state.moved_line = self.cur_line;
                    }
                    self.transfer_loans(id, dest, false);
                    // v1.2: a moved guard's loan moves with it, so
                    // the destination is a guard holder too (its
                    // loan is extended to its scope end like the
                    // original's — see `pop_scope`).
                    if self.guard_vars.contains(&id) {
                        if let Dest::Var(d) = dest {
                            self.guard_vars.insert(d);
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// `&place` / `&mut place`.
    fn check_borrow(
        &mut self,
        operand: &Expr,
        mutable: bool,
        dest: Dest,
    ) -> Result<(), BorrowError> {
        // v4.10: `&s[a..b]` is an owned String copy, not a borrow.
        if let Expr::Index { base, index } = operand {
            if matches!(index.as_ref(), Expr::Range { .. })
                && matches!(
                    strip_refs(self.expr_ty(base)),
                    Ty::String | Ty::Str
                )
            {
                return self.check_expr(operand, Ctx::Move, dest);
            }
        }
        if self.mode == Mode::Analyze {
            // Walk the operand as a place (records uses of the root and
            // of index expressions) or as a value if it is not a place.
            return self.walk_place_parts(operand);
        }
        let res = self.resolve_place(operand);
        if res.roots.is_empty() {
            // Not a place: a borrow of a literal is constant promotion
            // (no loan); anything else is a borrow of a temporary.
            if is_literal_expr(operand) {
                return Ok(());
            }
            self.check_expr(operand, Ctx::Read, Dest::Transient)?;
            if let Dest::Var(_) = dest {
                return self.err(
                    "cannot store a reference to a temporary value; \
                     the temporary is dropped at the end of this statement"
                        .to_string(),
                );
            }
            return Ok(());
        }
        // Walk index expressions inside the place.
        self.walk_place_parts(operand)?;
        // The intermediates are read (dereferenced) here.
        self.check_place_intermediates(&res)?;
        // Borrowing a moved place is an error.
        for (root, _) in &res.roots {
            if let Some(state) = self.vars.get(root) {
                if state.moved {
                    return self.err(format!("borrow of moved value `{}`", state.name));
                }
            }
        }
        self.create_borrow(&res, mutable, dest, self.cur_line)
    }

    /// `*e`: reading through a reference only uses the reference; moving
    /// the referent out is an error unless it is `Copy` (a `Box` is
    /// moved instead, which is allowed).
    fn check_deref(
        &mut self,
        operand: &Expr,
        ctx: Ctx,
        dest: Dest,
    ) -> Result<(), BorrowError> {
        if self.mode == Mode::Analyze {
            return self.check_expr(operand, Ctx::Read, Dest::Transient);
        }
        let op_ty = self.expr_ty(operand);
        match ctx {
            Ctx::Read => self.check_expr(operand, Ctx::Read, Dest::Transient),
            Ctx::Move | Ctx::Drop => {
                if matches!(op_ty, Ty::Box(_)) {
                    self.check_expr(operand, Ctx::Move, dest)
                } else if matches!(op_ty, Ty::Ref { .. } | Ty::RawPtr { .. }) {
                    self.check_expr(operand, Ctx::Read, Dest::Transient)?;
                    let inner = match op_ty {
                        Ty::Ref { inner, .. } | Ty::RawPtr { inner, .. } => *inner,
                        _ => Ty::Error,
                    };
                    if !is_copy(&inner) {
                        return self.err(
                            "cannot move out of borrowed content".to_string()
                        );
                    }
                    Ok(())
                } else if let Ty::Named(n, a) = &op_ty {
                    if n == "MutexGuard" && a.len() == 1 {
                        // v1.2: moving the protected value out of a
                        // guard would leave the mutex box holding a
                        // moved value (use-after-free for the next
                        // locker). Only `Copy` values may be copied
                        // out; anything else must be cloned or read
                        // in place.
                        self.check_expr(operand, Ctx::Read, Dest::Transient)?;
                        if !is_copy(&a[0]) {
                            return self.err(
                                "cannot move out of a mutex guard; the protected value stays in the mutex"
                                    .to_string(),
                            );
                        }
                        return Ok(());
                    }
                    self.check_expr(operand, Ctx::Read, Dest::Transient)
                } else {
                    self.check_expr(operand, Ctx::Read, Dest::Transient)
                }
            }
        }
    }

    /// `a[i]`: indexing reads the container; moving the element out is
    /// an error for non-`Copy` elements.
    fn check_index(
        &mut self,
        base: &Expr,
        index: &Expr,
        ctx: Ctx,
        dest: Dest,
    ) -> Result<(), BorrowError> {
        self.check_expr(index, Ctx::Read, Dest::Transient)?;
        if self.mode == Mode::Analyze {
            return self.check_expr(base, Ctx::Read, Dest::Transient);
        }
        self.check_expr(base, Ctx::Read, Dest::Transient)?;
        if matches!(ctx, Ctx::Move | Ctx::Drop) {
            let elem = match strip_refs(self.expr_ty(base)) {
                Ty::Array(t, _) | Ty::Slice(t) | Ty::Vec(t) => *t,
                _ => Ty::Error,
            };
            if !is_copy(&elem) {
                let what = match base {
                    Expr::Ident(name) => name.clone(),
                    _ => "value".to_string(),
                };
                return self.err(format!("cannot move out of index of `{what}`"));
            }
        }
        let _ = dest;
        Ok(())
    }

    /// `p.x` / `t.0`: the base is read; moving a non-`Copy` field out of
    /// an owned value is approximated as moving the whole place (Rust
    /// allows the partial move), and moving one out through a reference
    /// is an error.
    fn check_field(
        &mut self,
        base: &Expr,
        name: &str,
        ctx: Ctx,
        dest: Dest,
    ) -> Result<(), BorrowError> {
        if self.mode == Mode::Analyze {
            return self.check_expr(base, Ctx::Read, Dest::Transient);
        }
        self.check_expr(base, Ctx::Read, Dest::Transient)?;
        if matches!(ctx, Ctx::Move | Ctx::Drop) {
            let field_ty = self.field_ty(base, name);
            if !is_copy(&field_ty) {
                let base_ty = self.expr_ty(base);
                if matches!(base_ty, Ty::Ref { .. } | Ty::Box(_)) {
                    return self.err(
                        "cannot move out of borrowed content".to_string()
                    );
                }
                if let Expr::Ident(vname) = base {
                    if let Some(id) = self.lookup_var(vname) {
                        if self.vars.get(&id).map(|v| v.capture).unwrap_or(false) {
                            return self.err(format!(
                                "cannot move out of captured variable `{vname}`: captures are borrowed inside the closure; clone the field to get an owned copy"
                            ));
                        }
                        self.check_place_roots(&[(id, vec![])], UseKind::Move)?;
                        if let Some(state) = self.vars.get_mut(&id) {
                            state.moved = true;
                            state.moved_line = self.cur_line;
                        }
                        self.transfer_loans(id, dest, false);
                    }
                }
                // A non-variable base is a temporary: moving the field
                // out of it is fine.
            }
        }
        Ok(())
    }

    /// Type of the field `name` of the value `base` (struct field or
    /// tuple element), or `Ty::Error` when unknown. B0a: a generic
    /// struct's field types mention its parameters, so substitute
    /// the concrete arguments — `Pair<i32>` has field `a: i32`
    /// (Copy), not `a: T` (which would wrongly move the whole
    /// struct on a field read).
    fn field_ty(&self, base: &Expr, name: &str) -> Ty {
        let bt = strip_refs(self.expr_ty(base));
        match bt {
            Ty::Named(sname, args) => self
                .info
                .structs
                .get(&sname)
                .and_then(|fields| {
                    fields.iter().find(|(n, _)| n == name).map(|(_, t)| {
                        if args.is_empty() {
                            t.clone()
                        } else if let Some(params) = self.info.generic_structs.get(&sname) {
                            let bindings: HashMap<String, Ty> = params
                                .iter()
                                .cloned()
                                .zip(args.iter().cloned())
                                .collect();
                            crate::typecheck::subst_ty(t, &bindings)
                        } else {
                            t.clone()
                        }
                    })
                })
                .unwrap_or(Ty::Error),
            Ty::Tuple(elems) => name
                .parse::<usize>()
                .ok()
                .and_then(|i| elems.get(i).cloned())
                .unwrap_or(Ty::Error),
            _ => Ty::Error,
        }
    }

    /// v4.11: check a closure literal (docs/design/V4.11.md
    /// §2.1/§3). Captures are uses of the enclosing locals at
    /// the literal (copy for `Copy`, move otherwise); the body
    /// is then checked as its own function-like unit whose
    /// scope holds only the parameters (owned) and the captures
    /// (borrowed, read-only, never moved out).
    fn check_closure_expr(
        &mut self,
        id: usize,
        body: &Expr,
        line: usize,
    ) -> Result<(), BorrowError> {
        let Some(info) = self
            .info
            .check_info
            .closures
            .iter()
            .find(|c| c.id == id)
            .cloned()
        else {
            return self.err(format!(
                "internal error: closure {id} has no type-checker record"
            ));
        };
        // Capture uses in the enclosing function.
        for (name, _ty) in &info.captures {
            if let Some(var) = self.lookup_var(name) {
                let copy = self
                    .vars
                    .get(&var)
                    .map(|v| is_copy(&v.ty))
                    .unwrap_or(true);
                let ctx = if copy { Ctx::Read } else { Ctx::Move };
                self.check_ident(name, ctx, Dest::Transient)?;
            }
        }
        // Body unit: fresh scopes (params + captures at depth 1,
        // mirroring the type checker), fresh loop stack, and the
        // closure's var_types key. Statement sequence numbers
        // keep counting so Analyze/Check liveness lines up.
        let saved_scopes =
            std::mem::replace(&mut self.scopes, vec![HashMap::new()]);
        let closure_fn_name = format!("{}#closure{id}", self.cur_fn);
        let saved_fn = std::mem::replace(&mut self.cur_fn, closure_fn_name);
        let saved_loops = std::mem::take(&mut self.loop_stack);
        let saved_stmt_depth = self.stmt_depth;
        let saved_line = self.cur_line;
        self.cur_line = line;
        for (pname, _pty, _mutable) in &info.params {
            let pid = self.declare(pname);
            if let Some(state) = self.vars.get_mut(&pid) {
                if matches!(state.ty, Ty::Ref { .. }) {
                    state.borrow_of =
                        vec![Origin::Local(pid, vec![PathElem::Deref])];
                } else if contains_ref(&state.ty) {
                    state.borrow_of = vec![Origin::Local(pid, vec![])];
                }
            }
        }
        for (name, _ty) in &info.captures {
            let cid = self.declare(name);
            if let Some(state) = self.vars.get_mut(&cid) {
                state.capture = true;
                state.no_move = true;
            }
        }
        let result = match body {
            Expr::Block(stmts) => self.check_block_ctx(
                stmts,
                Dest::Transient,
                Some(Ctx::Move),
                EscapeCtx::Return,
            ),
            expr => {
                let esc = self.check_escaped_value(expr, 1, EscapeCtx::Return);
                match esc {
                    Ok(()) => self.check_expr(expr, Ctx::Move, Dest::Transient),
                    Err(e) => Err(e),
                }
            }
        };
        // Loans rooted in the closure's own variables die with
        // the call; outer loans are untouched.
        let closure_vars: HashSet<VarId> = self
            .scopes
            .iter()
            .flat_map(|s| s.values().copied())
            .collect();
        self.loans.retain(|l| {
            !closure_vars.contains(&l.root)
                && !matches!(l.borrower, Borrower::Var(b) if closure_vars.contains(&b))
        });
        self.scopes = saved_scopes;
        self.cur_fn = saved_fn;
        self.loop_stack = saved_loops;
        self.stmt_depth = saved_stmt_depth;
        self.cur_line = saved_line;
        result
    }

    /// v4.11: check an adapter/`sort_by` callable argument: a
    /// bare fn name is not a value; a closure literal's captures
    /// are uses here; a `fn`-typed value is borrowed for the
    /// call (not moved). Capturing the adapter's own source
    /// variable is rejected — the source is borrowed (or, for
    /// `sort_by`, mutated) while the closure runs.
    fn check_callable_arg(
        &mut self,
        base: &Expr,
        arg: &Expr,
        ctx_name: &str,
    ) -> Result<(), BorrowError> {
        if let Expr::Closure { id, .. } = arg {
            if let Expr::Ident(base_name) = base {
                if let Some(info) = self
                    .info
                    .check_info
                    .closures
                    .iter()
                    .find(|c| c.id == *id)
                {
                    if info.captures.iter().any(|(n, _)| n == base_name) {
                        return self.err(format!(
                            "cannot capture `{base_name}` in a closure passed to `{ctx_name}` on `{base_name}` itself; copy what the closure needs into a local first"
                        ));
                    }
                }
            }
        }
        if let Expr::Ident(name) = arg {
            if self.lookup_var(name).is_none()
                && self.info.fns.contains_key(name)
            {
                return Ok(()); // bare function name, not a value
            }
        }
        self.check_expr(arg, Ctx::Read, Dest::Transient)
    }

    /// A call: `println!`/`print!`/`panic!` only read their arguments;
    /// `vec!` and enum variant constructors store theirs into the
    /// result (so the destination propagates); a plain function call
    /// consumes its arguments (a moved borrow ends with the call).
    fn check_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        dest: Dest,
    ) -> Result<(), BorrowError> {
        // v4.11: calling a closure variable borrows it (it may
        // be called again); arguments move like a plain call.
        if let Expr::Ident(name) = callee {
            if let Some(id) = self.lookup_var(name) {
                if matches!(
                    self.vars.get(&id).map(|v| &v.ty),
                    Some(Ty::Fn(_, _))
                ) {
                    self.check_ident(name, Ctx::Read, Dest::Transient)?;
                    for arg in args {
                        self.check_expr(arg, Ctx::Move, Dest::Transient)?;
                    }
                    return Ok(());
                }
            }
        }
        if let Expr::Ident(name) = callee {
            match name.as_str() {
                "println!" | "print!" | "panic!" | "eprintln!" | "eprint!"
                | "assert!" | "assert_eq!" | "std::process::run_capture" => {
                    // v4.5: assert operands/conditions and
                    // run_capture arguments are only read
                    // (borrowed), never moved.
                    for arg in args {
                        self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                    }
                    return Ok(());
                }
                "vec!" => {
                    for arg in args {
                        self.check_expr(arg, Ctx::Move, dest)?;
                    }
                    return Ok(());
                }
                "String::from" | "String::new" | "String::with_capacity" => {
                    for arg in args {
                        self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                    }
                    return Ok(());
                }
                // `std::net` (docs/design/NET.md §1.7): `String::from_utf8`
                // moves its `Vec<u8>` argument in (the bytes are
                // consumed whether validation succeeds or not).
                "String::from_utf8" => {
                    for arg in args {
                        self.check_expr(arg, Ctx::Move, Dest::Transient)?;
                    }
                    return Ok(());
                }
                // B0b: `format!` only reads its arguments, and the
                // `std::fs` / `std::env` builtins only read theirs
                // (a `write` does not move its content, so the
                // content stays usable afterwards).
                "format!" => {
                    for arg in args {
                        self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                    }
                    return Ok(());
                }
                "std::env::args"
                | "std::fs::read_to_string"
                | "std::fs::write"
                | "std::fs::write_bytes"
                | "std::fs::append"
                | "std::fs::append_bytes"
                | "std::time::unix_now"
                | "std::time::unix_now_parts"
                | "std::time::unix_now_millis"
                | "std::time::monotonic_nanos"
                | "std::time::elapsed_nanos"
                | "std::time::elapsed_millis"
                | "std::fs::set_executable"
                | "std::fs::create_dir_all"
                | "std::fs::read_dir"
                | "std::env::current_dir"
                | "std::io::read_stdin_line"
                | "std::io::read_stdin_bytes"
                | "std::io::read_fd"
                | "std::io::write_fd"
                | "std::io::close_fd"
                | "__ferra_io_open"
                | "std::process::spawn"
                | "std::process::spawn_pipe"
                | "std::process::wait"
                | "std::process::id"
                | "std::process::exit" => {
                    for arg in args {
                        self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                    }
                    return Ok(());
                }
                // `std::net` (docs/design/NET.md §1.1): the socket bind /
                // connect associated functions only read their
                // `&str` address argument.
                "std::net::TcpListener::bind"
                | "std::net::TcpStream::connect"
                | "std::net::UdpSocket::bind" => {
                    for arg in args {
                        self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                    }
                    return Ok(());
                }
                "Some" | "Ok" | "Err" => {
                    for arg in args {
                        self.check_expr(arg, Ctx::Move, dest)?;
                    }
                    return Ok(());
                }
                // v1.2: `std::thread::spawn(f, arg)` — the first
                // argument is a function name, not a value; the
                // second is moved into the new thread.
                "std::thread::spawn" => {
                    if let Some(arg) = args.get(1) {
                        self.check_expr(arg, Ctx::Move, Dest::Transient)?;
                    }
                    return Ok(());
                }
                // v3.2: `std::thread::scope(f, &x)` — the first
                // argument is a function name, not a value; the
                // second is a borrow of its owner for the duration
                // of the call (the ordinary call-argument borrow
                // machinery — see `check_borrow` — with the
                // thread-boundary reference ban exempted, because
                // the join is inside the call).
                "std::thread::scope" => {
                    if let Some(arg) = args.get(1) {
                        self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                    }
                    return Ok(());
                }
                // v3.2: `std::thread::sleep(ms)` only reads its
                // argument; `yield_now()` and
                // `unbounded_channel()` take none.
                "std::thread::sleep" => {
                    for arg in args {
                        self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                    }
                    return Ok(());
                }
                "std::thread::yield_now"
                | "std::sync::mpsc::unbounded_channel" => {
                    return Ok(());
                }
                // v3.2: `std::sync::mpsc::select(&rx1, &rx2)` —
                // both arguments are borrows, checked as reads.
                "std::sync::mpsc::select" => {
                    for arg in args {
                        self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                    }
                    return Ok(());
                }
                // v1.3: `std::sync::mpsc::channel(cap)` — the
                // capacity is only read.
                "std::sync::mpsc::channel" => {
                    for arg in args {
                        self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                    }
                    return Ok(());
                }
                _ => {}
            }
            if name.ends_with('!') {
                // Unknown macro: the type checker already rejected it.
                for arg in args {
                    self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                }
                return Ok(());
            }
            if let Some((enum_name, _)) = name.split_once("::") {
                if self.info.enums.contains_key(enum_name) {
                    // Enum variant constructor: arguments flow into the
                    // constructed value.
                    for arg in args {
                        self.check_expr(arg, Ctx::Move, dest)?;
                    }
                    return Ok(());
                }
            }
            for arg in args {
                self.check_expr(arg, Ctx::Move, Dest::Transient)?;
            }
            return Ok(());
        }
        // Phase 5b: `v.push(x)` mutates the Vec in place (it may
        // realloc), so the base is a *write* use: it conflicts with
        // any live borrow of the Vec, and with a moved Vec. In the
        // Analyze pass only the uses are recorded. B0b: the same
        // holds for `s.push_str(x)` / `s.push(c)` on a `String`
        // (the argument is only read, not moved).
        if let Expr::Field { base, name } = callee {
            if name == "push_str" {
                for arg in args {
                    self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                }
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if self.mode == Mode::Check {
                    let res = self.resolve_place(base);
                    self.check_place_intermediates(&res)?;
                    self.check_place_roots(&res.roots, UseKind::Write)?;
                }
                return Ok(());
            }
            if name == "sort" {
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if self.mode == Mode::Check {
                    let res = self.resolve_place(base);
                    self.check_place_intermediates(&res)?;
                    self.check_place_roots(&res.roots, UseKind::Write)?;
                }
                return Ok(());
            }
            // v4.10: mutating Vec/String batch methods are write
            // uses of the base (like push); arguments move only
            // for `insert`'s element (handled by the insert arm
            // below, which also covers Vec::insert). sort_by's
            // function name is not a value.
            if matches!(
                name.as_str(),
                "pop" | "swap_remove" | "truncate" | "clear"
                    | "reserve" | "push_byte" | "sort_by"
            ) {
                if name == "sort_by" {
                    // v4.11: the comparator may be a closure
                    // (captures are uses) or a `fn` value
                    // (borrowed); a bare fn name is not a value.
                    if let Some(arg) = args.first() {
                        self.check_callable_arg(base, arg, "sort_by")?;
                    }
                } else {
                    for arg in args {
                        self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                    }
                }
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if self.mode == Mode::Check {
                    let res = self.resolve_place(base);
                    self.check_place_intermediates(&res)?;
                    self.check_place_roots(&res.roots, UseKind::Write)?;
                }
                return Ok(());
            }
            if name == "capacity" {
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                return Ok(());
            }
            // v4.7: buffered reader/writer methods mutate the
            // receiver (write use); arguments are only read.
            // `write` here is only reached for BufWriter (an
            // inherent `write` is rewritten in expand; raw
            // pointer write is handled by type in typecheck but
            // also lands here — a write use of the pointer
            // place is conservative and sound).
            if matches!(
                name.as_str(),
                "read_line" | "read_bytes" | "write_line" | "flush"
            ) {
                for arg in args {
                    self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                }
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if self.mode == Mode::Check {
                    let res = self.resolve_place(base);
                    self.check_place_intermediates(&res)?;
                    self.check_place_roots(&res.roots, UseKind::Write)?;
                }
                return Ok(());
            }
            // v4.7 adapters borrow the source Vec; v4.11 the
            // callable may be a closure (captures are uses) or a
            // `fn` value (borrowed for the call). fold's init is
            // moved. collect() reads the source.
            if name == "map" || name == "filter" {
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if let Some(arg) = args.first() {
                    self.check_callable_arg(base, arg, name)?;
                }
                return Ok(());
            }
            if name == "fold" {
                if let Some(init) = args.first() {
                    self.check_expr(init, Ctx::Move, Dest::Transient)?;
                }
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if let Some(arg) = args.get(1) {
                    self.check_callable_arg(base, arg, name)?;
                }
                return Ok(());
            }
            if name == "collect" {
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                return Ok(());
            }
            if name == "push" {
                for arg in args {
                    self.check_expr(arg, Ctx::Move, Dest::Transient)?;
                }
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if self.mode == Mode::Check {
                    let res = self.resolve_place(base);
                    self.check_place_intermediates(&res)?;
                    self.check_place_roots(&res.roots, UseKind::Write)?;
                }
                return Ok(());
            }
            // B0c (G-10): `m.insert(k, v)` moves the key and the
            // value into the map and writes the map (it may grow);
            // `m.remove(k)` only reads the key but writes the map
            // (tombstone + length); `m.get(k)` / `m.contains(k)`
            // only read both.
            if name == "insert" {
                for arg in args {
                    self.check_expr(arg, Ctx::Move, Dest::Transient)?;
                }
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if self.mode == Mode::Check {
                    let res = self.resolve_place(base);
                    self.check_place_intermediates(&res)?;
                    self.check_place_roots(&res.roots, UseKind::Write)?;
                }
                return Ok(());
            }
            if name == "remove" {
                for arg in args {
                    self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                }
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if self.mode == Mode::Check {
                    let res = self.resolve_place(base);
                    self.check_place_intermediates(&res)?;
                    self.check_place_roots(&res.roots, UseKind::Write)?;
                }
                return Ok(());
            }
            if name == "get" || name == "contains" {
                for arg in args {
                    self.check_expr(arg, Ctx::Read, Dest::Transient)?;
                }
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                return Ok(());
            }
            // v1.2: `m.lock()` is a write use of the mutex (like
            // `push`), and the returned guard holds a mutable loan
            // of the mutex until the guard's last use — a second
            // `lock()` while it is live is a borrow error, and the
            // mutex cannot be moved while locked. The loan is
            // created by `create_borrow`, so it gets the same
            // conflict checks and liveness expiry as a `&mut`
            // borrow; `lock()`'s destination variable is recorded
            // in `guard_vars` so its loan is extended to the end
            // of its scope (the IR unlocks a guard at scope end,
            // not at last use — see `pop_scope`).
            if name == "lock" {
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if let Dest::Var(v) = dest {
                    self.guard_vars.insert(v);
                }
                if self.mode == Mode::Check {
                    let res = self.resolve_place(base);
                    self.check_place_intermediates(&res)?;
                    self.check_place_roots(&res.roots, UseKind::Write)?;
                    self.create_borrow(&res, true, dest, self.cur_line)?;
                }
                return Ok(());
            }
            // v3.2: `m.try_lock()` is a write use of the mutex
            // exactly like `lock()` (the returned guard holds a
            // mutable loan of the mutex until the guard's last
            // use — conservative: the loan is created even when
            // the `None` arm creates no guard). The IR drops the
            // `Option<MutexGuard>` like any `Option`, unlocking
            // on the `Some` path.
            if name == "try_lock" {
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                if let Dest::Var(v) = dest {
                    self.guard_vars.insert(v);
                }
                if self.mode == Mode::Check {
                    let res = self.resolve_place(base);
                    self.check_place_intermediates(&res)?;
                    self.check_place_roots(&res.roots, UseKind::Write)?;
                    self.create_borrow(&res, true, dest, self.cur_line)?;
                }
                return Ok(());
            }
            // v1.2: `h.join()` consumes the handle (a move).
            if name == "join" {
                self.check_expr(base, Ctx::Move, Dest::Transient)?;
                return Ok(());
            }
            // v1.3: `tx.send(v)` reads the handle (it stays live
            // for the next send) and moves the value in;
            // `rx.recv()` reads the handle (it stays live for the
            // next `recv`); `tx.clone()` reads the handle. No
            // loans: concurrent sends are the point, and mutual
            // exclusion is the runtime lock's job.
            if name == "send" || name == "try_send" {
                for arg in args {
                    self.check_expr(arg, Ctx::Move, Dest::Transient)?;
                }
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                return Ok(());
            }
            if name == "recv" || name == "clone" || name == "try_recv" {
                self.check_expr(base, Ctx::Read, Dest::Transient)?;
                return Ok(());
            }
            // v1.1: a trait method call — the receiver moves (by
            // value), is read (`&self`), or is written (`&mut
            // self`, like `push`), and the arguments move (like a
            // free function). (Inherent method calls fall through
            // to the read treatment below — a pre-existing v1.0
            // gap; see docs/design/V1.1.md.)
            if let Some((_method, kind, _recv)) =
                self.resolve_trait_call(base, name)
            {
                for arg in args {
                    self.check_expr(arg, Ctx::Move, Dest::Transient)?;
                }
                match kind {
                    SelfKind::ByValue => {
                        self.check_expr(base, Ctx::Move, Dest::Transient)?;
                    }
                    SelfKind::Ref => {
                        self.check_expr(base, Ctx::Read, Dest::Transient)?;
                    }
                    SelfKind::RefMut => {
                        self.check_expr(base, Ctx::Read, Dest::Transient)?;
                        if self.mode == Mode::Check {
                            let res = self.resolve_place(base);
                            self.check_place_intermediates(&res)?;
                            self.check_place_roots(&res.roots, UseKind::Write)?;
                        }
                    }
                }
                return Ok(());
            }
        }
        // A non-identifier callee: a `fn`-typed value (struct
        // field, index, immediately-called closure literal) is
        // borrowed and its arguments move; anything else is a
        // method call the type checker rejected, walked as reads.
        let fn_value = matches!(self.expr_ty(callee), Ty::Fn(_, _))
            || matches!(callee, Expr::Closure { .. });
        self.check_expr(callee, Ctx::Read, Dest::Transient)?;
        for arg in args {
            let ctx = if fn_value { Ctx::Move } else { Ctx::Read };
            self.check_expr(arg, ctx, Dest::Transient)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    fn borrowcheck_src(src: &str) -> Result<(), BorrowError> {
        let prog = parser::parse(src).unwrap();
        // Expand first: the CLI contract passes the expanded
        // program to the borrow checker (impl method bodies only
        // exist after expansion, and `check_with_info` returns
        // info for the expanded program).
        let prog = crate::expand::expand_program(&prog).unwrap();
        let info = crate::typecheck::check_with_info(&prog).unwrap();
        check(&prog, &info)
    }

    fn borrowcheck_file(path: &str) -> Result<(), BorrowError> {
        let src = std::fs::read_to_string(path).unwrap();
        borrowcheck_src(&src)
    }

    fn assert_borrow_ok(src: &str) {
        if let Err(e) = borrowcheck_src(src) {
            panic!("expected program to borrowcheck, got error: {e}\nsrc:\n{src}");
        }
    }

    fn assert_borrow_err(src: &str, needle: &str) {
        match borrowcheck_src(src) {
            Ok(()) => panic!(
                "expected borrow error containing `{needle}`, but program checked ok\nsrc:\n{src}"
            ),
            Err(e) => assert!(
                e.message.contains(needle),
                "error `{}` did not contain `{needle}`\nsrc:\n{src}",
                e.message
            ),
        }
    }

    // B0c (G-10): a `HashMap` key moves into the map, and the map
    // cannot be mutated while borrowed.
    #[test]
    fn hashmap_key_moves_and_mutation_conflicts_with_borrow() {
        assert_borrow_ok(
            r#"
fn main() {
    let mut m: HashMap<String, i32> = HashMap::new();
    m.insert("a", 1);
    let k = String::from("b");
    m.insert(k, 2);
    match m.get("b") {
        Some(v) => println!("{}", v),
        None => println!("none"),
    }
    println!("{}", m.len());
}
"#,
        );
        // Reading through `get` does not move the key.
        assert_borrow_ok(
            r#"
fn main() {
    let mut m: HashMap<String, i32> = HashMap::new();
    m.insert("a", 1);
    let k = String::from("a");
    match m.get(k) {
        Some(v) => println!("{}", v),
        None => println!("none"),
    }
    println!("{}", k);
}
"#,
        );
        assert_borrow_err(
            r#"
fn main() {
    let mut m: HashMap<String, i32> = HashMap::new();
    let k = String::from("a");
    m.insert(k, 1);
    println!("{}", k);
}
"#,
            "moved",
        );
        assert_borrow_err(
            r#"
fn main() {
    let mut m: HashMap<String, i32> = HashMap::new();
    m.insert("a", 1);
    let r = &m;
    m.insert("b", 2);
    println!("{}", r.len());
}
"#,
            "cannot assign to `m` because it is borrowed",
        );
    }

    // ---------- Phase 7 ----------

    #[test]
    fn for_loop_var_over_vec_string_cannot_move() {
        // Moving the loop variable out would leave the Vec owning a
        // moved element (double free on drop).
        assert_borrow_err(
            r#"
fn main() {
    let v = vec![String::from("a"), String::from("b")];
    for s in v {
        let t = s;
        println!("{}", t);
    }
}
"#,
            "cannot move the loop variable `s` out of the `for` loop",
        );
        // Reading it (println!) is fine, and so is iterating over
        // `Copy` elements by value.
        assert_borrow_ok(
            r#"
fn main() {
    let v = vec![String::from("a"), String::from("b")];
    for s in v {
        println!("{}", s);
    }
    let ns = vec![1, 2, 3];
    for n in ns {
        let m = n;
        println!("{}", m);
    }
}
"#,
        );
    }

    #[test]
    fn try_operator_moves_its_operand() {
        // `o?` moves `o` (the IR frees the box on success), so
        // using `o` afterwards is a use-after-move.
        assert_borrow_err(
            r#"
fn f(o: Option<i32>) -> Option<i32> {
    let x = o?;
    let y = o;
    return Some(x);
}
fn main() {}
"#,
            "use of moved value `o`",
        );
        assert_borrow_ok(
            r#"
fn f(o: Option<i32>) -> Option<i32> {
    let x = o?;
    return Some(x);
}
fn main() {}
"#,
        );
    }

    // ---------- positive cases ----------

    #[test]
    fn two_immut_borrows_used_together() {
        assert_borrow_ok(
            r#"
fn main() {
    let x = 5;
    let r1 = &x;
    let r2 = &x;
    println!("{} {}", *r1, *r2);
}
"#,
        );
    }

    #[test]
    fn mut_borrow_after_immut_borrows_end() {
        assert_borrow_ok(
            r#"
fn main() {
    let mut y = 10;
    let a = &y;
    println!("{}", *a);
    let m = &mut y;
    *m += 1;
    println!("{}", y);
}
"#,
        );
    }

    #[test]
    fn unused_borrow_does_not_block_mut_borrow() {
        // Non-lexical liveness: a borrow whose holder is never used ends
        // immediately after its creation statement (verified vs rustc).
        assert_borrow_ok(
            r#"
fn main() {
    let mut x = 5;
    let r = &x;
    let m = &mut x;
    *m = 6;
    println!("{}", x);
}
"#,
        );
        assert_borrow_ok(
            r#"
fn take(s: String) -> String { s }
fn main() {
    let s = String::from("x");
    let _r = &s;
    let t = take(s);
    println!("{}", t);
}
"#,
        );
    }

    #[test]
    fn copy_move_then_reuse() {
        assert_borrow_ok(
            r#"
fn main() {
    let p = 7;
    let q = p;
    println!("{} {}", p, q);
    let b = true;
    let c = b;
    println!("{} {}", b, c);
}
"#,
        );
    }

    #[test]
    fn move_then_reassign() {
        assert_borrow_ok(
            r#"
fn main() {
    let mut s = String::from("a");
    let t = s;
    println!("{}", t);
    s = String::from("b");
    println!("{}", s);
}
"#,
        );
        assert_borrow_ok(
            r#"
fn main() {
    let mut x = 1;
    let mut m = &mut x;
    let m2 = m;
    *m2 = 2;
    m = &mut x;
    *m = 3;
    println!("{}", x);
}
"#,
        );
    }

    #[test]
    fn deref_assign_through_mut() {
        assert_borrow_ok(
            r#"
fn main() {
    let mut x = 5;
    let y = &mut x;
    *y = 1;
    *y += 1;
    println!("{}", x);
}
"#,
        );
    }

    #[test]
    fn reborrow_through_mut_and_shared() {
        // Reborrowing through a `&mut` is allowed; the original is
        // frozen while the reborrow is live, then usable again.
        assert_borrow_ok(
            r#"
fn main() {
    let mut x = 5;
    let m = &mut x;
    let r = &*m;
    println!("{}", *r);
    *m = 6;
    println!("{}", x);
}
"#,
        );
        // Reborrowing through a shared `&` does not freeze it at all
        // (verified vs rustc).
        assert_borrow_ok(
            r#"
fn main() {
    let x = 5;
    let r = &x;
    let r2 = &*r;
    let r3 = r;
    println!("{} {} {}", *r, *r2, *r3);
}
"#,
        );
    }

    #[test]
    fn return_ref_to_param() {
        assert_borrow_ok(
            r#"
fn first(p: &i32) -> &i32 {
    p
}
fn get(p: &i32) -> &i32 {
    let r = p;
    r
}
fn main() {
    let x = 5;
    println!("{}", *first(&x));
    println!("{}", *get(&x));
}
"#,
        );
    }

    #[test]
    fn borrow_used_in_one_if_branch_only() {
        // A borrow used in one branch does not block a conflicting
        // borrow in the other branch (verified vs rustc).
        assert_borrow_ok(
            r#"
fn main() {
    let mut x = 5;
    let m = &mut x;
    if true {
        *m = 1;
    } else {
        let m2 = &mut x;
        *m2 = 2;
    }
    println!("{}", x);
}
"#,
        );
    }

    #[test]
    fn borrow_in_loop_then_mut_after_loop() {
        assert_borrow_ok(
            r#"
fn main() {
    let mut x = 5;
    let r = &x;
    loop {
        println!("{}", *r);
        break;
    }
    let m = &mut x;
    *m = 6;
    println!("{}", x);
}
"#,
        );
    }

    #[test]
    fn shadowed_borrow_still_valid() {
        assert_borrow_ok(
            r#"
fn main() {
    let x = 5;
    let r = &x;
    let x = 6;
    println!("{} {}", *r, x);
}
"#,
        );
    }

    #[test]
    fn disjoint_struct_fields() {
        assert_borrow_ok(
            r#"
struct P { x: i32, y: i32 }
fn main() {
    let mut p = P { x: 1, y: 2 };
    let rx = &p.x;
    let my = &mut p.y;
    *my = 3;
    println!("{} {}", *rx, p.y);
}
"#,
        );
    }

    #[test]
    fn match_binding_of_copy_is_fine() {
        assert_borrow_ok(
            r#"
fn main() {
    let s: Option<i32> = Some(3);
    match s {
        Some(v) => println!("{}", v),
        None => println!("none"),
    }
    println!("{}", s);
}
"#,
        );
    }

    // ---------- negative cases ----------

    // Phase 5b: Vec/slice ownership.
    #[test]
    fn vec_use_after_move() {
        assert_borrow_err(
            r#"
fn main() {
    let v = vec![1, 2];
    let w = v;
    println!("{}", v[0]);
}
"#,
            "use of moved value `v`",
        );
    }

    #[test]
    fn push_while_borrowed() {
        // `push` may realloc, so it conflicts with any live borrow.
        assert_borrow_err(
            r#"
fn main() {
    let mut v = vec![1, 2];
    let s = &v;
    v.push(3);
    println!("{}", s[0]);
}
"#,
            "cannot assign to `v` because it is borrowed",
        );
        assert_borrow_err(
            r#"
fn main() {
    let mut v = vec![1, 2];
    let s = &v[0..1];
    v.push(3);
    println!("{}", s[0]);
}
"#,
            "cannot assign to `v` because it is borrowed",
        );
        // ...but after the borrow ends, pushing is fine.
        assert_borrow_ok(
            r#"
fn main() {
    let mut v = vec![1, 2];
    let s = &v;
    println!("{}", s[0]);
    v.push(3);
    println!("{}", v.len());
}
"#,
        );
    }

    #[test]
    fn slice_is_move_not_copy() {
        // Phase 5b: a slice is Move, so using it after it was moved
        // into another variable (or a call) is an error — the box has
        // exactly one owner.
        assert_borrow_err(
            r#"
fn sum(s: &[i32]) -> i32 { s[0] }
fn main() {
    let v = vec![1, 2];
    let s = &v;
    let t = s;
    println!("{}", s[0]);
}
"#,
            "use of moved value `s`",
        );
        assert_borrow_err(
            r#"
fn sum(s: &[i32]) -> i32 { s[0] }
fn main() {
    let v = vec![1, 2];
    let s = &v;
    println!("{}", sum(s));
    println!("{}", s[0]);
}
"#,
            "use of moved value `s`",
        );
    }

    #[test]
    fn cannot_return_slice_of_owned_vec() {
        // The Vec's buffer is freed when the function returns, so a
        // slice into it would dangle.
        assert_borrow_err(
            r#"
fn first(v: Vec<i32>) -> &[i32] { &v }
fn main() {}
"#,
            "cannot return a reference into `v`",
        );
        // Returning a slice borrowed from a slice parameter is fine:
        // its data is owned by the caller.
        assert_borrow_ok(
            r#"
fn id(s: &[i32]) -> &[i32] { s }
fn main() {
    let v = vec![1, 2];
    println!("{}", id(&v)[0]);
}
"#,
        );
    }

    #[test]
    fn for_over_vec_moves_it() {
        assert_borrow_err(
            r#"
fn main() {
    let v = vec![1, 2];
    for x in v {
        println!("{}", x);
    }
    println!("{}", v.len());
}
"#,
            "use of moved value `v`",
        );
        // Pushing inside `for x in &v` conflicts with the borrow.
        assert_borrow_err(
            r#"
fn main() {
    let mut v = vec![1, 2];
    for x in &v {
        v.push(3);
        println!("{}", x);
    }
}
"#,
            "cannot assign to `v` because it is borrowed",
        );
    }

    #[test]
    fn use_after_move() {
        assert_borrow_err(
            r#"
fn main() {
    let s = String::from("hi");
    let t = s;
    println!("{}", s);
}
"#,
            "use of moved value `s`",
        );
        assert_borrow_err(
            r#"
fn take(s: String) {}
fn main() {
    let s = String::from("hi");
    take(s);
    println!("{}", s);
}
"#,
            "use of moved value `s`",
        );
        assert_borrow_err(
            r#"
fn id(s: String) -> String { s }
fn main() {
    let s = String::from("hi");
    let t = id(s);
    println!("{}", s);
}
"#,
            "use of moved value `s`",
        );
    }

    #[test]
    fn move_in_one_branch_does_not_poison_the_other() {
        // v1.1 (DOGFOOD item 1): a move in one `if`/`match` branch
        // does not poison a use in the other branch — only one
        // branch ever executes.
        assert_borrow_ok(
            r#"
fn take(s: String) {}
fn main() {
    let args = std::env::args();
    let s = String::from("hi");
    if args.len() > 1 {
        take(s);
    } else {
        println!("{}", s);
    }
}
"#,
        );
        assert_borrow_ok(
            r#"
fn take(s: String) {}
fn main() {
    let s = String::from("hi");
    let o: Option<i32> = Some(1);
    match o {
        Some(_) => take(s),
        None => println!("{}", s),
    }
}
"#,
        );
        // ... but a use AFTER the branch still errors: the value
        // may have been moved (maybe-moved counts as moved).
        assert_borrow_err(
            r#"
fn take(s: String) {}
fn main() {
    let s = String::from("hi");
    if true { take(s); }
    println!("{}", s);
}
"#,
            "use of moved value `s`",
        );
        assert_borrow_err(
            r#"
fn take(s: String) {}
fn main() {
    let s = String::from("hi");
    if true { take(s); } else { take(s); }
    println!("{}", s);
}
"#,
            "use of moved value `s`",
        );
        assert_borrow_err(
            r#"
fn take(s: String) {}
fn main() {
    let s = String::from("hi");
    let o: Option<i32> = Some(1);
    match o {
        Some(_) => take(s),
        None => take(s),
    }
    println!("{}", s);
}
"#,
            "use of moved value `s`",
        );
    }

    #[test]
    fn trait_calls_move_and_borrow_v11() {
        // v1.1: a by-value trait method moves its receiver (a
        // later use errors), a `&self` method only reads it, and a
        // `&mut self` method conflicts with a live borrow.
        assert_borrow_err(
            r#"
trait Take { fn take(self) -> i32; }
struct P { x: i32 }
impl Take for P { fn take(self) -> i32 { return self.x; } }
fn main() {
    let p = P { x: 1 };
    let n = p.take();
    println!("{}", p.x);
}
"#,
            "use of moved value `p`",
        );
        assert_borrow_ok(
            r#"
trait Show { fn show(&self) -> String; }
struct P { x: i32 }
impl Show for P { fn show(&self) -> String { return self.x.to_string(); } }
fn main() {
    let p = P { x: 1 };
    println!("{}", p.show());
    println!("{}", p.x);
}
"#,
        );
        assert_borrow_err(
            r#"
trait Bump { fn bump(&mut self); }
struct P { x: i32 }
impl Bump for P { fn bump(&mut self) { self.x += 1; } }
fn main() {
    let mut p = P { x: 1 };
    let r = &p;
    p.bump();
    println!("{}", r.x);
}
"#,
            "borrow",
        );
        // A by-value trait method on a type parameter moves the
        // argument too (resolved through the bound).
        assert_borrow_err(
            r#"
trait Take { fn take(self) -> i32; }
fn use_it<T: Take>(x: T) -> i32 {
    let n = x.take();
    return x.take();
}
fn main() {}
"#,
            "use of moved value `x`",
        );
    }

    #[test]
    fn double_mut_borrow() {
        assert_borrow_err(
            r#"
fn main() {
    let mut x = 5;
    let m1 = &mut x;
    let m2 = &mut x;
    println!("{}", *m1);
}
"#,
            "cannot borrow `x` as mutable more than once at a time",
        );
    }

    #[test]
    fn mut_and_immut_borrows_conflict() {
        assert_borrow_err(
            r#"
fn main() {
    let mut x = 5;
    let r = &x;
    let m = &mut x;
    println!("{}", *r);
}
"#,
            "cannot borrow `x` as mutable because it is also borrowed as immutable",
        );
        assert_borrow_err(
            r#"
fn main() {
    let mut x = 5;
    let m = &mut x;
    let r = &x;
    println!("{}", *m);
}
"#,
            "cannot borrow `x` as immutable because it is also borrowed as mutable",
        );
    }

    #[test]
    fn dangling_return() {
        assert_borrow_err(
            r#"
fn f() -> &i32 {
    let x = 5;
    &x
}
"#,
            "cannot return a reference to local variable `x`",
        );
        assert_borrow_err(
            r#"
fn f() -> &i32 {
    let x = 5;
    return &x;
}
"#,
            "cannot return a reference to local variable `x`",
        );
        assert_borrow_err(
            r#"
fn f() -> &i32 {
    let x = 5;
    let r = &x;
    r
}
"#,
            "cannot return a reference to local variable `x`",
        );
    }

    #[test]
    fn borrow_outlives_owner() {
        assert_borrow_err(
            r#"
fn main() {
    let mut r: &i32;
    {
        let x = 5;
        r = &x;
    }
    println!("{}", *r);
}
"#,
            "borrowed value `x` does not live long enough",
        );
        assert_borrow_err(
            r#"
fn main() {
    let r = { let x = 5; &x };
    println!("{}", *r);
}
"#,
            "borrowed value `x` does not live long enough",
        );
    }

    #[test]
    fn move_out_of_borrowed_content() {
        assert_borrow_err(
            r#"
fn main() {
    let s = String::from("hi");
    let r = &s;
    let t = *r;
    println!("{}", t);
}
"#,
            "cannot move out of borrowed content",
        );
        assert_borrow_err(
            r#"
fn main() {
    let v = vec![String::from("a")];
    let t = v[0];
    println!("{}", t);
}
"#,
            "cannot move out of index of `v`",
        );
        assert_borrow_err(
            r#"
struct S { name: String }
fn main() {
    let s = S { name: String::from("x") };
    let r = &s;
    let t = r.name;
    println!("{}", t);
}
"#,
            "cannot move out of borrowed content",
        );
    }

    #[test]
    fn move_while_borrowed() {
        assert_borrow_err(
            r#"
fn main() {
    let s = String::from("hi");
    let r = &s;
    let t = s;
    println!("{}", *r);
}
"#,
            "cannot move out of `s` because it is borrowed",
        );
    }

    #[test]
    fn assign_while_borrowed() {
        assert_borrow_err(
            r#"
fn main() {
    let mut s = String::from("hi");
    let r = &s;
    s = String::from("bye");
    println!("{}", *r);
}
"#,
            "cannot assign to `s` because it is borrowed",
        );
        assert_borrow_err(
            r#"
fn main() {
    let mut x = 5;
    let m = &mut x;
    x = 6;
    *m = 7;
}
"#,
            "cannot assign to `x` because it is borrowed",
        );
    }

    #[test]
    fn use_while_mut_borrowed() {
        assert_borrow_err(
            r#"
fn main() {
    let mut x = 5;
    let m = &mut x;
    println!("{}", x);
    *m = 6;
}
"#,
            "cannot use `x` because it is mutably borrowed",
        );
    }

    #[test]
    fn borrow_of_moved_value() {
        assert_borrow_err(
            r#"
fn main() {
    let s = String::from("hi");
    let t = s;
    let r = &s;
    println!("{}", *r);
}
"#,
            "borrow of moved value `s`",
        );
    }

    #[test]
    fn move_in_loop_body() {
        // A use inside a loop body may run again on the next iteration,
        // so it blocks a conflicting borrow created later in the body.
        assert_borrow_err(
            r#"
fn main() {
    let mut x = 5;
    let r = &x;
    loop {
        println!("{}", *r);
        let m = &mut x;
        break;
    }
}
"#,
            "cannot borrow `x` as mutable because it is also borrowed as immutable",
        );
    }

    #[test]
    fn reborrow_freezes_mut_ref() {
        assert_borrow_err(
            r#"
fn main() {
    let mut x = 5;
    let m = &mut x;
    let r = &mut *m;
    let m2 = m;
    println!("{}", *r);
}
"#,
            "cannot move out of `m` because it is borrowed",
        );
    }

    #[test]
    fn store_temporary_borrow() {
        assert_borrow_err(
            r#"
fn main() {
    let r = &String::from("hi");
    println!("{}", r);
}
"#,
            "cannot store a reference to a temporary value",
        );
        assert_borrow_err(
            r#"
fn f() -> &String {
    return &String::from("hi");
}
"#,
            "cannot return a reference to a temporary value",
        );
    }

    #[test]
    fn move_out_of_match_scrutinee() {
        assert_borrow_err(
            r#"
fn main() {
    let s: Option<String> = Some(String::from("x"));
    match s {
        Some(v) => println!("{}", v),
        None => println!("none"),
    }
    println!("{}", s);
}
"#,
            "use of moved value `s`",
        );
    }

    // ---------- fixtures ----------

    #[test]
    fn fixture_ownership_positive() {
        assert!(borrowcheck_file("tests/ownership.fer").is_ok());
        assert!(borrowcheck_file("tests/fib.fer").is_ok());
        assert!(borrowcheck_file("tests/fizzbuzz.fer").is_ok());
        assert!(borrowcheck_file("examples/hello.fer").is_ok());
        assert!(borrowcheck_file("tests/assign.fer").is_ok());
        assert!(borrowcheck_file("tests/structs.fer").is_ok());
    }

    #[test]
    fn fixture_ownership_errors() {
        for (path, needle) in [
            ("tests/ownership_errors/use_after_move.fer", "use of moved value `s`"),
            ("tests/ownership_errors/use_after_move_call.fer", "use of moved value `s`"),
            ("tests/ownership_errors/double_mut_borrow.fer", "cannot borrow `x` as mutable more than once"),
            ("tests/ownership_errors/mut_and_immut.fer", "cannot borrow `x` as mutable because it is also borrowed as immutable"),
            ("tests/ownership_errors/immut_and_mut.fer", "cannot borrow `x` as immutable because it is also borrowed as mutable"),
            ("tests/ownership_errors/dangling_return.fer", "cannot return a reference to local variable `x`"),
            ("tests/ownership_errors/dangling_return_stmt.fer", "cannot return a reference to local variable `x`"),
            ("tests/ownership_errors/return_borrow_of_local.fer", "cannot return a reference to local variable `x`"),
            ("tests/ownership_errors/borrow_outlives_owner.fer", "borrowed value `x` does not live long enough"),
            ("tests/ownership_errors/move_out_of_borrow.fer", "cannot move out of borrowed content"),
            ("tests/ownership_errors/move_while_borrowed.fer", "cannot move out of `s` because it is borrowed"),
            ("tests/ownership_errors/assign_while_borrowed.fer", "cannot assign to `s` because it is borrowed"),
            ("tests/ownership_errors/use_while_mut_borrowed.fer", "cannot use `x` because it is mutably borrowed"),
            ("tests/ownership_errors/borrow_of_moved.fer", "borrow of moved value `s`"),
            ("tests/ownership_errors/move_out_of_index.fer", "cannot move out of index of `v`"),
            ("tests/ownership_errors/move_in_loop.fer", "cannot borrow `x` as mutable because it is also borrowed as immutable"),
            ("tests/ownership_errors/store_temporary_borrow.fer", "cannot store a reference to a temporary value"),
            ("tests/ownership_errors/push_while_borrowed.fer", "cannot assign to `v` because it is borrowed"),
            ("tests/ownership_errors/vec_use_after_move.fer", "use of moved value `v`"),
            ("tests/ownership_errors/slice_use_after_move.fer", "use of moved value `s`"),
            ("tests/ownership_errors/return_slice_of_vec.fer", "cannot return a reference into `v`"),
        ] {
            match borrowcheck_file(path) {
                Ok(()) => panic!("{path} should fail to borrowcheck"),
                Err(e) => assert!(
                    e.message.contains(needle),
                    "{path}: error `{}` did not contain `{needle}`",
                    e.message
                ),
            }
        }
    }
}
