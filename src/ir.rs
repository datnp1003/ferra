// Ferra IR — Phase 3.
// A simple 3-address IR lowered from the (typechecked) AST, close to
// Rust's MIR in spirit but deliberately small: every value lives in a
// 64-bit temp (a stack slot in codegen), control flow is explicit jumps
// and labels, and strings are pointers to read-only data (see
// `StrLit`). The IR has no types on instructions themselves — the
// lowering pass decides, from the typechecked AST, which instruction
// variant to emit (e.g. `NotBool` vs `NotInt`, `Print` kind).
//
// What v0.1 deliberately does NOT lower (clear error instead):
// floats, chars as values other than their code point, tuples,
// structs/enums and their constructors/fields, `?`, `for`
// over anything but integer ranges, arrays, slices and `Vec<T>`,
// `match` on anything but integers/bools, references to non-places.
// Phase 5a adds: heap `String` (`String::from`, drop on scope exit),
// `Box<i32>`/`Box<bool>`, and stack `[i32; N]`/`[bool; N]` arrays with
// indexing and bounds checks. Phase 5b adds: heap `Vec<i32>`/
// `Vec<bool>` (`Vec::new`, `vec![...]`, `push` with growth, indexing,
// `.len()`, `for` over a Vec/slice/array) and `&[T]` slices as
// `[ptr, len]` views of a Vec or an array. Phase 7 adds: `Option`/
// `Result` as heap boxes `[tag:8][payload:8]` (constructors,
// `match` on them, `?`), `Vec<String>`, `&v[i]`, `String` indexing,
// and the `std::env::args` / `std::fs::read_to_string` builtins.
// General struct/enum codegen is still unsupported (see `lower()`).

use crate::ast::*;
use std::collections::{HashMap, HashSet};
use std::fmt;

pub type Temp = u32;
pub type LabelId = u32;

/// The only types codegen v0.1 represents. Every one of them fits in a
/// single 64-bit slot, except arrays, which occupy one slot per element
/// starting at their base temp: integers and bools as values, `&str`/
/// `String`/references/`Box<T>` as pointers. A `String` is a pointer to
/// a heap buffer laid out exactly like a string literal: an 8-byte
/// length quad immediately before the bytes, so its length is always
/// `*(ptr - 8)` (its capacity is its length in Phase 5a — no growth
/// yet). A `Box<T>` is a pointer to one heap-allocated `T` (8 bytes).
/// A `Vec<T>` (Phase 5b) is a pointer to a heap header `[len:8]`
/// `[cap:8]` followed by one 8-byte slot per element. A slice
/// `&[T]` (Phase 5b) is a pointer to a heap-allocated 16-byte box
/// `[data_ptr:8][len:8]` viewing a Vec's buffer or a stack array;
/// the box is freed when the slice drops, the data never is.
/// An `Option<T>`/`Result<T, E>` (Phase 7) is a pointer to a heap
/// box `[tag:8][payload:8]`: `None` is tag 0 with an unused
/// payload, `Some` tag 1; `Ok` tag 0, `Err` tag 1. The payload is
/// the live value's 64-bit slot (a `String`/`Vec` payload is itself
/// a heap pointer, dropped recursively). Only `Option`/`Result`
/// have this representation — user enums are still unsupported in
/// codegen (see `lower()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrTy {
    Int,
    Bool,
    Str,
    String,
    Ptr(Box<IrTy>),
    /// Heap pointer to one `T` (Phase 5a: `T` is `i32`/`bool` only).
    Box(Box<IrTy>),
    /// Stack array: `len` consecutive 8-byte slots, first element in
    /// the base temp (Phase 5a: elements are `i32`/`bool` only).
    Array(Box<IrTy>, usize),
    /// Heap `Vec<T>` (Phase 5b: `T` is `i32`/`bool` only).
    Vec(Box<IrTy>),
    /// Heap slice `&[T]` (Phase 5b: `T` is `i32`/`bool` only).
    Slice(Box<IrTy>),
    Unit,
    /// Heap box `[tag:8][payload:8]` (Phase 7): `None` = tag 0,
    /// `Some` = tag 1. The payload slot is unused for `None`.
    Option(Box<IrTy>),
    /// Heap box `[tag:8][payload:8]` (Phase 7): `Ok` = tag 0,
    /// `Err` = tag 1.
    Result(Box<IrTy>, Box<IrTy>),
}

impl fmt::Display for IrTy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // All Ferra integers share one 64-bit slot representation.
            IrTy::Int => write!(f, "int"),
            IrTy::Bool => write!(f, "bool"),
            IrTy::Str => write!(f, "&str"),
            IrTy::String => write!(f, "String"),
            IrTy::Ptr(inner) => write!(f, "&{inner}"),
            IrTy::Box(inner) => write!(f, "Box<{inner}>"),
            IrTy::Array(inner, n) => write!(f, "[{inner}; {n}]"),
            IrTy::Vec(inner) => write!(f, "Vec<{inner}>"),
            IrTy::Slice(inner) => write!(f, "&[{inner}]"),
            IrTy::Unit => write!(f, "()"),
            IrTy::Option(inner) => write!(f, "Option<{inner}>"),
            IrTy::Result(ok, err) => write!(f, "Result<{ok}, {err}>"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    /// Pointer equality on string contents (length + bytes), not on the
    /// pointers themselves: `s == ""` must compare contents.
    StrEq,
    StrNe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrUnOp {
    Neg,
    NotBool,
    NotInt,
}

/// Which heap value a `Drop` frees (Phase 5a/5b/7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropKind {
    /// `free(ptr - 8)`: a `String`'s length-prefixed heap buffer.
    String,
    /// `free(ptr)`: a `Box<T>`'s single heap value.
    Box,
    /// `free(ptr)`: a `Vec<T>`'s `[len, cap, elems...]` header.
    Vec,
    /// `free(ptr)`: a slice's `[data_ptr, len]` box (the data itself
    /// is never freed by the slice).
    Slice,
    /// `free(ptr)`: an `Option`/`Result` box `[tag:8][payload:8]`
    /// (Phase 7). The payload itself is NOT freed by this — the
    /// caller drops it first with `emit_drop_value` when it is a
    /// heap value.
    Enum,
    /// A `Vec<String>`: drop every element `String` first, then
    /// free the Vec header (Phase 7).
    VecStr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintKind {
    Int,
    Bool,
    Str,
}

/// One 3-address instruction. `Temp`s are mutable slots, not SSA names:
/// a `let` allocates a fresh temp, an assignment writes back into the
/// variable's temp.
#[derive(Debug, Clone, PartialEq)]
pub enum IrInstr {
    Const { dest: Temp, val: i64 },
    /// dest = address of the string data for `label` (see `StrLit`).
    StrConst { dest: Temp, label: String },
    Copy { dest: Temp, src: Temp },
    Bin {
        dest: Temp,
        op: IrBinOp,
        lhs: Temp,
        rhs: Temp,
    },
    Un {
        dest: Temp,
        op: IrUnOp,
        src: Temp,
    },
    /// dest = *addr (64-bit load through a pointer temp).
    Load { dest: Temp, addr: Temp },
    /// *addr = src (64-bit store through a pointer temp).
    Store { addr: Temp, src: Temp },
    /// dest = address of src's stack slot.
    AddrOf { dest: Temp, src: Temp },
    /// dest = heap copy of the `&str`/`String` in src: malloc the
    /// length-prefixed buffer and copy the bytes (Phase 5a).
    StrFrom { dest: Temp, src: Temp },
    /// dest = malloc(8); `*dest = src` (Phase 5a: `Box<i32>`/`Box<bool>`).
    BoxNew { dest: Temp, src: Temp },
    /// dest = address of element `index` of the array whose first
    /// element lives in `base`; panics (exit 101) when `index >= len`
    /// (unsigned, so a negative index panics too). Phase 5a.
    IndexAddr {
        dest: Temp,
        base: Temp,
        index: Temp,
        len: usize,
    },
    /// dest = byte length of the `String`/`&str` in src, read from its
    /// length prefix (`*(src - 8)`). Phase 5a.
    StrLen { dest: Temp, src: Temp },
    /// dest = `Vec::new()`: a heap header `[len:8][cap:8]`, both 0
    /// (Phase 5b).
    VecNew { dest: Temp },
    /// Push `elem` onto the Vec in `vec`, growing it (realloc, doubling
    /// capacity) when full. The Vec's slot is rewritten with the
    /// possibly-moved pointer, so `vec` must be the variable's own
    /// temp (Phase 5b).
    VecPush { vec: Temp, elem: Temp },
    /// dest = length of the Vec in `src` (the header's first quad)
    /// (Phase 5b).
    VecLen { dest: Temp, src: Temp },
    /// dest = address of the first element of the Vec in `src`
    /// (`src + 16`) (Phase 5b).
    VecData { dest: Temp, src: Temp },
    /// dest = address of element `index` of the Vec in `base`; panics
    /// (exit 101) when `index >= len` (unsigned, so a negative index
    /// panics too) (Phase 5b).
    VecIndexAddr {
        dest: Temp,
        base: Temp,
        index: Temp,
    },
    /// dest = a slice `[data, len)` restricted to `[start, end)`;
    /// panics (exit 101) unless `start <= end <= len` (Phase 5b).
    SliceNew {
        dest: Temp,
        data: Temp,
        len: Temp,
        start: Temp,
        end: Temp,
    },
    /// dest = length of the slice in `src` (the box's second quad)
    /// (Phase 5b).
    SliceLen { dest: Temp, src: Temp },
    /// dest = data pointer of the slice in `src` (the box's first
    /// quad) (Phase 5b).
    SliceData { dest: Temp, src: Temp },
    /// dest = address of element `index` of the slice in `base`;
    /// panics (exit 101) when `index >= len` (Phase 5b).
    SliceIndexAddr {
        dest: Temp,
        base: Temp,
        index: Temp,
    },
    /// dest = a new `Option`/`Result` box `[tag:8][payload:8]`
    /// (Phase 7): `tag` is the variant tag (0/1), `payload` the
    /// live payload's 64-bit slot (ignored for `None`).
    EnumNew {
        dest: Temp,
        tag: i64,
        payload: Temp,
    },
    /// dest = the tag quad of the enum box in `src` (Phase 7).
    EnumTag { dest: Temp, src: Temp },
    /// dest = the payload quad of the enum box in `src` (Phase 7).
    EnumPayload { dest: Temp, src: Temp },
    /// dest = the byte at `index` of the `String`/`&str` in `base`,
    /// zero-extended to a 64-bit value (a `char` code point for
    /// ASCII); panics (exit 101) when `index >= len` (Phase 7).
    StrIndex {
        dest: Temp,
        base: Temp,
        index: Temp,
    },
    /// dest = a slice of the stack array whose first element is at
    /// `data`, copying elements `[start, end)` into a heap box
    /// `[data_ptr:8][len:8][elems...]`; panics (exit 101) unless
    /// `start <= end <= len` (Phase 5b). Array elements live in
    /// temps *below* the base slot, so a view (`ptr + i*8`) would
    /// read the wrong slots — the copy makes the layout match a Vec
    /// slice exactly, and the copy is unobservable: the borrow
    /// checker forbids mutating a borrowed array.
    SliceOfArray {
        dest: Temp,
        data: Temp,
        len: Temp,
        start: Temp,
        end: Temp,
    },
    /// Free the heap value in src. A null pointer is a no-op, and the
    /// slot is zeroed afterwards, so a repeated drop is harmless.
    /// Phase 5a: emitted when a `String`/`Box<T>` owner goes out of
    /// scope, is reassigned, or is dropped as a statement value.
    Drop { src: Temp, kind: DropKind },
    Call {
        dest: Option<Temp>,
        name: String,
        args: Vec<Temp>,
    },
    /// Print one formatted value (`{}`) to stdout (fd 1) or stderr (fd 2).
    Print {
        kind: PrintKind,
        src: Temp,
        stderr: bool,
    },
    /// Print a literal piece of a format string.
    PrintLit { label: String, stderr: bool },
    PrintNewline { stderr: bool },
    Jump { label: LabelId },
    JumpIf { cond: Temp, label: LabelId },
    JumpIfNot { cond: Temp, label: LabelId },
    Label(LabelId),
    Return { src: Option<Temp> },
    /// Exit the process with this code (used by `panic!`).
    Exit { code: i64 },
}

impl fmt::Display for IrInstr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IrInstr::Const { dest, val } => write!(f, "t{dest} = {val}"),
            IrInstr::StrConst { dest, label } => write!(f, "t{dest} = addr {label}"),
            IrInstr::Copy { dest, src } => write!(f, "t{dest} = t{src}"),
            IrInstr::Bin { dest, op, lhs, rhs } => {
                write!(f, "t{dest} = t{lhs} {} t{rhs}", binop_str(*op))
            }
            IrInstr::Un { dest, op, src } => {
                let s = match op {
                    IrUnOp::Neg => "-",
                    IrUnOp::NotBool => "!",
                    IrUnOp::NotInt => "~",
                };
                write!(f, "t{dest} = {s}t{src}")
            }
            IrInstr::Load { dest, addr } => write!(f, "t{dest} = *t{addr}"),
            IrInstr::Store { addr, src } => write!(f, "*t{addr} = t{src}"),
            IrInstr::AddrOf { dest, src } => write!(f, "t{dest} = &t{src}"),
            IrInstr::StrFrom { dest, src } => {
                write!(f, "t{dest} = String::from(t{src})")
            }
            IrInstr::BoxNew { dest, src } => write!(f, "t{dest} = Box::new(t{src})"),
            IrInstr::IndexAddr {
                dest,
                base,
                index,
                len,
            } => write!(f, "t{dest} = &t{base}[t{index}] (len {len})"),
            IrInstr::StrLen { dest, src } => write!(f, "t{dest} = len(t{src})"),
            IrInstr::VecNew { dest } => write!(f, "t{dest} = Vec::new()"),
            IrInstr::VecPush { vec, elem } => {
                write!(f, "t{vec}.push(t{elem})")
            }
            IrInstr::VecLen { dest, src } => write!(f, "t{dest} = len(t{src})"),
            IrInstr::VecData { dest, src } => write!(f, "t{dest} = data(t{src})"),
            IrInstr::VecIndexAddr { dest, base, index } => {
                write!(f, "t{dest} = &t{base}[t{index}] (vec)")
            }
            IrInstr::SliceNew {
                dest,
                data,
                len,
                start,
                end,
            } => write!(
                f,
                "t{dest} = slice(t{data}, t{len})[t{start}..t{end}]"
            ),
            IrInstr::SliceLen { dest, src } => write!(f, "t{dest} = len(t{src})"),
            IrInstr::SliceData { dest, src } => write!(f, "t{dest} = data(t{src})"),
            IrInstr::SliceIndexAddr { dest, base, index } => {
                write!(f, "t{dest} = &t{base}[t{index}] (slice)")
            }
            IrInstr::SliceOfArray {
                dest,
                data,
                len,
                start,
                end,
            } => write!(
                f,
                "t{dest} = slice_of_array(t{data}, t{len})[t{start}..t{end}]"
            ),
            IrInstr::EnumNew { dest, tag, payload } => {
                write!(f, "t{dest} = enum_new(tag {tag}, t{payload})")
            }
            IrInstr::EnumTag { dest, src } => write!(f, "t{dest} = tag(t{src})"),
            IrInstr::EnumPayload { dest, src } => {
                write!(f, "t{dest} = payload(t{src})")
            }
            IrInstr::StrIndex { dest, base, index } => {
                write!(f, "t{dest} = t{base}[t{index}] (byte)")
            }
            IrInstr::Drop { src, kind } => {
                let k = match kind {
                    DropKind::String => "String",
                    DropKind::Box => "Box",
                    DropKind::Vec => "Vec",
                    DropKind::Slice => "slice",
                    DropKind::Enum => "enum",
                    DropKind::VecStr => "Vec<String>",
                };
                write!(f, "drop[{k}] t{src}")
            }
            IrInstr::Call { dest, name, args } => {
                let a: Vec<String> = args.iter().map(|t| format!("t{t}")).collect();
                match dest {
                    Some(d) => write!(f, "t{d} = call {name}({})", a.join(", ")),
                    None => write!(f, "call {name}({})", a.join(", ")),
                }
            }
            IrInstr::Print { kind, src, stderr } => {
                let fd = if *stderr { "stderr" } else { "stdout" };
                let k = match kind {
                    PrintKind::Int => "int",
                    PrintKind::Bool => "bool",
                    PrintKind::Str => "str",
                };
                write!(f, "print[{fd}] {k} t{src}")
            }
            IrInstr::PrintLit { label, stderr } => {
                let fd = if *stderr { "stderr" } else { "stdout" };
                write!(f, "print[{fd}] lit {label}")
            }
            IrInstr::PrintNewline { stderr } => {
                let fd = if *stderr { "stderr" } else { "stdout" };
                write!(f, "print[{fd}] newline")
            }
            IrInstr::Jump { label } => write!(f, "jump L{label}"),
            IrInstr::JumpIf { cond, label } => write!(f, "jump L{label} if t{cond}"),
            IrInstr::JumpIfNot { cond, label } => {
                write!(f, "jump L{label} if !t{cond}")
            }
            IrInstr::Label(l) => write!(f, "L{l}:"),
            IrInstr::Return { src } => match src {
                Some(t) => write!(f, "return t{t}"),
                None => write!(f, "return"),
            },
            IrInstr::Exit { code } => write!(f, "exit {code}"),
        }
    }
}

fn binop_str(op: IrBinOp) -> &'static str {
    match op {
        IrBinOp::Add => "+",
        IrBinOp::Sub => "-",
        IrBinOp::Mul => "*",
        IrBinOp::Div => "/",
        IrBinOp::Mod => "%",
        IrBinOp::Eq => "==",
        IrBinOp::Ne => "!=",
        IrBinOp::Lt => "<",
        IrBinOp::Le => "<=",
        IrBinOp::Gt => ">",
        IrBinOp::Ge => ">=",
        IrBinOp::BitAnd => "&",
        IrBinOp::BitOr => "|",
        IrBinOp::BitXor => "^",
        IrBinOp::Shl => "<<",
        IrBinOp::Shr => ">>",
        IrBinOp::StrEq => "== (str)",
        IrBinOp::StrNe => "!= (str)",
    }
}

/// One interned string literal. Layout in `.rodata` (see codegen):
/// an 8-byte length quad immediately before the bytes, and `label`
/// points at the first byte, so a string value is just its pointer and
/// its length is always recoverable as `*(ptr - 8)`.
#[derive(Debug, Clone, PartialEq)]
pub struct StrLit {
    pub label: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct IrFn {
    pub name: String,
    /// (parameter name, type) in declaration order.
    pub params: Vec<(String, IrTy)>,
    /// Temp holding each parameter, in the same order as `params`.
    pub param_temps: Vec<Temp>,
    pub ret: IrTy,
    pub instrs: Vec<IrInstr>,
    pub ntemps: u32,
}

impl fmt::Display for IrFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let params: Vec<String> = self
            .params
            .iter()
            .zip(self.param_temps.iter())
            .map(|((n, t), tmp)| format!("{n}: {t} in t{tmp}"))
            .collect();
        writeln!(f, "fn {}({}) -> {}:", self.name, params.join(", "), self.ret)?;
        for ins in &self.instrs {
            match ins {
                IrInstr::Label(_) => writeln!(f, "  {ins}")?,
                _ => writeln!(f, "    {ins}")?,
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct IrProgram {
    pub fns: Vec<IrFn>,
    pub strings: Vec<StrLit>,
}

impl fmt::Display for IrProgram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for s in &self.strings {
            writeln!(f, "str {} = {:?} ({} bytes)", s.label, String::from_utf8_lossy(&s.bytes), s.bytes.len())?;
        }
        for fun in &self.fns {
            write!(f, "{fun}")?;
        }
        Ok(())
    }
}

impl IrProgram {
    /// Byte length of the interned string with this label, if known.
    pub fn str_len(&self, label: &str) -> Option<usize> {
        self.strings
            .iter()
            .find(|s| s.label == label)
            .map(|s| s.bytes.len())
    }
}

// ---------- lowering ----------

#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<(String, IrTy)>,
    ret: IrTy,
}

#[derive(Debug, Clone)]
enum ConstVal {
    Int(i64),
    Bool(bool),
    Str(String), // label of the interned literal
}

/// One variable's stack slot. `owned` tracks Phase 5a drop ownership:
/// true while this variable is the live owner of a heap value (`String`
/// or `Box<T>`) that must be freed when its scope ends. A move clears
/// it on the source (the new owner drops instead); a plain `=` frees
/// the old value first, then sets it again. Non-heap types never use
/// it, and a zero-initialised `let x: String;` starts unowned, so its
/// null slot is never freed.
#[derive(Debug, Clone)]
struct VarSlot {
    temp: Temp,
    ty: IrTy,
    owned: bool,
}

#[derive(Debug, Clone, Copy)]
struct LoopCtx {
    break_label: LabelId,
    continue_label: LabelId,
    /// Number of scopes live when the loop was entered. `break` /
    /// `continue` drop the heap values owned by scopes above this
    /// depth (the loop body's scopes); variables from outer scopes
    /// survive the jump.
    depth: usize,
}

/// Whether an expression's value is consumed (moved) or only read.
/// Threaded through lowering so a `String`/`Box<T>` variable used in
/// a move position stops being dropped by its old owner — exactly the
/// moves the borrow checker already approved. `Read` is the default:
/// `println!` arguments, `==` operands and conditions only borrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UseCtx {
    Read,
    Move,
}

const NOT_SUPPORTED: &str = "not supported in codegen v0.1";

fn err<T>(msg: impl Into<String>) -> Result<T, String> {
    Err(msg.into())
}

/// Lower a typechecked program to IR. Fails with a clear message for
/// any construct codegen v0.1 does not support (the program still
/// typechecked — this is a codegen limitation, not a type error).
pub fn lower(prog: &Program) -> Result<IrProgram, String> {
    // Phase 8: expand `impl`/`trait` items first (idempotent — the
    // CLI already expanded once in `parse_and_check`).
    let prog = crate::expand::expand_program(prog).map_err(|e| e.message)?;
    let prog = &prog;
    // Function signatures first (needed for calls). Generic
    // functions get no signature here: each call site instantiates
    // one concrete copy (see `lower_generic_call`).
    let mut sigs: HashMap<String, FnSig> = HashMap::new();
    let mut generic_fns: HashMap<String, FnItem> = HashMap::new();
    for item in &prog.items {
        if let Item::Fn(f) = item {
            if !f.type_params.is_empty() {
                if f.name == "main" {
                    return err("`fn main` cannot be generic");
                }
                generic_fns.insert(f.name.clone(), f.clone());
                continue;
            }
            let mut params = Vec::new();
            for p in &f.params {
                params.push((p.name.clone(), resolve_ty(&p.ty)?));
            }
            let ret = match &f.ret {
                Some(t) => resolve_ty(t)?,
                None => IrTy::Unit,
            };
            sigs.insert(f.name.clone(), FnSig { params, ret });
        }
    }
    if !sigs.contains_key("main") && !generic_fns.contains_key("main") {
        return err("no `fn main` found; every Ferra program needs `fn main()`");
    }
    if let Some(main_sig) = sigs.get("main") {
        if !main_sig.params.is_empty() {
            return err("`fn main` must take no parameters");
        }
        // Phase 7: `_start` exits with `main`'s return value in
        // `%rax`; only `()` (exit 0) and `i32` (an exit code) are
        // meaningful there — returning a heap pointer would exit
        // with a garbage code.
        if !matches!(main_sig.ret, IrTy::Unit | IrTy::Int) {
            return err(format!(
                "`fn main` must return `()` or `i32`, not `{}`",
                main_sig.ret
            ));
        }
    }

    // Constants (literal initializers only).
    let mut builder = FnLower::new(sigs);
    builder.generic_fns = generic_fns;
    let mut consts: HashMap<String, ConstVal> = HashMap::new();
    for item in &prog.items {
        if let Item::Const(c) = item {
            let v = builder.const_eval(&c.value, &consts)?;
            consts.insert(c.name.clone(), v);
        }
    }
    builder.consts = consts;

    let mut fns = Vec::new();
    for item in &prog.items {
        if let Item::Fn(f) = item {
            if !f.type_params.is_empty() {
                continue;
            }
            let ir_fn = builder.lower_fn(f)?;
            fns.push(ir_fn);
        }
    }
    // Drain the monomorphized copies queued while lowering (a mono
    // function's body may queue more of them).
    while let Some((_, f)) = builder.mono_queue.pop() {
        let ir_fn = builder.lower_fn(&f)?;
        fns.push(ir_fn);
    }
    Ok(IrProgram {
        fns,
        strings: builder.strings,
    })
}

/// An `Option`/`Result` payload must fit in one 64-bit slot and be
/// droppable: `Int`/`Bool`/`String`/`Box<Int|Bool>`/`Vec<Int|Bool|
/// `Vec<String>`/`Slice<Int|Bool>`/nested `Option`/`Result`/`Ptr`.
/// Rejected: floats, tuples, structs/user enums, arrays (they do not
/// fit in one slot, or cannot be dropped from a box).
fn check_enum_payload(ty: &IrTy, enum_name: &str) -> Result<(), String> {
    match ty {
        IrTy::Int
        | IrTy::Bool
        | IrTy::String
        | IrTy::Box(_)
        | IrTy::Vec(_)
        | IrTy::Slice(_)
        | IrTy::Option(_)
        | IrTy::Result(_, _)
        | IrTy::Ptr(_)
        | IrTy::Unit => Ok(()),
        _ => err(format!(
            "type `{ty}` cannot be an `{enum_name}` payload in codegen v0.1; payloads must be i32/bool/String/Box/Vec/slice/&T or a nested Option/Result"
        )),
    }
}

/// Map an AST type to the IR type, or reject it for codegen v0.1.
fn resolve_ty(t: &Type) -> Result<IrTy, String> {
    match t {
        Type::Unit => Ok(IrTy::Unit),
        Type::Named(name, args) => match name.as_str() {
            "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "isize"
            | "usize" => Ok(IrTy::Int),
            "bool" => Ok(IrTy::Bool),
            "char" => Ok(IrTy::Int), // a char value is its code point
            "str" => err("bare type `str` is unsized and cannot be a value in codegen v0.1; use `&str`"),
            "String" => Ok(IrTy::String),
            "f32" | "f64" => err(format!(
                "type `{name}` (floating point) is {NOT_SUPPORTED}; integers and bool only"
            )),
            // Phase 5a: `Box<i32>` / `Box<bool>` only. Anything else
            // (a `Box<String>`, a nested `Box<Box<_>>`, a `Box` of a
            // reference) cannot be dropped correctly yet.
            "Box" => {
                if args.len() != 1 {
                    return err(format!(
                        "type `Box` takes 1 type argument, got {}",
                        args.len()
                    ));
                }
                let inner = resolve_ty(&args[0])?;
                match inner {
                    IrTy::Int | IrTy::Bool => Ok(IrTy::Box(Box::new(inner))),
                    _ => err(format!(
                        "type `Box<{inner}>` is {NOT_SUPPORTED} (Phase 5a supports `Box<i32>` and `Box<bool>` only)"
                    )),
                }
            }
            // Phase 5b: `Vec<i32>` / `Vec<bool>`; Phase 7 adds
            // `Vec<String>` (dropped element-wise). Anything else
            // (a `Vec<Vec<_>>`) cannot be dropped yet.
            "Vec" => {
                if args.len() != 1 {
                    return err(format!(
                        "type `Vec` takes 1 type argument, got {}",
                        args.len()
                    ));
                }
                let inner = resolve_ty(&args[0])?;
                match inner {
                    IrTy::Int | IrTy::Bool | IrTy::String => {
                        Ok(IrTy::Vec(Box::new(inner)))
                    }
                    _ => err(format!(
                        "type `Vec<{inner}>` is {NOT_SUPPORTED} (Phase 7 supports `Vec<i32>`, `Vec<bool>` and `Vec<String>` only)"
                    )),
                }
            }
            // Phase 7: `Option<T>` / `Result<T, E>` as heap boxes
            // `[tag:8][payload:8]` (see the `IrTy` doc comment).
            // Payload types are the ones that fit in one 64-bit
            // slot and can be dropped: `i32`/`bool`/`String`/
            // `Box<i32>`/`Box<bool>`/`Vec<i32>`/`Vec<bool>`/
            // `Vec<String>`/`&[i32]`/`&[bool]`/nested
            // `Option`/`Result`/`&T`. The unknown side of a
            // constructor (`Ok(x)`'s `E`, `Err(e)`'s `T`,
            // `None`'s `T`) defaults to `Int` — see
            // `lower_call`'s `Some`/`Ok`/`Err` arms: the type
            // checker forces a full annotation wherever such a
            // constructor appears without context, and the tag
            // always selects the live payload side, so the
            // defaulted side is never consulted.
            "Option" => {
                if args.len() != 1 {
                    return err(format!(
                        "type `Option` takes 1 type argument, got {}",
                        args.len()
                    ));
                }
                let inner = resolve_ty(&args[0])?;
                check_enum_payload(&inner, "Option")?;
                Ok(IrTy::Option(Box::new(inner)))
            }
            "Result" => {
                if args.len() != 2 {
                    return err(format!(
                        "type `Result` takes 2 type arguments, got {}",
                        args.len()
                    ));
                }
                let ok = resolve_ty(&args[0])?;
                let err_ty = resolve_ty(&args[1])?;
                check_enum_payload(&ok, "Result")?;
                check_enum_payload(&err_ty, "Result")?;
                Ok(IrTy::Result(Box::new(ok), Box::new(err_ty)))
            }
            _ => {
                let _ = args;
                err(format!(
                    "type `{name}` (struct/enum) is {NOT_SUPPORTED}; only i32/i64, bool, &str and String values are supported"
                ))
            }
        },
        // Phase 5b: borrowing a Vec or an array always yields a slice
        // `&[T]` (a `[ptr, len]` box), never a `&Vec<T>` / `&[T; N]`
        // value; `&mut` borrows of Vecs/arrays/slices are not
        // supported (index the Vec or array directly instead).
        Type::Ref { mutable, inner } => match inner.as_ref() {
            // Phase 7: `&str` is a first-class parameter/return type
            // (a pointer to length-prefixed data, `IrTy::Str`).
            // Without this arm the catch-all below would try to
            // resolve the bare `str` type and reject it as unsized.
            Type::Named(name, _) if name == "str" => {
                if *mutable {
                    return err(
                        "`&mut str` is not supported in codegen v0.1; strings are immutable"
                            .to_string(),
                    );
                }
                Ok(IrTy::Str)
            }
            Type::Slice(elem) | Type::Array { inner: elem, .. } => {
                if *mutable {
                    return err(
                        "`&mut [T]` is not supported in Phase 5b; index the Vec or array directly"
                            .to_string(),
                    );
                }
                let elem = resolve_ty(elem)?;
                match elem {
                    IrTy::Int | IrTy::Bool => Ok(IrTy::Slice(Box::new(elem))),
                    _ => err(format!(
                        "slices of `{elem}` are {NOT_SUPPORTED} (Phase 5b supports `&[i32]` and `&[bool]` only)"
                    )),
                }
            }
            Type::Named(name, _) if name == "Vec" => err(
                "borrowing a `Vec<T>` as `&Vec<T>` (or `&mut Vec<T>`) is not supported in Phase 5b; borrow it as a slice (`&[T]`) instead"
                    .to_string(),
            ),
            _ => Ok(IrTy::Ptr(Box::new(resolve_ty(inner)?))),
        },
        Type::Array { .. } | Type::Slice(_) => {
            err(format!("array/slice types are {NOT_SUPPORTED}"))
        }
        Type::Tuple(_) => err(format!("tuple types are {NOT_SUPPORTED}")),
    }
}

/// Like `resolve_ty`, but also accepts stack arrays — only for `let`
/// annotations (Phase 5a). Function parameters and return types still
/// go through `resolve_ty`, which rejects arrays: passing an array by
/// value would need multi-slot arguments, which the ABI lowering does
/// not support yet.
fn resolve_local_ty(t: &Type) -> Result<IrTy, String> {
    match t {
        Type::Array { inner, size: Some(n) } => {
            let elem = resolve_ty(inner)?;
            match elem {
                IrTy::Int | IrTy::Bool => Ok(IrTy::Array(Box::new(elem), *n)),
                _ => err(format!(
                    "array element type `{elem}` is {NOT_SUPPORTED} (Phase 5a supports `[i32; N]` and `[bool; N]` only)"
                )),
            }
        }
        Type::Array { size: None, .. } => err(format!(
            "slice type `[T]` is unsized and {NOT_SUPPORTED}; use `[T; N]`"
        )),
        _ => resolve_ty(t),
    }
}

// ---------- Phase 8: generics (monomorphization) ----------

/// Render an IR type back as an AST type, for monomorphization.
/// All integers share one IR representation, so every `IrTy::Int`
/// becomes `i32` — the same 64-bit slot at runtime, so the choice
/// is unobservable. `IrTy::Str` / `IrTy::Slice` are values of
/// reference type, so they become `&str` / `&[T]`.
fn ir_ty_to_ast(ty: &IrTy) -> Type {
    match ty {
        IrTy::Int => Type::Named("i32".to_string(), vec![]),
        IrTy::Bool => Type::Named("bool".to_string(), vec![]),
        IrTy::Str => Type::Ref {
            mutable: false,
            inner: Box::new(Type::Named("str".to_string(), vec![])),
        },
        IrTy::String => Type::Named("String".to_string(), vec![]),
        IrTy::Ptr(inner) => Type::Ref {
            mutable: false,
            inner: Box::new(ir_ty_to_ast(inner)),
        },
        IrTy::Box(inner) => Type::Named("Box".to_string(), vec![ir_ty_to_ast(inner)]),
        IrTy::Array(inner, n) => Type::Array {
            inner: Box::new(ir_ty_to_ast(inner)),
            size: Some(*n),
        },
        IrTy::Vec(inner) => Type::Named("Vec".to_string(), vec![ir_ty_to_ast(inner)]),
        IrTy::Slice(inner) => Type::Ref {
            mutable: false,
            inner: Box::new(Type::Slice(Box::new(ir_ty_to_ast(inner)))),
        },
        IrTy::Unit => Type::Unit,
        IrTy::Option(inner) => {
            Type::Named("Option".to_string(), vec![ir_ty_to_ast(inner)])
        }
        IrTy::Result(ok, e) => Type::Named(
            "Result".to_string(),
            vec![ir_ty_to_ast(ok), ir_ty_to_ast(e)],
        ),
    }
}

/// Unify a generic function's parameter type with an argument's
/// actual (AST) type: bind each type parameter in `type_params` to
/// the corresponding part of the argument type.
fn unify_generic_arg(
    param: &Type,
    arg: &Type,
    type_params: &[String],
    subst: &mut HashMap<String, Type>,
) -> Result<(), String> {
    if let Type::Named(name, args) = param {
        if args.is_empty() && type_params.iter().any(|t| t == name) {
            if let Some(bound) = subst.get(name) {
                if bound != arg {
                    return err(format!(
                        "internal error: type parameter `{name}` has conflicting types `{}` and `{}`",
                        type_to_string(bound),
                        type_to_string(arg)
                    ));
                }
            } else {
                subst.insert(name.clone(), arg.clone());
            }
            return Ok(());
        }
    }
    let pairs: Option<Vec<(&Type, &Type)>> = match (param, arg) {
        (Type::Named(pn, pargs), Type::Named(an, aargs))
            if pn == an && pargs.len() == aargs.len() =>
        {
            Some(pargs.iter().zip(aargs.iter()).collect())
        }
        (Type::Ref { inner: p, .. }, Type::Ref { inner: a, .. }) => {
            Some(vec![(p, a)])
        }
        (Type::Array { inner: p, .. }, Type::Array { inner: a, .. }) => {
            Some(vec![(p, a)])
        }
        (Type::Slice(p), Type::Slice(a)) => Some(vec![(p, a)]),
        (Type::Tuple(pe), Type::Tuple(ae)) if pe.len() == ae.len() => {
            Some(pe.iter().zip(ae.iter()).collect())
        }
        _ => None,
    };
    if let Some(pairs) = pairs {
        for (p, a) in pairs {
            unify_generic_arg(p, a, type_params, subst)?;
        }
        return Ok(());
    }
    // A concrete parameter type must agree with the argument type
    // (compared in IR space, so `i32` and `i64` agree — both are
    // one 64-bit slot).
    if resolve_ty(param)? != resolve_ty(arg)? {
        return err(format!(
            "internal error: argument type `{}` does not match parameter type `{}`",
            type_to_string(arg),
            type_to_string(param)
        ));
    }
    Ok(())
}

/// Substitute type parameters in an AST type (Phase 8).
fn subst_ast_ty(ty: &Type, subst: &HashMap<String, Type>) -> Type {
    match ty {
        Type::Named(name, args) if args.is_empty() => subst
            .get(name)
            .cloned()
            .unwrap_or_else(|| ty.clone()),
        Type::Named(name, args) => Type::Named(
            name.clone(),
            args.iter().map(|a| subst_ast_ty(a, subst)).collect(),
        ),
        Type::Ref { mutable, inner } => Type::Ref {
            mutable: *mutable,
            inner: Box::new(subst_ast_ty(inner, subst)),
        },
        Type::Array { inner, size } => Type::Array {
            inner: Box::new(subst_ast_ty(inner, subst)),
            size: *size,
        },
        Type::Slice(inner) => Type::Slice(Box::new(subst_ast_ty(inner, subst))),
        Type::Tuple(tys) => {
            Type::Tuple(tys.iter().map(|t| subst_ast_ty(t, subst)).collect())
        }
        Type::Unit => Type::Unit,
    }
}

/// Substitute type parameters throughout a generic function body,
/// producing one concrete copy. Only `let` annotations and `as`
/// casts carry types inside a body; parameters and the return type
/// are substituted directly.
fn subst_in_fn(f: &FnItem, subst: &HashMap<String, Type>) -> FnItem {
    let mut out = FnItem {
        name: f.name.clone(),
        type_params: Vec::new(),
        params: f
            .params
            .iter()
            .map(|p| Param {
                name: p.name.clone(),
                ty: subst_ast_ty(&p.ty, subst),
            })
            .collect(),
        ret: f.ret.as_ref().map(|t| subst_ast_ty(t, subst)),
        body: f.body.clone(),
        line: f.line,
        col: f.col,
    };
    subst_in_stmts(&mut out.body, subst);
    out
}

fn subst_in_stmts(stmts: &mut [Stmt], subst: &HashMap<String, Type>) {
    for stmt in stmts.iter_mut() {
        match stmt {
            Stmt::Let { ty, value, .. } => {
                if let Some(t) = ty {
                    *t = subst_ast_ty(t, subst);
                }
                if let Some(v) = value {
                    subst_in_expr(v, subst);
                }
            }
            Stmt::Return(expr, _) => {
                if let Some(e) = expr {
                    subst_in_expr(e, subst);
                }
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::Expr(e, _, _) => subst_in_expr(e, subst),
            Stmt::Assign { target, value, .. } => {
                subst_in_expr(target, subst);
                subst_in_expr(value, subst);
            }
        }
    }
}

fn subst_in_expr(e: &mut Expr, subst: &HashMap<String, Type>) {
    match e {
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Char(_)
        | Expr::Bool(_)
        | Expr::Ident(_) => {}
        Expr::Binary { left, right, .. } => {
            subst_in_expr(left, subst);
            subst_in_expr(right, subst);
        }
        Expr::Unary { expr, .. } => subst_in_expr(expr, subst),
        Expr::Call { callee, args } => {
            subst_in_expr(callee, subst);
            for a in args.iter_mut() {
                subst_in_expr(a, subst);
            }
        }
        Expr::Index { base, index } => {
            subst_in_expr(base, subst);
            subst_in_expr(index, subst);
        }
        Expr::Struct { fields, .. } => {
            for (_, fe) in fields.iter_mut() {
                subst_in_expr(fe, subst);
            }
        }
        Expr::Field { base, .. } => subst_in_expr(base, subst),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            subst_in_expr(cond, subst);
            subst_in_stmts(then_branch, subst);
            if let Some(eb) = else_branch {
                subst_in_expr(eb, subst);
            }
        }
        Expr::Block(stmts) => subst_in_stmts(stmts, subst),
        Expr::Loop(stmts) => subst_in_stmts(stmts, subst),
        Expr::While { cond, body } => {
            subst_in_expr(cond, subst);
            subst_in_stmts(body, subst);
        }
        Expr::For { iter, body, .. } => {
            subst_in_expr(iter, subst);
            subst_in_stmts(body, subst);
        }
        Expr::Match { scrutinee, arms } => {
            subst_in_expr(scrutinee, subst);
            for arm in arms.iter_mut() {
                subst_in_expr(&mut arm.body, subst);
            }
        }
        Expr::Array(elems) => {
            for el in elems.iter_mut() {
                subst_in_expr(el, subst);
            }
        }
        Expr::Tuple(elems) => {
            for el in elems.iter_mut() {
                subst_in_expr(el, subst);
            }
        }
        Expr::Cast { expr, ty } => {
            *ty = subst_ast_ty(ty, subst);
            subst_in_expr(expr, subst);
        }
        Expr::Try(expr) => subst_in_expr(expr, subst),
        Expr::Range { start, end, .. } => {
            subst_in_expr(start, subst);
            subst_in_expr(end, subst);
        }
    }
}

// ---------- Phase 8: constant folding ----------

/// Evaluate a binary operation on two constant integers, if it is
/// safe to fold: division/modulo by zero and `i64::MIN / -1` are
/// left unfolded so the runtime panic still fires.
fn const_binop(op: BinOp, l: i64, r: i64) -> Option<i64> {
    Some(match op {
        BinOp::Add => l.wrapping_add(r),
        BinOp::Sub => l.wrapping_sub(r),
        BinOp::Mul => l.wrapping_mul(r),
        BinOp::Div => {
            if r == 0 || (l == i64::MIN && r == -1) {
                return None;
            }
            l.wrapping_div(r)
        }
        BinOp::Mod => {
            if r == 0 || (l == i64::MIN && r == -1) {
                return None;
            }
            l.wrapping_rem(r)
        }
        BinOp::Eq => (l == r) as i64,
        BinOp::NotEq => (l != r) as i64,
        BinOp::Lt => (l < r) as i64,
        BinOp::LtEq => (l <= r) as i64,
        BinOp::Gt => (l > r) as i64,
        BinOp::GtEq => (l >= r) as i64,
        BinOp::And => ((l != 0) && (r != 0)) as i64,
        BinOp::Or => ((l != 0) || (r != 0)) as i64,
        BinOp::BitAnd => l & r,
        BinOp::BitOr => l | r,
        BinOp::BitXor => l ^ r,
        BinOp::Shl => l.wrapping_shl(r as u32),
        BinOp::Shr => l.wrapping_shr(r as u32),
    })
}

/// Evaluate a pure integer-literal expression to its value, if it
/// consists only of literals and constant operations (no variables,
/// calls, or side effects, so folding it cannot change behaviour).
/// `!` is deliberately not folded: without type information `!1`
/// could be boolean-not (0) or bitwise-not (-2).
fn const_int(e: &Expr) -> Option<i64> {
    match e {
        Expr::Int(s) => parse_int_literal(s).ok(),
        Expr::Char(c) => Some(*c as i64),
        Expr::Bool(b) => Some(*b as i64),
        Expr::Unary {
            op: UnOp::Neg,
            expr,
        } => const_int(expr).map(|v| v.wrapping_neg()),
        Expr::Binary { op, left, right } => {
            let l = const_int(left)?;
            let r = const_int(right)?;
            const_binop(*op, l, r)
        }
        _ => None,
    }
}

struct FnLower {
    sigs: HashMap<String, FnSig>,
    consts: HashMap<String, ConstVal>,
    strings: Vec<StrLit>,
    string_ids: HashMap<Vec<u8>, String>,
    /// Generic function definitions (`fn id<T>(...)`), keyed by name
    /// (Phase 8): never lowered as-is — each call site instantiates
    /// one concrete copy (monomorphization, see
    /// `lower_generic_call`).
    generic_fns: HashMap<String, FnItem>,
    /// Monomorphized copies queued by `lower_generic_call`, drained
    /// by `lower()` after the concrete functions.
    mono_queue: Vec<(String, FnItem)>,
    /// Names already queued, so a recursive generic call does not
    /// queue its own copy forever.
    mono_seen: HashSet<String>,
    // Per-function state, reset by lower_fn.
    temps: u32,
    labels: u32,
    instrs: Vec<IrInstr>,
    scopes: Vec<HashMap<String, VarSlot>>,
    loops: Vec<LoopCtx>,
    /// The return type of the function currently being lowered
    /// (Phase 7: `?` lowering needs it to build the early-return
    /// value).
    cur_ret: IrTy,
    /// The type the expression currently being lowered is expected
    /// to have, when the enclosing context determines it (a `let`
    /// annotation, a `return`, or a call argument's parameter type).
    /// Phase 7: `Ok(x)`/`Err(e)`/`None` need this — the type
    /// checker forces a full annotation wherever such a constructor
    /// appears without context, and this field is how lowering
    /// recovers that type. It flows transparently through `if`/
    /// `match`/blocks (they never set it), and nested constructors
    /// set it to the payload type while lowering their argument.
    /// `None` means "no context": the unknown side defaults to
    /// `Int` (safe — see `resolve_ty`'s `Option`/`Result` note).
    expected: Option<IrTy>,
}

impl FnLower {
    fn new(sigs: HashMap<String, FnSig>) -> Self {
        FnLower {
            sigs,
            consts: HashMap::new(),
            strings: Vec::new(),
            string_ids: HashMap::new(),
            generic_fns: HashMap::new(),
            mono_queue: Vec::new(),
            mono_seen: HashSet::new(),
            temps: 0,
            labels: 0,
            instrs: Vec::new(),
            scopes: Vec::new(),
            loops: Vec::new(),
            cur_ret: IrTy::Unit,
            expected: None,
        }
    }

    /// Run `f` with `expected` as the contextual type, restoring
    /// the previous one afterwards (lowering is a strictly nested
    /// recursion, so save/restore is exact).
    fn with_expected<T>(
        &mut self,
        expected: Option<IrTy>,
        f: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let prev = std::mem::replace(&mut self.expected, expected);
        let r = f(self);
        self.expected = prev;
        r
    }

    // ---------- helpers ----------

    fn fresh_temp(&mut self) -> Temp {
        let t = self.temps;
        self.temps += 1;
        t
    }

    /// Reserve `n` consecutive temps (for an array's elements) and
    /// return the first (base) temp.
    fn fresh_temps(&mut self, n: usize) -> Temp {
        let base = self.temps;
        self.temps += n as u32;
        base
    }

    fn fresh_label(&mut self) -> LabelId {
        let l = self.labels;
        self.labels += 1;
        l
    }

    fn emit(&mut self, ins: IrInstr) {
        self.instrs.push(ins);
    }

    /// Intern a string literal's bytes, returning its `.rodata` label.
    fn intern(&mut self, bytes: &[u8]) -> String {
        if let Some(l) = self.string_ids.get(bytes) {
            return l.clone();
        }
        let label = format!(".Lstr{}", self.strings.len());
        self.string_ids.insert(bytes.to_vec(), label.clone());
        self.strings.push(StrLit {
            label: label.clone(),
            bytes: bytes.to_vec(),
        });
        label
    }

    fn intern_str(&mut self, s: &str) -> String {
        self.intern(s.as_bytes())
    }

    fn lookup_var(&self, name: &str) -> Option<VarSlot> {
        self.scopes.iter().rev().find_map(|s| s.get(name).cloned())
    }

    fn declare_var(&mut self, name: String, temp: Temp, ty: IrTy, owned: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, VarSlot { temp, ty, owned });
        }
    }

    /// True for the Phase 5a/5b/7 heap types, the only ones that
    /// need a `Drop` when their owner goes away.
    fn is_heap_ty(ty: &IrTy) -> bool {
        matches!(
            ty,
            IrTy::String | IrTy::Box(_) | IrTy::Vec(_) | IrTy::Slice(_) | IrTy::Option(_) | IrTy::Result(_, _)
        )
    }

    /// The `DropKind` for a heap type. `Vec<String>` drops via
    /// `VecStr` (elements first, then the header); `Option`/
    /// `Result` drop via `Enum` — but only after the live payload
    /// has been dropped by `emit_drop_value`, which is why most
    /// callers use that instead of calling this directly.
    fn drop_kind(ty: &IrTy) -> DropKind {
        match ty {
            IrTy::String => DropKind::String,
            IrTy::Box(_) => DropKind::Box,
            IrTy::Vec(inner) if **inner == IrTy::String => DropKind::VecStr,
            IrTy::Vec(_) => DropKind::Vec,
            IrTy::Slice(_) => DropKind::Slice,
            IrTy::Option(_) | IrTy::Result(_, _) => DropKind::Enum,
            _ => unreachable!("drop_kind called on a non-heap type"),
        }
    }

    /// Drop the heap value in `src` of type `ty`, including any
    /// heap payload it owns (Phase 7): for an `Option`/`Result`,
    /// load the tag once, drop the live payload when it is a heap
    /// value, then free the box exactly once. For `Vec<String>`,
    /// drop each element `String` first. Anything else is a single
    /// `Drop`.
    fn emit_drop_value(&mut self, src: Temp, ty: &IrTy) {
        match ty {
            IrTy::Option(inner) => {
                let tag = self.fresh_temp();
                self.emit(IrInstr::EnumTag { dest: tag, src });
                self.emit_drop_payload_if_tag(src, tag, 1, inner);
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::Enum,
                });
            }
            IrTy::Result(ok, err) => {
                let tag = self.fresh_temp();
                self.emit(IrInstr::EnumTag { dest: tag, src });
                self.emit_drop_payload_if_tag(src, tag, 0, ok);
                self.emit_drop_payload_if_tag(src, tag, 1, err);
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::Enum,
                });
            }
            _ => {
                self.emit(IrInstr::Drop {
                    src,
                    kind: Self::drop_kind(ty),
                });
            }
        }
    }

    /// If the enum box in `src` has tag `live_tag` (already loaded
    /// into `tag`), drop its payload — but only when the payload
    /// type is a heap type; a plain payload needs no drop, and the
    /// box itself is freed by the caller of `emit_drop_value`.
    fn emit_drop_payload_if_tag(
        &mut self,
        src: Temp,
        tag: Temp,
        live_tag: i64,
        payload_ty: &IrTy,
    ) {
        if !Self::is_heap_ty(payload_ty) {
            return;
        }
        let want = self.fresh_temp();
        self.emit(IrInstr::Const {
            dest: want,
            val: live_tag,
        });
        let is_live = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: is_live,
            op: IrBinOp::Eq,
            lhs: tag,
            rhs: want,
        });
        let drop_label = self.fresh_label();
        let done_label = self.fresh_label();
        self.emit(IrInstr::JumpIf {
            cond: is_live,
            label: drop_label,
        });
        self.emit(IrInstr::Jump { label: done_label });
        self.emit(IrInstr::Label(drop_label));
        let payload = self.fresh_temp();
        self.emit(IrInstr::EnumPayload {
            dest: payload,
            src,
        });
        self.emit_drop_value(payload, payload_ty);
        self.emit(IrInstr::Label(done_label));
    }

    /// Emit `Drop`s for every still-owned heap value in the scopes
    /// above `depth` (innermost first, highest temp first within a
    /// scope so the output is deterministic). Used when control leaves
    /// those scopes: block end (`depth` = current depth - 1), `return`
    /// (`depth` = 0), `break`/`continue` (`depth` = the loop's entry
    /// depth).
    ///
    /// Deliberately does NOT clear the variables' `owned` flags: the
    /// drops emitted here run only on the path that leaves the scope,
    /// while the scope's own end-of-block drop still runs on the
    /// fall-through path — the two are mutually exclusive, so clearing
    /// the flag would leak the fall-through value instead.
    fn drop_scopes_above(&mut self, depth: usize, except: Option<Temp>) {
        // Collect first: emitting needs `&mut self`, which cannot
        // overlap the borrow of the scopes.
        let mut drops: Vec<(Temp, IrTy)> = Vec::new();
        // Scopes with index >= depth, innermost first.
        for scope in self.scopes.iter().rev().take(self.scopes.len() - depth) {
            let mut owned: Vec<&VarSlot> = scope
                .values()
                .filter(|s| s.owned && Self::is_heap_ty(&s.ty))
                .collect();
            // Highest temp first: inner values (declared later) drop
            // before the values they may have been built from.
            owned.sort_by_key(|s| std::cmp::Reverse(s.temp));
            for slot in owned {
                if Some(slot.temp) == except {
                    continue;
                }
                drops.push((slot.temp, slot.ty.clone()));
            }
        }
        // Phase 7: `emit_drop_value` also drops an enum's live heap
        // payload and a `Vec<String>`'s elements, not just the box.
        for (src, ty) in drops {
            self.emit_drop_value(src, &ty);
        }
    }

    /// Copy a value from `src` (base temp) to `dest` (base temp). For
    /// an array this copies every element slot; anything else is one
    /// slot. No-op when source and destination are the same temp.
    fn emit_copy_value(&mut self, dest: Temp, src: Temp, ty: &IrTy) {
        match ty {
            IrTy::Array(_, n) => {
                for i in 0..*n {
                    let (d, s) = (dest + i as u32, src + i as u32);
                    if d != s {
                        self.emit(IrInstr::Copy { dest: d, src: s });
                    }
                }
            }
            _ => {
                if dest != src {
                    self.emit(IrInstr::Copy { dest, src });
                }
            }
        }
    }

    /// A variable use in a `Move` position: if the variable currently
    /// owns a heap value, ownership leaves it (the new owner drops
    /// instead), so its scope-end drop must be skipped.
    fn mark_moved(&mut self, name: &str) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(slot) = scope.get_mut(name) {
                if Self::is_heap_ty(&slot.ty) {
                    slot.owned = false;
                }
                return;
            }
        }
    }

    /// Evaluate a const initializer. Only literals and arithmetic on
    /// literals are supported; anything else is a clear error.
    fn const_eval(
        &mut self,
        e: &Expr,
        consts: &HashMap<String, ConstVal>,
    ) -> Result<ConstVal, String> {
        match e {
            Expr::Int(s) => Ok(ConstVal::Int(parse_int_literal(s)?)),
            Expr::Bool(b) => Ok(ConstVal::Bool(*b)),
            Expr::Str(s) => Ok(ConstVal::Str(self.intern_str(s))),
            Expr::Char(c) => Ok(ConstVal::Int(*c as i64)),
            Expr::Ident(name) => match consts.get(name) {
                Some(v) => Ok(v.clone()),
                None => err(format!(
                    "const initializer refers to unknown constant `{name}`"
                )),
            },
            Expr::Unary { op, expr } => {
                let v = self.const_eval(expr, consts)?;
                match (op, v) {
                    (UnOp::Neg, ConstVal::Int(n)) => Ok(ConstVal::Int(n.wrapping_neg())),
                    (UnOp::Not, ConstVal::Bool(b)) => Ok(ConstVal::Bool(!b)),
                    (UnOp::Not, ConstVal::Int(n)) => Ok(ConstVal::Int(!n)),
                    _ => err("const initializer uses an unsupported unary operator"),
                }
            }
            Expr::Binary { op, left, right } => {
                let l = self.const_eval(left, consts)?;
                let r = self.const_eval(right, consts)?;
                match (l, r) {
                    (ConstVal::Int(a), ConstVal::Int(b)) => {
                        let v = match op {
                            BinOp::Add => a.wrapping_add(b),
                            BinOp::Sub => a.wrapping_sub(b),
                            BinOp::Mul => a.wrapping_mul(b),
                            BinOp::Div => {
                                if b == 0 {
                                    return err("division by zero in const initializer");
                                }
                                a.wrapping_div(b)
                            }
                            BinOp::Mod => {
                                if b == 0 {
                                    return err("division by zero in const initializer");
                                }
                                a.wrapping_rem(b)
                            }
                            _ => {
                                return err(
                                    "const initializer uses an unsupported operator",
                                )
                            }
                        };
                        Ok(ConstVal::Int(v))
                    }
                    _ => err("const initializer uses an unsupported operator"),
                }
            }
            _ => err(format!(
                "const initializer of this form is {NOT_SUPPORTED}; only literal expressions are supported"
            )),
        }
    }

    // ---------- functions and blocks ----------

    fn lower_fn(&mut self, f: &FnItem) -> Result<IrFn, String> {
        let sig = self
            .sigs
            .get(&f.name)
            .cloned()
            .ok_or_else(|| format!("internal error: missing signature for `{}`", f.name))?;
        self.temps = 0;
        self.instrs = Vec::new();
        self.scopes = vec![HashMap::new()];
        self.loops = Vec::new();
        self.cur_ret = sig.ret.clone();
        self.expected = None;
        // NOTE: `labels` is intentionally NOT reset per function, so
        // label ids stay unique across the whole program.
        let mut param_temps = Vec::new();
        for (pname, pty) in &sig.params {
            let t = self.fresh_temp();
            param_temps.push(t);
            // A heap-typed parameter is owned by this function and is
            // dropped when it returns (unless it is moved out first).
            let owned = Self::is_heap_ty(pty);
            self.declare_var(pname.clone(), t, pty.clone(), owned);
        }
        let tail = self.lower_block_stmts(&f.body, UseCtx::Move)?;
        match tail {
            Some((t, _)) => {
                // The tail value moves out to the caller: drop every
                // other owned value, but not the returned temp itself.
                self.drop_scopes_above(0, Some(t));
                self.emit(IrInstr::Return { src: Some(t) });
            }
            None => {
                if sig.ret == IrTy::Unit {
                    self.drop_scopes_above(0, None);
                    self.emit(IrInstr::Return { src: None });
                } else {
                    // The type checker guarantees every path returns;
                    // this is only reachable on paths it proved return.
                    // Emit a defensive zero return so codegen always
                    // has a defined value in %rax.
                    self.drop_scopes_above(0, None);
                    let t = self.fresh_temp();
                    self.emit(IrInstr::Const { dest: t, val: 0 });
                    self.emit(IrInstr::Return { src: Some(t) });
                }
            }
        }
        Ok(IrFn {
            name: f.name.clone(),
            params: sig.params,
            param_temps,
            ret: sig.ret,
            instrs: std::mem::take(&mut self.instrs),
            ntemps: self.temps,
        })
    }

    /// Lower a block's statements in a fresh scope. Returns the block's
    /// tail value (last statement, an expression without `;`), if any.
    /// Owned heap values declared in the block are dropped when the
    /// block ends — except a tail value, which has already moved out
    /// (its variable was marked moved when it was used as the tail).
    /// `tail_ctx` is `Move` when the block's value is consumed by its
    /// context (a `let`, a return, an argument) and `Read` when it is
    /// only borrowed (a `println!` argument, a comparison operand):
    /// in a `Read` context the tail's variables keep owning their
    /// values and the result temp is only an alias, never dropped.
    fn lower_block(
        &mut self,
        stmts: &[Stmt],
        tail_ctx: UseCtx,
    ) -> Result<Option<(Temp, IrTy)>, String> {
        self.scopes.push(HashMap::new());
        let r = self.lower_block_stmts(stmts, tail_ctx);
        let depth = self.scopes.len() - 1;
        self.drop_scopes_above(depth, None);
        self.scopes.pop();
        r
    }

    fn lower_block_stmts(
        &mut self,
        stmts: &[Stmt],
        tail_ctx: UseCtx,
    ) -> Result<Option<(Temp, IrTy)>, String> {
        let n = stmts.len();
        for (i, stmt) in stmts.iter().enumerate() {
            if i + 1 == n {
                if let Stmt::Expr(e, false, _) = stmt {
                    return Ok(Some(self.lower_expr_ctx(e, tail_ctx)?));
                }
            }
            self.lower_stmt(stmt)?;
        }
        Ok(None)
    }

    // ---------- statements ----------

    fn lower_stmt(&mut self, stmt: &Stmt) -> Result<(), String> {
        match stmt {
            Stmt::Let {
                name,
                value,
                ty,
                ..
            } => {
                // Resolve the annotation first: an unsupported annotated
                // type must fail even if the initializer is a literal.
                // Array annotations are accepted (Phase 5a).
                let ann_ty = match ty {
                    Some(t) => Some(resolve_local_ty(t)?),
                    None => None,
                };
                match value {
                    Some(v) => {
                        // The initializer is consumed by the new
                        // variable: a heap variable used here moves.
                        // Phase 7: the annotation is the expected
                        // type while lowering the initializer, so
                        // `Ok(x)`/`Err(e)`/`None` recover their full
                        // type from it.
                        let (vt, vty) = self.with_expected(ann_ty.clone(), |s| {
                            s.lower_expr_ctx(v, UseCtx::Move)
                        })?;
                        // Phase 5b/7: an empty `vec![]` / `Vec::new()`
                        // has no elements to infer from, so lowering
                        // defaults its element type to `i32`; an
                        // annotation (`let v: Vec<bool> = ...`) is
                        // authoritative and wins, so indexing/printing
                        // the elements uses the right type. The same
                        // holds for `Option`/`Result`: a constructor
                        // without context defaults the unknown side
                        // to `i32`, and the annotation overrides it.
                        let vty = match (&ann_ty, &vty) {
                            (Some(IrTy::Vec(ann)), IrTy::Vec(_)) => {
                                IrTy::Vec(ann.clone())
                            }
                            (Some(ann @ IrTy::Option(_)), IrTy::Option(_)) => {
                                ann.clone()
                            }
                            (Some(ann @ IrTy::Result(_, _)), IrTy::Result(_, _)) => {
                                ann.clone()
                            }
                            _ => vty,
                        };
                        let owned = Self::is_heap_ty(&vty);
                        let dest = match &vty {
                            IrTy::Array(_, n) => self.fresh_temps(*n),
                            _ => self.fresh_temp(),
                        };
                        self.emit_copy_value(dest, vt, &vty);
                        self.declare_var(name.clone(), dest, vty, owned);
                    }
                    None => {
                        // `let x: T;` with no initializer: zero-init.
                        // (Rust would demand definite assignment; v0.1
                        // has no such analysis yet, so this is a
                        // documented simplification.) A zero-initialised
                        // heap value owns nothing, so it is never
                        // dropped; an array is zeroed slot by slot.
                        let ty = ann_ty.ok_or_else(|| {
                            "cannot infer the type of a `let` without an initializer or annotation".to_string()
                        })?;
                        match &ty {
                            IrTy::Array(_, n) => {
                                let dest = self.fresh_temps(*n);
                                for i in 0..*n {
                                    self.emit(IrInstr::Const {
                                        dest: dest + i as u32,
                                        val: 0,
                                    });
                                }
                                self.declare_var(name.clone(), dest, ty, false);
                            }
                            _ => {
                                let t = self.fresh_temp();
                                self.emit(IrInstr::Const { dest: t, val: 0 });
                                self.declare_var(name.clone(), t, ty, false);
                            }
                        }
                    }
                }
                Ok(())
            }
            Stmt::Return(expr, _) => {
                match expr {
                    Some(e) => {
                        // The returned value moves out: drop every
                        // other owned value, but not the returned temp.
                        // Phase 7: the function's return type is the
                        // expected type, so `Ok(x)`/`Err(e)` recover
                        // their full type from it.
                        let ret = self.cur_ret.clone();
                        let (t, _) = self.with_expected(Some(ret), |s| {
                            s.lower_expr_ctx(e, UseCtx::Move)
                        })?;
                        self.drop_scopes_above(0, Some(t));
                        self.emit(IrInstr::Return { src: Some(t) });
                    }
                    None => {
                        self.drop_scopes_above(0, None);
                        self.emit(IrInstr::Return { src: None })
                    }
                }
                Ok(())
            }
            Stmt::Break => {
                let ctx = self.loops.last().ok_or_else(|| {
                    "internal error: `break` outside a loop reached codegen".to_string()
                })?;
                // Leaving the loop drops the heap values owned by the
                // loop body's scopes (outer variables survive).
                let (label, depth) = (ctx.break_label, ctx.depth);
                self.drop_scopes_above(depth, None);
                self.emit(IrInstr::Jump { label });
                Ok(())
            }
            Stmt::Continue => {
                let ctx = self.loops.last().ok_or_else(|| {
                    "internal error: `continue` outside a loop reached codegen"
                        .to_string()
                })?;
                let (label, depth) = (ctx.continue_label, ctx.depth);
                self.drop_scopes_above(depth, None);
                self.emit(IrInstr::Jump { label });
                Ok(())
            }
            Stmt::Expr(e, _, _) => {
                // An expression statement's value is evaluated and
                // then dropped: a heap temporary (e.g. `String::from`
                // or a call returning `String`) is freed here, and a
                // moved variable is freed as the statement's value.
                let (t, ty) = self.lower_expr_ctx(e, UseCtx::Move)?;
                if Self::is_heap_ty(&ty) {
                    self.emit_drop_value(t, &ty);
                }
                Ok(())
            }
            Stmt::Assign { target, op, value, .. } => {
                match op {
                    AssignOp::Assign => {
                        let (vt, _) = self.lower_expr_ctx(value, UseCtx::Move)?;
                        self.lower_store(target, vt)
                    }
                    AssignOp::AddAssign
                    | AssignOp::SubAssign
                    | AssignOp::MulAssign
                    | AssignOp::DivAssign
                    | AssignOp::ModAssign => {
                        let (tt, tty) = self.lower_place_load(target)?;
                        if tty != IrTy::Int {
                            return err(format!(
                                "compound assignment is only supported on integers in codegen v0.1, not `{tty}`"
                            ));
                        }
                        let (vt, _) = self.lower_expr(value)?;
                        let dest = self.fresh_temp();
                        let binop = match op {
                            AssignOp::AddAssign => IrBinOp::Add,
                            AssignOp::SubAssign => IrBinOp::Sub,
                            AssignOp::MulAssign => IrBinOp::Mul,
                            AssignOp::DivAssign => IrBinOp::Div,
                            AssignOp::ModAssign => IrBinOp::Mod,
                            _ => unreachable!(),
                        };
                        self.emit(IrInstr::Bin {
                            dest,
                            op: binop,
                            lhs: tt,
                            rhs: vt,
                        });
                        self.lower_store(target, dest)
                    }
                }
            }
        }
    }

    /// Store `src` into the place `target` (variable, `*ptr`, or
    /// `arr[i]`). A plain `=` into a variable that owns a heap value
    /// frees the old value first (unless the new value is the variable
    /// itself, which was just marked moved, so there is nothing to
    /// free); afterwards the variable owns the new value.
    fn lower_store(&mut self, target: &Expr, src: Temp) -> Result<(), String> {
        match target {
            Expr::Ident(name) => {
                let slot = self.lookup_var(name).ok_or_else(|| {
                    format!("internal error: unknown variable `{name}` reached codegen")
                })?;
                if Self::is_heap_ty(&slot.ty) && slot.owned {
                    // Phase 7: drop the old value's payload too
                    // (an `Option<String>`'s `String`, a
                    // `Vec<String>`'s elements).
                    self.emit_drop_value(slot.temp, &slot.ty);
                }
                self.emit_copy_value(slot.temp, src, &slot.ty);
                if Self::is_heap_ty(&slot.ty) {
                    for scope in self.scopes.iter_mut().rev() {
                        if let Some(s) = scope.get_mut(name) {
                            s.owned = true;
                            break;
                        }
                    }
                }
                Ok(())
            }
            Expr::Unary {
                op: UnOp::Deref,
                expr,
            } => {
                let (at, _) = self.lower_expr(expr)?;
                self.emit(IrInstr::Store { addr: at, src });
                Ok(())
            }
            Expr::Index { base, index } => {
                let (bt, bty) = self.lower_expr(base)?;
                let (it, _) = self.lower_expr(index)?;
                match bty {
                    IrTy::Array(_, n) => {
                        let addr = self.fresh_temp();
                        self.emit(IrInstr::IndexAddr {
                            dest: addr,
                            base: bt,
                            index: it,
                            len: n,
                        });
                        self.emit(IrInstr::Store { addr, src });
                        Ok(())
                    }
                    // Phase 5b: `v[i] = x` on a Vec (bounds-checked
                    // at runtime). Assigning through a slice is
                    // rejected by the type checker (`&[T]` is shared).
                    IrTy::Vec(_) => {
                        let addr = self.fresh_temp();
                        self.emit(IrInstr::VecIndexAddr {
                            dest: addr,
                            base: bt,
                            index: it,
                        });
                        self.emit(IrInstr::Store { addr, src });
                        Ok(())
                    }
                    _ => err(format!(
                        "cannot index a value of type `{bty}` in codegen v0.1"
                    )),
                }
            }
            _ => err(
                "assignment to this target is not supported in codegen v0.1 (only variables, `*ptr` and `arr[i]`)",
            ),
        }
    }

    /// Load the current value of the place `target`, returning
    /// (temp, type). For a variable this is its temp itself (its base
    /// temp for an array); for `*ptr` and `arr[i]` a fresh temp.
    fn lower_place_load(&mut self, target: &Expr) -> Result<(Temp, IrTy), String> {
        match target {
            Expr::Ident(name) => {
                let slot = self.lookup_var(name).ok_or_else(|| {
                    format!("internal error: unknown variable `{name}` reached codegen")
                })?;
                Ok((slot.temp, slot.ty))
            }
            Expr::Unary {
                op: UnOp::Deref,
                expr,
            } => {
                let (at, aty) = self.lower_expr(expr)?;
                match aty {
                    IrTy::Ptr(inner) | IrTy::Box(inner) => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Load { dest, addr: at });
                        Ok((dest, *inner))
                    }
                    _ => err(format!(
                        "cannot dereference a value of type `{aty}` in codegen v0.1"
                    )),
                }
            }
            Expr::Index { base, index } => {
                let (bt, bty) = self.lower_expr(base)?;
                let (it, _) = self.lower_expr(index)?;
                match bty {
                    IrTy::Array(elem, n) => {
                        let addr = self.fresh_temp();
                        self.emit(IrInstr::IndexAddr {
                            dest: addr,
                            base: bt,
                            index: it,
                            len: n,
                        });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Load { dest, addr });
                        Ok((dest, *elem))
                    }
                    // Phase 5b: `v[i]` / `s[i]` on a Vec / slice
                    // (bounds-checked at runtime).
                    IrTy::Vec(elem) => {
                        let addr = self.fresh_temp();
                        self.emit(IrInstr::VecIndexAddr {
                            dest: addr,
                            base: bt,
                            index: it,
                        });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Load { dest, addr });
                        Ok((dest, *elem))
                    }
                    IrTy::Slice(elem) => {
                        let addr = self.fresh_temp();
                        self.emit(IrInstr::SliceIndexAddr {
                            dest: addr,
                            base: bt,
                            index: it,
                        });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Load { dest, addr });
                        Ok((dest, *elem))
                    }
                    // Phase 7: `s[i]` / `r[i]` on a `String`/`&str`
                    // is the byte at `i`, zero-extended (a `char`
                    // code point for ASCII); bounds-checked at
                    // runtime by `StrIndex`.
                    IrTy::Str | IrTy::String => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::StrIndex {
                            dest,
                            base: bt,
                            index: it,
                        });
                        Ok((dest, IrTy::Int))
                    }
                    _ => err(format!(
                        "cannot index a value of type `{bty}` in codegen v0.1"
                    )),
                }
            }
            _ => err(
                "reading this assignment target is not supported in codegen v0.1 (only variables, `*ptr` and `arr[i]`)",
            ),
        }
    }

    // ---------- expressions ----------

    /// Lower an expression, returning (temp holding the value, its type).
    /// The default context is `Read` (borrow): only the call sites that
    /// consume a value pass `Move` (see `lower_expr_ctx`).
    fn lower_expr(&mut self, e: &Expr) -> Result<(Temp, IrTy), String> {
        self.lower_expr_ctx(e, UseCtx::Read)
    }

    /// Lower an expression in a `Move` or `Read` context. In a `Move`
    /// context a `String`/`Box<T>` variable used as the value moves out
    /// of its owner (see `mark_moved`); in a `Read` context it only
    /// borrows, and the returned temp is an alias that must not be
    /// dropped. Blocks, `if` and `match` pass their context to the
    /// branch that produces the value.
    fn lower_expr_ctx(&mut self, e: &Expr, ctx: UseCtx) -> Result<(Temp, IrTy), String> {
        match e {
            Expr::Int(s) => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Const {
                    dest: t,
                    val: parse_int_literal(s)?,
                });
                Ok((t, IrTy::Int))
            }
            Expr::Float(_) => err(format!(
                "floating-point literals are {NOT_SUPPORTED}"
            )),
            Expr::Str(s) => {
                let label = self.intern_str(s);
                let t = self.fresh_temp();
                self.emit(IrInstr::StrConst { dest: t, label });
                Ok((t, IrTy::Str))
            }
            Expr::Char(c) => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Const {
                    dest: t,
                    val: *c as i64,
                });
                Ok((t, IrTy::Int))
            }
            Expr::Bool(b) => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Const {
                    dest: t,
                    val: if *b { 1 } else { 0 },
                });
                Ok((t, IrTy::Bool))
            }
            Expr::Ident(name) => {
                // Phase 7: `None` is an `Option` constructor, not a
                // variable: a box with tag 0 and an unused payload.
                // The payload type comes from the expected type when
                // there is one, and defaults to `Int` otherwise (the
                // type checker forces an annotation wherever `None`
                // appears without context).
                if name == "None" {
                    let payload_ty = match &self.expected {
                        Some(IrTy::Option(inner)) => (**inner).clone(),
                        _ => IrTy::Int,
                    };
                    let payload = self.fresh_temp();
                    self.emit(IrInstr::Const {
                        dest: payload,
                        val: 0,
                    });
                    let dest = self.fresh_temp();
                    self.emit(IrInstr::EnumNew {
                        dest,
                        tag: 0,
                        payload,
                    });
                    return Ok((dest, IrTy::Option(Box::new(payload_ty))));
                }
                if let Some(slot) = self.lookup_var(name) {
                    if ctx == UseCtx::Move {
                        self.mark_moved(name);
                    }
                    return Ok((slot.temp, slot.ty));
                }
                if let Some(c) = self.consts.get(name).cloned() {
                    let t = self.fresh_temp();
                    match c {
                        ConstVal::Int(n) => {
                            self.emit(IrInstr::Const { dest: t, val: n });
                            return Ok((t, IrTy::Int));
                        }
                        ConstVal::Bool(b) => {
                            self.emit(IrInstr::Const {
                                dest: t,
                                val: if b { 1 } else { 0 },
                            });
                            return Ok((t, IrTy::Bool));
                        }
                        ConstVal::Str(label) => {
                            self.emit(IrInstr::StrConst { dest: t, label });
                            return Ok((t, IrTy::Str));
                        }
                    }
                }
                err(format!(
                    "identifier `{name}` is not a variable or constant; bare enum variants other than `None` are {NOT_SUPPORTED} (general enum codegen, later phase)"
                ))
            }
            Expr::Binary { op, left, right } => self.lower_binary(*op, left, right),
            Expr::Unary { op, expr } => match op {
                UnOp::Neg => {
                    // Phase 8: constant folding for `-<literal>`.
                    if let Some(v) = const_int(expr) {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Const {
                            dest,
                            val: v.wrapping_neg(),
                        });
                        return Ok((dest, IrTy::Int));
                    }
                    let (t, ty) = self.lower_expr(expr)?;
                    if ty != IrTy::Int {
                        return err(format!("cannot negate a value of type `{ty}`"));
                    }
                    let dest = self.fresh_temp();
                    self.emit(IrInstr::Un {
                        dest,
                        op: IrUnOp::Neg,
                        src: t,
                    });
                    Ok((dest, IrTy::Int))
                }
                UnOp::Not => {
                    let (t, ty) = self.lower_expr(expr)?;
                    let dest = self.fresh_temp();
                    match ty {
                        IrTy::Bool => {
                            self.emit(IrInstr::Un {
                                dest,
                                op: IrUnOp::NotBool,
                                src: t,
                            });
                            Ok((dest, IrTy::Bool))
                        }
                        IrTy::Int => {
                            self.emit(IrInstr::Un {
                                dest,
                                op: IrUnOp::NotInt,
                                src: t,
                            });
                            Ok((dest, IrTy::Int))
                        }
                        _ => err(format!("cannot apply `!` to a value of type `{ty}`")),
                    }
                }
                UnOp::Deref => {
                    // Dereferencing only reads the pointer itself: a
                    // `Box<i32>` stays owned by its variable even when
                    // the `i32` inside is copied out (it is `Copy`).
                    let (t, ty) = self.lower_expr(expr)?;
                    match ty {
                        // Phase 7: a `&str` IS the string pointer
                        // (same length-prefixed layout), so `*r` on
                        // `&str` is the `&str` itself — loading
                        // through it would read string bytes as a
                        // pointer.
                        IrTy::Ptr(inner) if *inner == IrTy::Str => {
                            Ok((t, IrTy::Str))
                        }
                        IrTy::Ptr(inner) | IrTy::Box(inner) => {
                            let dest = self.fresh_temp();
                            self.emit(IrInstr::Load { dest, addr: t });
                            Ok((dest, *inner))
                        }
                        _ => err(format!(
                            "cannot dereference a value of type `{ty}`"
                        )),
                    }
                }
                UnOp::Ref | UnOp::RefMut => self.lower_ref(expr, *op == UnOp::RefMut),
            },
            Expr::Call { callee, args } => self.lower_call(callee, args),
            Expr::Index { base, index } => {
                // Phase 5b: a bare slice `v[a..b]` is not a value;
                // only `&v[a..b]` is (see `lower_ref`).
                if matches!(index.as_ref(), Expr::Range { .. }) {
                    return err(
                        "slicing a Vec/array without `&` is not supported in Phase 5b; write `&v[a..b]`"
                            .to_string(),
                    );
                }
                // Phase 5a: indexing a stack array. The base is read
                // (indexing borrows the array), the index is bounds
                // checked at runtime by `IndexAddr`.
                let (bt, bty) = self.lower_expr(base)?;
                let (it, ity) = self.lower_expr(index)?;
                if ity != IrTy::Int {
                    return err(format!(
                        "array index must be an integer, found `{ity}`"
                    ));
                }
                match bty {
                    IrTy::Array(elem, n) => {
                        let addr = self.fresh_temp();
                        self.emit(IrInstr::IndexAddr {
                            dest: addr,
                            base: bt,
                            index: it,
                            len: n,
                        });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Load { dest, addr });
                        Ok((dest, *elem))
                    }
                    // Phase 5b: `v[i]` / `s[i]` on a Vec / slice.
                    IrTy::Vec(elem) => {
                        let addr = self.fresh_temp();
                        self.emit(IrInstr::VecIndexAddr {
                            dest: addr,
                            base: bt,
                            index: it,
                        });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Load { dest, addr });
                        Ok((dest, *elem))
                    }
                    IrTy::Slice(elem) => {
                        let addr = self.fresh_temp();
                        self.emit(IrInstr::SliceIndexAddr {
                            dest: addr,
                            base: bt,
                            index: it,
                        });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Load { dest, addr });
                        Ok((dest, *elem))
                    }
                    // Phase 7: `s[i]` / `r[i]` on a `String`/`&str`
                    // is the byte at `i`, zero-extended (a `char`
                    // code point for ASCII); bounds-checked at
                    // runtime by `StrIndex`.
                    IrTy::Str | IrTy::String => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::StrIndex {
                            dest,
                            base: bt,
                            index: it,
                        });
                        Ok((dest, IrTy::Int))
                    }
                    _ => err(format!(
                        "cannot index a value of type `{bty}` in codegen v0.1"
                    )),
                }
            }
            Expr::Struct { name, .. } => err(format!(
                "struct literal `{name}` is {NOT_SUPPORTED}"
            )),
            Expr::Field { .. } => err(format!(
                "field access is {NOT_SUPPORTED} (structs, Phase 5)"
            )),
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => self.lower_if(cond, then_branch, else_branch.as_deref(), ctx),
            Expr::Block(stmts) => {
                let tail = self.lower_block(stmts, ctx)?;
                match tail {
                    Some(v) => Ok(v),
                    None => {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: t, val: 0 });
                        Ok((t, IrTy::Unit))
                    }
                }
            }
            Expr::Loop(body) => {
                let head = self.fresh_label();
                let done = self.fresh_label();
                self.loops.push(LoopCtx {
                    break_label: done,
                    continue_label: head,
                    depth: self.scopes.len(),
                });
                self.emit(IrInstr::Label(head));
                self.lower_block(body, UseCtx::Read)?;
                self.loops.pop();
                self.emit(IrInstr::Jump { label: head });
                self.emit(IrInstr::Label(done));
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            Expr::While { cond, body } => {
                let head = self.fresh_label();
                let done = self.fresh_label();
                self.loops.push(LoopCtx {
                    break_label: done,
                    continue_label: head,
                    depth: self.scopes.len(),
                });
                self.emit(IrInstr::Label(head));
                let (ct, _) = self.lower_expr(cond)?;
                self.emit(IrInstr::JumpIfNot { cond: ct, label: done });
                self.lower_block(body, UseCtx::Read)?;
                self.loops.pop();
                self.emit(IrInstr::Jump { label: head });
                self.emit(IrInstr::Label(done));
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            Expr::For { var, iter, body } => self.lower_for(var, iter, body),
            Expr::Match { scrutinee, arms } => self.lower_match(scrutinee, arms, ctx),
            Expr::Array(elems) => {
                // Phase 5a: stack array literal. The elements occupy
                // `n` consecutive temps starting at the base temp.
                let n = elems.len();
                let base = self.fresh_temps(n);
                let mut elem_ty: Option<IrTy> = None;
                for (i, elem) in elems.iter().enumerate() {
                    let (t, ty) = self.lower_expr_ctx(elem, UseCtx::Move)?;
                    match ty {
                        IrTy::Int | IrTy::Bool => {}
                        _ => {
                            return err(format!(
                                "array element type `{ty}` is {NOT_SUPPORTED} (Phase 5a supports `[i32; N]` and `[bool; N]` only)"
                            ))
                        }
                    }
                    match &elem_ty {
                        None => elem_ty = Some(ty),
                        Some(prev) if *prev != ty => {
                            return err(
                                "array literal elements must all have the same type"
                                    .to_string(),
                            )
                        }
                        _ => {}
                    }
                    self.emit(IrInstr::Copy {
                        dest: base + i as u32,
                        src: t,
                    });
                }
                // An empty array has no elements to infer from; the
                // element type is unobservable (nothing can index it),
                // so `int` is as good as anything.
                Ok((base, IrTy::Array(Box::new(elem_ty.unwrap_or(IrTy::Int)), n)))
            }
            Expr::Tuple(elems) if elems.is_empty() => {
                // `()` is the unit value (Phase 7: `Ok(())`).
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            Expr::Tuple(_) => err(format!("tuples are {NOT_SUPPORTED}")),
            Expr::Range { .. } => err(format!(
                "a range value is {NOT_SUPPORTED}; ranges are only supported as `for` iterators"
            )),
            Expr::Cast { expr, ty } => {
                let (t, sty) = self.lower_expr(expr)?;
                let tty = resolve_ty(ty)?;
                match (&sty, &tty) {
                    (IrTy::Int, IrTy::Int) => Ok((t, IrTy::Int)),
                    // `char as i32` / `bool as i32`: same representation.
                    (IrTy::Int, IrTy::Bool) => Ok((t, IrTy::Bool)),
                    (IrTy::Bool, IrTy::Int) => Ok((t, IrTy::Int)),
                    _ => err(format!(
                        "cast from `{sty}` to `{tty}` is {NOT_SUPPORTED}"
                    )),
                }
            }
            Expr::Try(expr) => {
                // Phase 7: `e?` unwraps an `Option`/`Result` box.
                // The type checker guarantees the enclosing function
                // returns a compatible `Option`/`Result` (same error
                // type for `Result`); the defensive check below is
                // only against a typechecker bug. The operand is
                // lowered in `Move` ctx — the borrow checker already
                // marked it moved, so the box is ours to free.
                let (et, ety) = self.lower_expr_ctx(expr, UseCtx::Move)?;
                let (ok_tag, ok_ty) = match &ety {
                    IrTy::Option(inner) => (1i64, (**inner).clone()),
                    IrTy::Result(ok, _) => (0i64, (**ok).clone()),
                    _ => {
                        return err(format!(
                            "internal error: `?` on a value of type `{ety}` reached codegen; the type checker should have rejected this"
                        ))
                    }
                };
                match (&ety, &self.cur_ret) {
                    (IrTy::Option(_), IrTy::Option(_)) => {}
                    (IrTy::Result(_, e1), IrTy::Result(_, e2)) if e1 == e2 => {}
                    _ => {
                        return err(format!(
                            "internal error: `?` on `{ety}` in a function returning `{}` reached codegen; the type checker should have rejected this",
                            self.cur_ret
                        ))
                    }
                }
                let tag = self.fresh_temp();
                self.emit(IrInstr::EnumTag { dest: tag, src: et });
                let want = self.fresh_temp();
                self.emit(IrInstr::Const {
                    dest: want,
                    val: ok_tag,
                });
                let is_ok = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest: is_ok,
                    op: IrBinOp::Eq,
                    lhs: tag,
                    rhs: want,
                });
                let ok_label = self.fresh_label();
                self.emit(IrInstr::JumpIf {
                    cond: is_ok,
                    label: ok_label,
                });
                // Failure path: build the early-return value (`None`
                // for `Option`, `Err(payload)` for `Result`),
                // drop every other owned value, and return it. The
                // source box is freed here (its payload either does
                // not exist — `None` — or moved into the new box).
                let ret = self.fresh_temp();
                match &ety {
                    IrTy::Option(_) => {
                        let payload = self.fresh_temp();
                        self.emit(IrInstr::Const {
                            dest: payload,
                            val: 0,
                        });
                        self.emit(IrInstr::EnumNew {
                            dest: ret,
                            tag: 0,
                            payload,
                        });
                        self.emit(IrInstr::Drop {
                            src: et,
                            kind: DropKind::Enum,
                        });
                    }
                    IrTy::Result(_, _) => {
                        let payload = self.fresh_temp();
                        self.emit(IrInstr::EnumPayload {
                            dest: payload,
                            src: et,
                        });
                        self.emit(IrInstr::Drop {
                            src: et,
                            kind: DropKind::Enum,
                        });
                        self.emit(IrInstr::EnumNew {
                            dest: ret,
                            tag: 1,
                            payload,
                        });
                    }
                    _ => unreachable!(),
                }
                self.drop_scopes_above(0, Some(ret));
                self.emit(IrInstr::Return { src: Some(ret) });
                // Success path: extract the payload, free the box,
                // and yield the payload.
                self.emit(IrInstr::Label(ok_label));
                let payload = self.fresh_temp();
                self.emit(IrInstr::EnumPayload {
                    dest: payload,
                    src: et,
                });
                self.emit(IrInstr::Drop {
                    src: et,
                    kind: DropKind::Enum,
                });
                Ok((payload, ok_ty))
            }
        }
    }

    /// (data temp, len temp, element type) for the Vec/slice in
    /// `base` — the pair a slice view is built from (Phase 5b).
    /// Stack arrays are NOT handled here: their elements live in
    /// temps below the base slot, so they are copied by
    /// `SliceOfArray` instead (see `lower_ref`).
    fn slice_source(&mut self, base: Temp, bty: &IrTy) -> Result<(Temp, Temp, IrTy), String> {
        match bty {
            IrTy::Vec(elem) => {
                let data = self.fresh_temp();
                self.emit(IrInstr::VecData { dest: data, src: base });
                let len = self.fresh_temp();
                self.emit(IrInstr::VecLen { dest: len, src: base });
                Ok((data, len, (**elem).clone()))
            }
            IrTy::Slice(elem) => {
                let data = self.fresh_temp();
                self.emit(IrInstr::SliceData { dest: data, src: base });
                let len = self.fresh_temp();
                self.emit(IrInstr::SliceLen { dest: len, src: base });
                Ok((data, len, (**elem).clone()))
            }
            _ => err(format!(
                "cannot slice a value of type `{bty}` in Phase 5b"
            )),
        }
    }

    /// Address of element `index` of the array/Vec/slice `base`,
    /// plus the element type (Phase 7: shared by `&v[i]` in
    /// `lower_ref`). Bounds-checked at runtime by the `*IndexAddr`
    /// instructions.
    fn lower_index_addr(
        &mut self,
        base: &Expr,
        index: &Expr,
    ) -> Result<(Temp, IrTy), String> {
        let (bt, bty) = self.lower_expr(base)?;
        let (it, ity) = self.lower_expr(index)?;
        if ity != IrTy::Int {
            return err(format!(
                "index must be an integer, found `{ity}`"
            ));
        }
        match bty {
            IrTy::Array(elem, n) => {
                let addr = self.fresh_temp();
                self.emit(IrInstr::IndexAddr {
                    dest: addr,
                    base: bt,
                    index: it,
                    len: n,
                });
                Ok((addr, *elem))
            }
            IrTy::Vec(elem) => {
                let addr = self.fresh_temp();
                self.emit(IrInstr::VecIndexAddr {
                    dest: addr,
                    base: bt,
                    index: it,
                });
                Ok((addr, *elem))
            }
            IrTy::Slice(elem) => {
                let addr = self.fresh_temp();
                self.emit(IrInstr::SliceIndexAddr {
                    dest: addr,
                    base: bt,
                    index: it,
                });
                Ok((addr, *elem))
            }
            _ => err(format!(
                "cannot index a value of type `{bty}` in codegen v0.1"
            )),
        }
    }

    /// `&place` / `&mut place`: variables, `&*p` (which is `p`), and
    /// — Phase 5b — slices: `&v` / `&arr` borrow the whole Vec/array
    /// as a `&[T]`, and `&v[a..b]` / `&arr[a..b]` / `&s[a..b]` borrow
    /// a sub-range. `&mut` of a Vec/array/slice is not supported.
    fn lower_ref(&mut self, expr: &Expr, mutable: bool) -> Result<(Temp, IrTy), String> {
        match expr {
            Expr::Ident(name) => {
                let slot = self.lookup_var(name).ok_or_else(|| {
                    format!("internal error: unknown variable `{name}` reached codegen")
                })?;
                if mutable
                    && matches!(slot.ty, IrTy::Vec(_) | IrTy::Array(..) | IrTy::Slice(_))
                {
                    return err(format!(
                        "cannot borrow a `{}` as mutable in Phase 5b; index the Vec or array directly",
                        slot.ty
                    ));
                }
                match &slot.ty {
                    // Phase 5b: `&v` is a slice view of the Vec's
                    // buffer (see `resolve_ty`).
                    IrTy::Vec(_) => {
                        let (data, len, elem) = self.slice_source(slot.temp, &slot.ty)?;
                        let zero = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: zero, val: 0 });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::SliceNew {
                            dest,
                            data,
                            len,
                            start: zero,
                            end: len,
                        });
                        Ok((dest, IrTy::Slice(Box::new(elem))))
                    }
                    // Phase 5b: `&arr` copies the array's elements
                    // into a heap box (a stack array's elements live
                    // in temps below the base slot, so a view would
                    // address them wrongly — see `SliceOfArray`).
                    IrTy::Array(elem, n) => {
                        let data = self.fresh_temp();
                        self.emit(IrInstr::AddrOf {
                            dest: data,
                            src: slot.temp,
                        });
                        let len = self.fresh_temp();
                        self.emit(IrInstr::Const {
                            dest: len,
                            val: *n as i64,
                        });
                        let zero = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: zero, val: 0 });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::SliceOfArray {
                            dest,
                            data,
                            len,
                            start: zero,
                            end: len,
                        });
                        Ok((dest, IrTy::Slice(elem.clone())))
                    }
                    // Reborrowing a slice is the slice itself.
                    IrTy::Slice(elem) => Ok((slot.temp, IrTy::Slice(elem.clone()))),
                    // Phase 7: a `String` value is already a pointer
                    // to length-prefixed data, so `&s` IS a `&str`
                    // (same layout) — no `AddrOf` needed.
                    IrTy::String => Ok((slot.temp, IrTy::Str)),
                    _ => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::AddrOf {
                            dest,
                            src: slot.temp,
                        });
                        Ok((dest, IrTy::Ptr(Box::new(slot.ty))))
                    }
                }
            }
            Expr::Index { base, index } => {
                // Phase 7: `&v[i]` — the address of one element.
                // (The range case `&v[a..b]` follows below.)
                if !matches!(index.as_ref(), Expr::Range { .. }) {
                    if mutable {
                        return err(
                            "`&mut v[i]` is not supported in codegen v0.1; index the Vec or array directly"
                                .to_string(),
                        );
                    }
                    let (addr, elem_ty) = self.lower_index_addr(base, index)?;
                    return match elem_ty {
                        // A `String` element is itself a pointer:
                        // `&v[i]` is that pointer as a `&str`.
                        IrTy::String => {
                            let dest = self.fresh_temp();
                            self.emit(IrInstr::Load { dest, addr });
                            Ok((dest, IrTy::Str))
                        }
                        IrTy::Int | IrTy::Bool => {
                            Ok((addr, IrTy::Ptr(Box::new(elem_ty))))
                        }
                        _ => err(format!(
                            "cannot borrow an element of type `{elem_ty}` in codegen v0.1"
                        )),
                    };
                }
                // Phase 5b: `&v[a..b]` / `&arr[a..b]` / `&s[a..b]`.
                let Expr::Range {
                    start,
                    end,
                    inclusive,
                } = index.as_ref()
                else {
                    return err(format!(
                        "taking a reference to this expression is {NOT_SUPPORTED}; only variables can be borrowed"
                    ));
                };
                if *inclusive {
                    return err(
                        "inclusive slice ranges (`a..=b`) are not supported in Phase 5b; use `a..b`"
                            .to_string(),
                    );
                }
                if mutable {
                    return err(
                        "`&mut` slices are not supported in Phase 5b".to_string()
                    );
                }
                let (bt, bty) = self.lower_expr(base)?;
                let (st, _) = self.lower_expr(start)?;
                let (et, _) = self.lower_expr(end)?;
                let dest = self.fresh_temp();
                match &bty {
                    // Phase 5b: `&arr[a..b]` copies the range (see
                    // `SliceOfArray`); `&v[a..b]` / `&s[a..b]` view it.
                    IrTy::Array(elem, n) => {
                        let data = self.fresh_temp();
                        self.emit(IrInstr::AddrOf { dest: data, src: bt });
                        let len = self.fresh_temp();
                        self.emit(IrInstr::Const {
                            dest: len,
                            val: *n as i64,
                        });
                        self.emit(IrInstr::SliceOfArray {
                            dest,
                            data,
                            len,
                            start: st,
                            end: et,
                        });
                        Ok((dest, IrTy::Slice(elem.clone())))
                    }
                    _ => {
                        let (data, len, elem) = self.slice_source(bt, &bty)?;
                        self.emit(IrInstr::SliceNew {
                            dest,
                            data,
                            len,
                            start: st,
                            end: et,
                        });
                        Ok((dest, IrTy::Slice(Box::new(elem))))
                    }
                }
            }
            Expr::Unary {
                op: UnOp::Deref,
                expr: inner,
            } => {
                // `&*p` is just `p` — but for a `Box<T>` the result is
                // a `&T`, not the box itself.
                let (t, ty) = self.lower_expr(inner)?;
                match ty {
                    IrTy::Ptr(_) => Ok((t, ty)),
                    IrTy::Box(inner_ty) => Ok((t, IrTy::Ptr(inner_ty))),
                    // Phase 5b: `&*s` is the slice `s` itself.
                    IrTy::Slice(_) => Ok((t, ty)),
                    _ => err(format!(
                        "cannot borrow through a value of type `{ty}`"
                    )),
                }
            }
            _ => err(format!(
                "taking a reference to this expression is {NOT_SUPPORTED}; only variables can be borrowed"
            )),
        }
    }

    fn lower_binary(
        &mut self,
        op: BinOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<(Temp, IrTy), String> {
        // Phase 8: constant folding — a binary operation on two
        // integer literals folds to one constant (division/modulo by
        // zero and `i64::MIN / -1` are left unfolded in `const_int`,
        // so the runtime panic still fires).
        if let (Some(l), Some(r)) = (const_int(left), const_int(right)) {
            if let Some(v) = const_binop(op, l, r) {
                let dest = self.fresh_temp();
                self.emit(IrInstr::Const { dest, val: v });
                let ty = match op {
                    BinOp::Eq
                    | BinOp::NotEq
                    | BinOp::Lt
                    | BinOp::LtEq
                    | BinOp::Gt
                    | BinOp::GtEq
                    | BinOp::And
                    | BinOp::Or => IrTy::Bool,
                    _ => IrTy::Int,
                };
                return Ok((dest, ty));
            }
        }
        // Short-circuit operators need jumps, not a single instruction.
        match op {
            BinOp::And => {
                let (lt, _) = self.lower_expr(left)?;
                let result = self.fresh_temp();
                self.emit(IrInstr::Const { dest: result, val: 0 });
                let end = self.fresh_label();
                self.emit(IrInstr::JumpIfNot { cond: lt, label: end });
                let (rt, _) = self.lower_expr(right)?;
                self.emit(IrInstr::Copy {
                    dest: result,
                    src: rt,
                });
                self.emit(IrInstr::Label(end));
                return Ok((result, IrTy::Bool));
            }
            BinOp::Or => {
                let (lt, _) = self.lower_expr(left)?;
                let result = self.fresh_temp();
                self.emit(IrInstr::Const { dest: result, val: 1 });
                let end = self.fresh_label();
                self.emit(IrInstr::JumpIf { cond: lt, label: end });
                let (rt, _) = self.lower_expr(right)?;
                self.emit(IrInstr::Copy {
                    dest: result,
                    src: rt,
                });
                self.emit(IrInstr::Label(end));
                return Ok((result, IrTy::Bool));
            }
            _ => {}
        }
        let (lt, lty) = self.lower_expr(left)?;
        let (rt, rty) = self.lower_expr(right)?;
        // Phase 5a has no array equality and no `Box<T>` equality
        // (comparing pointers would be silently wrong): compare the
        // elements or the dereferenced values instead. Phase 5b adds
        // `Vec<T>` and slices to the same rule; Phase 7 adds
        // `Option`/`Result` (pointer equality on the boxes would
        // say two equal values are different).
        if matches!(
            lty,
            IrTy::Array(..)
                | IrTy::Box(_)
                | IrTy::Vec(_)
                | IrTy::Slice(_)
                | IrTy::Option(_)
                | IrTy::Result(_, _)
        ) || matches!(
            rty,
            IrTy::Array(..)
                | IrTy::Box(_)
                | IrTy::Vec(_)
                | IrTy::Slice(_)
                | IrTy::Option(_)
                | IrTy::Result(_, _)
        ) {
            return err(format!(
                "equality on `{lty}` is {NOT_SUPPORTED} in codegen v0.1; compare the elements (`arr[i]`, `v[i]`) or the dereferenced values (`*a == *b`) instead"
            ));
        }
        let dest = self.fresh_temp();
        let ir_op = match op {
            BinOp::Add => IrBinOp::Add,
            BinOp::Sub => IrBinOp::Sub,
            BinOp::Mul => IrBinOp::Mul,
            BinOp::Div => IrBinOp::Div,
            BinOp::Mod => IrBinOp::Mod,
            BinOp::Eq => {
                if lty == IrTy::Str || lty == IrTy::String {
                    IrBinOp::StrEq
                } else {
                    IrBinOp::Eq
                }
            }
            BinOp::NotEq => {
                if lty == IrTy::Str || lty == IrTy::String {
                    IrBinOp::StrNe
                } else {
                    IrBinOp::Ne
                }
            }
            BinOp::Lt => IrBinOp::Lt,
            BinOp::LtEq => IrBinOp::Le,
            BinOp::Gt => IrBinOp::Gt,
            BinOp::GtEq => IrBinOp::Ge,
            BinOp::BitAnd => IrBinOp::BitAnd,
            BinOp::BitOr => IrBinOp::BitOr,
            BinOp::BitXor => IrBinOp::BitXor,
            BinOp::Shl => IrBinOp::Shl,
            BinOp::Shr => IrBinOp::Shr,
            BinOp::And | BinOp::Or => unreachable!(),
        };
        // Reject string ordering / arithmetic here: the type checker
        // already forbids them, so reaching this point means a bug.
        match ir_op {
            IrBinOp::Add | IrBinOp::Sub | IrBinOp::Mul | IrBinOp::Div | IrBinOp::Mod
            | IrBinOp::BitAnd | IrBinOp::BitOr | IrBinOp::BitXor | IrBinOp::Shl
            | IrBinOp::Shr => {
                if lty != IrTy::Int || rty != IrTy::Int {
                    return err(format!(
                        "operator `{}` on `{lty}` and `{rty}` is {NOT_SUPPORTED}",
                        binop_str(ir_op)
                    ));
                }
            }
            IrBinOp::Lt | IrBinOp::Le | IrBinOp::Gt | IrBinOp::Ge => {
                if lty == IrTy::Str || lty == IrTy::String {
                    return err(format!(
                        "string ordering comparison is {NOT_SUPPORTED}"
                    ));
                }
            }
            _ => {}
        }
        self.emit(IrInstr::Bin {
            dest,
            op: ir_op,
            lhs: lt,
            rhs: rt,
        });
        let ty = match ir_op {
            IrBinOp::Eq
            | IrBinOp::Ne
            | IrBinOp::Lt
            | IrBinOp::Le
            | IrBinOp::Gt
            | IrBinOp::Ge
            | IrBinOp::StrEq
            | IrBinOp::StrNe => IrTy::Bool,
            _ => IrTy::Int,
        };
        Ok((dest, ty))
    }

    fn lower_if(
        &mut self,
        cond: &Expr,
        then_branch: &[Stmt],
        else_branch: Option<&Expr>,
        ctx: UseCtx,
    ) -> Result<(Temp, IrTy), String> {
        let (ct, _) = self.lower_expr(cond)?;
        let else_label = self.fresh_label();
        let end_label = self.fresh_label();
        self.emit(IrInstr::JumpIfNot {
            cond: ct,
            label: else_label,
        });
        let then_val = self.lower_block(then_branch, ctx)?;
        // The result temp is created lazily from the first branch that
        // produces a value; the type checker guarantees both branches
        // agree, so whichever comes first defines it. An array result
        // needs one temp per element.
        let mut result: Option<(Temp, IrTy)> = None;
        if let Some((t, ty)) = then_val {
            if ty != IrTy::Unit {
                let r = match &ty {
                    IrTy::Array(_, n) => self.fresh_temps(*n),
                    _ => self.fresh_temp(),
                };
                self.emit_copy_value(r, t, &ty);
                result = Some((r, ty));
            }
        }
        self.emit(IrInstr::Jump { label: end_label });
        self.emit(IrInstr::Label(else_label));
        if let Some(else_e) = else_branch {
            let (et, ety) = self.lower_expr_ctx(else_e, ctx)?;
            if ety != IrTy::Unit {
                match result {
                    Some((r, _)) => {
                        self.emit_copy_value(r, et, &ety);
                    }
                    None => {
                        let r = match &ety {
                            IrTy::Array(_, n) => self.fresh_temps(*n),
                            _ => self.fresh_temp(),
                        };
                        self.emit_copy_value(r, et, &ety);
                        result = Some((r, ety));
                    }
                }
            }
        }
        self.emit(IrInstr::Label(end_label));
        match result {
            Some(v) => Ok(v),
            None => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
        }
    }

    fn lower_for(
        &mut self,
        var: &str,
        iter: &Expr,
        body: &[Stmt],
    ) -> Result<(Temp, IrTy), String> {
        // Phase 5b: `for` over an array, a Vec or a slice is lowered
        // by `lower_for_iter`; ranges keep the lowering below.
        if !matches!(iter, Expr::Range { .. }) {
            return self.lower_for_iter(var, iter, body);
        }
        let (start, end, inclusive) = match iter {
            Expr::Range {
                start,
                end,
                inclusive,
            } => (start, end, *inclusive),
            _ => unreachable!(),
        };
        let (st, sty) = self.lower_expr(start)?;
        if sty != IrTy::Int {
            return err("`for` range bounds must be integers".to_string());
        }
        let (et, _) = self.lower_expr(end)?;
        let head = self.fresh_label();
        let incr = self.fresh_label();
        let done = self.fresh_label();
        let var_temp = self.fresh_temp();
        self.emit(IrInstr::Copy {
            dest: var_temp,
            src: st,
        });
        self.emit(IrInstr::Label(head));
        // var < end (or <= for `..=`); exit when false.
        let cmp = self.fresh_temp();
        let cmp_op = if inclusive { IrBinOp::Le } else { IrBinOp::Lt };
        self.emit(IrInstr::Bin {
            dest: cmp,
            op: cmp_op,
            lhs: var_temp,
            rhs: et,
        });
        self.emit(IrInstr::JumpIfNot { cond: cmp, label: done });
        self.loops.push(LoopCtx {
            break_label: done,
            continue_label: incr,
            depth: self.scopes.len(),
        });
        self.scopes.push(HashMap::new());
        self.declare_var(var.to_string(), var_temp, IrTy::Int, false);
        // The body is a statement block: its trailing value (if any)
        // is discarded, so it is only borrowed, never moved out.
        self.lower_block_stmts(body, UseCtx::Read)?;
        // Heap values declared in the body are dropped at the end of
        // each iteration (the next iteration re-initialises the slots).
        let depth = self.scopes.len() - 1;
        self.drop_scopes_above(depth, None);
        self.scopes.pop();
        self.loops.pop();
        self.emit(IrInstr::Label(incr));
        let one = self.fresh_temp();
        self.emit(IrInstr::Const { dest: one, val: 1 });
        self.emit(IrInstr::Bin {
            dest: var_temp,
            op: IrBinOp::Add,
            lhs: var_temp,
            rhs: one,
        });
        self.emit(IrInstr::Jump { label: head });
        self.emit(IrInstr::Label(done));
        let t = self.fresh_temp();
        self.emit(IrInstr::Const { dest: t, val: 0 });
        Ok((t, IrTy::Unit))
    }

    /// `for x in <array | Vec | slice>` (Phase 5b): a counter loop
    /// from 0 to the (runtime) length, loading one element per
    /// iteration. The iterator is only borrowed: `for x in v` moves
    /// `v` in the borrow checker, so the loop body cannot mutate it
    /// (a `push` would realloc under the running loop), and `for x in
    /// &v` holds the borrow for the whole loop.
    fn lower_for_iter(
        &mut self,
        var: &str,
        iter: &Expr,
        body: &[Stmt],
    ) -> Result<(Temp, IrTy), String> {
        let (it, ity) = self.lower_expr(iter)?;
        let (elem_ty, len_temp) = match &ity {
            IrTy::Array(elem, n) => {
                let lt = self.fresh_temp();
                self.emit(IrInstr::Const {
                    dest: lt,
                    val: *n as i64,
                });
                ((**elem).clone(), lt)
            }
            IrTy::Vec(elem) => {
                let lt = self.fresh_temp();
                self.emit(IrInstr::VecLen { dest: lt, src: it });
                ((**elem).clone(), lt)
            }
            IrTy::Slice(elem) => {
                let lt = self.fresh_temp();
                self.emit(IrInstr::SliceLen { dest: lt, src: it });
                ((**elem).clone(), lt)
            }
            _ => {
                return err(format!(
                    "`for` over `{ity}` is {NOT_SUPPORTED}; only integer ranges, arrays, slices and `Vec<T>` are supported in codegen v0.1"
                ))
            }
        };
        let counter = self.fresh_temp();
        self.emit(IrInstr::Const {
            dest: counter,
            val: 0,
        });
        let head = self.fresh_label();
        let incr = self.fresh_label();
        let done = self.fresh_label();
        self.emit(IrInstr::Label(head));
        // counter < len; exit when false.
        let cmp = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cmp,
            op: IrBinOp::Lt,
            lhs: counter,
            rhs: len_temp,
        });
        self.emit(IrInstr::JumpIfNot { cond: cmp, label: done });
        let var_temp = self.fresh_temp();
        let addr = self.fresh_temp();
        match &ity {
            IrTy::Array(_, n) => {
                self.emit(IrInstr::IndexAddr {
                    dest: addr,
                    base: it,
                    index: counter,
                    len: *n,
                });
            }
            IrTy::Vec(_) => {
                self.emit(IrInstr::VecIndexAddr {
                    dest: addr,
                    base: it,
                    index: counter,
                });
            }
            IrTy::Slice(_) => {
                self.emit(IrInstr::SliceIndexAddr {
                    dest: addr,
                    base: it,
                    index: counter,
                });
            }
            _ => unreachable!(),
        }
        self.emit(IrInstr::Load {
            dest: var_temp,
            addr,
        });
        self.loops.push(LoopCtx {
            break_label: done,
            continue_label: incr,
            depth: self.scopes.len(),
        });
        self.scopes.push(HashMap::new());
        self.declare_var(var.to_string(), var_temp, elem_ty, false);
        // The body is a statement block: its trailing value (if any)
        // is discarded, so it is only borrowed, never moved out.
        self.lower_block_stmts(body, UseCtx::Read)?;
        // Heap values declared in the body are dropped at the end of
        // each iteration (the next iteration re-initialises the slots).
        let depth = self.scopes.len() - 1;
        self.drop_scopes_above(depth, None);
        self.scopes.pop();
        self.loops.pop();
        self.emit(IrInstr::Label(incr));
        let one = self.fresh_temp();
        self.emit(IrInstr::Const { dest: one, val: 1 });
        self.emit(IrInstr::Bin {
            dest: counter,
            op: IrBinOp::Add,
            lhs: counter,
            rhs: one,
        });
        self.emit(IrInstr::Jump { label: head });
        self.emit(IrInstr::Label(done));
        // A temporary iterator (a call, `vec![...]`, a `&v` slice)
        // has no owner: free it now that the loop is done, on every
        // exit path (`break` jumps to `done` too). A variable
        // iterator still owns its value and drops at scope end.
        if !matches!(iter, Expr::Ident(_)) && Self::is_heap_ty(&ity) {
            self.emit_drop_value(it, &ity);
        }
        let t = self.fresh_temp();
        self.emit(IrInstr::Const { dest: t, val: 0 });
        Ok((t, IrTy::Unit))
    }

    fn lower_match(
        &mut self,
        scrutinee: &Expr,
        arms: &[MatchArm],
        ctx: UseCtx,
    ) -> Result<(Temp, IrTy), String> {
        let (st, sty) = self.lower_expr(scrutinee)?;
        // Phase 7: `Option`/`Result` scrutinees take the enum
        // branch below (tag tests + payload extraction).
        if matches!(sty, IrTy::Option(_) | IrTy::Result(_, _)) {
            return self.lower_match_enum(st, &sty, scrutinee, arms, ctx);
        }
        if sty != IrTy::Int && sty != IrTy::Bool {
            return err(format!(
                "`match` on `{sty}` is {NOT_SUPPORTED}; only integers, bools and Option/Result are supported in codegen v0.1"
            ));
        }
        let end = self.fresh_label();
        // One label per arm body, in arm order.
        let arm_labels: Vec<LabelId> = arms.iter().map(|_| self.fresh_label()).collect();
        // Emit the tests first: fall through from one test to the next,
        // jumping to an arm body on a match.
        for (i, arm) in arms.iter().enumerate() {
            match &arm.pattern {
                Pattern::Wildcard => {
                    self.emit(IrInstr::Jump {
                        label: arm_labels[i],
                    });
                }
                Pattern::Ident(name) => {
                    // A binding pattern always matches.
                    let _ = name;
                    self.emit(IrInstr::Jump {
                        label: arm_labels[i],
                    });
                }
                Pattern::Int(s) => {
                    let ct = self.fresh_temp();
                    self.emit(IrInstr::Const {
                        dest: ct,
                        val: parse_int_literal(s)?,
                    });
                    let cmp = self.fresh_temp();
                    self.emit(IrInstr::Bin {
                        dest: cmp,
                        op: IrBinOp::Eq,
                        lhs: st,
                        rhs: ct,
                    });
                    self.emit(IrInstr::JumpIf {
                        cond: cmp,
                        label: arm_labels[i],
                    });
                }
                Pattern::Bool(b) => {
                    let ct = self.fresh_temp();
                    self.emit(IrInstr::Const {
                        dest: ct,
                        val: if *b { 1 } else { 0 },
                    });
                    let cmp = self.fresh_temp();
                    self.emit(IrInstr::Bin {
                        dest: cmp,
                        op: IrBinOp::Eq,
                        lhs: st,
                        rhs: ct,
                    });
                    self.emit(IrInstr::JumpIf {
                        cond: cmp,
                        label: arm_labels[i],
                    });
                }
                Pattern::Tuple(_) | Pattern::EnumVariant { .. } => {
                    return err(format!(
                        "this `match` pattern is {NOT_SUPPORTED}; only integer/bool literals, bindings and `_` are supported in codegen v0.1"
                    ));
                }
            }
        }
        // No arm matched: fall through to the end with a zero result.
        self.emit(IrInstr::Jump { label: end });
        let mut result: Option<(Temp, IrTy)> = None;
        for (i, arm) in arms.iter().enumerate() {
            self.emit(IrInstr::Label(arm_labels[i]));
            self.scopes.push(HashMap::new());
            if let Pattern::Ident(name) = &arm.pattern {
                // A binding aliases the scrutinee's temp (`match` only
                // runs on integers/bools, so it never owns a heap
                // value and is never dropped itself).
                self.declare_var(name.clone(), st, sty.clone(), false);
            }
            let (bt, bty) = self.lower_expr_ctx(&arm.body, ctx)?;
            self.scopes.pop();
            if bty != IrTy::Unit {
                match result {
                    Some((r, _)) => {
                        self.emit_copy_value(r, bt, &bty);
                    }
                    None => {
                        let r = match &bty {
                            IrTy::Array(_, n) => self.fresh_temps(*n),
                            _ => self.fresh_temp(),
                        };
                        self.emit_copy_value(r, bt, &bty);
                        result = Some((r, bty));
                    }
                }
            }
            self.emit(IrInstr::Jump { label: end });
        }
        self.emit(IrInstr::Label(end));
        match result {
            Some(v) => Ok(v),
            None => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
        }
    }

    /// (tag, payload type) for a variant name on an `Option`/
    /// `Result` type. `None` for the payload means the variant
    /// carries no payload (`None`). User-enum variants are never
    /// here: `resolve_ty` rejects user enums in codegen.
    fn enum_variant(sty: &IrTy, name: &str) -> Option<(i64, Option<IrTy>)> {
        match (sty, name) {
            (IrTy::Option(inner), "Some") => Some((1, Some((**inner).clone()))),
            (IrTy::Option(_), "None") => Some((0, None)),
            (IrTy::Result(ok, _), "Ok") => Some((0, Some((**ok).clone()))),
            (IrTy::Result(_, err), "Err") => Some((1, Some((**err).clone()))),
            _ => None,
        }
    }

    /// The payload binding an enum-match arm declares, if any:
    /// (name, payload type). `None` for wildcard / unit-variant /
    /// literal-payload / `Ok(())` arms. Nested enum patterns and
    /// non-empty tuple patterns inside a variant are errors.
    fn enum_arm_payload_binding(
        &self,
        pat: &Pattern,
        sty: &IrTy,
    ) -> Result<Option<(String, IrTy)>, String> {
        match pat {
            Pattern::EnumVariant { name, args } => {
                let short = name.split("::").last().unwrap_or(name);
                let Some((_, payload_ty)) = Self::enum_variant(sty, short) else {
                    return err(format!(
                        "`match` on `{sty}` with pattern `{name}` is {NOT_SUPPORTED} (only Some/None/Ok/Err patterns are supported in codegen v0.1)"
                    ));
                };
                if args.len() != 1 {
                    return err(format!(
                        "variant `{short}` takes 1 payload pattern, got {}",
                        args.len()
                    ));
                }
                let payload_ty = payload_ty.ok_or_else(|| {
                    format!("variant `{short}` has no payload to bind")
                })?;
                match &args[0] {
                    Pattern::Ident(name) => Ok(Some((name.clone(), payload_ty))),
                    Pattern::Wildcard | Pattern::Int(_) | Pattern::Bool(_) => {
                        Ok(None)
                    }
                    Pattern::Tuple(pats) if pats.is_empty() => Ok(None),
                    Pattern::Tuple(_) => err(
                        "non-empty tuple patterns inside an enum variant are not supported in codegen v0.1; bind the payload and match on it separately"
                            .to_string(),
                    ),
                    Pattern::EnumVariant { .. } => err(
                        "nested enum patterns are not supported in codegen v0.1; bind the payload and match on it separately"
                            .to_string(),
                    ),
                }
            }
            _ => Ok(None),
        }
    }

    /// `match` on an `Option<T>` / `Result<T, E>` (Phase 7).
    ///
    /// Ownership must agree with the borrow checker
    /// (`check_match_bindings` marks the scrutinee moved iff some
    /// arm binds a non-`Copy` value):
    /// - `consumes` is true when some arm binds a heap payload or
    ///   binds the whole enum: then the scrutinee variable (when it
    ///   is one) is marked moved, and every arm frees the box —
    ///   except an arm that binds the whole enum, whose binding
    ///   owns the box and drops it at the arm's scope end.
    /// - A temporary scrutinee (a call result, `vec![...]`) has no
    ///   owner, so its box is freed in the arms regardless.
    /// - A `Deref`/`Field`/`Index` scrutinee is never freed in the
    ///   arms: the referent owns the box (and the borrow checker
    ///   forbids binding a non-`Copy` payload out of a deref).
    /// The scrutinee is lowered in `Read` ctx: the tag/payload
    /// loads only read the box.
    fn lower_match_enum(
        &mut self,
        st: Temp,
        sty: &IrTy,
        scrutinee: &Expr,
        arms: &[MatchArm],
        ctx: UseCtx,
    ) -> Result<(Temp, IrTy), String> {
        let mut consumes = false;
        for arm in arms {
            if let Pattern::Ident(name) = &arm.pattern {
                if Self::enum_variant(sty, name).is_none() {
                    consumes = true; // binds the whole (Move) enum
                }
            }
            if let Some((_, pty)) = self.enum_arm_payload_binding(&arm.pattern, sty)? {
                if Self::is_heap_ty(&pty) {
                    consumes = true;
                }
            }
        }
        let is_place_scrut = matches!(
            scrutinee,
            Expr::Ident(_)
                | Expr::Unary {
                    op: UnOp::Deref,
                    ..
                }
                | Expr::Field { .. }
                | Expr::Index { .. }
        );
        let free_in_arms = consumes || !is_place_scrut;
        if consumes {
            if let Expr::Ident(name) = scrutinee {
                self.mark_moved(name);
            }
        }
        // Load the tag once; every arm's test compares against it.
        let tag = self.fresh_temp();
        self.emit(IrInstr::EnumTag { dest: tag, src: st });
        let end = self.fresh_label();
        let arm_labels: Vec<LabelId> = arms.iter().map(|_| self.fresh_label()).collect();
        for (i, arm) in arms.iter().enumerate() {
            match &arm.pattern {
                Pattern::Wildcard => {
                    self.emit(IrInstr::Jump {
                        label: arm_labels[i],
                    });
                }
                Pattern::Ident(name) => {
                    match Self::enum_variant(sty, name) {
                        // A bare unit variant (`None`): tag test.
                        Some((variant_tag, None)) => {
                            self.emit_tag_test(tag, variant_tag, arm_labels[i]);
                        }
                        // A binding (whole enum): always matches.
                        None => {
                            self.emit(IrInstr::Jump {
                                label: arm_labels[i],
                            });
                        }
                        Some((_, Some(_))) => {
                            return err(format!(
                                "pattern `{name}` without a payload is {NOT_SUPPORTED}; write `{name}(x)` or `{name}(_)`"
                            ));
                        }
                    }
                }
                Pattern::EnumVariant { name, args } => {
                    let short = name.split("::").last().unwrap_or(name);
                    let Some((variant_tag, _)) = Self::enum_variant(sty, short) else {
                        return err(format!(
                            "`match` on `{sty}` with pattern `{name}` is {NOT_SUPPORTED} (only Some/None/Ok/Err patterns are supported in codegen v0.1)"
                        ));
                    };
                    if args.len() != 1 {
                        return err(format!(
                            "variant `{short}` takes 1 payload pattern, got {}",
                            args.len()
                        ));
                    }
                    match &args[0] {
                        // A literal payload (`Some(0)`,
                        // `Some(true)`): the tag AND the payload
                        // must both match. The payload slot always
                        // exists in the box (unused for `None`), so
                        // loading it unconditionally is safe — the
                        // tag half of the conjunction gates it.
                        Pattern::Int(_) | Pattern::Bool(_) => {
                            let lit = match &args[0] {
                                Pattern::Int(s) => parse_int_literal(s)?,
                                Pattern::Bool(b) => {
                                    if *b {
                                        1
                                    } else {
                                        0
                                    }
                                }
                                _ => unreachable!(),
                            };
                            let payload = self.fresh_temp();
                            self.emit(IrInstr::EnumPayload {
                                dest: payload,
                                src: st,
                            });
                            let want = self.fresh_temp();
                            self.emit(IrInstr::Const {
                                dest: want,
                                val: lit,
                            });
                            let want_tag = self.fresh_temp();
                            self.emit(IrInstr::Const {
                                dest: want_tag,
                                val: variant_tag,
                            });
                            let tag_cmp = self.fresh_temp();
                            self.emit(IrInstr::Bin {
                                dest: tag_cmp,
                                op: IrBinOp::Eq,
                                lhs: tag,
                                rhs: want_tag,
                            });
                            let pay_cmp = self.fresh_temp();
                            self.emit(IrInstr::Bin {
                                dest: pay_cmp,
                                op: IrBinOp::Eq,
                                lhs: payload,
                                rhs: want,
                            });
                            let both = self.fresh_temp();
                            self.emit(IrInstr::Bin {
                                dest: both,
                                op: IrBinOp::BitAnd,
                                lhs: tag_cmp,
                                rhs: pay_cmp,
                            });
                            self.emit(IrInstr::JumpIf {
                                cond: both,
                                label: arm_labels[i],
                            });
                        }
                        Pattern::Ident(_)
                        | Pattern::Wildcard
                        | Pattern::Tuple(_) => {
                            // Binding / wildcard / `Ok(())`: the tag
                            // alone decides.
                            self.emit_tag_test(tag, variant_tag, arm_labels[i]);
                        }
                        Pattern::EnumVariant { .. } => {
                            return err(
                                "nested enum patterns are not supported in codegen v0.1; bind the payload and match on it separately"
                                    .to_string(),
                            );
                        }
                    }
                }
                Pattern::Int(_) | Pattern::Bool(_) | Pattern::Tuple(_) => {
                    return err(format!(
                        "pattern `{}` cannot match a value of type `{sty}` in codegen v0.1",
                        match &arm.pattern {
                            Pattern::Int(s) => s.clone(),
                            Pattern::Bool(b) => b.to_string(),
                            _ => "()".to_string(),
                        }
                    ));
                }
            }
        }
        // No arm matched: unreachable after typecheck (the match is
        // exhaustive), so fall through to the end with a zero result.
        self.emit(IrInstr::Jump { label: end });
        let mut result: Option<(Temp, IrTy)> = None;
        for (i, arm) in arms.iter().enumerate() {
            self.emit(IrInstr::Label(arm_labels[i]));
            let arm_depth = self.scopes.len();
            self.scopes.push(HashMap::new());
            let whole_binding = matches!(&arm.pattern, Pattern::Ident(name) if Self::enum_variant(sty, name).is_none());
            if whole_binding {
                let Pattern::Ident(name) = &arm.pattern else {
                    unreachable!()
                };
                // The binding aliases the box itself and owns it:
                // it drops at the arm's scope end.
                self.declare_var(name.clone(), st, sty.clone(), true);
            } else {
                if let Some((bname, pty)) =
                    self.enum_arm_payload_binding(&arm.pattern, sty)?
                {
                    let payload = self.fresh_temp();
                    self.emit(IrInstr::EnumPayload {
                        dest: payload,
                        src: st,
                    });
                    let owned = Self::is_heap_ty(&pty);
                    self.declare_var(bname, payload, pty, owned);
                }
                if free_in_arms {
                    self.emit(IrInstr::Drop {
                        src: st,
                        kind: DropKind::Enum,
                    });
                }
            }
            let (bt, bty) = self.lower_expr_ctx(&arm.body, ctx)?;
            if bty != IrTy::Unit {
                match result {
                    Some((r, _)) => {
                        self.emit_copy_value(r, bt, &bty);
                    }
                    None => {
                        let r = match &bty {
                            IrTy::Array(_, n) => self.fresh_temps(*n),
                            _ => self.fresh_temp(),
                        };
                        self.emit_copy_value(r, bt, &bty);
                        result = Some((r, bty));
                    }
                }
            }
            // Drop the arm's owned values (a whole-enum binding, a
            // heap payload binding the body did not return) — except
            // the body's own value, which now lives in the result
            // temp.
            self.drop_scopes_above(arm_depth, Some(bt));
            self.scopes.pop();
            self.emit(IrInstr::Jump { label: end });
        }
        self.emit(IrInstr::Label(end));
        match result {
            Some(v) => Ok(v),
            None => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
        }
    }

    /// `JumpIf` to `label` when the enum tag in `tag` equals
    /// `variant_tag`.
    fn emit_tag_test(&mut self, tag: Temp, variant_tag: i64, label: LabelId) {
        let want = self.fresh_temp();
        self.emit(IrInstr::Const {
            dest: want,
            val: variant_tag,
        });
        let cmp = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cmp,
            op: IrBinOp::Eq,
            lhs: tag,
            rhs: want,
        });
        self.emit(IrInstr::JumpIf {
            cond: cmp,
            label,
        });
    }

    // ---------- calls / macros ----------

    /// Lower a call to a generic function (Phase 8): instantiate
    /// one concrete copy of the function for the call's actual
    /// argument types, queue it for lowering, and emit a call to
    /// it. The copy's name is derived from its concrete parameter
    /// types, so two calls with the same argument types share one
    /// copy and a recursive generic call reuses the copy already
    /// being lowered.
    fn lower_generic_call(
        &mut self,
        gf: &FnItem,
        args: &[Expr],
    ) -> Result<(Temp, IrTy), String> {
        if args.len() != gf.params.len() {
            return err(format!(
                "internal error: wrong argument count for generic `{}` reached codegen",
                gf.name
            ));
        }
        // Lower the arguments first (as moves, like any call);
        // their IR types determine the instantiation.
        let mut arg_temps = Vec::with_capacity(args.len());
        let mut arg_tys = Vec::with_capacity(args.len());
        for arg in args {
            let (t, ty) = self.lower_expr_ctx(arg, UseCtx::Move)?;
            arg_temps.push(t);
            arg_tys.push(ty);
        }
        let mut subst: HashMap<String, Type> = HashMap::new();
        for (param, arg_ty) in gf.params.iter().zip(arg_tys.iter()) {
            unify_generic_arg(&param.ty, &ir_ty_to_ast(arg_ty), &gf.type_params, &mut subst)?;
        }
        for tp in &gf.type_params {
            if !subst.contains_key(tp) {
                return err(format!(
                    "internal error: type parameter `{tp}` of `{}` was not determined by its arguments",
                    gf.name
                ));
            }
        }
        let mono = subst_in_fn(gf, &subst);
        let mono_name = format!(
            "__mono_{}_{}",
            gf.name,
            mono.params
                .iter()
                .map(|p| type_mangle(&p.ty))
                .collect::<Vec<_>>()
                .join("_")
        );
        let ret_ty = match &mono.ret {
            Some(t) => resolve_ty(t)?,
            None => IrTy::Unit,
        };
        if !self.mono_seen.contains(&mono_name) {
            self.mono_seen.insert(mono_name.clone());
            let mut sig_params = Vec::new();
            for (p, aty) in mono.params.iter().zip(arg_tys.iter()) {
                let pty = resolve_ty(&p.ty)?;
                if pty != *aty {
                    return err(format!(
                        "internal error: argument type `{aty}` does not match monomorphized parameter type `{pty}` for `{}`",
                        gf.name
                    ));
                }
                sig_params.push((p.name.clone(), pty));
            }
            self.sigs.insert(
                mono_name.clone(),
                FnSig {
                    params: sig_params,
                    ret: ret_ty.clone(),
                },
            );
            let mut mono_named = mono;
            mono_named.name = mono_name.clone();
            self.mono_queue.push((mono_name.clone(), mono_named));
        }
        let dest = if ret_ty == IrTy::Unit {
            None
        } else {
            Some(self.fresh_temp())
        };
        self.emit(IrInstr::Call {
            dest,
            name: mono_name,
            args: arg_temps,
        });
        match dest {
            Some(d) => Ok((d, ret_ty)),
            None => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
        }
    }

    fn lower_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
    ) -> Result<(Temp, IrTy), String> {
        // Phase 5b: `.len()` is supported on arrays, strings, Vecs
        // and slices. The base is only borrowed, so a heap value is
        // not moved. `.push(x)` mutates a Vec in place.
        if let Expr::Field { base, name } = callee {
            if name == "len" && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Array(_, n) => {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Const {
                            dest: t,
                            val: n as i64,
                        });
                        Ok((t, IrTy::Int))
                    }
                    IrTy::Str | IrTy::String => {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::StrLen { dest: t, src: bt });
                        Ok((t, IrTy::Int))
                    }
                    // Phase 8: `.len()` on a `&String` (a `&self`
                    // method receiver, or a free function taking
                    // one) — the pointer is the same length-prefixed
                    // heap buffer as a `String` value.
                    IrTy::Ptr(inner) if matches!(inner.as_ref(), IrTy::String) => {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::StrLen { dest: t, src: bt });
                        Ok((t, IrTy::Int))
                    }
                    IrTy::Vec(_) => {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::VecLen { dest: t, src: bt });
                        Ok((t, IrTy::Int))
                    }
                    IrTy::Slice(_) => {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::SliceLen { dest: t, src: bt });
                        Ok((t, IrTy::Int))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `len()` in codegen v0.1"
                    )),
                };
            }
            if name == "push" {
                if args.len() != 1 {
                    return err(format!(
                        "`push` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (bt, bty) = self.lower_expr(base)?;
                match bty {
                    IrTy::Vec(_) => {
                        let (at, _) = self.lower_expr_ctx(&args[0], UseCtx::Move)?;
                        self.emit(IrInstr::VecPush { vec: bt, elem: at });
                        // A temporary Vec (e.g. `make_vec().push(1)`)
                        // has no owner: free it now that the push is
                        // done. A variable Vec keeps its owner.
                        // Phase 7: a `Vec<String>` temporary drops
                        // its elements too.
                        if !matches!(base.as_ref(), Expr::Ident(_)) {
                            self.emit_drop_value(bt, &bty);
                        }
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: t, val: 0 });
                        return Ok((t, IrTy::Unit));
                    }
                    _ => {
                        return err(format!(
                            "type `{bty}` has no method `push()` in Phase 5b (only `Vec<T>` does)"
                        ))
                    }
                }
            }
            return err(format!(
                "no method `{name}` for this type in codegen v0.1 (only `.len()` on arrays, strings, Vecs and slices, `.push()` on Vecs, and methods defined in `impl` blocks on i32, bool, String, Vec<T> and Box<T>)"
            ));
        }
        let Expr::Ident(name) = callee else {
            return err(format!(
                "calling a non-function expression is {NOT_SUPPORTED}"
            ));
        };
        match name.as_str() {
            "println!" => {
                self.lower_print(args, false)?;
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            "print!" => {
                self.lower_print(args, true)?;
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            "panic!" => {
                self.lower_panic(args)?;
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            "vec!" => {
                // Phase 5b: `vec![a, b, ...]` is `Vec::new()` plus one
                // `push` per element. Elements are `i32`/`bool` only
                // (like `Box` and arrays); an empty `vec![]` defaults
                // its element type to `i32` (a `let` annotation wins —
                // see Stmt::Let). Phase 7 adds `String` elements
                // (`vec![String::from("a")]` is a `Vec<String>`).
                let dest = self.fresh_temp();
                self.emit(IrInstr::VecNew { dest });
                let mut elem_ty: Option<IrTy> = None;
                for arg in args {
                    let (t, ty) = self.lower_expr_ctx(arg, UseCtx::Move)?;
                    match ty {
                        IrTy::Int | IrTy::Bool | IrTy::String => {}
                        _ => {
                            return err(format!(
                                "`vec!` element type `{ty}` is {NOT_SUPPORTED} (Phase 7 supports `vec!` of `i32`/`bool`/`String` only)"
                            ))
                        }
                    }
                    match &elem_ty {
                        None => elem_ty = Some(ty),
                        Some(prev) if *prev != ty => {
                            return err(
                                "`vec!` elements must all have the same type".to_string(),
                            )
                        }
                        _ => {}
                    }
                    self.emit(IrInstr::VecPush { vec: dest, elem: t });
                }
                Ok((
                    dest,
                    IrTy::Vec(Box::new(elem_ty.unwrap_or(IrTy::Int))),
                ))
            }
            "Vec::new" => {
                if !args.is_empty() {
                    return err(format!(
                        "`Vec::new` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                // The element type is unknown here (lowering does not
                // thread expected types); it defaults to `i32`, and a
                // `let` annotation overrides it (see Stmt::Let).
                let dest = self.fresh_temp();
                self.emit(IrInstr::VecNew { dest });
                Ok((dest, IrTy::Vec(Box::new(IrTy::Int))))
            }
            "String::from" => {
                if args.len() != 1 {
                    return err("`String::from` takes 1 argument".to_string());
                }
                // Phase 5a: heap-allocate a length-prefixed copy of the
                // argument — a `&str` literal or another `String`.
                // The argument is only borrowed, not moved.
                let (t, ty) = self.lower_expr(&args[0])?;
                match ty {
                    IrTy::Str | IrTy::String => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::StrFrom { dest, src: t });
                        Ok((dest, IrTy::String))
                    }
                    _ => err(format!(
                        "`String::from` expects `&str`, found `{ty}`"
                    )),
                }
            }
            "Box::new" => {
                if args.len() != 1 {
                    return err("`Box::new` takes 1 argument".to_string());
                }
                // The argument moves into the box.
                let (t, ty) = self.lower_expr_ctx(&args[0], UseCtx::Move)?;
                match ty {
                    IrTy::Int | IrTy::Bool => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::BoxNew { dest, src: t });
                        Ok((dest, IrTy::Box(Box::new(ty))))
                    }
                    _ => err(format!(
                        "`Box::new` with a value of type `{ty}` is {NOT_SUPPORTED} (Phase 5a supports `Box<i32>` and `Box<bool>` only)"
                    )),
                }
            }
            "Some" | "Ok" | "Err" => {
                // Phase 7: enum constructors. The full enum type
                // comes from the expected type when there is one (a
                // `let` annotation, a `return`, a call argument);
                // otherwise the payload type is inferred from the
                // argument and the unknown side defaults to `Int`
                // (see `resolve_ty` — the type checker forces a full
                // annotation wherever a constructor appears without
                // context, so the defaulted side is never consulted).
                if args.len() != 1 {
                    return err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let expected_enum = match (&self.expected, name.as_str()) {
                    (Some(t @ IrTy::Option(_)), "Some") => Some(t.clone()),
                    (Some(t @ IrTy::Result(_, _)), "Ok" | "Err") => Some(t.clone()),
                    _ => None,
                };
                let (payload_expected, tag): (Option<IrTy>, i64) =
                    match (&expected_enum, name.as_str()) {
                        (Some(IrTy::Option(inner)), _) => {
                            (Some((**inner).clone()), 1)
                        }
                        (Some(IrTy::Result(ok, _)), "Ok") => {
                            (Some((**ok).clone()), 0)
                        }
                        (Some(IrTy::Result(_, err)), "Err") => {
                            (Some((**err).clone()), 1)
                        }
                        (_, "Ok") => (None, 0),
                        (_, "Err") => (None, 1),
                        _ => (None, 1),
                    };
                let (at, aty) = self.with_expected(payload_expected, |s| {
                    s.lower_expr_ctx(&args[0], UseCtx::Move)
                })?;
                check_enum_payload(
                    &aty,
                    if name.as_str() == "Some" { "Option" } else { "Result" },
                )?;
                let full_ty = match (name.as_str(), expected_enum) {
                    (_, Some(t)) => t,
                    ("Some", None) => IrTy::Option(Box::new(aty)),
                    ("Ok", None) => IrTy::Result(Box::new(aty), Box::new(IrTy::Int)),
                    ("Err", None) => IrTy::Result(Box::new(IrTy::Int), Box::new(aty)),
                    _ => unreachable!(),
                };
                let dest = self.fresh_temp();
                self.emit(IrInstr::EnumNew {
                    dest,
                    tag,
                    payload: at,
                });
                Ok((dest, full_ty))
            }
            "None" => {
                // Phase 7: `None()` — same as the bare `None`
                // identifier (see the `Expr::Ident` arm).
                if !args.is_empty() {
                    return err(format!(
                        "`None` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let payload_ty = match &self.expected {
                    Some(IrTy::Option(inner)) => (**inner).clone(),
                    _ => IrTy::Int,
                };
                let payload = self.fresh_temp();
                self.emit(IrInstr::Const {
                    dest: payload,
                    val: 0,
                });
                let dest = self.fresh_temp();
                self.emit(IrInstr::EnumNew {
                    dest,
                    tag: 0,
                    payload,
                });
                Ok((dest, IrTy::Option(Box::new(payload_ty))))
            }
            "std::env::args" => {
                // Phase 7: `std::env::args()` -> the OS command-line
                // arguments (program name first) as `Vec<String>`,
                // via the `ferra_args` runtime helper.
                if !args.is_empty() {
                    return err(format!(
                        "`std::env::args` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_args".to_string(),
                    args: vec![],
                });
                Ok((dest, IrTy::Vec(Box::new(IrTy::String))))
            }
            "std::fs::read_to_string" => {
                // Phase 7: `std::fs::read_to_string(path: &str)` ->
                // `Result<String, String>` via the
                // `ferra_read_to_string` runtime helper. The path is
                // only borrowed, not moved.
                if args.len() != 1 {
                    return err(format!(
                        "`std::fs::read_to_string` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (t, ty) = self.lower_expr(&args[0])?;
                match ty {
                    IrTy::Str | IrTy::String => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_read_to_string".to_string(),
                            args: vec![t],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::String),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "`std::fs::read_to_string` expects `&str`, found `{ty}`"
                    )),
                }
            }
            _ => {
                if name.ends_with('!') {
                    return err(format!("unknown macro `{name}`"));
                }
                if name.contains("::") {
                    return err(format!(
                        "`{name}` (enum variant) is {NOT_SUPPORTED}"
                    ));
                }
                // Phase 8: a generic function is monomorphized for
                // this call's argument types.
                if let Some(gf) = self.generic_fns.get(name).cloned() {
                    return self.lower_generic_call(&gf, args);
                }
                let sig = self.sigs.get(name).cloned().ok_or_else(|| {
                    format!("internal error: unknown function `{name}` reached codegen")
                })?;
                if args.len() != sig.params.len() {
                    return err(format!(
                        "internal error: wrong argument count for `{name}` reached codegen"
                    ));
                }
                let mut arg_temps = Vec::with_capacity(args.len());
                for (i, arg) in args.iter().enumerate() {
                    // Arguments are consumed by the callee: a heap
                    // argument moves out of its variable. Phase 7:
                    // the parameter type is the expected type for
                    // the argument, so `Ok(x)`/`Err(e)`/`None` in
                    // argument position recover their full type.
                    let expected = sig.params.get(i).map(|(_, t)| t.clone());
                    let (t, _) = self.with_expected(expected, |s| {
                        s.lower_expr_ctx(arg, UseCtx::Move)
                    })?;
                    arg_temps.push(t);
                }
                let dest = if sig.ret == IrTy::Unit {
                    None
                } else {
                    Some(self.fresh_temp())
                };
                self.emit(IrInstr::Call {
                    dest,
                    name: name.clone(),
                    args: arg_temps,
                });
                match dest {
                    Some(d) => Ok((d, sig.ret)),
                    None => {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: t, val: 0 });
                        Ok((t, IrTy::Unit))
                    }
                }
            }
        }
    }

    /// Lower `println!`/`print!`. The first argument is the format
    /// string literal; each `{}` is replaced by one argument, printed
    /// according to its type. `{{`/`}}` escape to literal braces.
    fn lower_print(&mut self, args: &[Expr], no_newline: bool) -> Result<(), String> {
        let fmt = match args.first() {
            Some(Expr::Str(s)) => s.clone(),
            _ => {
                return err(
                    "first argument to `println!` must be a string literal".to_string()
                )
            }
        };
        let segments = parse_format(&fmt)?;
        if segments.placeholder_count != args.len() - 1 {
            return err(format!(
                "format string has {} `{{}}` placeholder(s) but {} argument(s) were given",
                segments.placeholder_count,
                args.len() - 1
            ));
        }
        let mut arg_iter = args[1..].iter();
        for seg in &segments.parts {
            match seg {
                FormatPart::Lit(text) => {
                    if !text.is_empty() {
                        let label = self.intern_str(text);
                        self.emit(IrInstr::PrintLit {
                            label,
                            stderr: false,
                        });
                    }
                }
                FormatPart::Arg => {
                    let arg = arg_iter.next().ok_or_else(|| {
                        "internal error: format argument missing".to_string()
                    })?;
                    let (t, ty) = self.lower_expr(arg)?;
                    let kind = match ty {
                        IrTy::Int => PrintKind::Int,
                        IrTy::Bool => PrintKind::Bool,
                        IrTy::Str | IrTy::String => PrintKind::Str,
                        IrTy::Ptr(_) => {
                            return err(format!(
                                "cannot print a value of type `{ty}` with `{{}}` in codegen v0.1"
                            ))
                        }
                        IrTy::Unit => {
                            return err(
                                "cannot print a `()` value with `{}`".to_string()
                            )
                        }
                        IrTy::Box(_)
                        | IrTy::Array(..)
                        | IrTy::Vec(_)
                        | IrTy::Slice(_)
                        | IrTy::Option(_)
                        | IrTy::Result(_, _) => {
                            return err(format!(
                                "cannot print a value of type `{ty}` with `{{}}` in codegen v0.1 (print `*b`, `arr[i]` or `v[i]` instead)"
                            ))
                        }
                    };
                    self.emit(IrInstr::Print {
                        kind,
                        src: t,
                        stderr: false,
                    });
                }
            }
        }
        if !no_newline {
            self.emit(IrInstr::PrintNewline { stderr: false });
        }
        Ok(())
    }

    /// Lower `panic!`: like `println!` but to stderr, then exit(101).
    /// With no arguments, prints a default message.
    fn lower_panic(&mut self, args: &[Expr]) -> Result<(), String> {
        if args.is_empty() {
            let label = self.intern_str("panic");
            self.emit(IrInstr::PrintLit {
                label,
                stderr: true,
            });
            self.emit(IrInstr::PrintNewline { stderr: true });
            self.emit(IrInstr::Exit { code: 101 });
            return Ok(());
        }
        let fmt = match args.first() {
            Some(Expr::Str(s)) => s.clone(),
            _ => {
                return err(
                    "first argument to `panic!` must be a string literal in codegen v0.1"
                        .to_string(),
                )
            }
        };
        let segments = parse_format(&fmt)?;
        if segments.placeholder_count != args.len() - 1 {
            return err(format!(
                "format string has {} `{{}}` placeholder(s) but {} argument(s) were given",
                segments.placeholder_count,
                args.len() - 1
            ));
        }
        let mut arg_iter = args[1..].iter();
        for seg in &segments.parts {
            match seg {
                FormatPart::Lit(text) => {
                    if !text.is_empty() {
                        let label = self.intern_str(text);
                        self.emit(IrInstr::PrintLit {
                            label,
                            stderr: true,
                        });
                    }
                }
                FormatPart::Arg => {
                    let arg = arg_iter.next().ok_or_else(|| {
                        "internal error: format argument missing".to_string()
                    })?;
                    let (t, ty) = self.lower_expr(arg)?;
                    let kind = match ty {
                        IrTy::Int => PrintKind::Int,
                        IrTy::Bool => PrintKind::Bool,
                        IrTy::Str | IrTy::String => PrintKind::Str,
                        _ => {
                            return err(format!(
                                "cannot print a value of type `{ty}` with `{{}}` in codegen v0.1"
                            ))
                        }
                    };
                    self.emit(IrInstr::Print {
                        kind,
                        src: t,
                        stderr: true,
                    });
                }
            }
        }
        self.emit(IrInstr::PrintNewline { stderr: true });
        self.emit(IrInstr::Exit { code: 101 });
        Ok(())
    }
}

// ---------- format strings ----------

#[derive(Debug, Clone, PartialEq)]
enum FormatPart {
    Lit(String),
    Arg,
}

struct ParsedFormat {
    parts: Vec<FormatPart>,
    placeholder_count: usize,
}

/// Split a format string into literal pieces and `{}` placeholders.
/// `{{` and `}}` become literal `{` and `}`. Anything else inside
/// braces (e.g. `{0}`, `{name}`) is rejected: v0.1 only supports `{}`.
fn parse_format(fmt: &str) -> Result<ParsedFormat, String> {
    let mut parts: Vec<FormatPart> = Vec::new();
    let mut lit = String::new();
    let mut count = 0;
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => match chars.peek() {
                Some('{') => {
                    chars.next();
                    lit.push('{');
                }
                Some('}') => {
                    chars.next();
                    if !lit.is_empty() {
                        parts.push(FormatPart::Lit(std::mem::take(&mut lit)));
                    }
                    parts.push(FormatPart::Arg);
                    count += 1;
                }
                _ => {
                    return err(
                        "unsupported format placeholder in codegen v0.1; only `{}` and `{{`/`}}` are supported",
                    )
                }
            },
            '}' => match chars.peek() {
                Some('}') => {
                    chars.next();
                    lit.push('}');
                }
                _ => {
                    return err(
                        "unmatched `}` in format string".to_string(),
                    )
                }
            },
            _ => lit.push(c),
        }
    }
    if !lit.is_empty() {
        parts.push(FormatPart::Lit(lit));
    }
    Ok(ParsedFormat {
        parts,
        placeholder_count: count,
    })
}

/// Parse an integer literal as it appears in the AST: decimal digits
/// (underscores allowed) plus an optional type suffix (`5u64`, `5i32`).
/// The value is returned as its 64-bit bit pattern (so `u64::MAX`
/// becomes -1 as i64, which is the correct bit pattern).
fn parse_int_literal(s: &str) -> Result<i64, String> {
    let idx = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
    let (digits, _) = s.split_at(idx);
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    match clean.parse::<u64>() {
        Ok(v) => Ok(v as i64),
        Err(_) => err(format!("integer literal `{s}` is out of range")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    fn lower_src(src: &str) -> Result<IrProgram, String> {
        let prog = parser::parse(src).unwrap();
        lower(&prog)
    }

    #[test]
    fn const_fn_lowers_to_const_and_return() {
        let ir = lower_src("fn main() -> i32 { 42 }").unwrap();
        assert_eq!(ir.fns.len(), 1);
        let f = &ir.fns[0];
        assert_eq!(f.name, "main");
        assert_eq!(f.ret, IrTy::Int);
        assert!(f.instrs.contains(&IrInstr::Const { dest: 0, val: 42 }));
        assert!(f.instrs.contains(&IrInstr::Return { src: Some(0) }));
    }

    #[test]
    fn fib_lowers_with_calls() {
        let ir = lower_src(
            "fn fib(n: i32) -> i32 {
                if n <= 1 { return n; }
                return fib(n - 1) + fib(n - 2);
            }
            fn main() { println!(\"{}\", fib(10)); }",
        )
        .unwrap();
        let fib = ir.fns.iter().find(|f| f.name == "fib").unwrap();
        let calls = fib
            .instrs
            .iter()
            .filter(|i| matches!(i, IrInstr::Call { name, .. } if name == "fib"))
            .count();
        assert_eq!(calls, 2);
    }

    #[test]
    fn println_format_splits_literals_and_args() {
        let ir = lower_src(
            "fn main() { let x = 5; println!(\"a={} b={}\", x, true); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        // literal "a=", int print, literal " b=", bool print, newline
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::Print { kind: PrintKind::Int, .. })));
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::Print { kind: PrintKind::Bool, .. })));
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::PrintNewline { stderr: false })));
        assert_eq!(ir.strings.len(), 2); // "a=" and " b="
    }

    #[test]
    fn short_circuit_and_or_uses_jumps() {
        // Non-constant operands still lower to jumps (Phase 8 folds
        // literal-only `&&` / `||` to a constant instead — see
        // `const_folding_folds_integer_literals`).
        let ir = lower_src(
            "fn main() { let a = true; let b = false; let x = a && b || a; }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert!(main.instrs.iter().any(|i| matches!(i, IrInstr::JumpIfNot { .. })));
        assert!(main.instrs.iter().any(|i| matches!(i, IrInstr::JumpIf { .. })));
    }

    #[test]
    fn const_folding_folds_integer_literals() {
        // Phase 8: `1 + 2 * 3` lowers to a single `tN = 7` — no
        // `Bin` instruction for the folded arithmetic.
        let ir = lower_src("fn main() { let x = 1 + 2 * 3; println!(\"{}\", x); }")
            .unwrap();
        let text = format!("{ir}");
        assert!(text.contains(" = 7"), "{text}");
        assert!(!text.contains(" + t"), "{text}");
        assert!(!text.contains(" * t"), "{text}");
        // ...but division by zero is NOT folded, so the runtime
        // panic still fires (see the e2e div-by-zero test).
        let ir = lower_src("fn main() { let x = 1 / 0; println!(\"{}\", x); }").unwrap();
        let text = format!("{ir}");
        assert!(text.contains(" / t"), "{text}");
    }

    #[test]
    fn for_range_lowers_to_compare_and_increment() {
        let ir = lower_src("fn main() { for i in 0..10 { println!(\"{}\", i); } }").unwrap();
        let main = &ir.fns[0];
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Bin { op: IrBinOp::Lt, .. }
        )));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Bin { op: IrBinOp::Add, .. }
        )));
    }

    #[test]
    fn match_on_int_lowers_with_eq_tests() {
        let ir = lower_src(
            "fn main() { let x = 2; let y = match x { 1 => 10, 2 => 20, _ => 30 }; println!(\"{}\", y); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        let eqs = main
            .instrs
            .iter()
            .filter(|i| matches!(i, IrInstr::Bin { op: IrBinOp::Eq, .. }))
            .count();
        assert_eq!(eqs, 2);
    }

    #[test]
    fn ref_and_deref_lower_to_addrof_and_load() {
        let ir = lower_src(
            "fn main() { let mut x = 5; let y = &mut x; *y += 1; println!(\"{}\", x); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert!(main.instrs.iter().any(|i| matches!(i, IrInstr::AddrOf { .. })));
        assert!(main.instrs.iter().any(|i| matches!(i, IrInstr::Load { .. })));
        assert!(main.instrs.iter().any(|i| matches!(i, IrInstr::Store { .. })));
    }

    #[test]
    fn unsupported_constructs_fail_with_clear_errors() {
        let err = lower_src("fn main() { let x = 1.5; }").unwrap_err();
        assert!(err.contains("floating-point"), "{err}");
        let err = lower_src("struct P { x: i32 } fn main() { let p = P { x: 1 }; }")
            .unwrap_err();
        assert!(err.contains("struct literal"), "{err}");
        // Phase 5b supports `vec![...]` of i32/bool...
        let ir = lower_src("fn main() { let v = vec![1, 2]; }").unwrap();
        assert!(ir.fns[0]
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::VecNew { .. })));
        // Phase 7 supports `Vec<String>` (dropped element-wise).
        let ir = lower_src("fn main() { let v: Vec<String> = Vec::new(); }").unwrap();
        assert!(ir.fns[0].instrs.iter().any(|i| matches!(
            i,
            IrInstr::Drop {
                kind: DropKind::VecStr,
                ..
            }
        )));
        // ...but not a `Vec<Vec<i32>>`.
        let err =
            lower_src("fn main() { let v: Vec<Vec<i32>> = Vec::new(); }").unwrap_err();
        assert!(err.contains("Vec<Vec"), "{err}");
        // Phase 5a supports `[i32; N]` but not arrays of heap values.
        let err = lower_src("fn main() { let a = [String::from(\"x\")]; }").unwrap_err();
        assert!(err.contains("array element"), "{err}");
        let err =
            lower_src("fn main() { let b = Box::new(String::from(\"x\")); }").unwrap_err();
        assert!(err.contains("Box::new"), "{err}");
        // `for` over a non-range, non-iterable value is rejected.
        let err = lower_src("fn main() { for i in 5 { println!(\"{}\", i); } }").unwrap_err();
        assert!(err.contains("`for` over"), "{err}");
        // Phase 7 supports `Ok(1)` and `?` (see
        // `result_and_option_lower`); a `Vec<Vec<i32>>` return type
        // is still rejected.
        let err = lower_src(
            "fn f() -> Vec<Vec<i32>> { Vec::new() }
             fn main() { let x = 1; }",
        )
        .unwrap_err();
        assert!(err.contains("Vec<Vec"), "{err}");
    }

    #[test]
    fn result_and_option_lower() {
        // Phase 7: constructors, match on them, and `?` lower to
        // enum-box instructions; the `?` emits an early `Return`.
        let ir = lower_src(
            r#"
fn read_num(s: &str) -> Result<i32, String> {
    if s == "" {
        return Err(String::from("empty"));
    }
    return Ok(42);
}
fn run() -> Result<(), String> {
    let n = read_num("42")?;
    let o: Option<i32> = Some(n);
    match o {
        Some(v) => println!("{}", v),
        None => println!("none"),
    }
    match read_num("") {
        Ok(v) => println!("{}", v),
        Err(e) => println!("error: {}", e),
    }
    return Ok(());
}
fn main() {
    match run() {
        Ok(()) => {},
        Err(e) => println!("error: {}", e),
    }
}
"#,
        )
        .unwrap();
        let all: Vec<&IrInstr> = ir
            .fns
            .iter()
            .flat_map(|f| f.instrs.iter())
            .collect();
        assert!(
            all.iter().any(|i| matches!(i, IrInstr::EnumNew { .. })),
            "no EnumNew"
        );
        assert!(
            all.iter().any(|i| matches!(i, IrInstr::EnumTag { .. })),
            "no EnumTag"
        );
        assert!(
            all.iter()
                .any(|i| matches!(i, IrInstr::EnumPayload { .. })),
            "no EnumPayload"
        );
        assert!(
            all.iter()
                .any(|i| matches!(i, IrInstr::Drop { kind: DropKind::Enum, .. })),
            "no enum Drop"
        );
        // `read_num` and `run` both return early via `?`/match, so
        // there is a `Return` with a value in each.
        for f in &ir.fns {
            if f.name == "run" {
                assert!(
                    f.instrs
                        .iter()
                        .any(|i| matches!(i, IrInstr::Return { src: Some(_) })),
                    "run has no valued Return"
                );
            }
        }
        // A `None` payload defaults to `Int` without context, and a
        // `let` annotation wins over the inferred type.
        let ir = lower_src(
            "fn main() { let o: Option<String> = None; match o { Some(s) => println!(\"{}\", s), None => println!(\"none\"), } }",
        )
        .unwrap();
        assert!(ir.fns[0]
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::EnumNew { tag: 0, .. })));
    }

    #[test]
    fn string_index_lowers_to_str_index() {
        let ir = lower_src(
            "fn main() { let s = String::from(\"hi\\n\"); let c = s[0]; println!(\"{}\", c); }",
        )
        .unwrap();
        assert!(ir.fns[0]
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::StrIndex { .. })));
    }

    #[test]
    fn match_on_user_enum_and_heap_main_are_clear_errors() {
        let err = lower_src(
            "enum Shape { Circle(f64), Rect(i32, i32) }\nfn a(s: Shape) -> i32 { match s { Shape::Circle(_) => 1, Shape::Rect(_, _) => 2, } }\nfn main() {}",
        )
        .unwrap_err();
        assert!(err.contains("Shape"), "{err}");
        let err = lower_src("fn main() -> String { String::from(\"x\") }").unwrap_err();
        assert!(err.contains("fn main"), "{err}");
    }

    #[test]
    fn string_from_heap_allocates_and_drops_at_scope_end() {
        let ir = lower_src(
            "fn main() { let s = String::from(\"hi\"); println!(\"{}\", s); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::StrFrom { .. }
        )));
        // The owned String is freed before the function returns.
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Drop { kind: DropKind::String, .. }
        )));
    }

    #[test]
    fn moved_string_is_dropped_once_by_the_new_owner() {
        let ir = lower_src(
            "fn main() { let s = String::from(\"a\"); let t = s; println!(\"{}\", t); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        // Exactly one drop: the new owner `t` at scope end. The moved
        // `s` must not be dropped again.
        let drops = main
            .instrs
            .iter()
            .filter(|i| matches!(i, IrInstr::Drop { .. }))
            .count();
        assert_eq!(drops, 1, "{}", format!("{ir}"));
    }

    #[test]
    fn reassigned_string_frees_the_old_value_first() {
        let ir = lower_src(
            "fn main() { let mut s = String::from(\"a\"); s = String::from(\"b\"); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        // One drop for the overwritten "a", one for "b" at scope end.
        let drops = main
            .instrs
            .iter()
            .filter(|i| matches!(i, IrInstr::Drop { .. }))
            .count();
        assert_eq!(drops, 2, "{}", format!("{ir}"));
    }

    #[test]
    fn box_new_allocates_and_drops() {
        let ir = lower_src(
            "fn main() { let b = Box::new(5); println!(\"{}\", *b); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::BoxNew { .. }
        )));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Drop { kind: DropKind::Box, .. }
        )));
        assert!(main.instrs.iter().any(|i| matches!(i, IrInstr::Load { .. })));
    }

    #[test]
    fn array_literal_and_index_lower_with_bounds_check() {
        let ir = lower_src(
            "fn main() { let a = [10, 20, 30]; println!(\"{}\", a[1]); println!(\"{}\", a.len()); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::IndexAddr { len: 3, .. }
        )));
        // `.len()` is a compile-time constant, not a runtime load.
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::Const { val: 3, .. })));
    }

    #[test]
    fn string_len_reads_the_length_prefix() {
        let ir = lower_src(
            "fn main() { let s = String::from(\"hi\"); println!(\"{}\", s.len()); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::StrLen { .. }
        )));
    }

    #[test]
    fn vec_new_push_len_and_index_lower() {
        let ir = lower_src(
            "fn main() { let mut v = Vec::new(); v.push(1); v.push(2); println!(\"{}\", v.len()); println!(\"{}\", v[1]); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::VecNew { .. }
        )));
        assert_eq!(
            main.instrs
                .iter()
                .filter(|i| matches!(i, IrInstr::VecPush { .. }))
                .count(),
            2
        );
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::VecLen { .. }
        )));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::VecIndexAddr { .. }
        )));
        // The Vec is dropped exactly once, at scope end.
        assert_eq!(
            main.instrs
                .iter()
                .filter(|i| matches!(i, IrInstr::Drop { kind: DropKind::Vec, .. }))
                .count(),
            1,
            "{}",
            format!("{ir}")
        );
    }

    #[test]
    fn moved_vec_is_dropped_once_by_the_new_owner() {
        let ir = lower_src(
            "fn main() { let v = vec![1, 2]; let w = v; println!(\"{}\", w[0]); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        let drops = main
            .instrs
            .iter()
            .filter(|i| matches!(i, IrInstr::Drop { kind: DropKind::Vec, .. }))
            .count();
        assert_eq!(drops, 1, "{}", format!("{ir}"));
    }

    #[test]
    fn slice_from_vec_and_array_lowers() {
        let ir = lower_src(
            "fn sum(s: &[i32]) -> i32 { s[0] }
             fn main() { let v = vec![10, 20]; let s = &v; let t = &v[0..1]; let a = [1, 2]; let b = &a; println!(\"{}\", s.len()); println!(\"{}\", sum(s)); println!(\"{}\", t[0]); println!(\"{}\", b[1]); }",
        )
        .unwrap();
        let main = ir.fns.iter().find(|f| f.name == "main").unwrap();
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::SliceNew { .. }
        )));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::SliceOfArray { .. }
        )));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::SliceLen { .. }
        )));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::SliceIndexAddr { .. }
        )));
        // Each slice box owned by `main` is dropped exactly once
        // (`s` moves into `sum`, whose parameter drops it there).
        assert_eq!(
            main.instrs
                .iter()
                .filter(|i| matches!(i, IrInstr::Drop { kind: DropKind::Slice, .. }))
                .count(),
            2,
            "{}",
            format!("{ir}")
        );
        // `&Vec<T>` as a written type is rejected, not miscompiled.
        let err = lower_src("fn f(v: &Vec<i32>) -> i32 { 0 } fn main() {}").unwrap_err();
        assert!(err.contains("&Vec<T>"), "{err}");
    }

    #[test]
    fn for_over_vec_and_slice_lowers_to_index_loop() {
        let ir = lower_src(
            "fn main() { let v = vec![1, 2]; let mut s = 0; for x in v { s += x; } for y in &v { s += y; } }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::VecIndexAddr { .. }
        )));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::SliceIndexAddr { .. }
        )));
    }

    #[test]
    fn empty_vec_with_bool_annotation_keeps_bool_elements() {
        // `let v: Vec<bool> = vec![];` must index as bool, not int.
        let ir = lower_src(
            "fn main() { let v: Vec<bool> = vec![]; let mut w: Vec<bool> = Vec::new(); w.push(true); println!(\"{}\", w[0]); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        // The bool element prints as a bool (Print Bool), not an int.
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Print { kind: PrintKind::Bool, .. }
        )));
    }

    #[test]
    fn format_placeholder_count_mismatch_errors() {
        let err = lower_src("fn main() { println!(\"{} {}\", 1); }").unwrap_err();
        assert!(err.contains("placeholder"), "{err}");
        let err = lower_src("fn main() { println!(\"{0}\", 1); }").unwrap_err();
        assert!(err.contains("unsupported format placeholder"), "{err}");
    }

    #[test]
    fn string_equality_uses_str_eq() {
        let ir = lower_src(
            "fn main() { let s = \"hi\"; if s == \"hi\" { println!(\"yes\"); } }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Bin { op: IrBinOp::StrEq, .. }
        )));
    }

    #[test]
    fn consts_lower_to_literals() {
        let ir = lower_src("const MAX: i32 = 100; fn main() { println!(\"{}\", MAX); }")
            .unwrap();
        assert!(ir.fns[0]
            .instrs
            .contains(&IrInstr::Const { dest: 0, val: 100 }));
    }

    #[test]
    fn ir_prints_readably() {
        let ir = lower_src("fn main() -> i32 { 42 }").unwrap();
        let text = format!("{ir}");
        assert!(text.contains("fn main() -> int:"));
        assert!(text.contains("t0 = 42"));
        assert!(text.contains("return t0"));
    }
}
