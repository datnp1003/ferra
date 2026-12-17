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
    /// v1.1 (floats): a 64-bit floating-point value, stored as f64
    /// bits in one stack slot. `f32` and `f64` share this
    /// representation: an `f32` literal parses as the f64 of its
    /// decimal text (NOT pre-rounded to single precision), all
    /// arithmetic is f64, and only an explicit `as f32` rounds
    /// (see `IrInstr::FloatToFloat`). `f32` is therefore a distinct
    /// type for signatures/annotations but has f64 precision and
    /// f64 printing in v1.1 — see docs/SPEC.md.
    Float,
    Ptr(Box<IrTy>),
    /// v3.1.0: a raw pointer `*const T` / `*mut T` — a single
    /// 64-bit slot like `Ptr`, but carrying the pointee's byte
    /// size so `offset` / volatile / deref widths are known at
    /// codegen (all plain integers share `IrTy::Int`, so the
    /// size cannot be recovered from the inner type alone).
    RawPtr {
        inner: Box<IrTy>,
        size: usize,
        /// Whether the pointee is a signed integer type (for
        /// sign- vs zero-extension on narrow loads).
        signed: bool,
    },
    /// Heap pointer to one `T` (Phase 5a: `T` is `i32`/`bool` only).
    Box(Box<IrTy>),
    /// Stack array: `len` consecutive 8-byte slots, first element in
    /// the base temp (Phase 5a: elements are `i32`/`bool` only).
    Array(Box<IrTy>, usize),
    /// Heap `Vec<T>` (Phase 5b: `T` is `i32`/`bool` only).
    Vec(Box<IrTy>),
    /// B0c (G-10): a `HashMap<String, V>` (G-10) — a single 64-bit
    /// slot holding a pointer to a heap box `[tag:8][buckets:8]`
    /// `[keys:8][vals:8][next:8][live:8][len:8][cap:8]` (see
    /// `FnLower::map_new` for the layout). The box is allocated by
    /// `EnumNewMulti` (tag 0, seven payloads) and freed by
    /// `emit_drop_value`, which drops the four internal `Vec`s
    /// first. Buckets are `Vec<i32>` head indices (+1, 0 = empty)
    /// into the parallel `keys: Vec<String>` / `vals: Vec<V>` /
    /// `next: Vec<i32>` (next entry +1, 0 = end) / `live:
    /// Vec<bool>` (tombstones stay chained but are skipped).
    /// `len` counts live entries; `cap` is the bucket count, always
    /// a power of two (starts at 16, doubles at load factor 3/4).
    /// Keys hash with FNV-1a over their bytes (see `map_hash`).
    Map(Box<IrTy>),
    /// Heap slice `&[T]` (Phase 5b: `T` is `i32`/`bool` only).
    Slice(Box<IrTy>),
    /// v1.2: a `Mutex<T>` handle — a single 64-bit slot holding a
    /// pointer to a heap box `[lock:8][value:8]`. `Copy`: copying
    /// the handle shares the box; dropping it never frees the box.
    Mutex(Box<IrTy>),
    /// v1.2: a `MutexGuard<T>` — a single 64-bit slot holding the
    /// mutex box pointer while the lock is held. Dropping it
    /// unlocks the mutex (`DropKind::MutexGuard`).
    Guard(Box<IrTy>),
    /// v1.2: a `JoinHandle<T>` — a single 64-bit slot holding a
    /// pointer to a heap box `[child_tid:8][stack_ptr:8][result:8]`.
    /// Dropping it without joining detaches the thread (the box
    /// and the stack leak).
    Handle(Box<IrTy>),
    /// v1.3: a `Sender<T>` — a single 64-bit slot holding a
    /// pointer to the channel box (§5.1 of docs/design/V1.3.md). `Move` +
    /// explicit `.clone()`; dropping it decrements the box's
    /// sender count (`DropKind::Sender`).
    Sender(Box<IrTy>),
    /// v1.3: a `Receiver<T>` — a single 64-bit slot holding a
    /// pointer to the channel box. `Move`, never cloned; dropping
    /// it sets the box's `closed` flag (`DropKind::Receiver`).
    Receiver(Box<IrTy>),
    /// v3.2: an `AtomicBool` — a single 64-bit slot holding a
    /// pointer to a heap box `[value:8]` (0/1). `Copy` like a
    /// `Mutex` handle; dropping it never frees the box.
    AtomicBool,
    /// v3.2: an `AtomicI32` — like `AtomicBool`, holding an `i32`.
    AtomicI32,
    /// v3.2: an `AtomicUsize` — like `AtomicBool`, holding an
    /// `i64` (Ferra has no `usize` type; this is the 64-bit
    /// atomic slot).
    AtomicUsize,
    /// `std::net` (docs/design/NET.md §1.3): a `TcpListener` — a single
    /// 64-bit slot holding a pointer to a heap box `[fd:8]`.
    /// `Move`; dropping it closes the listen fd
    /// (`DropKind::NetSocket`).
    TcpListener,
    /// `std::net` (docs/design/NET.md §1.3): a `TcpStream` — a single
    /// 64-bit slot holding a pointer to a heap box `[fd:8]`.
    /// `Move`; dropping it closes the fd (`DropKind::NetSocket`).
    TcpStream,
    /// `std::net` (docs/design/NET.md §1.3): a `UdpSocket` — a single
    /// 64-bit slot holding a pointer to a heap box `[fd:8]`.
    /// `Move`; dropping it closes the fd (`DropKind::NetSocket`).
    UdpSocket,
    /// v4.0: a `Condvar` — a single 64-bit slot holding a pointer
    /// to a heap box `[seq:8]` (the futex generation counter,
    /// docs/design/V4.0.md §6/§8.4). `Copy` like a `Mutex` handle;
    /// dropping it never frees the box.
    Condvar,
    /// v4.8: a builtin SIMD vector (`f32x4`/`f64x2`/`i32x4`/
    /// `i64x2`) — two consecutive 64-bit slots, 16 bytes, lane 0
    /// at the lowest address (the second slot), so the pair is
    /// exactly an SSE register image (docs/design/V4.8.md §1).
    /// `Copy`, never dropped.
    Simd(SimdKind),
    /// v4.0: a `dyn Trait` trait object — a single 64-bit slot
    /// holding a pointer to a heap box `[vtable:8][data:8]`
    /// (docs/design/V4.0.md §2/§8.2). The string is the trait's
    /// name. `Move`, never `Send` (v4.0), dropped via the vtable's
    /// drop slot (`DropKind::Dyn`).
    Dyn(String),
    /// v4.0: a `Future<T>` — a single 64-bit slot holding a
    /// pointer to a thread-handle box (the `JoinHandle` layout:
    /// `[child_tid:8][stack_ptr:8][result:8]`), produced by calling
    /// an `async fn` (docs/design/V4.0.md §1/§8.1). `Move`;
    /// dropping it without awaiting detaches the task (the
    /// `JoinHandle` drop rule).
    Future(Box<IrTy>),
    Unit,
    /// Heap box `[tag:8][payload:8]` (Phase 7): `None` = tag 0,
    /// `Some` = tag 1. The payload slot is unused for `None`.
    Option(Box<IrTy>),
    /// Heap box `[tag:8][payload:8]` (Phase 7): `Ok` = tag 0,
    /// `Err` = tag 1.
    Result(Box<IrTy>, Box<IrTy>),
    /// B0a: a struct value — `fields.len()` flattened 64-bit slots
    /// in declaration order, nested structs/tuples/arrays flattened
    /// in place (see the B0a ABI note in docs/self-hosting/BOOTSTRAP.md). `name` is
    /// the struct's name and `args` its concrete type arguments
    /// (empty for a non-generic struct), so a generic instantiation
    /// such as `Pair<i32>` round-trips back to an AST type.
    Struct {
        name: String,
        args: Vec<IrTy>,
        fields: Vec<IrTy>,
    },
    /// B0a: a tuple value — flattened slots like a struct, in
    /// element order. A 0-element tuple is `IrTy::Unit`, never this.
    Tuple(Vec<IrTy>),
    /// B0a: a user-enum value — a single 64-bit slot holding a
    /// pointer to a heap box `[tag:8][payload slots...]`, where the
    /// tag is the variant's index in declaration order (0-based)
    /// and the payload is the variant's fields flattened in order;
    /// the box has `1 + max_payload_slots` slots. `variants` lists
    /// every variant's field types in declaration order, so dropping
    /// and matching can find the live payload's layout from the
    /// type alone.
    Enum {
        name: String,
        variants: Vec<Vec<IrTy>>,
    },
    /// v4.11: a closure / function value `fn(P...) -> R` — a
    /// single 64-bit slot holding a pointer to a heap environment
    /// box `[code_ptr:8][drop_ptr:8][capture0:8]...`
    /// (docs/design/V4.11.md §5). `code_ptr` is the generated
    /// `__closure_<id>(env, params...)` (or a `__fnwrap_<name>`
    /// wrapper for a bare function coerced to this type);
    /// `drop_ptr` drops the move captures and frees the box.
    /// `Move`, never `Send`/`Sync` (v4.11), dropped via
    /// `DropKind::Closure`.
    Fn(Vec<IrTy>, Box<IrTy>),
}

/// v4.8 (docs/design/V4.8.md §1/§6): the four builtin 128-bit
/// SIMD vector kinds. Flat enum on purpose: stage 2 mirrors this
/// in the Ferra-written compiler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdKind {
    F32x4,
    F64x2,
    I32x4,
    I64x2,
}

impl SimdKind {
    pub fn name(&self) -> &'static str {
        match self {
            SimdKind::F32x4 => "f32x4",
            SimdKind::F64x2 => "f64x2",
            SimdKind::I32x4 => "i32x4",
            SimdKind::I64x2 => "i64x2",
        }
    }

    pub fn from_name(name: &str) -> Option<SimdKind> {
        match name {
            "f32x4" => Some(SimdKind::F32x4),
            "f64x2" => Some(SimdKind::F64x2),
            "i32x4" => Some(SimdKind::I32x4),
            "i64x2" => Some(SimdKind::I64x2),
            _ => None,
        }
    }

    pub fn lanes(&self) -> usize {
        match self {
            SimdKind::F32x4 | SimdKind::I32x4 => 4,
            SimdKind::F64x2 | SimdKind::I64x2 => 2,
        }
    }

    /// Lane byte width (4 for f32/i32 lanes, 8 for f64/i64).
    pub fn lane_bytes(&self) -> usize {
        match self {
            SimdKind::F32x4 | SimdKind::I32x4 => 4,
            SimdKind::F64x2 | SimdKind::I64x2 => 8,
        }
    }

    pub fn is_float(&self) -> bool {
        matches!(self, SimdKind::F32x4 | SimdKind::F64x2)
    }

    /// The scalar lane type in the IR.
    pub fn lane_ir_ty(&self) -> IrTy {
        if self.is_float() {
            IrTy::Float
        } else {
            IrTy::Int
        }
    }
}

/// v4.8 (docs/design/V4.8.md §6): one SIMD operation. Operand
/// meaning by op is documented on `IrInstr::Simd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdOp {
    Add,
    Sub,
    Mul,
    Div,
    Neg,
    BitAnd,
    BitOr,
    BitXor,
    CmpEq,
    CmpNe,
    CmpLt,
    CmpLe,
    CmpGt,
    CmpGe,
    Splat,
    Extract,
    Insert,
    ReduceAdd,
    Any,
    All,
    Select,
    Load,
    Store,
}

impl fmt::Display for IrTy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // All Ferra integers share one 64-bit slot representation.
            IrTy::Int => write!(f, "int"),
            IrTy::Bool => write!(f, "bool"),
            IrTy::Float => write!(f, "f64"),
            IrTy::Str => write!(f, "&str"),
            IrTy::String => write!(f, "String"),
            IrTy::Ptr(inner) => write!(f, "&{inner}"),
            IrTy::RawPtr { inner, size, .. } => {
                write!(f, "*raw({inner}, {size})")
            }
            IrTy::Box(inner) => write!(f, "Box<{inner}>"),
            IrTy::Array(inner, n) => write!(f, "[{inner}; {n}]"),
            IrTy::Vec(inner) => write!(f, "Vec<{inner}>"),
            IrTy::Map(inner) => write!(f, "HashMap<String, {inner}>"),
            IrTy::Slice(inner) => write!(f, "&[{inner}]"),
            IrTy::Mutex(inner) => write!(f, "Mutex<{inner}>"),
            IrTy::Guard(inner) => write!(f, "MutexGuard<{inner}>"),
            IrTy::Handle(inner) => write!(f, "JoinHandle<{inner}>"),
            IrTy::Dyn(name) => write!(f, "dyn {name}"),
            IrTy::Future(inner) => write!(f, "Future<{inner}>"),
            IrTy::Sender(inner) => write!(f, "Sender<{inner}>"),
            IrTy::Receiver(inner) => write!(f, "Receiver<{inner}>"),
            IrTy::AtomicBool => write!(f, "AtomicBool"),
            IrTy::AtomicI32 => write!(f, "AtomicI32"),
            IrTy::AtomicUsize => write!(f, "AtomicUsize"),
            IrTy::TcpListener => write!(f, "TcpListener"),
            IrTy::TcpStream => write!(f, "TcpStream"),
            IrTy::UdpSocket => write!(f, "UdpSocket"),
            IrTy::Condvar => write!(f, "Condvar"),
            IrTy::Simd(kind) => write!(f, "{}", kind.name()),
            IrTy::Unit => write!(f, "()"),
            IrTy::Option(inner) => write!(f, "Option<{inner}>"),
            IrTy::Result(ok, err) => write!(f, "Result<{ok}, {err}>"),
            IrTy::Struct { name, args, .. } => {
                if args.is_empty() {
                    write!(f, "{name}")
                } else {
                    let parts: Vec<String> =
                        args.iter().map(|a| format!("{a}")).collect();
                    write!(f, "{}<{}>", name, parts.join(", "))
                }
            }
            IrTy::Tuple(elems) => {
                let parts: Vec<String> =
                    elems.iter().map(|e| format!("{e}")).collect();
                write!(f, "({})", parts.join(", "))
            }
            IrTy::Enum { name, .. } => write!(f, "{name}"),
            IrTy::Fn(params, ret) => {
                let parts: Vec<String> =
                    params.iter().map(|p| format!("{p}")).collect();
                if **ret == IrTy::Unit {
                    write!(f, "fn({})", parts.join(", "))
                } else {
                    write!(f, "fn({}) -> {ret}", parts.join(", "))
                }
            }
        }
    }
}

/// B0a: number of consecutive 64-bit stack slots a value of this
/// type occupies. Every scalar type is 1; arrays, structs and
/// tuples flatten their elements/fields; enums are a single heap
/// pointer regardless of payload size.
pub fn slot_count(ty: &IrTy) -> usize {
    match ty {
        IrTy::Array(elem, n) => slot_count(elem) * n,
        IrTy::Struct { fields, .. } => fields.iter().map(slot_count).sum(),
        IrTy::Tuple(elems) => elems.iter().map(slot_count).sum(),
        // v4.8: a SIMD vector is two slots (16 bytes).
        IrTy::Simd(_) => 2,
        _ => 1,
    }
}

/// v3.1.0: whether an AST integer type is signed (for
/// sign-extension on narrow raw-pointer loads).
fn ast_int_is_signed(t: &Type) -> bool {
    matches!(
        t,
        Type::Named(name, args)
            if args.is_empty()
                && matches!(
                    name.as_str(),
                    "i8" | "i16" | "i32" | "i64" | "isize"
                )
    )
}

/// v3.1.0: byte size of one element of a raw pointer to this IR
/// type (scalar `Int` counts as 8 — the true width is only known
/// from the AST type, see `raw_ptr_elem_size`).
fn raw_ptr_elem_size_ast(ir_ty: &IrTy) -> usize {
    ir_ty_byte_size(ir_ty)
}

/// v3.1.0: byte size of one element of a raw pointer to this type.
/// Scalar integers/floats/`bool`/`char` use their true width
/// (a `*mut u8` advances 1 byte per `offset(1)`); composites use
/// the IR slot layout (8 bytes per slot).
fn raw_ptr_elem_size(ir_ty: &IrTy, ast_ty: &Type) -> usize {
    if let Type::Named(name, args) = ast_ty {
        if args.is_empty() {
            return match name.as_str() {
                "i8" | "u8" | "bool" | "char" => 1,
                "i16" | "u16" => 2,
                "i32" | "u32" | "f32" => 4,
                "i64" | "u64" | "isize" | "usize" | "f64" => 8,
                _ => ir_ty_byte_size(ir_ty),
            };
        }
    }
    ir_ty_byte_size(ir_ty)
}

/// v3.1.0: one `asm!` operand after lowering (a temp holding the
/// value, or the address of the place, plus a constant value).
#[derive(Debug, Clone, PartialEq)]
pub struct AsmIrOperand {
    pub kind: AsmIrOpKind,
    /// The register name for a named operand (`Some("rax")`),
    /// or `None` for a compiler-chosen `reg` operand.
    pub reg: Option<String>,
    /// For `in`: the temp holding the value. For `out`/`inout`:
    /// the temp holding the *address* of the place. Unused for
    /// `const` (see `const_val`).
    pub temp: Temp,
    /// For `const`: the integer constant value.
    pub const_val: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsmIrOpKind {
    In,
    Out,
    InOut,
    Const,
}

/// v3.1.0: byte size of a value of this IR type, for raw-pointer
/// element sizes (`offset` scaling, volatile widths, struct
/// deref copies). Scalars and pointers are 8 bytes in the slot
/// model; composites sum their parts.
pub fn ir_ty_byte_size(ty: &IrTy) -> usize {
    match ty {
        IrTy::Unit => 0,
        IrTy::Array(elem, n) => ir_ty_byte_size(elem) * n,
        IrTy::Struct { fields, .. } => fields.iter().map(ir_ty_byte_size).sum(),
        IrTy::Tuple(elems) => elems.iter().map(ir_ty_byte_size).sum(),
        IrTy::Simd(_) => 16,
        _ => 8,
    }
}

/// B0a: slot offset of each field/element of a composite type, in
/// order (field `i` starts at `offsets[i]`). For a struct the
/// offsets follow declaration order; nested composites flatten.
pub fn field_offsets(fields: &[IrTy]) -> Vec<usize> {
    let mut offsets = Vec::with_capacity(fields.len());
    let mut off = 0;
    for f in fields {
        offsets.push(off);
        off += slot_count(f);
    }
    offsets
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
    /// v1.1 (floats): f64 arithmetic / comparisons. NaN handling is
    /// in the emitters: comparisons are false when unordered (true
    /// for `!=`), per IEEE 754.
    FAdd,
    FSub,
    FMul,
    FDiv,
    FEq,
    FNe,
    FLt,
    FLe,
    FGt,
    FGe,
    /// v1.1 (DOGFOOD item 2): lexicographic string comparison —
    /// `-1` if the left string sorts before the right, `0` if
    /// equal, `1` if after (byte-wise, shorter-is-less on a common
    /// prefix). `lower_binary` compares the result against `0` to
    /// implement `<` / `<=` / `>` / `>=`.
    StrCmp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrUnOp {
    Neg,
    NotBool,
    NotInt,
    /// v1.1 (floats): negate an f64 (flip the sign bit, so `-0.0`
    /// is -0.0, not +0.0 as `0.0 - x` would give).
    NegFloat,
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
    /// v1.2: a `MutexGuard<T>`: unlock the mutex whose box pointer
    /// is in `src` (store 0 to its lock word). The box itself is
    /// never freed here — the `Mutex<T>` handle owns it, and a
    /// `Mutex` drop never frees it either (see `IrTy::Mutex`).
    MutexGuard,
    /// v1.3: a `Sender<T>`: decrement the channel box's sender
    /// count, waking a blocked receiver when the last sender
    /// drops; free the box when it also observes `closed == 1`
    /// (`ferra_channel_sender_drop`, null-safe).
    Sender,
    /// v1.3: a `Receiver<T>`: set the channel box's `closed`
    /// flag and wake all blocked senders; free the box when it
    /// also observes `senders == 0`
    /// (`ferra_channel_receiver_drop`, null-safe).
    Receiver,
    /// `std::net` (docs/design/NET.md §1.3): a socket handle (`TcpListener` /
    /// `TcpStream` / `UdpSocket`): close the fd in the box
    /// (`ferra_net_close`, null-safe; the box itself is never
    /// freed, like a `Mutex` box).
    NetSocket,
    /// v4.0: a `dyn Trait` trait object: call the drop function in
    /// the vtable's first slot with the data pointer (`box + 8`),
    /// then free the `[vtable, data]` box (`DropKind::Dyn` —
    /// implemented by the emitters, which know the vtable layout).
    /// Null-safe, like the other handle drops.
    Dyn,
    /// v4.11: a closure environment box: call the drop function
    /// in slot 1 with the box pointer (it drops the move
    /// captures and frees the box — docs/design/V4.11.md §5).
    /// Null-safe, like the other handle drops.
    Closure,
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
    /// v1.1 (floats): dest = the f64 bit pattern `bits` (a float
    /// literal). The bits are moved as an integer — no rodata pool
    /// is needed.
    FloatConst { dest: Temp, bits: u64 },
    /// v1.1 (floats): dest = src converted from i64 to f64
    /// (`cvtsi2sd`).
    IntToFloat { dest: Temp, src: Temp },
    /// v1.1 (floats): dest = src converted from f64 to i64,
    /// truncating toward zero (`cvttsd2si`).
    FloatToInt { dest: Temp, src: Temp },
    /// v1.1 (floats): dest = src rounded to f32 and widened back
    /// to f64 (`cvtsd2ss` + `cvtss2sd`) — the `as f32` cast.
    FloatToFloat { dest: Temp, src: Temp },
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
    /// B0a: dest = *(base + offset) — a 64-bit load at a constant
    /// byte offset from a pointer temp. Used to read a struct field
    /// out of a by-pointer parameter / return slot, and an enum
    /// payload field out of its heap box.
    LoadOff { dest: Temp, base: Temp, offset: i64 },
    /// B0a: *(base + offset) = src — a 64-bit store at a constant
    /// byte offset from a pointer temp. Used to write a struct field
    /// through a pointer, and a struct return value through the
    /// hidden out-pointer (see the B0a ABI note in docs/self-hosting/BOOTSTRAP.md).
    StoreOff { base: Temp, offset: i64, src: Temp },
    /// dest = address of src's stack slot.
    AddrOf { dest: Temp, src: Temp },
    /// dest = address of the function `name` (v1.2:
    /// `std::thread::spawn` passes a thread function's address to
    /// the `clone` trampoline).
    FnAddr { dest: Temp, name: String },
    /// v4.0: dest = address of the vtable for the (`trait_name`,
    /// `concrete`) pair — the `__vtable_{Trait}_{mangle}` symbol
    /// the emitters emit from `IrProgram::dyn_vtables` (§8.2).
    /// Used by `coerce_to_dyn` when boxing a value as `dyn Trait`.
    VTableAddr {
        dest: Temp,
        trait_name: String,
        concrete: Type,
    },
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
    /// B0a: dest = a new user-enum box `[tag:8][payload slots...]`
    /// with `payloads.len()` payload slots (`tag` is the variant
    /// index in declaration order). Unlike `EnumNew` (exactly one
    /// payload slot, for `Option`/`Result`), this allocates
    /// `8 * (1 + payloads.len())` bytes, so multi-field variants
    /// (e.g. `Rect(Point, Point)`) fit.
    EnumNewMulti {
        dest: Temp,
        tag: i64,
        payloads: Vec<Temp>,
    },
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
    /// v4.0: an indirect call through a function pointer held in
    /// a temp — `dest = (*fn_ptr)(args)`. Used for `dyn Trait`
    /// method dispatch: the pointer is loaded out of the vtable
    /// (see `try_lower_dyn_call`). The emitters lower it as an
    /// indirect call (`call *%reg` / `blr`).
    DynCall {
        dest: Option<Temp>,
        fn_ptr: Temp,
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
    /// v3.1.0: dest = a `size`-byte load through `addr`, with
    /// sign-extension when `signed` (narrow raw-pointer deref /
    /// `p.read()`). `size` is 1, 2, 4 or 8.
    LoadSized {
        dest: Temp,
        addr: Temp,
        size: u8,
        signed: bool,
    },
    /// v3.1.0: a `size`-byte store of `src` through `addr`
    /// (narrow raw-pointer store / `p.write(v)`).
    StoreSized {
        addr: Temp,
        src: Temp,
        size: u8,
    },
    /// v3.1.0: dest = a volatile `size`-byte load through `src`
    /// (see docs/design/V3.1.md §4.2: emitted exactly once, never folded).
    VolatileLoad {
        dest: Temp,
        src: Temp,
        size: u8,
        signed: bool,
    },
    /// v3.1.0: a volatile `size`-byte store of `val` through `src`.
    VolatileStore {
        src: Temp,
        val: Temp,
        size: u8,
    },
    /// v4.8 (docs/design/V4.8.md §6): one SIMD operation on
    /// two-slot vector temps. Operand meaning by `op`:
    /// binary/`cmp_*`: dest = a op b (vectors); `Neg`: dest = -a;
    /// `Splat`: dest = broadcast scalar a; `Extract`: dest
    /// (scalar) = lane b of a; `Insert`: dest = a with lane b
    /// replaced by scalar c; `ReduceAdd`/`Any`/`All`: dest
    /// (scalar) from a; `Select`: dest = a ? b : c; `Load`: dest
    /// = lanes gathered from data pointer a at element offset b;
    /// `Store`: lanes of a scattered to data pointer b at element
    /// offset c (dest unused). Unused operands are 0. Bounds for
    /// extract/insert/load/store are checked in lowering.
    Simd {
        dest: Temp,
        op: SimdOp,
        kind: SimdKind,
        a: Temp,
        b: Temp,
        c: Temp,
    },
    /// v3.1.0: an inline-asm block (see docs/design/V3.1.md §5). The emitters
    /// substitute `{n}` placeholders with the operand registers
    /// (direct emitter: whitelist encoder; `--emit-asm`:
    /// passthrough to GNU `as`).
    Asm {
        template: String,
        operands: Vec<AsmIrOperand>,
        options: Vec<String>,
    },
}

impl fmt::Display for IrInstr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IrInstr::Const { dest, val } => write!(f, "t{dest} = {val}"),
            IrInstr::FloatConst { dest, bits } => {
                write!(f, "t{dest} = f64(0x{bits:x})")
            }
            IrInstr::IntToFloat { dest, src } => {
                write!(f, "t{dest} = t{src} as f64")
            }
            IrInstr::FloatToInt { dest, src } => {
                write!(f, "t{dest} = t{src} as i64")
            }
            IrInstr::FloatToFloat { dest, src } => {
                write!(f, "t{dest} = t{src} as f32")
            }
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
                    IrUnOp::NegFloat => "-(f64)",
                };
                write!(f, "t{dest} = {s}t{src}")
            }
            IrInstr::Load { dest, addr } => write!(f, "t{dest} = *t{addr}"),
            IrInstr::Store { addr, src } => write!(f, "*t{addr} = t{src}"),
            IrInstr::LoadOff { dest, base, offset } => {
                write!(f, "t{dest} = *(t{base} + {offset})")
            }
            IrInstr::StoreOff { base, offset, src } => {
                write!(f, "*(t{base} + {offset}) = t{src}")
            }
            IrInstr::AddrOf { dest, src } => write!(f, "t{dest} = &t{src}"),
            IrInstr::FnAddr { dest, name } => {
                write!(f, "t{dest} = fnaddr {name}")
            }
            IrInstr::VTableAddr {
                dest,
                trait_name,
                concrete,
            } => {
                write!(
                    f,
                    "t{dest} = vtable {trait_name} for {}",
                    crate::ast::type_mangle(concrete)
                )
            }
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
            IrInstr::EnumNewMulti {
                dest,
                tag,
                payloads,
            } => {
                let p: Vec<String> =
                    payloads.iter().map(|t| format!("t{t}")).collect();
                write!(f, "t{dest} = enum_new_multi(tag {tag}, {})", p.join(", "))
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
                    DropKind::MutexGuard => "MutexGuard",
                    DropKind::Sender => "Sender",
                    DropKind::Receiver => "Receiver",
                    DropKind::NetSocket => "NetSocket",
                    DropKind::Dyn => "dyn",
                    DropKind::Closure => "closure",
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
            IrInstr::DynCall {
                dest,
                fn_ptr,
                args,
            } => {
                let a: Vec<String> = args.iter().map(|t| format!("t{t}")).collect();
                match dest {
                    Some(d) => {
                        write!(f, "t{d} = call *t{fn_ptr}({})", a.join(", "))
                    }
                    None => write!(f, "call *t{fn_ptr}({})", a.join(", ")),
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
            IrInstr::LoadSized {
                dest,
                addr,
                size,
                signed,
            } => write!(
                f,
                "t{dest} = *t{addr} (sized {size}, signed {signed})"
            ),
            IrInstr::StoreSized { addr, src, size } => {
                write!(f, "*t{addr} = t{src} (sized {size})")
            }
            IrInstr::VolatileLoad {
                dest,
                src,
                size,
                signed,
            } => write!(
                f,
                "t{dest} = volatile_load t{src} (size {size}, signed {signed})"
            ),
            IrInstr::VolatileStore { src, val, size } => {
                write!(f, "volatile_store t{src} = t{val} (size {size})")
            }
            IrInstr::Simd {
                dest,
                op,
                kind,
                a,
                b,
                c,
            } => write!(
                f,
                "t{dest} = simd {op:?} {} t{a} t{b} t{c}",
                kind.name()
            ),
            IrInstr::Asm {
                template,
                operands,
                options,
            } => write!(
                f,
                "asm! {:?} ({} operands, options {:?})",
                template,
                operands.len(),
                options
            ),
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
        IrBinOp::FAdd => "+ (f64)",
        IrBinOp::FSub => "- (f64)",
        IrBinOp::FMul => "* (f64)",
        IrBinOp::FDiv => "/ (f64)",
        IrBinOp::FEq => "== (f64)",
        IrBinOp::FNe => "!= (f64)",
        IrBinOp::FLt => "< (f64)",
        IrBinOp::FLe => "<= (f64)",
        IrBinOp::FGt => "> (f64)",
        IrBinOp::FGe => ">= (f64)",
        IrBinOp::StrCmp => "cmp (str)",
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
    /// For a struct/tuple parameter this is the base temp of its
    /// multi-slot local; the incoming argument is a pointer to the
    /// caller's slots, copied in by the function's first
    /// instructions (see the B0a ABI note in docs/self-hosting/BOOTSTRAP.md).
    pub param_temps: Vec<Temp>,
    /// B0a: when the function returns a struct/tuple, the temp
    /// holding the hidden out-pointer — passed by the caller as an
    /// extra last argument, pointing at the caller's result slots.
    /// `None` for every other return type.
    pub ret_ptr_temp: Option<Temp>,
    pub ret: IrTy,
    pub instrs: Vec<IrInstr>,
    pub ntemps: u32,
    /// Register allocation (elf.rs): `(base, n)` runs of consecutive temps
    /// reserved by `fresh_temps` (arrays, structs, tuples); they are
    /// addressed through pointers, so the emitter keeps them in memory.
    pub multi: Vec<(Temp, u32)>,
}

impl fmt::Display for IrFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let params: Vec<String> = self
            .params
            .iter()
            .zip(self.param_temps.iter())
            .map(|((n, t), tmp)| format!("{n}: {t} in t{tmp}"))
            .collect();
        match self.ret_ptr_temp {
            Some(t) => writeln!(
                f,
                "fn {}({}) -> {} (ret_ptr in t{}):",
                self.name,
                params.join(", "),
                self.ret,
                t
            )?,
            None => writeln!(
                f,
                "fn {}({}) -> {}:",
                self.name,
                params.join(", "),
                self.ret
            )?,
        }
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
    /// v4.0: the vtables to emit, one per (trait, concrete type)
    /// pair actually used as a `dyn` value: (trait name, concrete
    /// type, receiver kind, function names in vtable order — the
    /// drop function first, then the trait's methods in
    /// declaration order). The vtable symbol is
    /// `__vtable_{Trait}_{mangle}` (§8.2). The receiver kind is
    /// the word at vtable slot 0: 0 means a dyn call passes the
    /// address of the data slot (`box + 8`) as the `&self` /
    /// `&mut self` receiver; 1 means it passes the loaded data
    /// value — the `String` case only, whose `&String` IS the
    /// buffer pointer itself (see `lower_ref`).
    pub dyn_vtables: Vec<(String, Type, i64, Vec<String>)>,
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

/// A codegen (IR lowering) failure, with the source location of the
/// construct that could not be lowered, when it is known (B0c,
/// G-35). `line == 0` means the location is unknown — e.g. a missing
/// `fn main`, or a `const` initializer (`ConstItem` carries no line).
/// The location comes from the enclosing statement's line (every
/// `Stmt` carries one) or the enclosing function's line for
/// signature-level rejections; expressions themselves carry no line,
/// so a rejection inside a nested expression reports its statement's
/// line. The CLI renders this as
/// `error: codegen: <message> at <file>:<line>:<col>`, like the
/// type checker and borrow checker already do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrError {
    pub message: String,
    pub line: usize,
    pub col: usize,
}

impl IrError {
    fn new(message: String, line: usize, col: usize) -> Self {
        IrError { message, line, col }
    }

    fn unlocated(message: String) -> Self {
        IrError {
            message,
            line: 0,
            col: 0,
        }
    }
}

impl fmt::Display for IrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

/// Lower a typechecked program to IR. Fails with a clear message for
/// any construct codegen v0.1 does not support (the program still
/// typechecked — this is a codegen limitation, not a type error).
pub fn lower(prog: &Program) -> Result<IrProgram, IrError> {
    lower_with_opts(prog, LowerOpts::default())
}

/// v3.1.0 options for lowering.
#[derive(Debug, Clone, Copy, Default)]
pub struct LowerOpts {
    /// `--target freestanding-x86_64`: `kernel_main` is a valid
    /// entry point and `main() -> i32` is rejected.
    pub freestanding: bool,
}

/// v3.1.0: lowering with options (freestanding entry rules).
pub fn lower_with_opts(
    prog: &Program,
    opts: LowerOpts,
) -> Result<IrProgram, IrError> {
    // Phase 8: expand `impl`/`trait` items first (idempotent — the
    // CLI already expanded once in `parse_and_check`).
    let prog = crate::expand::expand_program(prog)
        .map_err(|e| IrError::new(e.message, e.line, e.col))?;
    let prog = &prog;
    // B0a: collect the user-defined types first — signatures below
    // resolve struct/enum parameter and return types through them.
    let mut builder = FnLower::new_opts(HashMap::new(), opts.freestanding);
    builder.collect_type_defs(prog);
    builder.collect_traits(prog);
    // v4.0: `async fn` declarations and the type checker's
    // `impl Trait` resolutions travel with the program (see
    // `Program::async_fns` / `Program::impl_trait_concrete`).
    builder.async_fns = prog
        .async_fns
        .iter()
        .map(|a| (a.name.clone(), a.clone()))
        .collect();
    builder.impl_trait_concrete = prog.impl_trait_concrete.clone();
    // v4.11: the type checker's closure records travel with
    // the program (`Program::closures`).
    builder.closures = prog
        .closures
        .iter()
        .map(|c| (c.id, c.clone()))
        .collect();
    // Function signatures first (needed for calls). Generic
    // functions get no signature here: each call site instantiates
    // one concrete copy (see `lower_generic_call`).
    let mut sigs: HashMap<String, FnSig> = HashMap::new();
    let mut generic_fns: HashMap<String, FnItem> = HashMap::new();
    for item in &prog.items {
        if let Item::Fn(f) = item {
            if !f.type_params.is_empty() {
                if f.name == "main" {
                    return Err(IrError::unlocated(
                        "`fn main` cannot be generic".to_string(),
                    ));
                }
                generic_fns.insert(f.name.clone(), f.clone());
                continue;
            }
            let mut params = Vec::new();
            for p in &f.params {
                let ty = resolve_ty(&p.ty, &mut builder.tables)
                    .map_err(|m| IrError::new(m, f.line, f.col))?;
                params.push((p.name.clone(), ty));
            }
            // v4.0: an `impl Trait` return type resolves to the
            // concrete type the type checker recorded for this
            // function (the callers see only the trait, but
            // codegen uses the concrete type — §8.5).
            let ret = match &f.ret {
                Some(Type::ImplTrait(tr)) => {
                    match prog.impl_trait_concrete.get(&f.name) {
                        Some(concrete) => resolve_ty(concrete, &mut builder.tables)
                            .map_err(|m| IrError::new(m, f.line, f.col))?,
                        None => {
                            return Err(IrError::new(
                                format!(
                                    "internal error: `fn {}` returns `impl {tr}` but the type checker recorded no concrete type for it",
                                    f.name
                                ),
                                f.line,
                                f.col,
                            ));
                        }
                    }
                }
                Some(t) => resolve_ty(t, &mut builder.tables)
                    .map_err(|m| IrError::new(m, f.line, f.col))?,
                None => IrTy::Unit,
            };
            sigs.insert(f.name.clone(), FnSig { params, ret });
        }
    }
    if !sigs.contains_key("main") && !generic_fns.contains_key("main") {
        if opts.freestanding
            && (sigs.contains_key("kernel_main")
                || generic_fns.contains_key("kernel_main"))
        {
            // `kernel_main` is the freestanding entry point; the
            // rest of lowering proceeds with it as `main`'s
            // stand-in (the emitters look for it by name).
        } else {
            return Err(IrError::unlocated(
                "no `fn main` found; every Ferra program needs `fn main()`".to_string(),
            ));
        }
    }
    if opts.freestanding {
        if let Some(main_sig) = sigs.get("main") {
            if !matches!(main_sig.ret, IrTy::Unit) {
                return Err(IrError::unlocated(format!(
                    "freestanding main must return (), not {}: there is no exit code to return to",
                    main_sig.ret
                )));
            }
        }
        if let Some(km_sig) = sigs.get("kernel_main") {
            if !km_sig.params.is_empty()
                || !matches!(km_sig.ret, IrTy::Unit)
            {
                return Err(IrError::unlocated(
                    "`fn kernel_main` must take no parameters and return ()".to_string(),
                ));
            }
        }
    }
    if let Some(main_sig) = sigs.get("main") {
        if !main_sig.params.is_empty() {
            let line = prog
                .items
                .iter()
                .find_map(|i| match i {
                    Item::Fn(f) if f.name == "main" => Some((f.line, f.col)),
                    _ => None,
                })
                .unwrap_or((0, 0));
            return Err(IrError::new(
                "`fn main` must take no parameters".to_string(),
                line.0,
                line.1,
            ));
        }
        // Phase 7: `_start` exits with `main`'s return value in
        // `%rax`; only `()` (exit 0) and `i32` (an exit code) are
        // meaningful there — returning a heap pointer would exit
        // with a garbage code.
        if !matches!(main_sig.ret, IrTy::Unit | IrTy::Int) {
            return Err(IrError::unlocated(format!(
                "`fn main` must return `()` or `i32`, not `{}`",
                main_sig.ret
            )));
        }
    }

    // Constants (literal initializers only).
    builder.sigs = sigs;
    builder.generic_fns = generic_fns;
    let mut consts: HashMap<String, ConstVal> = HashMap::new();
    for item in &prog.items {
        if let Item::Const(c) = item {
            // `ConstItem` carries no line, so a failing initializer
            // is unlocated (see `IrError`).
            let v = builder
                .const_eval(&c.value, &consts)
                .map_err(IrError::unlocated)?;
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
            // `lower_fn` tracks the failing statement's line in
            // `builder.cur_line` (see `lower_stmt`); a signature
            // failure before any statement keeps the fn's line.
            let ir_fn = builder.lower_fn(f).map_err(|m| {
                IrError::new(m, builder.cur_line, builder.cur_col)
            })?;
            fns.push(ir_fn);
        }
    }
    // Drain the monomorphized copies queued while lowering (a mono
    // function's body may queue more of them). v4.11: closure
    // bodies/wrappers queue here too, interleaved — a closure
    // body may call generic functions (queueing mono copies)
    // and a mono body may contain closure literals.
    loop {
        if let Some((_, f)) = builder.mono_queue.pop() {
            let ir_fn = builder.lower_fn(&f).map_err(|m| {
                IrError::new(m, builder.cur_line, builder.cur_col)
            })?;
            fns.push(ir_fn);
            continue;
        }
        if let Some(synth) = builder.synth_queue.pop() {
            match synth {
                SynthFn::Closure(info) => {
                    let body = builder.synth_closure(&info).map_err(|m| {
                        IrError::new(m, builder.cur_line, builder.cur_col)
                    })?;
                    fns.push(body);
                    let drop_fn =
                        builder.synth_closure_drop(&info).map_err(|m| {
                            IrError::new(
                                m,
                                builder.cur_line,
                                builder.cur_col,
                            )
                        })?;
                    fns.push(drop_fn);
                }
                SynthFn::FnWrap(fname) => {
                    let wrap = builder.synth_fnwrap(&fname).map_err(|m| {
                        IrError::new(m, builder.cur_line, builder.cur_col)
                    })?;
                    fns.push(wrap);
                    let drop_fn =
                        builder.synth_fnwrap_drop(&fname).map_err(|m| {
                            IrError::new(
                                m,
                                builder.cur_line,
                                builder.cur_col,
                            )
                        })?;
                    fns.push(drop_fn);
                }
            }
            continue;
        }
        break;
    }
    // v4.0: synthesize the trampolines for the `async fn`s that
    // were actually called, the `std::future::sleep` body if it
    // was used, and one `__dyn_drop_*` function per concrete
    // type used as a `dyn` value. These are synthesized here —
    // after all user code is lowered — because the sets they
    // depend on are only complete once lowering has finished.
    // (Sorted for a deterministic `IrProgram`.)
    let mut called_async: Vec<String> =
        builder.called_async.iter().cloned().collect();
    called_async.sort();
    for name in &called_async {
        let tramp = builder.synth_async_tramp(name).map_err(|m| {
            IrError::new(m, builder.cur_line, builder.cur_col)
        })?;
        fns.push(tramp);
    }
    if builder.used_future_sleep {
        let sleep_body = builder.synth_future_sleep_body();
        fns.push(sleep_body);
        let tramp = builder.synth_future_sleep_tramp().map_err(|m| {
            IrError::new(m, builder.cur_line, builder.cur_col)
        })?;
        fns.push(tramp);
    }
    let mut dyn_concrete: Vec<Type> = Vec::new();
    for (_, t) in &builder.dyn_vtables {
        let m = crate::ast::type_mangle(t);
        if !dyn_concrete
            .iter()
            .any(|c| crate::ast::type_mangle(c) == m)
        {
            dyn_concrete.push(t.clone());
        }
    }
    dyn_concrete.sort_by_key(|t| crate::ast::type_mangle(t));
    for concrete in &dyn_concrete {
        let drop_fn = builder.synth_dyn_drop(concrete).map_err(|m| {
            IrError::new(m, builder.cur_line, builder.cur_col)
        })?;
        fns.push(drop_fn);
    }
    // v4.0: the vtable list for the emitters — one entry per
    // (trait, concrete type) pair recorded during lowering. The
    // function list is the drop function first, then the trait's
    // methods in declaration order (§8.2); the receiver kind is
    // 1 for `String` (its `&self` is the loaded data value)
    // and 0 otherwise (the receiver is `box + 8`).
    let mut dyn_vtables: Vec<(String, Type, i64, Vec<String>)> = Vec::new();
    let mut pairs: Vec<(String, Type)> = builder.dyn_vtables.clone();
    pairs.sort_by_key(|(tr, t)| {
        (tr.clone(), crate::ast::type_mangle(t))
    });
    for (tr, concrete) in pairs {
        let mangle = crate::ast::type_mangle(&concrete);
        let kind: i64 = match &concrete {
            Type::Named(n, args) if n == "String" && args.is_empty() => 1,
            _ => 0,
        };
        let mut fns_names =
            vec![format!("__dyn_drop_{mangle}")];
        let methods = builder.traits.get(&tr).cloned().unwrap_or_default();
        for m in &methods {
            fns_names.push(format!(
                "__trait_{tr}_{mangle}_{}",
                m.name
            ));
        }
        dyn_vtables.push((tr, concrete, kind, fns_names));
    }
    Ok(IrProgram {
        fns,
        strings: builder.strings,
        dyn_vtables,
    })
}

/// B0a: the user-defined types of a program, in AST form, plus the
/// cache of generic-struct instantiations already resolved to IR
/// field layouts. `lower()` fills the raw definitions from the
/// program's items; `FnLower::resolve_ty` resolves field types
/// lazily (on first use of a struct/enum as a value type) so a
/// struct/enum is only paid for when it is actually used.
struct TypeTables {
    /// Concrete structs: name -> (field name, field AST type).
    structs: HashMap<String, Vec<(String, Type)>>,
    /// Generic structs: name -> (type parameter names, fields).
    generic_structs: HashMap<String, (Vec<String>, Vec<(String, Type)>)>,
    /// Enums: name -> (variant name, variant field AST types).
    enums: HashMap<String, Vec<(String, Vec<Type>)>>,
    /// Generic-struct instantiations already resolved: the full
    /// AST type as printed by `type_to_string` (e.g. `Pair<i32>`)
    /// -> (field name, field IR type).
    instances: HashMap<String, Vec<(String, IrTy)>>,
    /// Struct/enum names currently being resolved (a re-entry is a
    /// recursive type used by value — infinitely sized, rejected
    /// with a clear error; see `resolve_struct_fields`).
    resolving: HashSet<String>,
}

impl TypeTables {
    fn new() -> Self {
        TypeTables {
            structs: HashMap::new(),
            generic_structs: HashMap::new(),
            enums: HashMap::new(),
            instances: HashMap::new(),
            resolving: HashSet::new(),
        }
    }
}

/// An `Option`/`Result` payload must fit in one 64-bit slot and be
/// droppable: `Int`/`Bool`/`String`/`Box<Int|Bool>`/`Vec<Int|Bool|
/// `Vec<String>`/`Slice<Int|Bool>`/nested `Option`/`Result`/`Ptr`,
/// and (B0a) a user enum — which is itself one heap-pointer slot.
/// Rejected: floats, arrays, and multi-slot structs/tuples (they
/// do not fit in the box's single payload slot — use an enum
/// wrapper or a `Result<T, String>` instead; see docs/self-hosting/BOOTSTRAP.md).
fn check_enum_payload(ty: &IrTy, enum_name: &str) -> Result<(), String> {
    match ty {
        IrTy::Int
        | IrTy::Bool
        | IrTy::Float
        | IrTy::String
        | IrTy::Box(_)
        | IrTy::Vec(_)
        | IrTy::Slice(_)
        | IrTy::Option(_)
        | IrTy::Result(_, _)
        | IrTy::Ptr(_)
        | IrTy::Enum { .. }
        // v4.11: a closure value is one slot and drops via its
        // environment drop function.
        | IrTy::Fn(_, _)
        | IrTy::Dyn(_)
        | IrTy::Unit => Ok(()),
        // `std::net` (docs/design/NET.md §1.6): `recv_from` returns
        // `Result<(Vec<u8>, String), String>`, so a tuple may
        // be an `Option`/`Result` payload — but only when every
        // element is itself a valid single-slot payload. The
        // box then has one slot per element after the tag
        // (`[tag][elem0][elem1]`, the `EnumNewMulti` layout),
        // and extraction loads each element out of it (see
        // `emit_extract_enum_payload`).
        IrTy::Tuple(elems) => {
            for e in elems {
                if slot_count(e) != 1 {
                    return err(format!(
                        "type `{ty}` cannot be an `{enum_name}` payload in codegen v0.1; tuple payload elements must fit in one 64-bit slot"
                    ));
                }
                check_enum_payload(e, enum_name)?;
            }
            Ok(())
        }
        // v4.7: a struct payload, same multi-slot box layout
        // as a tuple payload (`[tag][field0][field1]...`),
        // provided every field is itself a valid single-slot
        // payload. This is the `Result<Struct, E>` /
        // `Result<T, Struct>` shape `packages/pg` needed.
        IrTy::Struct { fields, .. } => {
            for e in fields {
                if slot_count(e) != 1 {
                    return err(format!(
                        "type `{ty}` cannot be an `{enum_name}` payload in codegen v0.1; struct payload fields must fit in one 64-bit slot"
                    ));
                }
                check_enum_payload(e, enum_name)?;
            }
            Ok(())
        }
        _ => err(format!(
            "type `{ty}` cannot be an `{enum_name}` payload in codegen v0.1; payloads must be i32/bool/f64/String/Box/Vec/slice/&T, a user enum, or a nested Option/Result"
        )),
    }
}

/// Map an AST type to the IR type, or reject it for codegen v0.1.
/// B0a: user structs/enums resolve through `tables` (filled by
/// `collect_type_defs` in `lower()`); generic structs are
/// instantiated per concrete argument list and cached there.
fn resolve_ty(t: &Type, tables: &mut TypeTables) -> Result<IrTy, String> {
    match t {
        Type::Unit => Ok(IrTy::Unit),
        // v4.11: `fn(P...) -> R` — the closure/function value
        // type (one slot: the environment pointer). Parameter
        // and return types are single-slot by the type checker's
        // rule; resolution just recurses.
        Type::Fn { params, ret } => {
            let mut ps = Vec::with_capacity(params.len());
            for p in params {
                ps.push(resolve_ty(p, tables)?);
            }
            let r = resolve_ty(ret, tables)?;
            Ok(IrTy::Fn(ps, Box::new(r)))
        }
        Type::Named(name, args) => match name.as_str() {
            "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "isize"
            | "usize" => Ok(IrTy::Int),
            "bool" => Ok(IrTy::Bool),
            "char" => Ok(IrTy::Int), // a char value is its code point
            "str" => err("bare type `str` is unsized and cannot be a value in codegen v0.1; use `&str`"),
            "String" => Ok(IrTy::String),
            // v1.1 (floats): f32 and f64 share `IrTy::Float`
            // (f64 bits in one slot); see the `IrTy::Float` doc.
            "f32" | "f64" => Ok(IrTy::Float),
            // v4.8: builtin SIMD vectors (docs/design/V4.8.md §1).
            "f32x4" | "f64x2" | "i32x4" | "i64x2" => {
                if !args.is_empty() {
                    return err(format!(
                        "type `{name}` does not take generic arguments"
                    ));
                }
                Ok(IrTy::Simd(SimdKind::from_name(name).unwrap()))
            }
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
                let inner = resolve_ty(&args[0], tables)?;
                match inner {
                    // v4.11: `Box<fn(...) -> ...>` — one slot,
                    // like `Box<i32>` (dropping the box leaks
                    // the closure environment, the same rule
                    // as any heap payload in a `Box`).
                    IrTy::Int | IrTy::Bool | IrTy::Fn(_, _) => {
                        Ok(IrTy::Box(Box::new(inner)))
                    }
                    _ => err(format!(
                        "type `Box<{inner}>` is {NOT_SUPPORTED} (Phase 5a supports `Box<i32>` and `Box<bool>` only)"
                    )),
                }
            }
            // Phase 5b: `Vec<i32>` / `Vec<bool>`; Phase 7 adds
            // `Vec<String>` (dropped element-wise); v1.1 adds
            // `Vec<f64>` / `Vec<f32>` (elements are f64 bits in
            // 8-byte slots, like ints — no drop needed).
            // Anything else (a `Vec<Vec<_>>`) cannot be dropped yet.
            "Vec" => {
                if args.len() != 1 {
                    return err(format!(
                        "type `Vec` takes 1 type argument, got {}",
                        args.len()
                    ));
                }
                let inner = resolve_ty(&args[0], tables)?;
                match inner {
                    // v4.11: `Vec<fn(...) -> ...>` — closure
                    // values are one slot each; dropping the
                    // Vec drops every environment
                    // (`emit_drop_value`).
                    IrTy::Int | IrTy::Bool | IrTy::String | IrTy::Float
                    | IrTy::Fn(_, _) => {
                        Ok(IrTy::Vec(Box::new(inner)))
                    }
                    // v4.11: `Vec<(String, V)>` (the `entries()`
                    // result) — a tuple element is stored as one
                    // heap box per element (`EnumNewMulti` layout
                    // `[tag][field0][field1]...`), so the Vec
                    // itself keeps the single-slot element layout.
                    // Tuple fields must each fit one slot.
                    IrTy::Tuple(ref elems)
                        if elems.len() >= 2
                            && elems.iter().all(|e| {
                                matches!(
                                    e,
                                    IrTy::Int
                                        | IrTy::Bool
                                        | IrTy::String
                                        | IrTy::Float
                                )
                            }) =>
                    {
                        Ok(IrTy::Vec(Box::new(inner)))
                    }
                    _ => err(format!(
                        "type `Vec<{inner}>` is {NOT_SUPPORTED} (Phase 7 supports `Vec<i32>`, `Vec<bool>` and `Vec<String>` only; v1.1 adds `Vec<f64>` / `Vec<f32>`; v4.11 adds `Vec<(String, V)>` tuple elements with single-slot fields)"
                    )),
                }
            }
            // B0c (G-10): `HashMap<String, V>` — string keys, and
            // values that fit in one 64-bit slot (`i32`/`bool`/
            // `String`; the value `Vec` is `Vec<V>`). Anything else
            // (a `HashMap` of structs, of `Vec`s, of another map)
            // cannot be stored yet.
            "HashMap" => {
                if args.len() != 2 {
                    return err(format!(
                        "type `HashMap` takes 2 type arguments, got {}",
                        args.len()
                    ));
                }
                let key = resolve_ty(&args[0], tables)?;
                if key != IrTy::String {
                    return err(format!(
                        "`HashMap` keys must be `String`, found `{key}`"
                    ));
                }
                let value = resolve_ty(&args[1], tables)?;
                match value {
                    // v4.11: closure values may be map values
                    // (the internal `vals` Vec drops them).
                    IrTy::Int | IrTy::Bool | IrTy::String | IrTy::Float
                    | IrTy::Fn(_, _) => {
                        Ok(IrTy::Map(Box::new(value)))
                    }
                    _ => err(format!(
                        "type `HashMap<String, {value}>` is {NOT_SUPPORTED} (B0c supports integer, `bool`, `String` and v1.1 `f64`/`f32` values only)"
                    )),
                }
            }
            // v1.2: `Mutex<T>` / `MutexGuard<T>` — a heap box
            // `[lock:8][value:8]`; the protected value must be an
            // integer, `bool`, `char`, `f32`/`f64` or `String`
            // (the type checker enforces this, so this arm is a
            // defence in depth for IR built without it).
            "Mutex" | "MutexGuard" => {
                if args.len() != 1 {
                    return err(format!(
                        "type `{name}` takes 1 type argument, got {}",
                        args.len()
                    ));
                }
                let inner = resolve_ty(&args[0], tables)?;
                match inner {
                    IrTy::Int | IrTy::Bool | IrTy::String | IrTy::Float => {
                        if name == "Mutex" {
                            Ok(IrTy::Mutex(Box::new(inner)))
                        } else {
                            Ok(IrTy::Guard(Box::new(inner)))
                        }
                    }
                    _ => err(format!(
                        "type `{name}<{inner}>` is {NOT_SUPPORTED} (v1.2 supports integer, `bool`, `String` and `f32`/`f64` mutex values only)"
                    )),
                }
            }
            // v4.0: `Condvar` — a heap box `[seq:8]` (the futex
            // generation counter, §6/§8.4). The `std::sync::`
            // path normalises to the bare name (the socket
            // precedent above).
            "Condvar" | "std::sync::Condvar" => {
                if !args.is_empty() {
                    return err(format!(
                        "type `{name}` does not take generic arguments"
                    ));
                }
                Ok(IrTy::Condvar)
            }
            // v1.2: `JoinHandle<T>` — a heap box
            // `[child_tid:8][stack_ptr:8][result:8]`; `T` must fit
            // in one 64-bit slot.
            "JoinHandle" => {
                if args.len() != 1 {
                    return err(format!(
                        "type `JoinHandle` takes 1 type argument, got {}",
                        args.len()
                    ));
                }
                let inner = resolve_ty(&args[0], tables)?;
                match inner {
                    IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Array(_, _) | IrTy::Simd(_) => {
                        err(format!(
                            "type `JoinHandle<{inner}>` is {NOT_SUPPORTED} (only single-slot values can cross a thread boundary)"
                        ))
                    }
                    _ => Ok(IrTy::Handle(Box::new(inner))),
                }
            }
            // v4.0: `Future<T>` — the same heap box as a
            // `JoinHandle<T>` (docs/design/V4.0.md §8.1); `T`
            // must fit in one 64-bit slot.
            "Future" => {
                if args.len() != 1 {
                    return err(format!(
                        "type `Future` takes 1 type argument, got {}",
                        args.len()
                    ));
                }
                let inner = resolve_ty(&args[0], tables)?;
                match inner {
                    IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Array(_, _) | IrTy::Simd(_) => {
                        err(format!(
                            "type `Future<{inner}>` is {NOT_SUPPORTED} (only single-slot values can be an async result)"
                        ))
                    }
                    _ => Ok(IrTy::Future(Box::new(inner))),
                }
            }
            // v1.3: `Sender<T>` / `Receiver<T>` — a channel box
            // pointer; `T` must fit in one 64-bit slot (the type
            // checker enforces the full §1.3 rule, so this arm is
            // a defence in depth for IR built without it, like
            // the `JoinHandle` arm above).
            "Sender" | "Receiver" => {
                if args.len() != 1 {
                    return err(format!(
                        "type `{name}` takes 1 type argument, got {}",
                        args.len()
                    ));
                }
                let inner = resolve_ty(&args[0], tables)?;
                match inner {
                    IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Array(_, _) | IrTy::Simd(_) => {
                        err(format!(
                            "type `{name}<{inner}>` is not supported in v1.3: only single-slot values can be sent through a channel"
                        ))
                    }
                    _ => {
                        if name == "Sender" {
                            Ok(IrTy::Sender(Box::new(inner)))
                        } else {
                            Ok(IrTy::Receiver(Box::new(inner)))
                        }
                    }
                }
            }
            // v3.2: `AtomicBool` / `AtomicI32` / `AtomicUsize`
            // (docs/design/V3.2.md §1) — concrete types, no type
            // arguments. The `std::sync::atomic::` path is accepted
            // in type position too, and normalises to the bare
            // name (the `std::net` precedent above).
            "AtomicBool" | "AtomicI32" | "AtomicUsize"
            | "std::sync::atomic::AtomicBool"
            | "std::sync::atomic::AtomicI32"
            | "std::sync::atomic::AtomicUsize" => {
                if !args.is_empty() {
                    return err(format!(
                        "type `{name}` takes 0 type arguments, got {}",
                        args.len()
                    ));
                }
                match name.rsplit("::").next().unwrap_or(name) {
                    "AtomicBool" => Ok(IrTy::AtomicBool),
                    "AtomicI32" => Ok(IrTy::AtomicI32),
                    _ => Ok(IrTy::AtomicUsize),
                }
            }
            // `std::net` (docs/design/NET.md §1.3): the socket handles — a
            // heap box `[fd:8]`; no type arguments. The
            // `std::net::` path normalises to the bare name (the
            // type checker already does this; this arm is a
            // defence in depth for IR built without it).
            "TcpListener" | "TcpStream" | "UdpSocket"
            | "std::net::TcpListener" | "std::net::TcpStream"
            | "std::net::UdpSocket" => {
                if !args.is_empty() {
                    return err(format!(
                        "type `{name}` takes 0 type arguments, got {}",
                        args.len()
                    ));
                }
                match name.as_str() {
                    "TcpListener" | "std::net::TcpListener" => {
                        Ok(IrTy::TcpListener)
                    }
                    "TcpStream" | "std::net::TcpStream" => {
                        Ok(IrTy::TcpStream)
                    }
                    _ => Ok(IrTy::UdpSocket),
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
                let inner = resolve_ty(&args[0], tables)?;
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
                let ok = resolve_ty(&args[0], tables)?;
                let err_ty = resolve_ty(&args[1], tables)?;
                check_enum_payload(&ok, "Result")?;
                check_enum_payload(&err_ty, "Result")?;
                Ok(IrTy::Result(Box::new(ok), Box::new(err_ty)))
            }
            _ => {
                // B0a: a user struct or enum. A concrete struct or
                // enum resolves to its flattened field / variant
                // layouts; a generic struct instantiates per
                // concrete argument list (see
                // `resolve_user_struct` / `resolve_user_enum`).
                if tables.structs.contains_key(name) {
                    if !args.is_empty() {
                        return err(format!(
                            "type `{name}` does not take generic arguments"
                        ));
                    }
                    let fields = resolve_struct_fields(name, &[], tables)?;
                    return Ok(IrTy::Struct {
                        name: name.clone(),
                        args: vec![],
                        fields: fields.into_iter().map(|(_, t)| t).collect(),
                    });
                }
                if tables.generic_structs.contains_key(name) {
                    let fields = resolve_struct_fields(name, args, tables)?;
                    let arg_tys: Vec<IrTy> = args
                        .iter()
                        .map(|a| resolve_ty(a, tables))
                        .collect::<Result<Vec<_>, _>>()?;
                    return Ok(IrTy::Struct {
                        name: name.clone(),
                        args: arg_tys,
                        fields: fields.into_iter().map(|(_, t)| t).collect(),
                    });
                }
                if tables.enums.contains_key(name) {
                    if !args.is_empty() {
                        return err(format!(
                            "enum `{name}` does not take generic arguments"
                        ));
                    }
                    return Ok(resolve_user_enum(name, tables)?);
                }
                err(format!("unknown type `{name}`"))
            }
        },
        // Phase 5b: borrowing a Vec or an array always yields a slice
        // `&[T]` (a `[ptr, len]` box), never a `&Vec<T>` / `&[T; N]`
        // value; `&mut` borrows of Vecs/arrays/slices are not
        // supported (index the Vec or array directly instead).
        Type::RawPtr { mutable, inner } => {
            let _ = mutable;
            let signed = ast_int_is_signed(inner);
            let inner_ty = resolve_ty(inner, tables)?;
            let size = raw_ptr_elem_size(&inner_ty, inner);
            Ok(IrTy::RawPtr {
                inner: Box::new(inner_ty),
                size,
                signed,
            })
        }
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
                let elem = resolve_ty(elem, tables)?;
                match elem {
                    IrTy::Int | IrTy::Bool | IrTy::Float => {
                        Ok(IrTy::Slice(Box::new(elem)))
                    }
                    _ => err(format!(
                        "slices of `{elem}` are {NOT_SUPPORTED} (Phase 5b supports `&[i32]` and `&[bool]` only; v1.1 adds `&[f64]` / `&[f32]`)"
                    )),
                }
            }
            Type::Named(name, args) if name == "Vec" => {
                // B0c (G-29): `&Vec<T>` / `&mut Vec<T>` is a pointer
                // to the Vec value's slot (a pointer to the heap
                // header pointer), distinct from `&[T]` (a slice
                // view). The type checker produces it only when the
                // context expects it (a `&self` / `&mut self`
                // method receiver); lowering a `&v` in that context
                // yields this type (see `lower_ref`).
                if args.len() != 1 {
                    return err(format!(
                        "type `Vec` takes 1 type argument, got {}",
                        args.len()
                    ));
                }
                let inner = match &args[0] {
                    Type::Named(n, a)
                        if a.is_empty()
                            && matches!(
                                n.as_str(),
                                "i8" | "i16"
                                    | "i32"
                                    | "i64"
                                    | "u8"
                                    | "u16"
                                    | "u32"
                                    | "u64"
                                    | "isize"
                                    | "usize"
                                    | "bool"
                                    | "String"
                                    | "f32"
                                    | "f64"
                            ) =>
                    {
                        resolve_ty(&args[0], tables)?
                    }
                    // v4.11: `&Vec<(String, V)>` — the entries
                    // vector behind a reference (no slice form:
                    // slices of tuples stay unsupported).
                    Type::Tuple(_) => {
                        let resolved = resolve_ty(&args[0], tables)?;
                        match &resolved {
                            IrTy::Tuple(elems)
                                if elems.len() >= 2
                                    && elems.iter().all(|e| {
                                        matches!(
                                            e,
                                            IrTy::Int
                                                | IrTy::Bool
                                                | IrTy::String
                                                | IrTy::Float
                                        )
                                    }) =>
                            {
                                resolved
                            }
                            _ => {
                                return err(format!(
                                    "borrowing a `Vec<T>` as `&Vec<T>` (or `&mut Vec<T>`) is not supported in Phase 5b; borrow it as a slice (`&[T]`) instead"
                                ))
                            }
                        }
                    }
                    _ => {
                        return err(format!(
                            "borrowing a `Vec<T>` as `&Vec<T>` (or `&mut Vec<T>`) is not supported in Phase 5b; borrow it as a slice (`&[T]`) instead"
                        ))
                    }
                };
                Ok(IrTy::Ptr(Box::new(IrTy::Vec(Box::new(inner)))))
            }
            // B0a: `&Point` / `&mut Point` is a pointer to the
            // struct's base slot (its first field); field access
            // through it loads/stores at a constant offset.
            // `&T` where `T` is a struct/tuple/enum is a pointer
            // to a single slot for enums (a heap box) and to the
            // base slot for structs/tuples.
            _ => Ok(IrTy::Ptr(Box::new(resolve_ty(inner, tables)?))),
        },
        Type::Array { .. } | Type::Slice(_) => {
            err(format!("array/slice types are {NOT_SUPPORTED}"))
        }
        // B0a: tuples are flattened multi-slot values, like structs.
        Type::Tuple(tys) => {
            let mut elems = Vec::with_capacity(tys.len());
            for t in tys {
                elems.push(resolve_field_ty(t, tables)?);
            }
            Ok(IrTy::Tuple(elems))
        }
        // v4.0: `dyn Trait` lowers to the trait-object IR type
        // (docs/design/V4.0.md §8.2). The type checker has already
        // validated object safety and the coercion.
        Type::Dyn(name) => Ok(IrTy::Dyn(name.clone())),
        // v4.0: `impl Trait` must have been resolved to its
        // concrete type by the type checker (see
        // `Program::impl_trait_concrete`); reaching `resolve_ty`
        // with one means a caller bypassed the checker.
        Type::ImplTrait(name) => err(format!(
            "internal error: `impl {name}` reached codegen unresolved; the type checker must resolve it to its concrete type"
        )),
    }
}

/// Like `resolve_ty`, but for a field/element position inside a
/// composite value: stack arrays are allowed there (a struct field
/// `[i32; 3]` flattens to 3 slots), while a bare slice is not.
fn resolve_field_ty(t: &Type, tables: &mut TypeTables) -> Result<IrTy, String> {
    match t {
        Type::Array { inner, size: Some(n) } => {
            let elem = resolve_field_ty(inner, tables)?;
            Ok(IrTy::Array(Box::new(elem), *n))
        }
        Type::Array { size: None, .. } => err(format!(
            "slice type `[T]` is unsized and {NOT_SUPPORTED}; use `[T; N]`"
        )),
        _ => resolve_ty(t, tables),
    }
}

/// Resolve the fields of a struct named `name` to IR types.
/// `args` are the concrete type arguments for a generic struct
/// (empty for a concrete struct); the instantiation is cached by
/// its full printed type, so `Pair<i32>` resolves once. A struct
/// that (transitively) contains itself by value is infinitely
/// sized and is rejected: recursive types need an indirection
/// (`Box<T>` / an index), which B0a does not yet provide for
/// structs/enums — see docs/self-hosting/BOOTSTRAP.md.
fn resolve_struct_fields(
    name: &str,
    args: &[Type],
    tables: &mut TypeTables,
) -> Result<Vec<(String, IrTy)>, String> {
    let key = type_to_string(&Type::Named(name.to_string(), args.to_vec()));
    if let Some(fields) = tables.instances.get(&key) {
        return Ok(fields.clone());
    }
    if !tables.resolving.insert(key.clone()) {
        return err(format!(
            "type `{name}` contains itself by value (recursive structs/enums are not supported in B0a); use an index instead of nesting the type directly"
        ));
    }
    let result = resolve_struct_fields_inner(name, args, tables);
    tables.resolving.remove(&key);
    let fields = result?;
    tables.instances.insert(key, fields.clone());
    Ok(fields)
}

fn resolve_struct_fields_inner(
    name: &str,
    args: &[Type],
    tables: &mut TypeTables,
) -> Result<Vec<(String, IrTy)>, String> {
    if let Some(raw) = tables.structs.get(name).cloned() {
        let mut out = Vec::with_capacity(raw.len());
        for (fname, fty) in raw {
            out.push((fname, resolve_field_ty(&fty, tables)?));
        }
        return Ok(out);
    }
    let (params, raw) = tables
        .generic_structs
        .get(name)
        .cloned()
        .ok_or_else(|| format!("unknown struct `{name}`"))?;
    if params.len() != args.len() {
        return err(format!(
            "generic struct `{name}` takes {} type argument(s), got {}",
            params.len(),
            args.len()
        ));
    }
    let subst: HashMap<String, Type> = params
        .iter()
        .cloned()
        .zip(args.iter().cloned())
        .collect();
    let mut out = Vec::with_capacity(raw.len());
    for (fname, fty) in raw {
        let fty = subst_ast_ty(&fty, &subst);
        out.push((fname, resolve_field_ty(&fty, tables)?));
    }
    Ok(out)
}

/// Resolve a user enum to its IR type: every variant's field types,
/// in declaration order (the variant index is the runtime tag).
fn resolve_user_enum(name: &str, tables: &mut TypeTables) -> Result<IrTy, String> {
    if !tables.resolving.insert(format!("enum:{name}")) {
        return err(format!(
            "enum `{name}` contains itself by value (recursive enums are not supported in B0a); use an index instead of nesting the type directly"
        ));
    }
    let result = (|| -> Result<IrTy, String> {
        let raw = tables
            .enums
            .get(name)
            .cloned()
            .ok_or_else(|| format!("unknown enum `{name}`"))?;
        let mut variants = Vec::with_capacity(raw.len());
        for (_, fty) in raw {
            let mut fields = Vec::with_capacity(fty.len());
            for t in fty {
                fields.push(resolve_field_ty(&t, tables)?);
            }
            variants.push(fields);
        }
        Ok(IrTy::Enum {
            name: name.to_string(),
            variants,
        })
    })();
    tables.resolving.remove(&format!("enum:{name}"));
    result
}

/// Like `resolve_ty`, but also accepts stack arrays — only for `let`
/// annotations (Phase 5a). Function parameters and return types still
/// go through `resolve_ty`, which rejects arrays: passing an array by
/// value would need multi-slot arguments, which the ABI lowering does
/// not support yet. (Struct/tuple parameters and returns DO go
/// through the B0a by-pointer ABI instead — see docs/self-hosting/BOOTSTRAP.md.)
fn resolve_local_ty(t: &Type, tables: &mut TypeTables) -> Result<IrTy, String> {
    match t {
        Type::Array { inner, size: Some(n) } => {
            let elem = resolve_ty(inner, tables)?;
            match elem {
                IrTy::Int | IrTy::Bool | IrTy::Float => {
                    Ok(IrTy::Array(Box::new(elem), *n))
                }
                _ => err(format!(
                    "array element type `{elem}` is {NOT_SUPPORTED} (Phase 5a supports `[i32; N]` and `[bool; N]` only; v1.1 adds `[f64; N]` / `[f32; N]`)"
                )),
            }
        }
        Type::Array { size: None, .. } => err(format!(
            "slice type `[T]` is unsized and {NOT_SUPPORTED}; use `[T; N]`"
        )),
        _ => resolve_ty(t, tables),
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
        // v1.1 (floats): f32 and f64 both map back to f64 (they
        // share the representation); monomorphization therefore
        // instantiates `f32` and `f64` arguments identically.
        IrTy::Float => Type::Named("f64".to_string(), vec![]),
        IrTy::Str => Type::Ref {
            mutable: false,
            inner: Box::new(Type::Named("str".to_string(), vec![])),
        },
        IrTy::String => Type::Named("String".to_string(), vec![]),
        IrTy::Ptr(inner) => Type::Ref {
            mutable: false,
            inner: Box::new(ir_ty_to_ast(inner)),
        },
        IrTy::RawPtr { inner, .. } => Type::RawPtr {
            mutable: false,
            inner: Box::new(ir_ty_to_ast(inner)),
        },
        IrTy::Box(inner) => Type::Named("Box".to_string(), vec![ir_ty_to_ast(inner)]),
        IrTy::Array(inner, n) => Type::Array {
            inner: Box::new(ir_ty_to_ast(inner)),
            size: Some(*n),
        },
        IrTy::Vec(inner) => Type::Named("Vec".to_string(), vec![ir_ty_to_ast(inner)]),
        IrTy::Map(inner) => Type::Named(
            "HashMap".to_string(),
            vec![
                Type::Named("String".to_string(), vec![]),
                ir_ty_to_ast(inner),
            ],
        ),
        // v1.2: thread types round-trip by name (monomorphization
        // never instantiates them — thread functions cannot be
        // generic — but the match must stay exhaustive).
        IrTy::Mutex(inner) => {
            Type::Named("Mutex".to_string(), vec![ir_ty_to_ast(inner)])
        }
        IrTy::Guard(inner) => {
            Type::Named("MutexGuard".to_string(), vec![ir_ty_to_ast(inner)])
        }
        IrTy::Handle(inner) => {
            Type::Named("JoinHandle".to_string(), vec![ir_ty_to_ast(inner)])
        }
        // v4.0: `dyn Trait` / `Future<T>` round-trip by name.
        IrTy::Dyn(name) => Type::Dyn(name.clone()),
        IrTy::Future(inner) => {
            Type::Named("Future".to_string(), vec![ir_ty_to_ast(inner)])
        }
        IrTy::Sender(inner) => {
            Type::Named("Sender".to_string(), vec![ir_ty_to_ast(inner)])
        }
        IrTy::Receiver(inner) => {
            Type::Named("Receiver".to_string(), vec![ir_ty_to_ast(inner)])
        }
        IrTy::TcpListener => Type::Named("TcpListener".to_string(), vec![]),
        IrTy::TcpStream => Type::Named("TcpStream".to_string(), vec![]),
        IrTy::UdpSocket => Type::Named("UdpSocket".to_string(), vec![]),
        IrTy::Condvar => Type::Named("Condvar".to_string(), vec![]),
        IrTy::Simd(kind) => Type::Named(kind.name().to_string(), vec![]),
        IrTy::AtomicBool => Type::Named("AtomicBool".to_string(), vec![]),
        IrTy::AtomicI32 => Type::Named("AtomicI32".to_string(), vec![]),
        IrTy::AtomicUsize => Type::Named("AtomicUsize".to_string(), vec![]),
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
        IrTy::Struct { name, args, .. } => Type::Named(
            name.clone(),
            args.iter().map(ir_ty_to_ast).collect(),
        ),
        IrTy::Tuple(elems) => {
            Type::Tuple(elems.iter().map(ir_ty_to_ast).collect())
        }
        IrTy::Enum { name, .. } => Type::Named(name.clone(), vec![]),
        // v4.11: closure/function value type round-trips.
        IrTy::Fn(params, ret) => Type::Fn {
            params: params.iter().map(ir_ty_to_ast).collect(),
            ret: Box::new(ir_ty_to_ast(ret)),
        },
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
    tables: &mut TypeTables,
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
        // v4.11: `fn(P...) -> R` unifies component-wise, so a
        // generic function can take a closure parameter whose
        // signature mentions the type parameters.
        (
            Type::Fn {
                params: pp,
                ret: pr,
            },
            Type::Fn {
                params: ap,
                ret: ar,
            },
        ) if pp.len() == ap.len() => {
            let mut pairs: Vec<(&Type, &Type)> =
                pp.iter().zip(ap.iter()).collect();
            pairs.push((pr, ar));
            Some(pairs)
        }
        _ => None,
    };
    if let Some(pairs) = pairs {
        for (p, a) in pairs {
            unify_generic_arg(p, a, type_params, subst, tables)?;
        }
        return Ok(());
    }
    // A concrete parameter type must agree with the argument type
    // (compared in IR space, so `i32` and `i64` agree — both are
    // one 64-bit slot). A type parameter left inside `param` here
    // (e.g. a generic struct's field type) cannot be resolved to
    // IR, so it is a mismatch, not a resolution error.
    let pty = resolve_ty(param, tables);
    let aty = resolve_ty(arg, tables);
    if pty.is_err() || aty.is_err() || pty.unwrap() != aty.unwrap() {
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
        Type::RawPtr { mutable, inner } => Type::RawPtr {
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
        // v4.0: `dyn Trait` / `impl Trait` never mention a type
        // parameter (a projection `T::Item` is a `Named("T::Item")`
        // and is substituted by the first arm, via a `subst` entry
        // keyed `"T::Item"` — see `lower_generic_call`).
        Type::Dyn(_) | Type::ImplTrait(_) => ty.clone(),
        // v4.11: closure/function value type.
        Type::Fn { params, ret } => Type::Fn {
            params: params
                .iter()
                .map(|p| subst_ast_ty(p, subst))
                .collect(),
            ret: Box::new(subst_ast_ty(ret, subst)),
        },
    }
}

/// Substitute type parameters throughout a generic function body,
/// producing one concrete copy. Only `let` annotations and `as`
/// casts carry types inside a body; parameters and the return type
/// are substituted directly.
fn subst_in_fn(f: &FnItem, subst: &HashMap<String, Type>) -> FnItem {
    let mut out = FnItem {
        is_unsafe: f.is_unsafe,
        is_async: f.is_async,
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
            // v1.3: tuple destructuring.
            Stmt::LetTuple { ty, value, .. } => {
                if let Some(t) = ty {
                    *t = subst_ast_ty(t, subst);
                }
                subst_in_expr(value, subst);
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
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) => subst_in_stmts(stmts, subst),
        Expr::RawAddr { place, .. } => subst_in_expr(place, subst),
        Expr::Asm { operands, .. } => {
            for op in operands {
                match op {
                    AsmOperand::In { expr, .. } => subst_in_expr(expr, subst),
                    AsmOperand::Out { place, .. } | AsmOperand::InOut { place, .. } => {
                        subst_in_expr(place, subst)
                    }
                    AsmOperand::Const(e) => subst_in_expr(e, subst),
                }
            }
        }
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
        Expr::Await(expr) => subst_in_expr(expr, subst),
        // v4.11: a closure literal inside a generic function.
        // Its signature cannot mention the type parameters
        // (type checker), but `let` annotations / casts inside
        // the body substitute like anywhere else.
        Expr::Closure {
            params,
            ret,
            body,
            ..
        } => {
            for p in params.iter_mut() {
                if let Some(t) = &mut p.ty {
                    *t = subst_ast_ty(t, subst);
                }
            }
            if let Some(t) = ret {
                *t = subst_ast_ty(t, subst);
            }
            subst_in_expr(body, subst);
        }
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

/// B0a: where one field of a struct/tuple value lives.
#[derive(Debug, Clone, Copy)]
enum FieldLoc {
    /// Stack slots starting at this temp (a variable's field,
    /// a temporary struct value's field, or a nested field).
    Slot(Temp),
    /// A pointer value in `ptr` plus a byte offset from it (a
    /// field of a struct behind `&T` / `&mut T`).
    Ptr { ptr: Temp, off: i64 },
}

/// v4.11: a callable argument after lowering (iterator
/// adapters, `sort_by`): a bare function called directly, or
/// a closure environment called through its code pointer.
/// `owned` marks an environment the adapter created (closure
/// literal / call result) and must drop after the loop.
enum Callable {
    Bare(String),
    Env {
        env: Temp,
        code: Temp,
        owned: bool,
    },
}

/// v4.11: a synthesized function queued while lowering user
/// code (a closure body + its drop function, or a bare
/// function wrapper + its drop function). Drained by
/// `lower_with_opts` interleaved with the monomorphization
/// queue: a closure body may call generic functions, and a
/// monomorphized body may contain closure literals.
enum SynthFn {
    Closure(ClosureInfo),
    FnWrap(String),
}

struct FnLower {
    sigs: HashMap<String, FnSig>,
    /// B0a: user-defined types (structs, generic structs, enums)
    /// in AST form; see `TypeTables`.
    tables: TypeTables,
    consts: HashMap<String, ConstVal>,
    strings: Vec<StrLit>,
    string_ids: HashMap<Vec<u8>, String>,
    /// v3.1.0: `--target freestanding-x86_64` — `panic!` lowers to
    /// a halt instead of printing + exiting (see `lower_panic`).
    freestanding: bool,
    /// Generic function definitions (`fn id<T>(...)`), keyed by name
    /// (Phase 8): never lowered as-is — each call site instantiates
    /// one concrete copy (monomorphization, see
    /// `lower_generic_call`).
    generic_fns: HashMap<String, FnItem>,
    /// Trait declarations, by name (v1.1): method signatures as
    /// parsed, with `Self` as the `__Self` placeholder. Used to
    /// resolve trait method calls (see `try_lower_trait_call`).
    traits: HashMap<String, Vec<TraitMethod>>,
    /// Trait implementations recorded by the expansion pass
    /// (`Program::trait_impls`, v1.1).
    trait_impls: Vec<TraitImpl>,
    /// Monomorphized copies queued by `lower_generic_call`, drained
    /// by `lower()` after the concrete functions.
    mono_queue: Vec<(String, FnItem)>,
    /// Names already queued, so a recursive generic call does not
    /// queue its own copy forever.
    mono_seen: HashSet<String>,
    /// v4.0: `async fn` declarations, by name — the lowering of a
    /// call to one spawns its trampoline (`__async_tramp_{name}`)
    /// and returns a `Future<R>` (see `lower_async_call`).
    async_fns: HashMap<String, AsyncFn>,
    /// v4.0: the concrete type each `impl Trait`-returning
    /// function returns (from `Program::impl_trait_concrete`,
    /// computed by the type checker) — used to resolve `impl
    /// Trait` return types in `sigs` and in monomorphized
    /// generic calls.
    impl_trait_concrete: HashMap<String, Type>,
    /// v4.0: (trait, concrete type) pairs actually coerced to a
    /// `dyn` value while lowering — drives the vtable list and
    /// the synthesized `__dyn_drop_*` functions in `lower()`.
    /// A `Vec`, not a set: `ast::Type` has no `Hash`/`Eq`
    /// (see `coerce_to_dyn` for the dedup).
    dyn_vtables: Vec<(String, Type)>,
    /// v4.0: `async fn` names actually called while lowering —
    /// only those get a synthesized trampoline in `lower()`.
    called_async: HashSet<String>,
    /// v4.0: set when `std::future::sleep` is lowered — only then
    /// does `lower()` synthesize `__ferra_future_sleep_body`
    /// (a program that never sleeps must carry no sleep call, so
    /// the macOS ARM64 emitter keeps accepting it).
    used_future_sleep: bool,
    /// v4.11: the type checker's closure records by id
    /// (`Program::closures`), consulted when a closure literal
    /// is lowered.
    closures: HashMap<usize, ClosureInfo>,
    /// v4.11: synthesized closure/wrapper functions queued
    /// while lowering, drained by `lower_with_opts`.
    synth_queue: Vec<SynthFn>,
    /// v4.11: synthesized names already queued.
    synth_seen: HashSet<String>,
    // Per-function state, reset by lower_fn.
    temps: u32,
    multi: Vec<(Temp, u32)>,
    labels: u32,
    instrs: Vec<IrInstr>,
    scopes: Vec<HashMap<String, VarSlot>>,
    loops: Vec<LoopCtx>,
    /// The return type of the function currently being lowered
    /// (Phase 7: `?` lowering needs it to build the early-return
    /// value).
    cur_ret: IrTy,
    /// B0a: the temp holding the hidden out-pointer for a
    /// struct/tuple return (see the B0a ABI note in docs/self-hosting/BOOTSTRAP.md),
    /// or `None` when the current function returns any other type.
    /// Set by `lower_fn`; `emit_return` stores through it.
    cur_ret_ptr: Option<Temp>,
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
    /// B0c (G-35): the source location of the statement currently
    /// being lowered (its line, column 1), or of the function being
    /// lowered when no statement has started yet. `lower()` reads
    /// this when `lower_fn` fails, so a codegen rejection reports
    /// `file:line:col` like the other stages.
    cur_line: usize,
    cur_col: usize,
}

impl FnLower {
    fn new(sigs: HashMap<String, FnSig>) -> Self {
        Self::new_opts(sigs, false)
    }

    fn new_opts(sigs: HashMap<String, FnSig>, freestanding: bool) -> Self {
        FnLower {
            freestanding,
            sigs,
            tables: TypeTables::new(),
            consts: HashMap::new(),
            strings: Vec::new(),
            string_ids: HashMap::new(),
            generic_fns: HashMap::new(),
            traits: HashMap::new(),
            trait_impls: Vec::new(),
            mono_queue: Vec::new(),
            mono_seen: HashSet::new(),
            async_fns: HashMap::new(),
            impl_trait_concrete: HashMap::new(),
            dyn_vtables: Vec::new(),
            called_async: HashSet::new(),
            used_future_sleep: false,
            closures: HashMap::new(),
            synth_queue: Vec::new(),
            synth_seen: HashSet::new(),
            temps: 0,
            multi: Vec::new(),
            labels: 0,
            instrs: Vec::new(),
            scopes: Vec::new(),
            loops: Vec::new(),
            cur_ret: IrTy::Unit,
            cur_ret_ptr: None,
            expected: None,
            cur_line: 0,
            cur_col: 0,
        }
    }

    /// B0a: record every struct / generic struct / enum definition
    /// of the program in `self.tables` (AST form; field types are
    /// resolved lazily by `resolve_ty` on first use).
    fn collect_type_defs(&mut self, prog: &Program) {
        for item in &prog.items {
            match item {
                Item::Struct(s) => {
                    if s.type_params.is_empty() {
                        self.tables.structs.insert(s.name.clone(), s.fields.clone());
                    } else {
                        self.tables.generic_structs.insert(
                            s.name.clone(),
                            (s.type_params.clone(), s.fields.clone()),
                        );
                    }
                }
                Item::Enum(e) => {
                    let variants: Vec<(String, Vec<Type>)> = e
                        .variants
                        .iter()
                        .map(|v| (v.name.clone(), v.fields.clone()))
                        .collect();
                    self.tables.enums.insert(e.name.clone(), variants);
                }
                _ => {}
            }
        }
    }

    /// v1.1: record the trait declarations and implementations of
    /// the program (the declarations are `Item::Trait` items kept
    /// by the expansion pass; the implementations are
    /// `Program::trait_impls`, recorded when `impl Trait for Type`
    /// was desugared).
    fn collect_traits(&mut self, prog: &Program) {
        for item in &prog.items {
            if let Item::Trait { name, methods, .. } = item {
                self.traits.insert(name.clone(), methods.clone());
            }
        }
        self.trait_impls = prog.trait_impls.clone();
    }

    /// B0a: a bare unit-variant name (e.g. `Red` for `enum Color {
    /// Red }`) that unambiguously names one variant — mirroring
    /// the type checker's `bare_unit_variant`. Returns
    /// (enum name, variant index). Ambiguous names return `None`
    /// (the identifier is then a variable binding, as in the
    /// type checker).
    fn bare_unit_variant(&self, name: &str) -> Option<(String, i64)> {
        let mut found: Option<(String, i64)> = None;
        for (enum_name, variants) in &self.tables.enums {
            for (i, (vname, fields)) in variants.iter().enumerate() {
                if vname == name && fields.is_empty() {
                    if found.is_some() {
                        return None;
                    }
                    found = Some((enum_name.clone(), i as i64));
                }
            }
        }
        found
    }

    /// B0a: look a struct definition up by name: (field names,
    /// field IR types) for the given concrete instantiation.
    fn struct_fields(&mut self, name: &str, args: &[Type]) -> Result<Vec<(String, IrTy)>, String> {
        resolve_struct_fields(name, args, &mut self.tables)
    }

    /// B0a: the IR type of an enum named `name`.
    fn enum_ty(&mut self, name: &str) -> Result<IrTy, String> {
        resolve_user_enum(name, &mut self.tables)
    }

    /// B0a: reserve temps for a value of type `ty` and return the
    /// base temp (one temp for a scalar, `slot_count(ty)` temps
    /// for a composite).
    fn alloc_for_ty(&mut self, ty: &IrTy) -> Temp {
        let n = slot_count(ty);
        if n == 1 {
            self.fresh_temp()
        } else {
            self.fresh_temps(n)
        }
    }

    /// B0a: copy every slot of a value of type `ty` from `src`
    /// into the pointer in `ptr` (used for struct/tuple returns
    /// through the hidden out-pointer).
    fn emit_store_value_through(&mut self, ptr: Temp, src: Temp, ty: &IrTy) {
        for i in 0..slot_count(ty) {
            self.emit(IrInstr::StoreOff {
                base: ptr,
                offset: -((i * 8) as i64),
                src: src + i as u32,
            });
        }
    }

    /// v4.9 stage 0: load every slot of a value of type `ty`
    /// through the pointer in `ptr` into fresh temps (the
    /// inverse of `emit_store_value_through`). A multi-slot
    /// pointee (struct / tuple / SIMD vector) behind a
    /// reference lives in descending stack slots, so slot `i`
    /// is at byte offset `-8*i` from the base pointer. The
    /// deref paths used to load/store a single slot here,
    /// silently corrupting the other half of the value; the
    /// Ferra-written compiler already moved all slots.
    fn emit_load_value_through(&mut self, ptr: Temp, ty: &IrTy) -> Temp {
        let dest = self.alloc_for_ty(ty);
        for i in 0..slot_count(ty) {
            self.emit(IrInstr::LoadOff {
                dest: dest + i as u32,
                base: ptr,
                offset: -((i * 8) as i64),
            });
        }
        dest
    }

    /// B0a: emit a `Return` for a value in `src` of type `ty`:
    /// struct/tuple values are stored through the hidden
    /// out-pointer and return with no value in `%rax`; every other
    /// type returns its temp in `%rax` as before. Callers must
    /// already have dropped every other owned value (see
    /// `drop_scopes_above` at the call sites).
    fn emit_return(&mut self, src: Option<(Temp, IrTy)>) {
        match src {
            Some((t, ty)) if matches!(ty, IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Simd(_)) => {
                let ptr = self.cur_ret_ptr.expect(
                    "internal error: struct/tuple return without an out-pointer",
                );
                self.emit_store_value_through(ptr, t, &ty);
                self.emit(IrInstr::Return { src: None });
            }
            Some((t, _)) => {
                self.emit(IrInstr::Return { src: Some(t) });
            }
            None => {
                if let Some(ptr) = self.cur_ret_ptr {
                    // Defensive zero return (unreachable after
                    // typechecking): zero the out-pointer slots.
                    let n = slot_count(&self.cur_ret.clone());
                    for i in 0..n {
                        let z = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: z, val: 0 });
                        self.emit(IrInstr::StoreOff {
                            base: ptr,
                            offset: -((i * 8) as i64),
                            src: z,
                        });
                    }
                }
                self.emit(IrInstr::Return { src: None });
            }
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
        self.multi.push((base, n as u32));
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
    /// need a `Drop` when their owner goes away. B0a: a struct /
    /// tuple / array is a heap type when any of its (flattened)
    /// fields is, and a user enum is always a heap type (its box
    /// is heap-allocated even for a unit-only enum).
    fn is_heap_ty(ty: &IrTy) -> bool {
        match ty {
            IrTy::String | IrTy::Box(_) | IrTy::Vec(_) | IrTy::Slice(_)
            | IrTy::Option(_) | IrTy::Result(_, _) | IrTy::Enum { .. }
            | IrTy::Map(_) | IrTy::Guard(_)
            // v1.3: a live `Sender` / `Receiver` local must be
            // dropped at scope end (decrement / close).
            | IrTy::Sender(_) | IrTy::Receiver(_)
            // `std::net`: a live socket handle local must be
            // dropped at scope end (close the fd).
            | IrTy::TcpListener | IrTy::TcpStream | IrTy::UdpSocket
            // v4.0: a live `dyn Trait` local must be dropped at
            // scope end (vtable drop + free the box).
            | IrTy::Dyn(_)
            // v4.11: a live closure local must be dropped at
            // scope end (environment drop function).
            | IrTy::Fn(_, _) => true,
            IrTy::Struct { fields, .. } => fields.iter().any(Self::is_heap_ty),
            IrTy::Tuple(elems) => elems.iter().any(Self::is_heap_ty),
            IrTy::Array(elem, _) => Self::is_heap_ty(elem),
            _ => false,
        }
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
            IrTy::Enum { .. } => DropKind::Enum,
            // v4.0: a trait object drops via its vtable.
            IrTy::Dyn(_) => DropKind::Dyn,
            // v4.11: a closure drops via its environment.
            IrTy::Fn(_, _) => DropKind::Closure,
            _ => unreachable!("drop_kind called on a non-heap type"),
        }
    }

    /// Drop the heap value in `src` of type `ty`, including any
    /// heap payload it owns (Phase 7): for an `Option`/`Result`,
    /// load the tag once, drop the live payload when it is a heap
    /// value, then free the box exactly once. For `Vec<String>`,
    /// drop each element `String` first. Anything else is a single
    /// `Drop`. B0a: for a struct/tuple/array, drop each heap field
    /// / element in place; for a user enum, drop the live variant's
    /// heap payload fields, then free the box.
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
            IrTy::Struct { fields, .. } | IrTy::Tuple(fields) => {
                // Drop each heap field in place, highest slot
                // first (a field built from another drops after
                // it, mirroring `drop_scopes_above`).
                let offsets = field_offsets(fields);
                for (i, fty) in fields.iter().enumerate().rev() {
                    if Self::is_heap_ty(fty) {
                        self.emit_drop_value(src + offsets[i] as u32, fty);
                    }
                }
            }
            IrTy::Array(elem, n) => {
                if Self::is_heap_ty(elem) {
                    for i in (0..*n).rev() {
                        let base = src + (i * slot_count(elem)) as u32;
                        self.emit_drop_value(base, elem);
                    }
                }
            }
            IrTy::Enum { variants, .. } => {
                // Drop the live variant's heap payload fields,
                // then free the box exactly once.
                let tag = self.fresh_temp();
                self.emit(IrInstr::EnumTag { dest: tag, src });
                for (i, fields) in variants.iter().enumerate() {
                    self.emit_drop_enum_payload_if_tag(src, tag, i as i64, fields);
                }
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::Enum,
                });
            }
            // B0c (G-10): drop a map's four internal `Vec`s (the
            // keys `Vec<String>` drops its elements too, via
            // `VecStr`), then free the header box itself (an
            // `EnumNewMulti` box, freed like any enum box). Field
            // offsets: buckets 8, keys 16, vals 24, next 32, live
            // 40 (see the `IrTy::Map` doc comment).
            IrTy::Map(val_ty) => {
                for (off, elem) in [
                    (8, IrTy::Int),
                    (16, IrTy::String),
                    (24, (**val_ty).clone()),
                    (32, IrTy::Int),
                    (40, IrTy::Bool),
                ] {
                    let vec = self.fresh_temp();
                    self.emit(IrInstr::LoadOff {
                        dest: vec,
                        base: src,
                        offset: off,
                    });
                    self.emit_drop_value(vec, &IrTy::Vec(Box::new(elem)));
                }
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::Enum,
                });
            }
            // v1.2: dropping a guard unlocks its mutex (the box
            // itself is never freed — see `IrTy::Mutex`). The
            // `Drop` emitter calls `ferra_mutex_unlock`, which
            // stores 0 to the lock word.
            // v4.11: `Vec<(String, V)>` — drop every boxed
            // tuple element (its heap fields, then the box),
            // then the Vec header.
            IrTy::Vec(inner)
                if matches!(inner.as_ref(), IrTy::Tuple(_)) =>
            {
                let fields = match inner.as_ref() {
                    IrTy::Tuple(f) => f.clone(),
                    _ => unreachable!(),
                };
                self.drop_vec_tuple_elems(src, &fields, None);
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::Vec,
                });
            }
            IrTy::Guard(_) => {
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::MutexGuard,
                });
            }
            // v1.3: dropping a sender decrements the channel
            // box's sender count (`ferra_channel_sender_drop`);
            // dropping a receiver closes the channel
            // (`ferra_channel_receiver_drop`). Both helpers are
            // null-safe, so dropping a moved-from (zeroed) slot
            // is a no-op — mirroring the guard drop above.
            IrTy::Sender(_) => {
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::Sender,
                });
            }
            IrTy::Receiver(_) => {
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::Receiver,
                });
            }
            // `std::net`: dropping a socket handle closes its
            // fd (`ferra_net_close`). The helper is null-safe,
            // so dropping a moved-from (zeroed) slot is a no-op
            // — mirroring the guard / channel drops above.
            IrTy::TcpListener | IrTy::TcpStream | IrTy::UdpSocket => {
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::NetSocket,
                });
            }
            // v4.11: dropping a closure calls the drop
            // function in the environment's slot 1 with the
            // environment pointer (it drops the move captures
            // and frees the box). The emitter implements
            // `DropKind::Closure` (null-safe).
            IrTy::Fn(_, _) => {
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::Closure,
                });
            }
            // v4.11: `Vec<fn(...) -> ...>` — drop every
            // element environment, then the Vec header.
            IrTy::Vec(inner) if matches!(inner.as_ref(), IrTy::Fn(_, _)) => {
                self.drop_vec_closure_elems(src);
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::Vec,
                });
            }
            // v4.0: dropping a trait object calls the drop
            // function in its vtable with the data pointer,
            // then frees the `[vtable, data]` box. The emitter
            // implements `DropKind::Dyn` (null-safe, like the
            // other handle drops).
            IrTy::Dyn(_) => {
                self.emit(IrInstr::Drop {
                    src,
                    kind: DropKind::Dyn,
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

    /// B0a: if the user-enum box in `src` has tag `live_tag`
    /// (already loaded into `tag`), drop the heap fields of that
    /// variant's payload — each field's slots are loaded out of
    /// the box (`LoadOff` at `8 + 8 * slot`) into fresh temps and
    /// dropped there. No-op when the variant has no heap fields.
    fn emit_drop_enum_payload_if_tag(
        &mut self,
        src: Temp,
        tag: Temp,
        live_tag: i64,
        fields: &[IrTy],
    ) {
        if !fields.iter().any(Self::is_heap_ty) {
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
        let offsets = field_offsets(fields);
        for (i, fty) in fields.iter().enumerate().rev() {
            if Self::is_heap_ty(fty) {
                let base = self.alloc_for_ty(fty);
                for s in 0..slot_count(fty) {
                    self.emit(IrInstr::LoadOff {
                        dest: base + s as u32,
                        base: src,
                        offset: (8 + (offsets[i] + s) * 8) as i64,
                    });
                }
                self.emit_drop_value(base, fty);
            }
        }
        self.emit(IrInstr::Label(done_label));
    }

    /// Load an enum box's payload out of `src` into fresh temps
    /// and return the base temp. A single-slot payload is one
    /// `EnumPayload`; a tuple payload (`Result<(Vec<u8>,
    /// String), String>` from `recv_from` — see
    /// `check_enum_payload`) loads each element out of the box
    /// (`LoadOff` at `8 + 8 * slot`, the `EnumNewMulti` layout).
    fn emit_extract_enum_payload(
        &mut self,
        src: Temp,
        payload_ty: &IrTy,
    ) -> Temp {
        match payload_ty {
            // Tuple (v4.2) and struct (v4.7) payloads: one box
            // slot per element/field after the tag.
            IrTy::Tuple(_) | IrTy::Struct { .. } => {
                let base = self.alloc_for_ty(payload_ty);
                for i in 0..slot_count(payload_ty) {
                    self.emit(IrInstr::LoadOff {
                        dest: base + i as u32,
                        base: src,
                        offset: (8 + i * 8) as i64,
                    });
                }
                base
            }
            _ => {
                let payload = self.fresh_temp();
                self.emit(IrInstr::EnumPayload {
                    dest: payload,
                    src,
                });
                payload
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
        let payload = self.emit_extract_enum_payload(src, payload_ty);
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
    /// an array, a struct or a tuple this copies every slot; anything
    /// else is one slot. No-op when source and destination are the
    /// same temp.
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
            IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Simd(_) => {
                for i in 0..slot_count(ty) {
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
        // B0c (G-35): the function's own line until a statement
        // sets a closer one (see `lower_stmt`).
        self.cur_line = f.line;
        self.cur_col = f.col;
        let sig = self
            .sigs
            .get(&f.name)
            .cloned()
            .ok_or_else(|| format!("internal error: missing signature for `{}`", f.name))?;
        self.temps = 0;
        self.multi.clear();
        self.instrs = Vec::new();
        self.scopes = vec![HashMap::new()];
        self.loops = Vec::new();
        self.cur_ret = sig.ret.clone();
        self.cur_ret_ptr = None;
        self.expected = None;
        // NOTE: `labels` is intentionally NOT reset per function, so
        // label ids stay unique across the whole program.
        // B0a: a struct/tuple return uses a hidden out-pointer,
        // passed by the caller as an extra last argument; its temp
        // is allocated here so `emit_return` can store through it.
        let mut ret_ptr_temp = None;
        if matches!(sig.ret, IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Simd(_)) {
            ret_ptr_temp = Some(self.fresh_temp());
            self.cur_ret_ptr = ret_ptr_temp;
        }
        let mut param_temps = Vec::new();
        for (pname, pty) in &sig.params {
            // B0a: a struct/tuple parameter occupies one temp per
            // slot; the incoming argument is a pointer to the
            // caller's slots (see the B0a ABI note in docs/self-hosting/BOOTSTRAP.md).
            let t = if matches!(pty, IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Simd(_)) {
                self.fresh_temps(slot_count(pty))
            } else {
                self.fresh_temp()
            };
            param_temps.push(t);
            // A heap-typed parameter is owned by this function and is
            // dropped when it returns (unless it is moved out first).
            let owned = Self::is_heap_ty(pty);
            self.declare_var(pname.clone(), t, pty.clone(), owned);
        }
        // B0a: copy each by-pointer struct/tuple parameter's fields
        // out of the caller's slots into this function's own slots.
        // The pointer arrives in the parameter's base slot; save it
        // in a fresh temp first, then load every field through it.
        for (i, (_, pty)) in sig.params.iter().enumerate() {
            if matches!(pty, IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Simd(_)) {
                let base = param_temps[i];
                let ptr = self.fresh_temp();
                self.emit(IrInstr::Copy { dest: ptr, src: base });
                for s in 0..slot_count(pty) {
                    self.emit(IrInstr::LoadOff {
                        dest: base + s as u32,
                        base: ptr,
                        // Stack slots grow down from the base slot.
                        offset: -((s * 8) as i64),
                    });
                }
            }
        }
        // v4.11: the return type is the expected type while
        // lowering the body, so a tail bare function name
        // coerces to a `fn` return type (and a tail closure
        // literal is checked against it). `let` initializers
        // reset the expected type to their annotation, so this
        // only reaches tail positions.
        let ret_expected = sig.ret.clone();
        let tail = self.with_expected(Some(ret_expected), |s| {
            s.lower_block_stmts(&f.body, UseCtx::Move)
        })?;
        match tail {
            Some((t, ty)) => {
                // B0c (G-29): a `&Vec<T>` tail value coerces to a
                // `&[T]` return type.
                let (t, ty) = if matches!(sig.ret, IrTy::Slice(_)) {
                    self.coerce_vec_ptr_to_slice(t, &ty)
                } else {
                    (t, ty)
                };
                // v4.0: a concrete tail value where the function's
                // return type is `dyn Trait` — box it (§8.2).
                let (t, ty) = self.maybe_coerce_to_dyn(t, ty, &sig.ret)?;
                // The tail value moves out to the caller: drop every
                // other owned value, but not the returned temp itself.
                self.drop_scopes_above(0, Some(t));
                self.emit_return(Some((t, ty)));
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
                    if matches!(sig.ret, IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Simd(_)) {
                        self.emit_return(None);
                    } else {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: t, val: 0 });
                        self.emit(IrInstr::Return { src: Some(t) });
                    }
                }
            }
        }
        Ok(IrFn {
            name: f.name.clone(),
            params: sig.params,
            param_temps,
            ret_ptr_temp,
            ret: sig.ret,
            instrs: std::mem::take(&mut self.instrs),
            ntemps: self.temps,
            multi: std::mem::take(&mut self.multi),
        })
    }

    // ---------- v4.0: synthesized functions ----------
    //
    // The async trampolines, the `std::future::sleep` body and the
    // `dyn` drop functions have no Ferra source — they are built
    // directly as IR here, after all user code is lowered (see
    // `lower_with_opts`).

    /// Reset the per-function lowering state the way `lower_fn`
    /// does, for a synthesized function with the given return
    /// type. `labels` is not reset (ids stay unique program-wide).
    fn synth_begin(&mut self, ret: IrTy) {
        self.temps = 0;
        self.multi.clear();
        self.instrs = Vec::new();
        self.scopes = vec![HashMap::new()];
        self.loops = Vec::new();
        self.cur_ret = ret;
        self.cur_ret_ptr = None;
        self.expected = None;
    }

    /// v4.0: the trampoline for the `async fn` named `name`
    /// (docs/design/V4.0.md §8.1.1): `__async_tramp_{name}(box)`
    /// loads each argument out of the heap box the call site
    /// allocated (`[arg0:8][arg1:8]...`), frees the box, and calls
    /// the body `__async_body_{name}`. The trampoline is the thread
    /// function `ferra_thread_spawn` runs, so its own return value
    /// is the task's result (stored in the handle box by the
    /// spawn machinery).
    fn synth_async_tramp(&mut self, name: &str) -> Result<IrFn, String> {
        let body_name = format!("__async_body_{name}");
        self.synth_async_tramp_for(&body_name, &format!("__async_tramp_{name}"))
    }

    /// v4.0: the trampoline for `std::future::sleep` — the body is
    /// the synthesized `__ferra_future_sleep_body`.
    fn synth_future_sleep_tramp(&mut self) -> Result<IrFn, String> {
        self.synth_async_tramp_for(
            "__ferra_future_sleep_body",
            "__async_tramp_future_sleep",
        )
    }

    /// v4.0: the shared trampoline shape, for the body function
    /// named `body_name` (its signature is looked up in
    /// `self.sigs`): one `i64` box-pointer parameter, one
    /// `LoadOff` per body parameter, a `ferra_free` of the box,
    /// then a call to the body with the loaded arguments.
    fn synth_async_tramp_for(
        &mut self,
        body_name: &str,
        tramp_name: &str,
    ) -> Result<IrFn, String> {
        let sig = self.sigs.get(body_name).cloned().ok_or_else(|| {
            format!("internal error: missing signature for `{body_name}`")
        })?;
        self.synth_begin(sig.ret.clone());
        // The single parameter is the args-box pointer.
        let box_ptr = self.fresh_temp();
        self.declare_var("__async_box".to_string(), box_ptr, IrTy::Int, false);
        let mut args = Vec::new();
        for i in 0..sig.params.len() {
            let t = self.fresh_temp();
            self.emit(IrInstr::LoadOff {
                dest: t,
                base: box_ptr,
                offset: (i * 8) as i64,
            });
            args.push(t);
        }
        self.emit(IrInstr::Call {
            dest: None,
            name: "ferra_free".to_string(),
            args: vec![box_ptr],
        });
        let ret = sig.ret.clone();
        if ret == IrTy::Unit {
            self.emit(IrInstr::Call {
                dest: None,
                name: body_name.to_string(),
                args,
            });
            self.emit(IrInstr::Return { src: None });
        } else {
            let dest = self.fresh_temp();
            self.emit(IrInstr::Call {
                dest: Some(dest),
                name: body_name.to_string(),
                args,
            });
            self.emit(IrInstr::Return { src: Some(dest) });
        }
        Ok(IrFn {
            name: tramp_name.to_string(),
            params: vec![("__async_box".to_string(), IrTy::Int)],
            param_temps: vec![box_ptr],
            ret_ptr_temp: None,
            ret,
            instrs: std::mem::take(&mut self.instrs),
            ntemps: self.temps,
            multi: std::mem::take(&mut self.multi),
        })
    }

    /// v4.0: the body of `std::future::sleep` —
    /// `__ferra_future_sleep_body(ms: i64) -> ()` calls
    /// `ferra_thread_sleep` (the same runtime helper
    /// `std::thread::sleep` lowers to) and returns. Its signature
    /// is registered in `self.sigs` so `synth_future_sleep_tramp`
    /// can find it (the body itself is synthesized directly, not
    /// through `lower_fn`).
    fn synth_future_sleep_body(&mut self) -> IrFn {
        self.sigs.insert(
            "__ferra_future_sleep_body".to_string(),
            FnSig {
                params: vec![("ms".to_string(), IrTy::Int)],
                ret: IrTy::Unit,
            },
        );
        self.synth_begin(IrTy::Unit);
        let ms = self.fresh_temp();
        self.declare_var("ms".to_string(), ms, IrTy::Int, false);
        self.emit(IrInstr::Call {
            dest: None,
            name: "ferra_thread_sleep".to_string(),
            args: vec![ms],
        });
        self.emit(IrInstr::Return { src: None });
        IrFn {
            name: "__ferra_future_sleep_body".to_string(),
            params: vec![("ms".to_string(), IrTy::Int)],
            param_temps: vec![ms],
            ret_ptr_temp: None,
            ret: IrTy::Unit,
            instrs: std::mem::take(&mut self.instrs),
            ntemps: self.temps,
            multi: std::mem::take(&mut self.multi),
        }
    }

    /// v4.0: the drop function for the concrete type `concrete`
    /// (docs/design/V4.0.md §8.2.1): `__dyn_drop_{mangle}(data)`
    /// takes the concrete value (one slot — the type checker only
    /// allows single-slot `dyn` coercions) and drops it by running
    /// the ordinary function epilogue: the parameter is declared
    /// owned, so `lower_fn`'s return path drops it. The function
    /// is synthesized by lowering a synthetic `FnItem` with an
    /// empty body, so the drop logic is exactly the normal one.
    // ---------- v4.11: closures ----------
    //
    // A closure value is one slot: a pointer to a heap
    // environment box `[code_ptr:8][drop_ptr:8][capture0:8]...`
    // (docs/design/V4.11.md §5). `code_ptr` is the generated
    // `__closure_<id>(env, params...)`; `drop_ptr` is
    // `__closure_<id>_drop(env)`, which drops the move captures
    // and frees the box. A bare function coerced to a `fn` type
    // gets a `__fnwrap_<name>` wrapper (ignores the env) and a
    // `__fnwrap_<name>_drop` that frees the empty box. Calls
    // load `code_ptr` and use the existing `DynCall` with the
    // env as the hidden first argument; drops use
    // `DropKind::Closure` (`ferra_closure_drop`).

    /// Queue a closure's synthesized functions for lowering
    /// (once per closure id).
    fn queue_closure(&mut self, info: &ClosureInfo) {
        let name = format!("__closure_{}", info.id);
        if self.synth_seen.insert(name) {
            self.synth_queue
                .push(SynthFn::Closure(info.clone()));
        }
    }

    /// Queue a bare-function wrapper's synthesized functions
    /// (once per function name).
    fn queue_fnwrap(&mut self, fname: &str) {
        let name = format!("__fnwrap_{fname}");
        if self.synth_seen.insert(name) {
            self.synth_queue
                .push(SynthFn::FnWrap(fname.to_string()));
        }
    }

    /// Allocate an environment box of `slots` slots, store the
    /// code/drop function addresses in slots 0/1, and return
    /// the box temp. The caller stores captures from slot 2.
    fn build_env_box(
        &mut self,
        code_name: &str,
        drop_name: &str,
        slots: usize,
    ) -> Temp {
        let size = self.const_val((slots * 8) as i64);
        let env = self.call_runtime("ferra_alloc", vec![size]);
        let code = self.fresh_temp();
        self.emit(IrInstr::FnAddr {
            dest: code,
            name: code_name.to_string(),
        });
        self.emit(IrInstr::StoreOff {
            base: env,
            offset: 0,
            src: code,
        });
        let drop = self.fresh_temp();
        self.emit(IrInstr::FnAddr {
            dest: drop,
            name: drop_name.to_string(),
        });
        self.emit(IrInstr::StoreOff {
            base: env,
            offset: 8,
            src: drop,
        });
        env
    }

    /// Lower a closure literal: build its environment box,
    /// moving (or copying, for `Copy` types) each capture into
    /// it, and queue the synthesized body/drop functions. The
    /// signature and capture list come from the type checker's
    /// record (`Program::closures`); a missing record means the
    /// program reached codegen without type checking.
    fn lower_closure_literal(
        &mut self,
        id: usize,
        line: usize,
    ) -> Result<(Temp, IrTy), String> {
        let info = self.closures.get(&id).cloned().ok_or_else(|| {
            format!(
                "internal error: closure at line {line} has no type-checker record (id {id}); closures must be type-checked before codegen"
            )
        })?;
        self.queue_closure(&info);
        let env = self.build_env_box(
            &format!("__closure_{id}"),
            &format!("__closure_{id}_drop"),
            2 + info.captures.len(),
        );
        for (i, (cname, _)) in info.captures.iter().enumerate() {
            // A capture use is a `Move` use: a heap capture
            // moves into the environment (its scope-end drop
            // is skipped), a `Copy` capture is copied.
            let (t, _ty) = self.lower_expr_ctx(
                &Expr::Ident(cname.clone()),
                UseCtx::Move,
            )?;
            self.emit(IrInstr::StoreOff {
                base: env,
                offset: (16 + 8 * i) as i64,
                src: t,
            });
        }
        let mut params = Vec::with_capacity(info.params.len());
        for (_, pty, _) in &info.params {
            params.push(resolve_ty(pty, &mut self.tables)?);
        }
        let ret = resolve_ty(&info.ret, &mut self.tables)?;
        Ok((env, IrTy::Fn(params, Box::new(ret))))
    }

    /// Lower a bare function name coerced to a `fn` type: an
    /// empty environment box whose code pointer is the
    /// `__fnwrap_<name>` wrapper. The caller has checked the
    /// name is a function (not a local variable).
    fn lower_fn_coercion(
        &mut self,
        fname: &str,
    ) -> Result<(Temp, IrTy), String> {
        if self.async_fns.contains_key(fname) {
            return err(format!(
                "`{fname}` is an `async fn` and cannot be used as a function value"
            ));
        }
        let sig = self.sigs.get(fname).cloned().ok_or_else(|| {
            format!(
                "internal error: function `{fname}` used as a value has no signature"
            )
        })?;
        self.queue_fnwrap(fname);
        let env = self.build_env_box(
            &format!("__fnwrap_{fname}"),
            &format!("__fnwrap_{fname}_drop"),
            2,
        );
        let params: Vec<IrTy> =
            sig.params.iter().map(|(_, t)| t.clone()).collect();
        Ok((env, IrTy::Fn(params, Box::new(sig.ret))))
    }

    /// Synthesize `__closure_<id>(env, params...) -> ret`: load
    /// each capture out of the environment into a non-owning
    /// temp (the environment owns it; the body only reads it),
    /// then lower the body like a function body. Heap
    /// parameters are owned and dropped on return, exactly
    /// like a named function's.
    fn synth_closure(
        &mut self,
        info: &ClosureInfo,
    ) -> Result<IrFn, String> {
        let name = format!("__closure_{}", info.id);
        let mut params: Vec<(String, IrTy)> =
            vec![("__closure_env".to_string(), IrTy::Int)];
        for (pname, pty, _) in &info.params {
            params.push((
                pname.clone(),
                resolve_ty(pty, &mut self.tables)?,
            ));
        }
        let ret = resolve_ty(&info.ret, &mut self.tables)?;
        self.cur_line = info.line;
        self.cur_col = 1;
        self.synth_begin(ret.clone());
        let mut param_temps = Vec::new();
        for (pname, pty) in &params {
            let t = self.fresh_temp();
            param_temps.push(t);
            let owned = Self::is_heap_ty(pty);
            self.declare_var(pname.clone(), t, pty.clone(), owned);
        }
        let env = param_temps[0];
        for (i, (cname, cty)) in info.captures.iter().enumerate() {
            let ty = resolve_ty(cty, &mut self.tables)?;
            let t = self.fresh_temp();
            self.emit(IrInstr::LoadOff {
                dest: t,
                base: env,
                offset: (16 + 8 * i) as i64,
            });
            // Non-owning: the environment drops the capture
            // when the closure value itself drops.
            self.declare_var(cname.clone(), t, ty, false);
        }
        let tail = match &info.body {
            Expr::Block(stmts) => {
                let ret2 = ret.clone();
                self.with_expected(Some(ret2), |s| {
                    s.lower_block_stmts(stmts, UseCtx::Move)
                })?
            }
            body => {
                let ret2 = ret.clone();
                let v = self.with_expected(Some(ret2), |s| {
                    s.lower_expr_ctx(body, UseCtx::Move)
                })?;
                Some(v)
            }
        };
        match tail {
            Some((t, ty)) => {
                let (t, ty) = self.maybe_coerce_to_dyn(t, ty, &ret)?;
                self.drop_scopes_above(0, Some(t));
                self.emit_return(Some((t, ty)));
            }
            None => {
                self.drop_scopes_above(0, None);
                if ret == IrTy::Unit {
                    self.emit(IrInstr::Return { src: None });
                } else {
                    // Every path returns (type checker); a
                    // defensive zero, like `lower_fn`.
                    let t = self.fresh_temp();
                    self.emit(IrInstr::Const { dest: t, val: 0 });
                    self.emit(IrInstr::Return { src: Some(t) });
                }
            }
        }
        Ok(IrFn {
            name,
            params,
            param_temps,
            ret_ptr_temp: None,
            ret,
            instrs: std::mem::take(&mut self.instrs),
            ntemps: self.temps,
            multi: std::mem::take(&mut self.multi),
        })
    }

    /// Synthesize `__closure_<id>_drop(env)`: drop each move
    /// capture in place, then free the box. `Copy` captures
    /// need no drop. Called through `ferra_closure_drop`,
    /// which tail-calls the drop pointer in slot 1.
    fn synth_closure_drop(
        &mut self,
        info: &ClosureInfo,
    ) -> Result<IrFn, String> {
        let name = format!("__closure_{}_drop", info.id);
        self.synth_begin(IrTy::Unit);
        let env = self.fresh_temp();
        self.declare_var(
            "__closure_env".to_string(),
            env,
            IrTy::Int,
            false,
        );
        for (i, (_, cty)) in info.captures.iter().enumerate() {
            let ty = resolve_ty(cty, &mut self.tables)?;
            if Self::is_heap_ty(&ty) {
                let t = self.fresh_temp();
                self.emit(IrInstr::LoadOff {
                    dest: t,
                    base: env,
                    offset: (16 + 8 * i) as i64,
                });
                self.emit_drop_value(t, &ty);
            }
        }
        self.emit(IrInstr::Call {
            dest: None,
            name: "ferra_free".to_string(),
            args: vec![env],
        });
        self.emit(IrInstr::Return { src: None });
        Ok(IrFn {
            name,
            params: vec![("__closure_env".to_string(), IrTy::Int)],
            param_temps: vec![env],
            ret_ptr_temp: None,
            ret: IrTy::Unit,
            instrs: std::mem::take(&mut self.instrs),
            ntemps: self.temps,
            multi: std::mem::take(&mut self.multi),
        })
    }

    /// Synthesize `__fnwrap_<name>(env, params...) -> ret`:
    /// ignore the environment and call the named function.
    fn synth_fnwrap(&mut self, fname: &str) -> Result<IrFn, String> {
        let sig = self.sigs.get(fname).cloned().ok_or_else(|| {
            format!("internal error: missing signature for `{fname}`")
        })?;
        let mut params: Vec<(String, IrTy)> =
            vec![("__closure_env".to_string(), IrTy::Int)];
        params.extend(sig.params.iter().cloned());
        let ret = sig.ret.clone();
        self.synth_begin(ret.clone());
        let mut param_temps = Vec::new();
        for (pname, pty) in &params {
            let t = self.fresh_temp();
            param_temps.push(t);
            self.declare_var(pname.clone(), t, pty.clone(), false);
        }
        let args: Vec<Temp> = param_temps[1..].to_vec();
        if ret == IrTy::Unit {
            self.emit(IrInstr::Call {
                dest: None,
                name: fname.to_string(),
                args,
            });
            self.emit(IrInstr::Return { src: None });
        } else {
            let dest = self.fresh_temp();
            self.emit(IrInstr::Call {
                dest: Some(dest),
                name: fname.to_string(),
                args,
            });
            self.emit(IrInstr::Return { src: Some(dest) });
        }
        Ok(IrFn {
            name: format!("__fnwrap_{fname}"),
            params,
            param_temps,
            ret_ptr_temp: None,
            ret,
            instrs: std::mem::take(&mut self.instrs),
            ntemps: self.temps,
            multi: std::mem::take(&mut self.multi),
        })
    }

    /// Synthesize `__fnwrap_<name>_drop(env)`: free the empty
    /// environment box.
    fn synth_fnwrap_drop(
        &mut self,
        fname: &str,
    ) -> Result<IrFn, String> {
        self.synth_begin(IrTy::Unit);
        let env = self.fresh_temp();
        self.declare_var(
            "__closure_env".to_string(),
            env,
            IrTy::Int,
            false,
        );
        self.emit(IrInstr::Call {
            dest: None,
            name: "ferra_free".to_string(),
            args: vec![env],
        });
        self.emit(IrInstr::Return { src: None });
        Ok(IrFn {
            name: format!("__fnwrap_{fname}_drop"),
            params: vec![("__closure_env".to_string(), IrTy::Int)],
            param_temps: vec![env],
            ret_ptr_temp: None,
            ret: IrTy::Unit,
            instrs: std::mem::take(&mut self.instrs),
            ntemps: self.temps,
            multi: std::mem::take(&mut self.multi),
        })
    }

    /// Lower the callable argument of an iterator adapter /
    /// `sort_by` (v4.11): a bare function name (direct call,
    /// the pre-closure form), a closure literal (a fresh
    /// environment the caller drops after the loop), or any
    /// other `fn`-typed expression (borrowed — a closure
    /// variable is not moved or dropped by the adapter).
    /// Returns the callable and its return type.
    fn lower_callable(
        &mut self,
        e: &Expr,
        ctx_name: &str,
    ) -> Result<(Callable, IrTy), String> {
        if let Expr::Ident(name) = e {
            if self.lookup_var(name).is_none()
                && self.sigs.contains_key(name)
            {
                let ret = self.sigs[name].ret.clone();
                return Ok((Callable::Bare(name.clone()), ret));
            }
        }
        let owned = matches!(e, Expr::Closure { .. } | Expr::Call { .. });
        let (env, ty) = if owned {
            self.lower_expr_ctx(e, UseCtx::Move)?
        } else {
            self.lower_expr(e)?
        };
        match ty {
            IrTy::Fn(_, ret) => {
                let code = self.fresh_temp();
                self.emit(IrInstr::LoadOff {
                    dest: code,
                    base: env,
                    offset: 0,
                });
                Ok((
                    Callable::Env { env, code, owned },
                    *ret,
                ))
            }
            _ => err(format!(
                "`{ctx_name}()` expects a function or closure, found `{ty}`"
            )),
        }
    }

    /// Emit one call through a `Callable` (adapter element,
    /// sort comparison): a direct `Call` for a bare function,
    /// a `DynCall` with the environment first for a closure.
    fn emit_callable_call(
        &mut self,
        dest: Temp,
        callable: &Callable,
        args: Vec<Temp>,
    ) {
        match callable {
            Callable::Bare(name) => {
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: name.clone(),
                    args,
                });
            }
            Callable::Env { env, code, .. } => {
                let mut all = vec![*env];
                all.extend(args);
                self.emit(IrInstr::DynCall {
                    dest: Some(dest),
                    fn_ptr: *code,
                    args: all,
                });
            }
        }
    }

    /// Drop a callable's environment when the adapter created
    /// it (closure literal / call result); a borrowed closure
    /// variable and a bare function own nothing here.
    fn drop_callable(&mut self, callable: &Callable) {
        if let Callable::Env {
            env,
            owned: true,
            ..
        } = callable
        {
            self.emit(IrInstr::Drop {
                src: *env,
                kind: DropKind::Closure,
            });
        }
    }

    /// v4.11: drop every element environment of a
    /// `Vec<fn(...) -> ...>` (the header is freed by the
    /// caller). Elements moved out by `pop` are already
    /// removed from the length, so each live element drops
    /// exactly once.
    fn drop_vec_closure_elems(&mut self, vec: Temp) {
        let n = self.fresh_temp();
        self.emit(IrInstr::VecLen { dest: n, src: vec });
        let one = self.const_val(1);
        let i = self.const_val(0);
        let top = self.fresh_label();
        let done = self.fresh_label();
        self.emit(IrInstr::Label(top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: i,
            rhs: n,
        });
        self.emit(IrInstr::JumpIfNot { cond, label: done });
        let elem = self.map_vec_elem(vec, i);
        self.emit(IrInstr::Drop {
            src: elem,
            kind: DropKind::Closure,
        });
        let i_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i_next,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: i, src: i_next });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
    }

    /// Lower a call through a closure/function value
    /// (`f(args)`, `s.f(args)`, `v[0](args)`, `(|x| x)(args)`):
    /// load the code pointer from the environment and
    /// `DynCall` with the env as the hidden first argument.
    /// `owned_env` drops the environment after the call (a
    /// closure literal / call-result callee); a closure
    /// variable is only borrowed.
    fn lower_fn_value_call(
        &mut self,
        env: Temp,
        params: &[IrTy],
        ret: &IrTy,
        args: &[Expr],
        owned_env: bool,
    ) -> Result<(Temp, IrTy), String> {
        if args.len() != params.len() {
            return err(format!(
                "closure takes {} argument(s), got {}",
                params.len(),
                args.len()
            ));
        }
        let code = self.fresh_temp();
        self.emit(IrInstr::LoadOff {
            dest: code,
            base: env,
            offset: 0,
        });
        let mut call_args = vec![env];
        for (arg, pty) in args.iter().zip(params.iter()) {
            let (t, ty) = self.with_expected(Some(pty.clone()), |s| {
                s.lower_expr_ctx(arg, UseCtx::Move)
            })?;
            let (t, ty) = self.maybe_coerce_to_dyn(t, ty, pty)?;
            call_args.push(self.call_arg_temp(t, &ty));
        }
        let result = if *ret == IrTy::Unit {
            self.emit(IrInstr::DynCall {
                dest: None,
                fn_ptr: code,
                args: call_args,
            });
            let t = self.fresh_temp();
            self.emit(IrInstr::Const { dest: t, val: 0 });
            (t, IrTy::Unit)
        } else {
            let dest = self.fresh_temp();
            self.emit(IrInstr::DynCall {
                dest: Some(dest),
                fn_ptr: code,
                args: call_args,
            });
            (dest, ret.clone())
        };
        if owned_env {
            self.emit(IrInstr::Drop {
                src: env,
                kind: DropKind::Closure,
            });
        }
        Ok(result)
    }

    fn synth_dyn_drop(&mut self, concrete: &Type) -> Result<IrFn, String> {
        let mangle = crate::ast::type_mangle(concrete);
        let name = format!("__dyn_drop_{mangle}");
        let f = FnItem {
            name: name.clone(),
            is_unsafe: false,
            is_async: false,
            type_params: Vec::new(),
            params: vec![Param {
                name: "data".to_string(),
                ty: concrete.clone(),
            }],
            ret: None,
            body: Vec::new(),
            line: 0,
            col: 0,
        };
        let param_ty = resolve_ty(concrete, &mut self.tables)?;
        self.sigs.insert(
            name.clone(),
            FnSig {
                params: vec![("data".to_string(), param_ty)],
                ret: IrTy::Unit,
            },
        );
        self.lower_fn(&f)
    }

    /// v4.0: coerce the single-slot value in temp `t` (of the
    /// concrete AST type `ty`) to a `dyn Trait` object (§8.2):
    /// allocate a 16-byte box, store the vtable address
    /// (`VTableAddr` — the emitter resolves the
    /// `__vtable_{Trait}_{mangle}` symbol) at offset 0 and the
    /// data slot at offset 8, and record the (trait, concrete
    /// type) pair so `lower()` emits the vtable and the
    /// `__dyn_drop_*` function. The type checker guarantees the
    /// value is single-slot, reference-free and implements the
    /// trait; this is only called at positions whose expected
    /// type is the `dyn` type (never on a sub-expression).
    fn coerce_to_dyn(
        &mut self,
        t: Temp,
        ty: &Type,
        tr: &str,
    ) -> Result<(Temp, IrTy), String> {
        // Record the (trait, concrete type) pair once (a `Vec`
        // dedup — `Type` has no `Hash`/`Eq`).
        if !self
            .dyn_vtables
            .iter()
            .any(|(t, c)| t == tr && c == ty)
        {
            self.dyn_vtables.push((tr.to_string(), ty.clone()));
        }
        let size = self.const_val(16);
        let box_ptr = self.call_runtime("ferra_alloc", vec![size]);
        let vt = self.fresh_temp();
        self.emit(IrInstr::VTableAddr {
            dest: vt,
            trait_name: tr.to_string(),
            concrete: ty.clone(),
        });
        self.emit(IrInstr::StoreOff {
            base: box_ptr,
            offset: 0,
            src: vt,
        });
        self.emit(IrInstr::StoreOff {
            base: box_ptr,
            offset: 8,
            src: t,
        });
        Ok((box_ptr, IrTy::Dyn(tr.to_string())))
    }

    /// v4.0: if `expected` is a `dyn Trait` type and `ty` is not
    /// already that `dyn` type, coerce the value in `t` to the
    /// trait object (§8.2). Returns the (possibly new) temp and
    /// type. The concrete type is recovered from `ty` via
    /// `ir_ty_to_ast` (the type checker guarantees the value is
    /// a single-slot, reference-free value implementing the
    /// trait). A value that is already `dyn` moves as-is.
    fn maybe_coerce_to_dyn(
        &mut self,
        t: Temp,
        ty: IrTy,
        expected: &IrTy,
    ) -> Result<(Temp, IrTy), String> {
        if let IrTy::Dyn(tr) = expected {
            if !matches!(&ty, IrTy::Dyn(_)) {
                let concrete = ir_ty_to_ast(&ty);
                return self.coerce_to_dyn(t, &concrete, tr);
            }
        }
        Ok((t, ty))
    }

    /// v4.0: lower a call to an `async fn` (or to
    /// `std::future::sleep`, whose body is the synthesized
    /// `__ferra_future_sleep_body`): lower each argument in
    /// `Move` context with its parameter type as the expected
    /// type, allocate the args box (`8 * max(1, n)` bytes),
    /// store each argument at `8 * i`, spawn the trampoline
    /// named `tramp_name` via `ferra_thread_spawn`, and return
    /// the handle as a `Future<R>` (`ret_ty` is the async
    /// function's declared return type). `param_tys` are the
    /// body function's parameter IR types, in order.
    fn lower_async_call(
        &mut self,
        args: &[Expr],
        param_tys: &[IrTy],
        ret_ty: IrTy,
        tramp_name: &str,
        called_async_name: Option<&str>,
    ) -> Result<(Temp, IrTy), String> {
        if let Some(name) = called_async_name {
            self.called_async.insert(name.to_string());
        }
        let mut arg_temps = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            let expected = param_tys.get(i).cloned();
            let (t, _ty) =
                self.with_expected(expected, |s| s.lower_expr_ctx(arg, UseCtx::Move))?;
            arg_temps.push(t);
        }
        let n = args.len().max(1);
        let size = self.const_val((n * 8) as i64);
        let box_ptr = self.call_runtime("ferra_alloc", vec![size]);
        for (i, t) in arg_temps.iter().enumerate() {
            self.emit(IrInstr::StoreOff {
                base: box_ptr,
                offset: (i * 8) as i64,
                src: *t,
            });
        }
        let tramp = self.fresh_temp();
        self.emit(IrInstr::FnAddr {
            dest: tramp,
            name: tramp_name.to_string(),
        });
        let handle = self.call_runtime("ferra_thread_spawn", vec![tramp, box_ptr]);
        Ok((handle, IrTy::Future(Box::new(ret_ty))))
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
        // B0c (G-35): record the statement's line, so a codegen
        // rejection inside it (including inside a nested expression,
        // which carries no line of its own) reports this line.
        // `break` / `continue` carry no line; they keep the
        // enclosing statement's.
        match stmt {
            Stmt::Let { line, .. }
            | Stmt::LetTuple { line, .. }
            | Stmt::Return(_, line)
            | Stmt::Expr(_, _, line)
            | Stmt::Assign { line, .. } => {
                self.cur_line = *line;
                self.cur_col = 1;
            }
            Stmt::Break | Stmt::Continue => {}
        }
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
                    Some(t) => Some(resolve_local_ty(t, &mut self.tables)?),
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
                        // B0c (G-29): a `&Vec<T>` initializer coerces
                        // to an annotated `&[T]` type.
                        let (vt, vty) = match &ann_ty {
                            Some(IrTy::Slice(_)) => {
                                self.coerce_vec_ptr_to_slice(vt, &vty)
                            }
                            _ => (vt, vty),
                        };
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
                            // B0c (G-10): a `HashMap::new()` without
                            // context defaults its value type to
                            // `i32`; an annotation wins, as for `Vec`.
                            (Some(ann @ IrTy::Map(_)), IrTy::Map(_)) => {
                                ann.clone()
                            }
                            (Some(ann @ IrTy::Option(_)), IrTy::Option(_)) => {
                                ann.clone()
                            }
                            (Some(ann @ IrTy::Result(_, _)), IrTy::Result(_, _)) => {
                                ann.clone()
                            }
                            // v3.1.0: a raw-pointer annotation is
                            // authoritative for the element size
                            // (`let p: *mut u16 = ...` stores 2-byte
                            // elements, not 8-byte slots).
                            (Some(ann @ IrTy::RawPtr { .. }), IrTy::RawPtr { .. }) => {
                                ann.clone()
                            }
                            _ => vty,
                        };
                        // v4.0: a concrete value initializes a
                        // `dyn Trait` variable — box it (§8.2).
                        let (vt, vty) = match &ann_ty {
                            Some(ann) => {
                                self.maybe_coerce_to_dyn(vt, vty, ann)?
                            }
                            None => (vt, vty),
                        };
                        let owned = Self::is_heap_ty(&vty);
                        let dest = self.alloc_for_ty(&vty);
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
                        // Zero-init every slot (a struct/tuple/array
                        // has more than one).
                        let dest = self.alloc_for_ty(&ty);
                        for i in 0..slot_count(&ty) {
                            self.emit(IrInstr::Const {
                                dest: dest + i as u32,
                                val: 0,
                            });
                        }
                        self.declare_var(name.clone(), dest, ty, false);
                    }
                }
                Ok(())
            }
            // v1.3: `let (a, b) = expr;` — the value must lower
            // to a tuple of the same arity (the type checker
            // guarantees this). Each element is copied to its own
            // fresh temps and declared under its name, so each
            // element owns its slots independently: the tuple
            // value itself is a transient and is never dropped,
            // and a `Move` element (e.g. a `Sender`) drops exactly
            // once, through its own name.
            Stmt::LetTuple {
                names,
                value,
                ty,
                ..
            } => {
                let ann_ty = match ty {
                    Some(t) => Some(resolve_local_ty(t, &mut self.tables)?),
                    None => None,
                };
                let (vt, vty) = self.with_expected(ann_ty.clone(), |s| {
                    s.lower_expr_ctx(value, UseCtx::Move)
                })?;
                let elems = match &vty {
                    IrTy::Tuple(elems) if elems.len() == names.len() => {
                        elems.clone()
                    }
                    _ => {
                        return err(format!(
                            "cannot destructure a value of type `{vty}` into {} name(s); expected a tuple",
                            names.len()
                        ));
                    }
                };
                let offsets = field_offsets(&elems);
                for (i, (name, ety)) in
                    names.iter().zip(elems.iter()).enumerate()
                {
                    let owned = Self::is_heap_ty(ety);
                    let dest = self.alloc_for_ty(ety);
                    self.emit_copy_value(
                        dest,
                        vt + offsets[i] as u32,
                        ety,
                    );
                    self.declare_var(
                        name.clone(),
                        dest,
                        ety.clone(),
                        owned,
                    );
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
                        let (t, ty) = self.with_expected(Some(ret.clone()), |s| {
                            s.lower_expr_ctx(e, UseCtx::Move)
                        })?;
                        // B0c (G-29): a `&Vec<T>` return value coerces
                        // to a `&[T]` return type.
                        let (t, ty) = if matches!(ret, IrTy::Slice(_)) {
                            self.coerce_vec_ptr_to_slice(t, &ty)
                        } else {
                            (t, ty)
                        };
                        // v4.0: a concrete value returned where the
                        // function's return type is `dyn Trait` —
                        // box it (§8.2).
                        let (t, ty) = self.maybe_coerce_to_dyn(t, ty, &ret)?;
                        self.drop_scopes_above(0, Some(t));
                        self.emit_return(Some((t, ty)));
                    }
                    None => {
                        self.drop_scopes_above(0, None);
                        self.emit_return(None);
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
                        // v4.11: the target's type is the
                        // expected type, so `f = some_fn;`
                        // coerces the bare function name.
                        let target_ty = match target.as_ref() {
                            Expr::Ident(name) => {
                                self.lookup_var(name).map(|s| s.ty)
                            }
                            Expr::Field { .. } => {
                                self.base_ir_ty(target)?
                            }
                            _ => None,
                        };
                        let (vt, vty) = self
                            .with_expected(target_ty, |s| {
                                s.lower_expr_ctx(value, UseCtx::Move)
                            })?;
                        // B0c (G-29): assigning a `&Vec<T>` value
                        // into a `&[T]` variable coerces it to a
                        // slice box first.
                        let (vt, _) = match target.as_ref() {
                            Expr::Ident(name) => match self.lookup_var(name) {
                                Some(slot)
                                    if matches!(slot.ty, IrTy::Slice(_)) =>
                                {
                                    self.coerce_vec_ptr_to_slice(vt, &vty)
                                }
                                // v4.0: assigning a concrete value
                                // into a `dyn Trait` variable — box
                                // it (§8.2). `lower_store` drops
                                // the old box.
                                Some(slot) => {
                                    let expected = slot.ty.clone();
                                    self.maybe_coerce_to_dyn(vt, vty, &expected)?
                                }
                                _ => (vt, vty),
                            },
                            // v4.0: assigning a concrete value into
                            // a `dyn Trait` struct field — box it
                            // (§8.2). `base_ir_ty` resolves the
                            // field's type statically, without
                            // lowering the base twice.
                            Expr::Field { .. } => match self.base_ir_ty(target)? {
                                Some(fty) => {
                                    self.maybe_coerce_to_dyn(vt, vty, &fty)?
                                }
                                None => (vt, vty),
                            },
                            _ => (vt, vty),
                        };
                        self.lower_store(target, vt)
                    }
                    AssignOp::AddAssign
                    | AssignOp::SubAssign
                    | AssignOp::MulAssign
                    | AssignOp::DivAssign
                    | AssignOp::ModAssign => {
                        // B0b: `s += x` on a `String` concatenates
                        // (`x` is `&str` or `String`) and stores the
                        // result back; `lower_store` drops the old
                        // buffer. The RHS is only read.
                        if *op == AssignOp::AddAssign {
                            let (tt, tty) = self.lower_place_load(target)?;
                            if tty == IrTy::String {
                                let (vt, vty) = self.lower_expr(value)?;
                                if !matches!(vty, IrTy::Str | IrTy::String) {
                                    return err(format!(
                                        "cannot apply `+=` to `String` and `{vty}` in codegen v0.1"
                                    ));
                                }
                                let dest = self.call_runtime(
                                    "ferra_str_append",
                                    vec![tt, vt],
                                );
                                return self.write_back_moved(
                                    target,
                                    dest,
                                    &IrTy::String,
                                );
                            }
                        }
                        let (tt, tty) = self.lower_place_load(target)?;
                        // v4.8: compound assignment on SIMD vectors.
                        if let IrTy::Simd(kind) = tty {
                            let simd_op = match op {
                                AssignOp::AddAssign => SimdOp::Add,
                                AssignOp::SubAssign => SimdOp::Sub,
                                AssignOp::MulAssign => SimdOp::Mul,
                                AssignOp::DivAssign => SimdOp::Div,
                                _ => {
                                    return err(format!(
                                        "compound assignment `{op:?}` is not supported on `{tty}`"
                                    ))
                                }
                            };
                            let (vt, vty) = self.lower_expr(value)?;
                            if vty != tty {
                                return err(format!(
                                    "compound assignment on `{tty}` with `{vty}` is {NOT_SUPPORTED}; SIMD operands must have the same vector type"
                                ));
                            }
                            let dest = self.alloc_for_ty(&tty);
                            self.emit(IrInstr::Simd {
                                dest,
                                op: simd_op,
                                kind,
                                a: tt,
                                b: vt,
                                c: 0,
                            });
                            return self.lower_store(target, dest);
                        }
                        // v1.1 (floats): `+= -= *= /=` on f64 use
                        // the float ops; `%=` on floats is rejected
                        // by the type checker.
                        let binop = match (&tty, op) {
                            (IrTy::Float, AssignOp::AddAssign) => IrBinOp::FAdd,
                            (IrTy::Float, AssignOp::SubAssign) => IrBinOp::FSub,
                            (IrTy::Float, AssignOp::MulAssign) => IrBinOp::FMul,
                            (IrTy::Float, AssignOp::DivAssign) => IrBinOp::FDiv,
                            (IrTy::Float, _) => {
                                return err(format!(
                                    "compound assignment `{op:?}` is not supported on floats in codegen v0.1"
                                ))
                            }
                            (IrTy::Int, AssignOp::AddAssign) => IrBinOp::Add,
                            (IrTy::Int, AssignOp::SubAssign) => IrBinOp::Sub,
                            (IrTy::Int, AssignOp::MulAssign) => IrBinOp::Mul,
                            (IrTy::Int, AssignOp::DivAssign) => IrBinOp::Div,
                            (IrTy::Int, AssignOp::ModAssign) => IrBinOp::Mod,
                            _ => {
                                return err(format!(
                                    "compound assignment is only supported on integers and floats in codegen v0.1, not `{tty}`"
                                ))
                            }
                        };
                        let (vt, _) = self.lower_expr(value)?;
                        let dest = self.fresh_temp();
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

    /// B0a: the root variable name of a place expression, if it is
    /// a variable or a field chain rooted at one (`p`, `p.inner`).
    fn root_var_name(e: &Expr) -> Option<String> {
        match e {
            Expr::Ident(name) => Some(name.clone()),
            Expr::Field { base, .. } => Self::root_var_name(base),
            _ => None,
        }
    }

    /// B0a: resolve `base.name` to its location and type. Returns
    /// (location, field type, root variable name if the base is a
    /// variable or a field chain on one, base temp + base field
    /// types for a stack (non-pointer) base — the siblings needed
    /// to drop the rest of a struct when one heap field moves out).
    /// Struct fields are found by name (via the struct definition
    /// in `self.tables`), tuple fields by index (`t.0`).
    fn field_loc(
        &mut self,
        base: &Expr,
        name: &str,
    ) -> Result<(FieldLoc, IrTy, Option<String>, Option<(Temp, Vec<IrTy>)>), String> {
        // A nested field path (`vm.h.n0`) whose inner field is a
        // struct/tuple VALUE behind a pointer must stay a location:
        // lowering the inner field as an expression would load a
        // copy and writes/borrows would hit the copy (nested `&mut`
        // bug). `nested_ptr` = (pointer, byte offset of that value).
        let mut nested_ptr: Option<(Temp, i64)> = None;
        let (bt, bty) = match base {
            Expr::Field { base: b2, name: n2 }
                if !matches!(b2.as_ref(), Expr::Index { .. }) =>
            {
                let (loc2, fty2, _, _) = self.field_loc(b2, n2)?;
                if let (FieldLoc::Ptr { ptr, off }, IrTy::Struct { .. } | IrTy::Tuple(_)) =
                    (loc2, &fty2)
                {
                    nested_ptr = Some((ptr, off));
                    (ptr, fty2)
                } else {
                    (self.load_field_value(loc2, &fty2)?, fty2)
                }
            }
            _ => self.lower_expr(base)?,
        };
        // (field types in order, field names for structs, pointer?)
        let (field_tys, field_names, is_ptr): (Vec<IrTy>, Option<Vec<String>>, bool) =
            match &bty {
                IrTy::Struct { name: sname, args: ty_args, .. } => {
                    let ast_args: Vec<Type> =
                        ty_args.iter().map(ir_ty_to_ast).collect();
                    let def = self.struct_fields(sname, &ast_args)?;
                    (
                        def.iter().map(|(_, t)| t.clone()).collect(),
                        Some(def.iter().map(|(n, _)| n.clone()).collect()),
                        false,
                    )
                }
                IrTy::Tuple(elems) => (elems.clone(), None, false),
                IrTy::Ptr(inner) => match inner.as_ref() {
                    IrTy::Struct { name: sname, args: ty_args, .. } => {
                        let ast_args: Vec<Type> =
                            ty_args.iter().map(ir_ty_to_ast).collect();
                        let def = self.struct_fields(sname, &ast_args)?;
                        (
                            def.iter().map(|(_, t)| t.clone()).collect(),
                            Some(def.iter().map(|(n, _)| n.clone()).collect()),
                            true,
                        )
                    }
                    IrTy::Tuple(elems) => (elems.clone(), None, true),
                    _ => {
                        return err(format!(
                            "type `{bty}` has no field `{name}`"
                        ))
                    }
                },
                _ => {
                    return err(format!(
                        "type `{bty}` has no field `{name}`"
                    ))
                }
            };
        let idx = match &field_names {
            Some(names) => names.iter().position(|n| n == name).ok_or_else(|| {
                format!("type `{bty}` has no field `{name}`")
            })?,
            None => name.parse::<usize>().map_err(|_| {
                format!(
                    "tuple field `{name}` is not a valid index; use `.0`, `.1`, ..."
                )
            })?,
        };
        let fty = field_tys.get(idx).cloned().ok_or_else(|| {
            format!("type `{bty}` has no field `{name}`")
        })?;
        let offsets = field_offsets(&field_tys);
        let off = offsets[idx];
        let root = Self::root_var_name(base);
        if is_ptr {
            Ok((
                FieldLoc::Ptr {
                    ptr: bt,
                    // Stack slots grow down from the base slot, so
                    // field `idx` sits at a *negative* byte offset.
                    off: -((off * 8) as i64),
                },
                fty,
                root,
                None,
            ))
        } else if let Some((ptr, base_off)) = nested_ptr {
            Ok((
                FieldLoc::Ptr {
                    ptr,
                    off: base_off - (off * 8) as i64,
                },
                fty,
                root,
                None,
            ))
        } else {
            Ok((
                FieldLoc::Slot(bt + off as u32),
                fty,
                root,
                Some((bt, field_tys)),
            ))
        }
    }

    /// B0a: load the value at a field location into fresh temps
    /// (pointer fields) or return the slot itself (stack fields,
    /// an alias — the caller copies it out when it needs an owned
    /// value).
    fn load_field_value(&mut self, loc: FieldLoc, ty: &IrTy) -> Result<Temp, String> {
        match loc {
            FieldLoc::Slot(t) => Ok(t),
            FieldLoc::Ptr { ptr, off } => {
                let dest = self.alloc_for_ty(ty);
                for s in 0..slot_count(ty) {
                    self.emit(IrInstr::LoadOff {
                        dest: dest + s as u32,
                        base: ptr,
                        offset: off - (s * 8) as i64,
                    });
                }
                Ok(dest)
            }
        }
    }

    /// B0a: store the value in `src` (base temp) into a field
    /// location, slot by slot.
    fn store_field_value(&mut self, loc: FieldLoc, src: Temp, ty: &IrTy) {
        match loc {
            FieldLoc::Slot(t) => self.emit_copy_value(t, src, ty),
            FieldLoc::Ptr { ptr, off } => {
                for s in 0..slot_count(ty) {
                    self.emit(IrInstr::StoreOff {
                        base: ptr,
                        offset: off - (s * 8) as i64,
                        src: src + s as u32,
                    });
                }
            }
        }
    }

    /// B0a: drop the heap value at a field location (the old value
    /// before an assignment, or a sibling field when one heap field
    /// moves out of a struct).
    fn drop_field_value(&mut self, loc: FieldLoc, ty: &IrTy) {
        if !Self::is_heap_ty(ty) {
            return;
        }
        match loc {
            FieldLoc::Slot(t) => self.emit_drop_value(t, ty),
            FieldLoc::Ptr { ptr, off } => {
                let tmp = self.alloc_for_ty(ty);
                for s in 0..slot_count(ty) {
                    self.emit(IrInstr::LoadOff {
                        dest: tmp + s as u32,
                        base: ptr,
                        offset: off - (s * 8) as i64,
                    });
                }
                self.emit_drop_value(tmp, ty);
            }
        }
    }

    /// B0a: mark a variable as owning a heap value (e.g. after a
    /// heap value is assigned into one of its fields).
    fn set_owned(&mut self, name: &str, owned: bool) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(s) = scope.get_mut(name) {
                s.owned = owned;
                return;
            }
        }
    }

    /// v4.11: if `base` is a `Vec<(...)>` (or behind `&Vec`),
    /// its boxed-tuple field types — decided from `base_ir_ty`
    /// without lowering, so callers can special-case
    /// `v[i].0` before the generic field path clones the tuple.
    fn vec_tuple_fields(
        &mut self,
        base: &Expr,
    ) -> Result<Option<Vec<IrTy>>, String> {
        let Some(bt) = self.base_ir_ty(base)? else {
            return Ok(None);
        };
        let bt = match bt {
            IrTy::Ptr(inner) => *inner,
            t => t,
        };
        Ok(match bt {
            IrTy::Vec(elem) => Self::tuple_fields(&elem),
            _ => None,
        })
    }

    /// v4.11: lower `base[index]` where `base` is a
    /// `Vec<(...)>`, returning the element's box temp and field
    /// types; `None` (nothing lowered) for any other base.
    fn lower_index_tuple_box(
        &mut self,
        base: &Expr,
        index: &Expr,
    ) -> Result<Option<(Temp, Vec<IrTy>)>, String> {
        let Some(fields) = self.vec_tuple_fields(base)? else {
            return Ok(None);
        };
        let (bt, bty) = self.lower_expr(base)?;
        let vec = match &bty {
            IrTy::Vec(_) => bt,
            IrTy::Ptr(inner)
                if matches!(inner.as_ref(), IrTy::Vec(_)) =>
            {
                self.load_vec_ptr(bt)
            }
            _ => return Ok(None),
        };
        let (it, _) = self.lower_expr(index)?;
        let addr = self.fresh_temp();
        self.emit(IrInstr::VecIndexAddr {
            dest: addr,
            base: vec,
            index: it,
        });
        let boxed = self.fresh_temp();
        self.emit(IrInstr::Load { dest: boxed, addr });
        Ok(Some((boxed, fields)))
    }

    /// B0a: lower a struct/tuple field access `base.name` in
    /// `ctx`. In a `Move` context with a heap field, the field
    /// moves out of its struct: the struct's other heap fields are
    /// dropped here (the borrow checker already moved the whole
    /// struct, so they would otherwise leak), and the root variable
    /// is marked moved. Moving a field out of a borrowed struct
    /// (`&T`) is rejected — the borrow checker forbids it.
    fn lower_field(
        &mut self,
        base: &Expr,
        name: &str,
        ctx: UseCtx,
    ) -> Result<(Temp, IrTy), String> {
        // v4.11: `v[i].0` on a `Vec<(String, V)>` — load the
        // field straight out of the element box (no tuple clone;
        // a `String` field aliases the element on a read and is
        // cloned on a move, like `Vec<String>` indexing).
        if let Expr::Index { base: ib, index } = base {
            if let Some((boxed, fields)) =
                self.lower_index_tuple_box(ib, index)?
            {
                let idx: usize = name.parse().map_err(|_| {
                    format!(
                        "tuple field `{name}` is not a valid index; use `.0`, `.1`, ..."
                    )
                })?;
                let fty = fields.get(idx).cloned().ok_or_else(|| {
                    format!(
                        "type `({})` has no field `{name}`",
                        fields
                            .iter()
                            .map(|f| f.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?;
                let raw = self.fresh_temp();
                self.emit(IrInstr::LoadOff {
                    dest: raw,
                    base: boxed,
                    offset: (8 + idx * 8) as i64,
                });
                if ctx == UseCtx::Move && fty == IrTy::String {
                    let cloned = self.fresh_temp();
                    self.emit(IrInstr::StrFrom {
                        dest: cloned,
                        src: raw,
                    });
                    return Ok((cloned, fty));
                }
                return Ok((raw, fty));
            }
        }
        let (loc, fty, root, base_info) = self.field_loc(base, name)?;
        if ctx == UseCtx::Move && Self::is_heap_ty(&fty) {
            match loc {
                FieldLoc::Ptr { .. } => {
                    return err(
                        "cannot move a field out of a borrowed struct in codegen v0.1"
                            .to_string(),
                    );
                }
                FieldLoc::Slot(field_temp) => {
                    // Drop the struct's other heap fields: they
                    // belonged to the struct, which the borrow
                    // checker has now moved as a whole.
                    if let Some((base_temp, field_tys)) = base_info {
                        let offsets = field_offsets(&field_tys);
                        for (i, sib_ty) in field_tys.iter().enumerate() {
                            let sib = base_temp + offsets[i] as u32;
                            if sib != field_temp && Self::is_heap_ty(sib_ty) {
                                self.emit_drop_value(sib, sib_ty);
                            }
                        }
                    }
                    if let Some(root) = root {
                        self.mark_moved(&root);
                    }
                    return Ok((field_temp, fty));
                }
            }
        }
        let t = self.load_field_value(loc, &fty)?;
        Ok((t, fty))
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
                let (at, aty) = self.lower_expr(expr)?;
                // v1.2: `*guard = v` stores through the mutex box
                // at offset 8 (offset 0 is the lock word). A heap
                // protected value (`String`) is dropped first, so
                // overwriting it does not leak its buffer.
                if let IrTy::Guard(inner) = &aty {
                    if Self::is_heap_ty(inner) {
                        let old = self.fresh_temp();
                        self.emit(IrInstr::LoadOff {
                            dest: old,
                            base: at,
                            offset: 8,
                        });
                        self.emit_drop_value(old, inner);
                    }
                    self.emit(IrInstr::StoreOff {
                        base: at,
                        offset: 8,
                        src,
                    });
                    return Ok(());
                }
                if let IrTy::RawPtr {
                    inner,
                    size,
                    ..
                } = &aty
                {
                    return self.store_through_raw(at, src, inner, *size);
                }
                // v4.9 stage 0: storing a multi-slot value
                // (struct / tuple / SIMD vector) through a
                // reference writes every slot at descending
                // offsets, mirroring the Ferra-written
                // compiler. (The old code emitted one `Store`,
                // corrupting the remaining slots.)
                if let IrTy::Ptr(inner) = &aty {
                    let inner = (**inner).clone();
                    self.emit_store_value_through(at, src, &inner);
                    return Ok(());
                }
                self.emit(IrInstr::Store { addr: at, src });
                Ok(())
            }
            // B0a: `p.x = v` / `t.0 = v` — drop the old heap field
            // value first, then store slot by slot. Storing a heap
            // value into a field makes the root variable an owner
            // (it may have been zero-initialised before).
            Expr::Field { base, name } => {
                // v4.11: `v[i].0 = x` on a `Vec<(String, V)>` —
                // store into the element box, dropping the old
                // heap field first.
                if let Expr::Index { base: ib, index } = base.as_ref() {
                    if let Some((boxed, fields)) =
                        self.lower_index_tuple_box(ib, index)?
                    {
                        let idx: usize = name.parse().map_err(|_| {
                            format!("tuple field `{name}` is not a valid index; use `.0`, `.1`, ...")
                        })?;
                        let fty = fields.get(idx).cloned().ok_or_else(|| {
                            format!("tuple has no field `{name}`")
                        })?;
                        if Self::is_heap_ty(&fty) {
                            let old = self.fresh_temp();
                            self.emit(IrInstr::LoadOff {
                                dest: old,
                                base: boxed,
                                offset: (8 + idx * 8) as i64,
                            });
                            self.emit_drop_value(old, &fty);
                        }
                        self.emit(IrInstr::StoreOff {
                            base: boxed,
                            offset: (8 + idx * 8) as i64,
                            src,
                        });
                        return Ok(());
                    }
                }
                let (loc, fty, root, _) = self.field_loc(base, name)?;
                self.drop_field_value(loc, &fty);
                self.store_field_value(loc, src, &fty);
                if Self::is_heap_ty(&fty) {
                    if let Some(root) = root {
                        self.set_owned(&root, true);
                    }
                }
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
                    IrTy::Vec(elem) => {
                        let addr = self.fresh_temp();
                        self.emit(IrInstr::VecIndexAddr {
                            dest: addr,
                            base: bt,
                            index: it,
                        });
                        // v4.11: `v[i] = (k, v)` — drop the old
                        // boxed tuple, box the new one.
                        if let Some(fields) = Self::tuple_fields(&elem)
                        {
                            let old = self.fresh_temp();
                            self.emit(IrInstr::Load { dest: old, addr });
                            self.drop_boxed_tuple(old, &fields);
                            let boxed = self.box_tuple_value(src, &fields);
                            self.emit(IrInstr::Store { addr, src: boxed });
                        } else {
                            self.emit(IrInstr::Store { addr, src });
                        }
                        Ok(())
                    }
                    // B0c (G-29): `self[i] = x` through a
                    // `&mut Vec<T>` receiver — load the Vec first.
                    IrTy::Ptr(inner) => match inner.as_ref() {
                        IrTy::Vec(elem) => {
                            let elem = (**elem).clone();
                            let vec = self.load_vec_ptr(bt);
                            let addr = self.fresh_temp();
                            self.emit(IrInstr::VecIndexAddr {
                                dest: addr,
                                base: vec,
                                index: it,
                            });
                            if let Some(fields) = Self::tuple_fields(&elem)
                            {
                                let old = self.fresh_temp();
                                self.emit(IrInstr::Load { dest: old, addr });
                                self.drop_boxed_tuple(old, &fields);
                                let boxed =
                                    self.box_tuple_value(src, &fields);
                                self.emit(IrInstr::Store {
                                    addr,
                                    src: boxed,
                                });
                            } else {
                                self.emit(IrInstr::Store { addr, src });
                            }
                            Ok(())
                        }
                        _ => err(format!(
                            "cannot index a value of type `&{inner}` in codegen v0.1"
                        )),
                    },
                    _ => err(format!(
                        "cannot index a value of type `{bty}` in codegen v0.1"
                    )),
                }
            }
            _ => err(
                "assignment to this target is not supported in codegen v0.1 (only variables, `*ptr`, `arr[i]` and struct/tuple fields)",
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
                    // v4.9 stage 0: a multi-slot pointee loads
                    // slot by slot (see
                    // `emit_load_value_through`).
                    IrTy::Ptr(inner) => {
                        let dest = self.emit_load_value_through(at, &inner);
                        Ok((dest, *inner))
                    }
                    IrTy::Box(inner) => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Load { dest, addr: at });
                        Ok((dest, *inner))
                    }
                    // v1.2: `*guard` loads the protected value at
                    // box offset 8 (used by compound assignment,
                    // e.g. `*g += 1`).
                    IrTy::Guard(inner) => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::LoadOff {
                            dest,
                            base: at,
                            offset: 8,
                        });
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
                        // v4.11: boxed tuple element — unbox a
                        // clone, so the read owns its `String`
                        // fields (the element keeps its own).
                        if let Some(fields) = Self::tuple_fields(&elem)
                        {
                            let base = self.unbox_tuple_value(
                                dest, &fields, true,
                            );
                            return Ok((base, *elem));
                        }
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
                    // B0c (G-29): `self[i]` through a `&Vec<T>` /
                    // `&mut Vec<T>` receiver — load the Vec first.
                    IrTy::Ptr(inner) => match inner.as_ref() {
                        IrTy::Vec(elem) => {
                            let vec = self.load_vec_ptr(bt);
                            let addr = self.fresh_temp();
                            self.emit(IrInstr::VecIndexAddr {
                                dest: addr,
                                base: vec,
                                index: it,
                            });
                            let dest = self.fresh_temp();
                            self.emit(IrInstr::Load { dest, addr });
                            if let Some(fields) =
                                Self::tuple_fields(elem)
                            {
                                let base = self.unbox_tuple_value(
                                    dest, &fields, true,
                                );
                                return Ok((base, (**elem).clone()));
                            }
                            Ok((dest, (**elem).clone()))
                        }
                        _ => err(format!(
                            "cannot index a value of type `&{inner}` in codegen v0.1"
                        )),
                    },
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
            // B0a: `p.x` / `t.0` as a compound-assignment target
            // (`p.x += 1`): load the field's current value.
            Expr::Field { base, name } => {
                // v4.11: `v[i].1 += 1` — load from the box.
                if let Expr::Index { base: ib, index } = base.as_ref() {
                    if let Some((boxed, fields)) =
                        self.lower_index_tuple_box(ib, index)?
                    {
                        let idx: usize = name.parse().map_err(|_| {
                            format!("tuple field `{name}` is not a valid index; use `.0`, `.1`, ...")
                        })?;
                        let fty = fields.get(idx).cloned().ok_or_else(|| {
                            format!("tuple has no field `{name}`")
                        })?;
                        let t = self.fresh_temp();
                        self.emit(IrInstr::LoadOff {
                            dest: t,
                            base: boxed,
                            offset: (8 + idx * 8) as i64,
                        });
                        return Ok((t, fty));
                    }
                }
                let (loc, fty, _, _) = self.field_loc(base, name)?;
                let t = self.load_field_value(loc, &fty)?;
                Ok((t, fty))
            }
            _ => err(
                "reading this assignment target is not supported in codegen v0.1 (only variables, `*ptr`, `arr[i]` and struct/tuple fields)",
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
            Expr::Float(s) => {
                // v1.1 (floats): the f64 bit pattern, moved as an
                // integer into the slot — no rodata pool needed.
                let bits = parse_float_literal(s)?;
                let t = self.fresh_temp();
                self.emit(IrInstr::FloatConst { dest: t, bits });
                Ok((t, IrTy::Float))
            }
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
                        // `&[T]` is Copy in the language but a heap box
                        // here, and the consumer frees the box it gets
                        // (a callee drops its slice params). Hand it a
                        // fresh box so this variable stays valid: passing
                        // a slice param on, then using it again, was a
                        // use-after-free (gzip inflate on multi-block streams).
                        if matches!(slot.ty, IrTy::Slice(_)) {
                            let (data, len, _) = self.slice_source(slot.temp, &slot.ty)?;
                            let zero = self.const_val(0);
                            let dest = self.fresh_temp();
                            self.emit(IrInstr::SliceNew { dest, data, len, start: zero, end: len });
                            return Ok((dest, slot.ty));
                        }
                        self.mark_moved(name);
                    }
                    return Ok((slot.temp, slot.ty));
                }
                // v4.11: a bare function name where a `fn` type
                // is expected coerces to a closure value (an
                // empty environment wrapping the function).
                if matches!(self.expected, Some(IrTy::Fn(_, _)))
                    && self.sigs.contains_key(name)
                {
                    let fname = name.clone();
                    return self.lower_fn_coercion(&fname);
                }
                // B0a: a bare unit variant (`Color::Red` is a call;
                // a bare `Red` is this) constructs its enum box.
                // A variable shadows it (checked above), and an
                // ambiguous name is a binding, not a variant.
                if let Some((enum_name, tag)) = self.bare_unit_variant(name) {
                    let dest = self.fresh_temp();
                    self.emit(IrInstr::EnumNewMulti {
                        dest,
                        tag,
                        payloads: vec![],
                    });
                    let ty = self.enum_ty(&enum_name)?;
                    return Ok((dest, ty));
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
                // B0a: a qualified unit variant used as a value
                // (`Color::Red` without parens) constructs its
                // enum box. Variants with payloads must be called.
                if let Some((enum_name, variant)) = name.split_once("::") {
                    if self.tables.enums.contains_key(enum_name) {
                        let variants = self
                            .tables
                            .enums
                            .get(enum_name)
                            .cloned()
                            .unwrap_or_default();
                        if let Some((tag, fields)) = variants
                            .iter()
                            .enumerate()
                            .find(|(_, (v, _))| v == variant)
                            .map(|(i, (_, f))| (i as i64, f.clone()))
                        {
                            if fields.is_empty() {
                                let dest = self.fresh_temp();
                                self.emit(IrInstr::EnumNewMulti {
                                    dest,
                                    tag,
                                    payloads: vec![],
                                });
                                let ty = self.enum_ty(enum_name)?;
                                return Ok((dest, ty));
                            }
                            return err(format!(
                                "enum variant `{name}` takes {} argument(s); call it like `{name}(...)`",
                                fields.len()
                            ));
                        }
                        return err(format!(
                            "enum `{enum_name}` has no variant `{variant}`"
                        ));
                    }
                }
                err(format!(
                    "identifier `{name}` is not a variable or constant; a non-unit enum variant must be called like `Enum::Variant(...)`"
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
                    // v1.1 (floats): `-x` on an f64 is `0.0 - x`
                    // (so `-0.0` works).
                    if ty == IrTy::Float {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Un {
                            dest,
                            op: IrUnOp::NegFloat,
                            src: t,
                        });
                        return Ok((dest, IrTy::Float));
                    }
                    // v4.8: `-v` negates every lane.
                    if let IrTy::Simd(kind) = ty {
                        let dest = self.alloc_for_ty(&ty);
                        self.emit(IrInstr::Simd {
                            dest,
                            op: SimdOp::Neg,
                            kind,
                            a: t,
                            b: 0,
                            c: 0,
                        });
                        return Ok((dest, ty));
                    }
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
                        // A `&String` / `&mut String` likewise holds the
                        // heap buffer pointer itself (see `lower_ref`
                        // and `lower_str_base`): `*t` is a borrowed
                        // `&str` view. Loading through it read the
                        // length word as a pointer and, as an owned
                        // `String`, freed the caller's buffer.
                        IrTy::Ptr(inner) if *inner == IrTy::String => {
                            Ok((t, IrTy::Str))
                        }
                        // v4.9 stage 0: a multi-slot pointee
                        // (struct / tuple / SIMD vector) loads
                        // slot by slot at descending offsets,
                        // like the parameter copy-in.
                        IrTy::Ptr(inner) => {
                            let dest =
                                self.emit_load_value_through(t, &inner);
                            Ok((dest, *inner))
                        }
                        IrTy::Box(inner) => {
                            let dest = self.fresh_temp();
                            self.emit(IrInstr::Load { dest, addr: t });
                            Ok((dest, *inner))
                        }
                        // v3.1.0: raw-pointer deref — a sized load for
                        // narrow scalars, a plain load for 8-byte
                        // scalars, a slot-by-slot copy for composites.
                        IrTy::RawPtr {
                            inner,
                            size,
                            signed,
                        } => self.load_through_raw(t, &inner, size, signed),
                        // v1.2: `*guard` reads the protected value
                        // at box offset 8 (offset 0 is the lock word).
                        IrTy::Guard(inner) => {
                            let dest = self.fresh_temp();
                            self.emit(IrInstr::LoadOff {
                                dest,
                                base: t,
                                offset: 8,
                            });
                            Ok((dest, *inner))
                        }
                        _ => err(format!(
                            "cannot dereference a value of type `{ty}`"
                        )),
                    }
                }
                UnOp::Ref | UnOp::RefMut => {
                    // v3.1.0: `&*p` / `&mut *p` — reborrowing a raw
                    // pointer is the pointer value itself.
                    if let Expr::Unary {
                        op: UnOp::Deref,
                        expr: inner,
                    } = expr.as_ref()
                    {
                        let (t, ty) = self.lower_expr(inner)?;
                        if let IrTy::RawPtr { inner: pinner, .. } = ty {
                            return Ok((t, IrTy::Ptr(pinner)));
                        }
                    }
                    self.lower_ref(expr, *op == UnOp::RefMut)
                }
            },
            Expr::Call { callee, args } => self.lower_call(callee, args),
            Expr::Index { base, index } => {
                // v4.10: `s[a..b]` on a String/&str is an owned
                // String copy of the byte range (bounds-checked).
                if let Expr::Range {
                    start,
                    end,
                    inclusive,
                } = index.as_ref()
                {
                    let (bt, bty) = self.lower_expr(base)?;
                    if matches!(bty, IrTy::String | IrTy::Str) {
                        if *inclusive {
                            return err(
                                "inclusive slice ranges (`a..=b`) are not supported; use `a..b`"
                                    .to_string(),
                            );
                        }
                        let (st, _) = self.lower_expr(start)?;
                        let (et, _) = self.lower_expr(end)?;
                        let dest = self.call_runtime(
                            "ferra_str_slice_checked",
                            vec![bt, st, et],
                        );
                        return Ok((dest, IrTy::String));
                    }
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
                        // v4.11: boxed tuple element — unbox a
                        // clone, so the read owns its `String`
                        // fields (the element keeps its own).
                        if let Some(fields) = Self::tuple_fields(&elem)
                        {
                            let base = self.unbox_tuple_value(
                                dest, &fields, true,
                            );
                            return Ok((base, *elem));
                        }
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
                    // B0c (G-29): `self[i]` through a `&Vec<T>` /
                    // `&mut Vec<T>` receiver — load the Vec first.
                    IrTy::Ptr(inner) => match inner.as_ref() {
                        IrTy::Vec(elem) => {
                            let vec = self.load_vec_ptr(bt);
                            let addr = self.fresh_temp();
                            self.emit(IrInstr::VecIndexAddr {
                                dest: addr,
                                base: vec,
                                index: it,
                            });
                            let dest = self.fresh_temp();
                            self.emit(IrInstr::Load { dest, addr });
                            if let Some(fields) =
                                Self::tuple_fields(elem)
                            {
                                let base = self.unbox_tuple_value(
                                    dest, &fields, true,
                                );
                                return Ok((base, (**elem).clone()));
                            }
                            Ok((dest, (**elem).clone()))
                        }
                        _ => err(format!(
                            "cannot index a value of type `&{inner}` in codegen v0.1"
                        )),
                    },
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
            Expr::Struct { name, fields } => {
                // B0a: struct literal. The instantiation comes from
                // the expected type when there is one (a `let`
                // annotation, a return type, a call argument); for
                // a generic struct without context it is inferred
                // from the field values (like a generic call).
                // Fields are stored in declaration order, whatever
                // order the literal lists them in.
                let expected_args: Option<Vec<Type>> = match &self.expected {
                    Some(IrTy::Struct {
                        name: en, args, ..
                    }) if en == name => {
                        Some(args.iter().map(ir_ty_to_ast).collect())
                    }
                    _ => None,
                };
                let is_generic = self.tables.generic_structs.contains_key(name);
                if !self.tables.structs.contains_key(name) && !is_generic {
                    return err(format!("unknown struct `{name}`"));
                }
                let mut lowered: Vec<(String, Temp, IrTy)> = Vec::new();
                let defs: Vec<(String, IrTy)>;
                let mut arg_tys: Vec<IrTy> = Vec::new();
                match &expected_args {
                    Some(args) => {
                        defs = self.struct_fields(name, args)?;
                        arg_tys = args
                            .iter()
                            .map(|a| resolve_ty(a, &mut self.tables))
                            .collect::<Result<Vec<_>, _>>()?;
                        for (fname, fexpr) in fields {
                            let fty = defs
                                .iter()
                                .find(|(n, _)| n == fname)
                                .map(|(_, t)| t.clone());
                            let (t, ty) = match fty {
                                Some(ft) => {
                                    let (t, ty) = self
                                        .with_expected(Some(ft.clone()), |s| {
                                            s.lower_expr_ctx(fexpr, UseCtx::Move)
                                        })?;
                                    // v4.0: a concrete field value
                                    // where the field is `dyn Trait`
                                    // — box it (§8.2).
                                    self.maybe_coerce_to_dyn(t, ty, &ft)?
                                }
                                None => self.lower_expr_ctx(fexpr, UseCtx::Move)?,
                            };
                            lowered.push((fname.clone(), t, ty));
                        }
                    }
                    None if !is_generic => {
                        defs = self.struct_fields(name, &[])?;
                        for (fname, fexpr) in fields {
                            let fty = defs
                                .iter()
                                .find(|(n, _)| n == fname)
                                .map(|(_, t)| t.clone());
                            let (t, ty) = match fty {
                                Some(ft) => {
                                    let (t, ty) = self
                                        .with_expected(Some(ft.clone()), |s| {
                                            s.lower_expr_ctx(fexpr, UseCtx::Move)
                                        })?;
                                    // v4.0: a concrete field value
                                    // where the field is `dyn Trait`
                                    // — box it (§8.2).
                                    self.maybe_coerce_to_dyn(t, ty, &ft)?
                                }
                                None => self.lower_expr_ctx(fexpr, UseCtx::Move)?,
                            };
                            lowered.push((fname.clone(), t, ty));
                        }
                    }
                    None => {
                        // Generic struct, no context: lower the
                        // fields, then infer the type arguments
                        // from their types. A field whose
                        // declared type is concrete (mentions no
                        // type parameter) still provides the
                        // expected type (v4.11: so a bare
                        // function name coerces to a `fn` field).
                        let raw_fields = self
                            .tables
                            .generic_structs
                            .get(name)
                            .map(|(params, raw)| {
                                (params.clone(), raw.clone())
                            });
                        for (fname, fexpr) in fields {
                            let expected = raw_fields
                                .as_ref()
                                .and_then(|(params, raw)| {
                                    raw.iter()
                                        .find(|(n, _)| n == fname)
                                        .and_then(|(_, decl)| {
                                            let mentions = params
                                                .iter()
                                                .any(|tp| {
                                                    crate::ast::type_mentions_name(
                                                        decl, tp,
                                                    )
                                                });
                                            if mentions {
                                                None
                                            } else {
                                                resolve_ty(
                                                    decl,
                                                    &mut self.tables,
                                                )
                                                .ok()
                                            }
                                        })
                                });
                            let (t, ty) = self
                                .with_expected(expected, |s| {
                                    s.lower_expr_ctx(
                                        fexpr,
                                        UseCtx::Move,
                                    )
                                })?;
                            lowered.push((fname.clone(), t, ty));
                        }
                        let (params, raw) = self
                            .tables
                            .generic_structs
                            .get(name)
                            .cloned()
                            .ok_or_else(|| format!("unknown struct `{name}`"))?;
                        let mut subst: HashMap<String, Type> = HashMap::new();
                        for (fname, _, fty) in &lowered {
                            if let Some((_, decl)) =
                                raw.iter().find(|(n, _)| n == fname)
                            {
                                unify_generic_arg(
                                    decl,
                                    &ir_ty_to_ast(fty),
                                    &params,
                                    &mut subst,
                                    &mut self.tables,
                                )?;
                            }
                        }
                        let mut args: Vec<Type> = Vec::new();
                        for tp in &params {
                            match subst.get(tp) {
                                Some(t) => args.push(t.clone()),
                                None => {
                                    return err(format!(
                                        "cannot infer type argument `{tp}` for generic struct `{name}`; annotate the type"
                                    ))
                                }
                            }
                        }
                        defs = self.struct_fields(name, &args)?;
                        arg_tys = args
                            .iter()
                            .map(|a| resolve_ty(a, &mut self.tables))
                            .collect::<Result<Vec<_>, _>>()?;
                    }
                }
                let field_tys: Vec<IrTy> =
                    defs.iter().map(|(_, t)| t.clone()).collect();
                let offsets = field_offsets(&field_tys);
                let base = self.alloc_for_ty(&IrTy::Struct {
                    name: name.clone(),
                    args: arg_tys.clone(),
                    fields: field_tys.clone(),
                });
                for (fname, t, ty) in &lowered {
                    let idx = defs
                        .iter()
                        .position(|(n, _)| n == fname)
                        .ok_or_else(|| {
                            format!("struct `{name}` has no field `{fname}`")
                        })?;
                    if defs[idx].1 != *ty {
                        return err(format!(
                            "field `{fname}` of struct `{name}` has wrong type: expected `{}`, found `{ty}`",
                            defs[idx].1
                        ));
                    }
                    self.emit_copy_value(base + offsets[idx] as u32, *t, ty);
                }
                Ok((
                    base,
                    IrTy::Struct {
                        name: name.clone(),
                        args: arg_tys,
                        fields: field_tys,
                    },
                ))
            }
            Expr::Field { base, name } => self.lower_field(base, name, ctx),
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
            // v3.1.0: an `unsafe` block lowers exactly like a
            // plain block; the safety boundary is enforced by the
            // type checker, not by codegen.
            Expr::UnsafeBlock(stmts) => {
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
            // v3.1.0: `&raw const/mut place` — the address of the
            // place, as a raw pointer (no borrow is recorded).
            Expr::RawAddr { mutable, place } => {
                self.lower_raw_addr(place, *mutable)
            }
            // v3.1.0: `asm!` — lower the operands, emit one IR asm
            // instruction; the value is `()`.
            Expr::Asm {
                template,
                operands,
                options,
                ..
            } => {
                let lowered = self.lower_asm_operands(operands)?;
                self.emit(IrInstr::Asm {
                    template: template.clone(),
                    operands: lowered,
                    options: options.clone(),
                });
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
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
                        // v1.1: float elements are f64 bits in
                        // 8-byte slots, like ints.
                        IrTy::Int | IrTy::Bool | IrTy::Float => {}
                        _ => {
                            return err(format!(
                                "array element type `{ty}` is {NOT_SUPPORTED} (Phase 5a supports `[i32; N]` and `[bool; N]` only; v1.1 adds `[f64; N]` / `[f32; N]`)"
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
            Expr::Tuple(elems) => {
                // B0a: tuple literal — flattened slots in element
                // order, like a struct with anonymous fields.
                // v4.0: when the expected type is a tuple, each
                // element lowers with its expected element type,
                // so a concrete element coerces to a `dyn Trait`
                // element (§8.2).
                let expected_elems: Option<Vec<IrTy>> =
                    match &self.expected {
                        Some(IrTy::Tuple(elems)) => {
                            Some(elems.clone())
                        }
                        _ => None,
                    };
                let mut lowered: Vec<(Temp, IrTy)> = Vec::new();
                for (i, elem) in elems.iter().enumerate() {
                    let expected = expected_elems
                        .as_ref()
                        .and_then(|e| e.get(i).cloned());
                    let (t, ty) = self.with_expected(expected.clone(), |s| {
                        s.lower_expr_ctx(elem, UseCtx::Move)
                    })?;
                    let (t, ty) = match &expected {
                        Some(exp) => self.maybe_coerce_to_dyn(t, ty, exp)?,
                        None => (t, ty),
                    };
                    lowered.push((t, ty));
                }
                let elem_tys: Vec<IrTy> =
                    lowered.iter().map(|(_, t)| t.clone()).collect();
                let offsets = field_offsets(&elem_tys);
                let base = self.alloc_for_ty(&IrTy::Tuple(elem_tys.clone()));
                for (i, (t, ty)) in lowered.iter().enumerate() {
                    self.emit_copy_value(base + offsets[i] as u32, *t, ty);
                }
                Ok((base, IrTy::Tuple(elem_tys)))
            }
            // v4.11: a closure literal builds its environment
            // box (captures moved/copied in).
            Expr::Closure { id, line, .. } => {
                self.lower_closure_literal(*id, *line)
            }
            Expr::Range { .. } => err(format!(
                "a range value is {NOT_SUPPORTED}; ranges are only supported as `for` iterators"
            )),
            Expr::Cast { expr, ty } => {
                let (t, sty) = self.lower_expr(expr)?;
                let tty = resolve_ty(ty, &mut self.tables)?;
                match (&sty, &tty) {
                    (IrTy::Int, IrTy::Int) => Ok((t, IrTy::Int)),
                    // v3.1.0: raw pointers and integers are both
                    // 64-bit values; the casts are no-ops.
                    (IrTy::RawPtr { .. }, IrTy::Int) => Ok((t, IrTy::Int)),
                    (IrTy::Int, IrTy::RawPtr { .. }) => Ok((t, tty)),
                    (IrTy::RawPtr { .. }, IrTy::RawPtr { .. }) => {
                        Ok((t, tty))
                    }
                    // `char as i32` / `bool as i32`: same representation.
                    (IrTy::Int, IrTy::Bool) => Ok((t, IrTy::Bool)),
                    (IrTy::Bool, IrTy::Int) => Ok((t, IrTy::Int)),
                    // v1.1 (floats): `int as f64` / `f64 as int`
                    // (truncating), and `f64 as f32` (rounds to
                    // single precision and back; `as f64` is the
                    // identity). The AST target type decides the
                    // rounding — both float types share `IrTy::Float`.
                    (IrTy::Int, IrTy::Float) => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::IntToFloat { dest, src: t });
                        Ok((dest, IrTy::Float))
                    }
                    (IrTy::Float, IrTy::Int) => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::FloatToInt { dest, src: t });
                        Ok((dest, IrTy::Int))
                    }
                    (IrTy::Float, IrTy::Float) => {
                        if matches!(ty, Type::Named(n, _) if n == "f32") {
                            let dest = self.fresh_temp();
                            self.emit(IrInstr::FloatToFloat { dest, src: t });
                            Ok((dest, IrTy::Float))
                        } else {
                            Ok((t, IrTy::Float))
                        }
                    }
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
                    IrTy::Result(_, err_ty) => {
                        let payload =
                            self.emit_extract_enum_payload(et, err_ty);
                        self.emit(IrInstr::Drop {
                            src: et,
                            kind: DropKind::Enum,
                        });
                        match err_ty.as_ref() {
                            IrTy::Tuple(_) | IrTy::Struct { .. } => {
                                let payloads: Vec<Temp> = (0
                                    ..slot_count(err_ty))
                                    .map(|i| payload + i as u32)
                                    .collect();
                                self.emit(IrInstr::EnumNewMulti {
                                    dest: ret,
                                    tag: 1,
                                    payloads,
                                });
                            }
                            _ => {
                                self.emit(IrInstr::EnumNew {
                                    dest: ret,
                                    tag: 1,
                                    payload,
                                });
                            }
                        }
                    }
                    _ => unreachable!(),
                }
                self.drop_scopes_above(0, Some(ret));
                self.emit(IrInstr::Return { src: Some(ret) });
                // Success path: extract the payload, free the box,
                // and yield the payload.
                self.emit(IrInstr::Label(ok_label));
                let payload = self.emit_extract_enum_payload(et, &ok_ty);
                self.emit(IrInstr::Drop {
                    src: et,
                    kind: DropKind::Enum,
                });
                Ok((payload, ok_ty))
            }
            // v4.0: `fut.await` joins the future's task and yields
            // its result (docs/design/V4.0.md §8.1). The future is
            // lowered in `Move` ctx — it is consumed by the await.
            // The type checker guarantees the operand is a
            // `Future<T>` and the enclosing function is `async`;
            // the check below is defence in depth.
            Expr::Await(expr) => {
                let (ft, fty) = self.lower_expr_ctx(expr, UseCtx::Move)?;
                let inner = match &fty {
                    IrTy::Future(inner) => (**inner).clone(),
                    _ => {
                        return err(format!(
                            "internal error: `.await` on a value of type `{fty}` reached codegen; the type checker should have rejected this"
                        ))
                    }
                };
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_thread_join".to_string(),
                    args: vec![ft],
                });
                Ok((dest, inner))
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

    /// B0c (G-29): load the `Vec<T>` value behind a `&Vec<T>` /
    /// `&mut Vec<T>` pointer temp (the pointer points at the Vec
    /// value's slot, which holds the heap header pointer).
    fn load_vec_ptr(&mut self, ptr: Temp) -> Temp {
        let vec = self.fresh_temp();
        self.emit(IrInstr::Load { dest: vec, addr: ptr });
        vec
    }

    /// B0c (G-29): convert a `&Vec<T>` value (temp `t` of type
    /// `ty`) into a real `&[T]` slice box — a `[data, len]` view of
    /// the Vec's buffer — for the positions where the type checker
    /// allows the coercion (call arguments, `let` annotations,
    /// returns, assignments). Any other type passes through
    /// unchanged. The slice box is freshly allocated and owned by
    /// the consumer (it drops like any other slice); the Vec itself
    /// is untouched.
    fn coerce_vec_ptr_to_slice(&mut self, t: Temp, ty: &IrTy) -> (Temp, IrTy) {
        let (vec, elem) = match ty {
            IrTy::Ptr(inner) => match inner.as_ref() {
                IrTy::Vec(elem) => (self.load_vec_ptr(t), (**elem).clone()),
                _ => return (t, ty.clone()),
            },
            _ => return (t, ty.clone()),
        };
        let data = self.fresh_temp();
        self.emit(IrInstr::VecData { dest: data, src: vec });
        let len = self.fresh_temp();
        self.emit(IrInstr::VecLen { dest: len, src: vec });
        let zero = self.const_val(0);
        let dest = self.fresh_temp();
        self.emit(IrInstr::SliceNew {
            dest,
            data,
            len,
            start: zero,
            end: len,
        });
        (dest, IrTy::Slice(Box::new(elem)))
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
            // B0c (G-29): indexing through a `&Vec<T>` /
            // `&mut Vec<T>` — load the Vec first, then index it.
            IrTy::Ptr(inner) => match inner.as_ref() {
                IrTy::Vec(elem) => {
                    let vec = self.load_vec_ptr(bt);
                    let addr = self.fresh_temp();
                    self.emit(IrInstr::VecIndexAddr {
                        dest: addr,
                        base: vec,
                        index: it,
                    });
                    Ok((addr, (**elem).clone()))
                }
                _ => err(format!(
                    "cannot index a value of type `&{inner}` in codegen v0.1"
                )),
            },
            _ => err(format!(
                "cannot index a value of type `{bty}` in codegen v0.1"
            )),
        }
    }

    /// `&place` / `&mut place`: variables, `&*p` (which is `p`), and
    /// — Phase 5b — slices: `&v` / `&arr` borrow the whole Vec/array
    /// as a `&[T]`, and `&v[a..b]` / `&arr[a..b]` / `&s[a..b]` borrow
    /// a sub-range. `&mut` of a Vec/array/slice is not supported.
    /// v3.1.0: load a value through a raw pointer. Narrow scalars
    /// use a sized load (sign- or zero-extended); 8-byte scalars a
    /// plain load; composites copy slot by slot into fresh
    /// consecutive temps (the value's base temp is returned).
    fn load_through_raw(
        &mut self,
        addr: Temp,
        inner: &IrTy,
        size: usize,
        signed: bool,
    ) -> Result<(Temp, IrTy), String> {
        match slot_count(inner) {
            1 => {
                let dest = self.fresh_temp();
                if size == 8 {
                    self.emit(IrInstr::Load { dest, addr });
                } else {
                    self.emit(IrInstr::LoadSized {
                        dest,
                        addr,
                        size: size as u8,
                        signed,
                    });
                }
                Ok((dest, inner.clone()))
            }
            n => {
                let base = self.fresh_temp();
                for _ in 1..n {
                    // Reserve consecutive temps for the slots.
                    self.fresh_temp();
                }
                for i in 0..n {
                    self.emit(IrInstr::LoadOff {
                        dest: base + i as u32,
                        base: addr,
                        offset: (i * 8) as i64,
                    });
                }
                Ok((base, inner.clone()))
            }
        }
    }

    /// v3.1.0: store a value through a raw pointer (the inverse of
    /// `load_through_raw`).
    fn store_through_raw(
        &mut self,
        addr: Temp,
        src: Temp,
        inner: &IrTy,
        size: usize,
    ) -> Result<(), String> {
        match slot_count(inner) {
            1 => {
                if size == 8 {
                    self.emit(IrInstr::Store { addr, src });
                } else {
                    self.emit(IrInstr::StoreSized {
                        addr,
                        src,
                        size: size as u8,
                    });
                }
                Ok(())
            }
            n => {
                for i in 0..n {
                    self.emit(IrInstr::StoreOff {
                        base: addr,
                        offset: (i * 8) as i64,
                        src: src + i as u32,
                    });
                }
                Ok(())
            }
        }
    }

    /// v3.1.0: lower `&raw const/mut place` to a raw-pointer value.
    /// Array/Vec idents give the address of the first slot (not a
    /// slice view); other places go through `lower_ref`.
    fn lower_raw_addr(
        &mut self,
        place: &Expr,
        mutable: bool,
    ) -> Result<(Temp, IrTy), String> {
        match place {
            Expr::Ident(name) => {
                let slot = self.lookup_var(name).ok_or_else(|| {
                    format!("internal error: unknown variable `{name}` reached codegen")
                })?;
                if matches!(slot.ty, IrTy::Array(..) | IrTy::Vec(_)) {
                    let dest = self.fresh_temp();
                    self.emit(IrInstr::AddrOf {
                        dest,
                        src: slot.temp,
                    });
                    let (inner, size) = match &slot.ty {
                        IrTy::Array(elem, _) => {
                            ((**elem).clone(), raw_ptr_elem_size_ast(elem))
                        }
                        IrTy::Vec(elem) => {
                            ((**elem).clone(), raw_ptr_elem_size_ast(elem))
                        }
                        _ => unreachable!(),
                    };
                    return Ok((
                        dest,
                        IrTy::RawPtr {
                            inner: Box::new(inner),
                            size,
                            signed: false,
                        },
                    ));
                }
                let (t, ty) = self.lower_ref(place, mutable)?;
                let (inner, size, signed) = match ty {
                    IrTy::Ptr(inner) => {
                        // The expected type (a `let` annotation)
                        // carries the true element size; otherwise
                        // the slot size (8) is the best guess.
                        let (size, signed) = match &self.expected {
                            Some(IrTy::RawPtr {
                                size, signed, ..
                            }) => (*size, *signed),
                            _ => (ir_ty_byte_size(&inner), matches!(*inner, IrTy::Int)),
                        };
                        (*inner, size, signed)
                    }
                    IrTy::Slice(elem) => {
                        let size = ir_ty_byte_size(&elem);
                        (*elem, size, false)
                    }
                    t => {
                        return err(format!(
                            "cannot take `&raw` of a value of type `{t}` in codegen v0.1"
                        ))
                    }
                };
                Ok((
                    t,
                    IrTy::RawPtr {
                        inner: Box::new(inner),
                        size,
                        signed,
                    },
                ))
            }
            // `&raw mut *p` is just `p` itself.
            Expr::Unary {
                op: UnOp::Deref,
                expr,
            } => {
                let (t, ty) = self.lower_expr(expr)?;
                match ty {
                    IrTy::RawPtr { .. } => Ok((t, ty)),
                    IrTy::Ptr(inner) => {
                        let size = ir_ty_byte_size(&inner);
                        Ok((
                            t,
                            IrTy::RawPtr {
                                inner,
                                size,
                                signed: false,
                            },
                        ))
                    }
                    _ => err(format!(
                        "cannot take `&raw` of a value of type `{ty}` in codegen v0.1"
                    )),
                }
            }
            // `&raw mut arr[i]` / `&raw mut v[i]` — the element
            // address directly (lower_ref refuses `&mut` indexing
            // of arrays/Vecs in Phase 5b, but a raw address is not
            // a borrow).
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
                        let size = raw_ptr_elem_size_ast(&elem);
                        Ok((
                            addr,
                            IrTy::RawPtr {
                                inner: elem,
                                size,
                                signed: false,
                            },
                        ))
                    }
                    IrTy::Vec(elem) => {
                        let addr = self.fresh_temp();
                        self.emit(IrInstr::VecIndexAddr {
                            dest: addr,
                            base: bt,
                            index: it,
                        });
                        let size = raw_ptr_elem_size_ast(&elem);
                        Ok((
                            addr,
                            IrTy::RawPtr {
                                inner: elem,
                                size,
                                signed: false,
                            },
                        ))
                    }
                    _ => err(format!(
                        "cannot take `&raw` of an element of `{bty}` in codegen v0.1"
                    )),
                }
            }
            _ => {
                let (t, ty) = self.lower_ref(place, mutable)?;
                match ty {
                    IrTy::Ptr(inner) => {
                        let size = ir_ty_byte_size(&inner);
                        Ok((
                            t,
                            IrTy::RawPtr {
                                inner,
                                size,
                                signed: false,
                            },
                        ))
                    }
                    IrTy::Slice(elem) => {
                        let size = ir_ty_byte_size(&elem);
                        Ok((
                            t,
                            IrTy::RawPtr {
                                inner: Box::new(*elem),
                                size,
                                signed: false,
                            },
                        ))
                    }
                    t => err(format!(
                        "cannot take `&raw` of a value of type `{t}` in codegen v0.1"
                    )),
                }
            }
        }
    }

    /// v3.1.0: lower the operands of an `asm!` expression to IR
    /// operands. `in` lowers the value expression; `out`/`inout`
    /// lower the place to its address; `const` evaluates the
    /// constant integer.
    fn lower_asm_operands(
        &mut self,
        operands: &[AsmOperand],
    ) -> Result<Vec<AsmIrOperand>, String> {
        let mut out = Vec::with_capacity(operands.len());
        for op in operands {
            match op {
                AsmOperand::In { reg, expr } => {
                    let (t, _) = self.lower_expr(expr)?;
                    out.push(AsmIrOperand {
                        kind: AsmIrOpKind::In,
                        reg: reg.clone(),
                        temp: t,
                        const_val: 0,
                    });
                }
                AsmOperand::Out { reg, place } => {
                    let (t, _) = self.lower_raw_addr(place, true)?;
                    out.push(AsmIrOperand {
                        kind: AsmIrOpKind::Out,
                        reg: reg.clone(),
                        temp: t,
                        const_val: 0,
                    });
                }
                AsmOperand::InOut { reg, place } => {
                    let (t, _) = self.lower_raw_addr(place, true)?;
                    out.push(AsmIrOperand {
                        kind: AsmIrOpKind::InOut,
                        reg: reg.clone(),
                        temp: t,
                        const_val: 0,
                    });
                }
                AsmOperand::Const(expr) => {
                    let v = const_int(expr).ok_or_else(|| {
                        "`asm!` const operands must be compile-time integer constants".to_string()
                    })?;
                    let t = self.fresh_temp();
                    self.emit(IrInstr::Const { dest: t, val: v });
                    out.push(AsmIrOperand {
                        kind: AsmIrOpKind::Const,
                        reg: None,
                        temp: t,
                        const_val: v,
                    });
                }
            }
        }
        Ok(out)
    }

    fn lower_ref(&mut self, expr: &Expr, mutable: bool) -> Result<(Temp, IrTy), String> {
        match expr {
            Expr::Ident(name) => {
                let slot = self.lookup_var(name).ok_or_else(|| {
                    format!("internal error: unknown variable `{name}` reached codegen")
                })?;
                // B0c (G-29): when the context expects a `&Vec<T>`
                // / `&mut Vec<T>` (a method receiver — see
                // `resolve_ty`), `&v` / `&mut v` is a pointer to
                // the Vec value's slot, not a slice view.
                let want_vec_ptr = matches!(
                    &self.expected,
                    Some(IrTy::Ptr(inner))
                        if matches!(inner.as_ref(), IrTy::Vec(_))
                );
                if mutable
                    && matches!(slot.ty, IrTy::Vec(_) | IrTy::Array(..) | IrTy::Slice(_))
                    && !(want_vec_ptr && matches!(slot.ty, IrTy::Vec(_)))
                {
                    return err(format!(
                        "cannot borrow a `{}` as mutable in Phase 5b; index the Vec or array directly",
                        slot.ty
                    ));
                }
                match &slot.ty {
                    // B0c (G-29): `&v` / `&mut v` where a `&Vec<T>`
                    // is expected — the address of the Vec's slot
                    // (which holds the heap header pointer).
                    IrTy::Vec(_) if want_vec_ptr => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::AddrOf {
                            dest,
                            src: slot.temp,
                        });
                        Ok((dest, IrTy::Ptr(Box::new(slot.ty))))
                    }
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
                    // v1.1: reborrowing a reference (`&r` / `&mut r`
                    // where `r: &T` / `&mut T`) is the pointer
                    // itself — the typechecker collapses the type,
                    // so lowering must collapse the value too.
                    IrTy::Ptr(inner) => Ok((slot.temp, IrTy::Ptr(inner.clone()))),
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
                // v4.10: `&s[a..b]` is the same owned String copy
                // as `s[a..b]` (a &str cannot view a substring).
                if matches!(bty, IrTy::String | IrTy::Str) {
                    let (st, _) = self.lower_expr(start)?;
                    let (et, _) = self.lower_expr(end)?;
                    let dest = self.call_runtime(
                        "ferra_str_slice_checked",
                        vec![bt, st, et],
                    );
                    return Ok((dest, IrTy::String));
                }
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
            // B0a: `&p.x` / `&mut p.x` / `&t.0` — the address of a
            // field. For a stack field it is the address of its
            // slot; for a field behind a pointer it is the pointer
            // plus the field offset.
            Expr::Field { base, name } => {
                // v4.11: `&v[i].0` / `&v[i].1` on a
                // `Vec<(String, V)>` — a `String` field borrows
                // as its heap pointer; other fields borrow the
                // box slot address.
                if let Expr::Index { base: ib, index } = base.as_ref() {
                    if let Some((boxed, fields)) =
                        self.lower_index_tuple_box(ib, index)?
                    {
                        let idx: usize = name.parse().map_err(|_| {
                            format!("tuple field `{name}` is not a valid index; use `.0`, `.1`, ...")
                        })?;
                        let fty = fields.get(idx).cloned().ok_or_else(|| {
                            format!("tuple has no field `{name}`")
                        })?;
                        if fty == IrTy::String {
                            let t = self.fresh_temp();
                            self.emit(IrInstr::LoadOff {
                                dest: t,
                                base: boxed,
                                offset: (8 + idx * 8) as i64,
                            });
                            return Ok((t, IrTy::Str));
                        }
                        let off_t = self.const_val((8 + idx * 8) as i64);
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Bin {
                            dest,
                            op: IrBinOp::Add,
                            lhs: boxed,
                            rhs: off_t,
                        });
                        return Ok((dest, IrTy::Ptr(Box::new(fty))));
                    }
                }
                let (loc, fty, _, _) = self.field_loc(base, name)?;
                // v4.10.1: a `String` field is the exception — a
                // `&String` / `&str` value IS the String's heap
                // pointer (length at ptr-8; see `lower_str_base`),
                // not the address of the slot holding it. Passing
                // the slot address made the callee read the
                // neighbouring slot as the length (garbage length,
                // OOM/segfault). Load the field value and return
                // it as a `&str`, mirroring `&local`, `&v[i]` and
                // `&temporary` above/below.
                if fty == IrTy::String {
                    let t = self.load_field_value(loc, &fty)?;
                    return Ok((t, IrTy::Str));
                }
                match loc {
                    FieldLoc::Slot(t) => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::AddrOf { dest, src: t });
                        Ok((dest, IrTy::Ptr(Box::new(fty))))
                    }
                    FieldLoc::Ptr { ptr, off } => {
                        let off_t = self.fresh_temp();
                        self.emit(IrInstr::Const {
                            dest: off_t,
                            val: off,
                        });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Bin {
                            dest,
                            op: IrBinOp::Add,
                            lhs: ptr,
                            rhs: off_t,
                        });
                        Ok((dest, IrTy::Ptr(Box::new(fty))))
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
                    // B0c (G-29): `&*self` where a `&[T]` is expected
                    // is a slice view of the Vec, not the `&Vec<T>`.
                    IrTy::Ptr(ref inner_ty)
                        if matches!(inner_ty.as_ref(), IrTy::Vec(_))
                            && matches!(self.expected, Some(IrTy::Slice(_))) =>
                    {
                        Ok(self.coerce_vec_ptr_to_slice(t, &ty))
                    }
                    IrTy::Ptr(_) => Ok((t, ty)),
                    IrTy::Box(inner_ty) => Ok((t, IrTy::Ptr(inner_ty))),
                    // Phase 5b: `&*s` is the slice `s` itself.
                    IrTy::Slice(_) => Ok((t, ty)),
                    _ => err(format!(
                        "cannot borrow through a value of type `{ty}`"
                    )),
                }
            }
            _ => {
                // v1.1: borrowing a temporary — the value of a
                // call, an `if`/`match`, a struct literal, ...
                // (`x.doubled().show()` borrows the result of the
                // inner call for the outer `&self` method). Lower
                // the expression as a value into a temp and borrow
                // the temp; the temp lives in the current frame for
                // the statement's duration, so the borrow is valid
                // for the call. A `&mut` borrow of a temporary
                // mutates the temp, which is then dropped — as in
                // Rust. (The variable case above is separate: a
                // `&mut self` mutation must reach the variable,
                // not a copy.)
                let (t, ty) = self.lower_expr_ctx(expr, UseCtx::Move)?;
                // A String value IS its heap pointer: `&s` is a
                // `&str`, not a pointer to the temp.
                if matches!(ty, IrTy::String) {
                    return Ok((t, IrTy::Str));
                }
                // A Vec value borrows as a slice view — unless the
                // context expects a `&Vec<T>` (a `&self` / `&mut
                // self` method receiver), in which case it is a
                // pointer to the temp (mirroring the variable case
                // above). A `&mut` borrow of a Vec as a slice is
                // rejected, as for variables.
                if matches!(ty, IrTy::Vec(_)) {
                    let want_vec_ptr = matches!(
                        &self.expected,
                        Some(IrTy::Ptr(inner))
                            if matches!(inner.as_ref(), IrTy::Vec(_))
                    );
                    if mutable && !want_vec_ptr {
                        return err(format!(
                            "cannot borrow a `{ty}` as mutable in Phase 5b; index the Vec or array directly"
                        ));
                    }
                    if want_vec_ptr {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::AddrOf { dest, src: t });
                        return Ok((dest, IrTy::Ptr(Box::new(ty))));
                    }
                    let (data, len, elem) = self.slice_source(t, &ty)?;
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
                    return Ok((dest, IrTy::Slice(Box::new(elem))));
                }
                // An array value borrows as a heap-boxed slice copy
                // (mirroring the variable case above).
                if let IrTy::Array(elem, n) = &ty {
                    if mutable {
                        return err(format!(
                            "cannot borrow a `{ty}` as mutable in Phase 5b; index the Vec or array directly"
                        ));
                    }
                    let data = self.fresh_temp();
                    self.emit(IrInstr::AddrOf { dest: data, src: t });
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
                    return Ok((dest, IrTy::Slice(elem.clone())));
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::AddrOf { dest, src: t });
                Ok((dest, IrTy::Ptr(Box::new(ty))))
            }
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
        // v4.8 (docs/design/V4.8.md §2): SIMD lane-wise operators.
        if let IrTy::Simd(kind) = lty {
            if rty != lty {
                return err(format!(
                    "operator `{op:?}` on `{lty}` and `{rty}` is {NOT_SUPPORTED}; SIMD operands must have the same vector type"
                ));
            }
            let simd_op = match op {
                BinOp::Add => SimdOp::Add,
                BinOp::Sub => SimdOp::Sub,
                BinOp::Mul => SimdOp::Mul,
                BinOp::Div => SimdOp::Div,
                BinOp::BitAnd => SimdOp::BitAnd,
                BinOp::BitOr => SimdOp::BitOr,
                BinOp::BitXor => SimdOp::BitXor,
                _ => {
                    return err(format!(
                        "operator `{op:?}` on `{lty}` is {NOT_SUPPORTED}; SIMD vectors support `+ - * / & | ^` and the `cmp_*` methods"
                    ))
                }
            };
            let dest = self.alloc_for_ty(&lty);
            self.emit(IrInstr::Simd {
                dest,
                op: simd_op,
                kind,
                a: lt,
                b: rt,
                c: 0,
            });
            return Ok((dest, lty));
        }
        // v1.1 (DOGFOOD item 2): `String`/`&str` ordering — compare
        // lexicographically with `ferra_str_cmp` (-1/0/1), then
        // compare that result against 0. Either side may be `String`
        // or `&str`: both are length-prefixed buffers.
        if matches!(
            op,
            BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq
        ) && matches!(lty, IrTy::Str | IrTy::String)
            && matches!(rty, IrTy::Str | IrTy::String)
        {
            let cmp = self.fresh_temp();
            self.emit(IrInstr::Bin {
                dest: cmp,
                op: IrBinOp::StrCmp,
                lhs: lt,
                rhs: rt,
            });
            let zero = self.const_val(0);
            let dest = self.fresh_temp();
            let int_op = match op {
                BinOp::Lt => IrBinOp::Lt,
                BinOp::LtEq => IrBinOp::Le,
                BinOp::Gt => IrBinOp::Gt,
                BinOp::GtEq => IrBinOp::Ge,
                _ => unreachable!(),
            };
            self.emit(IrInstr::Bin {
                dest,
                op: int_op,
                lhs: cmp,
                rhs: zero,
            });
            return Ok((dest, IrTy::Bool));
        }
        // v1.1 (floats): arithmetic and comparisons on f64 (f32
        // shares the representation). `%` and bitwise ops on floats
        // are rejected by the type checker; reaching this point with
        // them means a bug.
        if lty == IrTy::Float || rty == IrTy::Float {
            if lty != IrTy::Float || rty != IrTy::Float {
                return err(format!(
                    "operator `{op:?}` on `{lty}` and `{rty}` is {NOT_SUPPORTED}"
                ));
            }
            let dest = self.fresh_temp();
            let ir_op = match op {
                BinOp::Add => IrBinOp::FAdd,
                BinOp::Sub => IrBinOp::FSub,
                BinOp::Mul => IrBinOp::FMul,
                BinOp::Div => IrBinOp::FDiv,
                BinOp::Eq => IrBinOp::FEq,
                BinOp::NotEq => IrBinOp::FNe,
                BinOp::Lt => IrBinOp::FLt,
                BinOp::LtEq => IrBinOp::FLe,
                BinOp::Gt => IrBinOp::FGt,
                BinOp::GtEq => IrBinOp::FGe,
                _ => {
                    return err(format!(
                        "operator `{op:?}` on floats is {NOT_SUPPORTED}; `%` and bitwise operators are not defined for floats"
                    ))
                }
            };
            self.emit(IrInstr::Bin {
                dest,
                op: ir_op,
                lhs: lt,
                rhs: rt,
            });
            let ty = match ir_op {
                IrBinOp::FEq
                | IrBinOp::FNe
                | IrBinOp::FLt
                | IrBinOp::FLe
                | IrBinOp::FGt
                | IrBinOp::FGe => IrTy::Bool,
                _ => IrTy::Float,
            };
            return Ok((dest, ty));
        }
        // B0b: `String`/`&str` concatenation — `+` borrows both
        // operands (the borrow checker treats binary operands as
        // reads) and returns a fresh `String`. Any combination of
        // `String` and `&str` works.
        if op == BinOp::Add
            && matches!(lty, IrTy::Str | IrTy::String)
            && matches!(rty, IrTy::Str | IrTy::String)
        {
            let dest = self.fresh_temp();
            self.emit(IrInstr::Call {
                dest: Some(dest),
                name: "ferra_str_concat".to_string(),
                args: vec![lt, rt],
            });
            return Ok((dest, IrTy::String));
        }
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
                | IrTy::Struct { .. }
                | IrTy::Tuple(_)
                | IrTy::Enum { .. }
                | IrTy::Simd(_)
        ) || matches!(
            rty,
            IrTy::Array(..)
                | IrTy::Box(_)
                | IrTy::Vec(_)
                | IrTy::Slice(_)
                | IrTy::Option(_)
                | IrTy::Result(_, _)
                | IrTy::Struct { .. }
                | IrTy::Tuple(_)
                | IrTy::Enum { .. }
                | IrTy::Simd(_)
        ) {
            return err(format!(
                "equality on `{lty}` is {NOT_SUPPORTED} in codegen v0.1; compare the fields (`p.x`, `t.0`) or the elements (`arr[i]`, `v[i]`) or the dereferenced values (`*a == *b`) instead"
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
        // Reject string arithmetic here: the type checker already
        // forbids it, so reaching this point means a bug. (String
        // ordering is handled above, via `StrCmp`.)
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
                let r = self.alloc_for_ty(&ty);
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
                        let r = self.alloc_for_ty(&ety);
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
        // B0c (G-29): `for x in self` over a `&Vec<T>` receiver —
        // load the Vec and iterate it like a plain Vec.
        let (it, ity) = match &ity {
            IrTy::Ptr(inner) if matches!(inner.as_ref(), IrTy::Vec(_)) => {
                let vec = self.load_vec_ptr(it);
                (vec, (**inner).clone())
            }
            _ => (it, ity),
        };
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
        // v4.11: a boxed tuple element unboxes into an owned
        // clone per iteration (dropped at iteration end).
        let tuple_fields = Self::tuple_fields(&elem_ty);
        let var_temp = match &tuple_fields {
            Some(fields) => {
                self.alloc_for_ty(&IrTy::Tuple(fields.clone()))
            }
            None => self.fresh_temp(),
        };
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
        if let Some(fields) = &tuple_fields {
            let boxed = self.fresh_temp();
            self.emit(IrInstr::Load { dest: boxed, addr });
            let base = self.unbox_tuple_value(boxed, fields, true);
            self.emit_copy_value(var_temp, base, &elem_ty);
        } else {
            self.emit(IrInstr::Load {
                dest: var_temp,
                addr,
            });
        }
        self.loops.push(LoopCtx {
            break_label: done,
            continue_label: incr,
            depth: self.scopes.len(),
        });
        self.scopes.push(HashMap::new());
        self.declare_var(
            var.to_string(),
            var_temp,
            elem_ty,
            tuple_fields.is_some(),
        );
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
        // B0a: user enums match by tag + payload extraction; a
        // struct/tuple scrutinee only supports binding / wildcard
        // / tuple patterns (no literal or variant patterns).
        if matches!(sty, IrTy::Enum { .. }) {
            return self.lower_match_user_enum(st, &sty, scrutinee, arms, ctx);
        }
        if matches!(sty, IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Simd(_)) {
            return self.lower_match_composite(st, &sty, scrutinee, arms, ctx);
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
                        let r = self.alloc_for_ty(&bty);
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
                    let payload = self.emit_extract_enum_payload(st, &pty);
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
                        let r = self.alloc_for_ty(&bty);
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

    /// B0a: (tag, field types) for the variant named `name`
    /// (qualified `Enum::Variant` or bare `Variant`) of the enum
    /// type `sty`. Field types are resolved from the definition
    /// in the type tables.
    fn user_enum_variant(
        &mut self,
        sty: &IrTy,
        name: &str,
    ) -> Result<(i64, Vec<IrTy>), String> {
        let short = name.split("::").last().unwrap_or(name);
        let enum_name = match sty {
            IrTy::Enum { name, .. } => name.clone(),
            _ => unreachable!(),
        };
        let def = self
            .tables
            .enums
            .get(&enum_name)
            .cloned()
            .ok_or_else(|| format!("unknown enum `{enum_name}`"))?;
        let (tag, raw_fields) = def
            .iter()
            .enumerate()
            .find(|(_, (v, _))| v == short)
            .map(|(i, (_, f))| (i as i64, f.clone()))
            .ok_or_else(|| format!("enum `{enum_name}` has no variant `{short}`"))?;
        let mut fields = Vec::with_capacity(raw_fields.len());
        for t in &raw_fields {
            fields.push(resolve_field_ty(t, &mut self.tables)?);
        }
        Ok((tag, fields))
    }

    /// B0a: the variant a bare `Ident` pattern names, if it is one
    /// — (tag, field types) — or `None` when the identifier is a
    /// whole-enum binding.
    fn bare_user_enum_variant(
        &mut self,
        sty: &IrTy,
        name: &str,
    ) -> Result<Option<(i64, Vec<IrTy>)>, String> {
        let enum_name = match sty {
            IrTy::Enum { name, .. } => name.clone(),
            _ => unreachable!(),
        };
        let def = self
            .tables
            .enums
            .get(&enum_name)
            .cloned()
            .ok_or_else(|| format!("unknown enum `{enum_name}`"))?;
        match def.iter().enumerate().find(|(_, (v, _))| v == name) {
            Some((i, (_, raw))) => {
                let mut fields = Vec::with_capacity(raw.len());
                for t in raw {
                    fields.push(resolve_field_ty(t, &mut self.tables)?);
                }
                Ok(Some((i as i64, fields)))
            }
            None => Ok(None),
        }
    }

    /// B0a: whether a pattern binds a heap (non-`Copy`) value out
    /// of a value of type `ty` — used to decide whether a `match`
    /// moves its scrutinee (mirroring the borrow checker's
    /// `check_match_bindings`).
    fn pattern_binds_heap(pat: &Pattern, ty: &IrTy) -> bool {
        match pat {
            Pattern::Ident(_) => Self::is_heap_ty(ty),
            Pattern::Tuple(pats) => {
                if let IrTy::Tuple(elems) = ty {
                    pats.iter()
                        .zip(elems.iter())
                        .any(|(p, t)| Self::pattern_binds_heap(p, t))
                } else {
                    false
                }
            }
            Pattern::EnumVariant { args, .. } => {
                if let IrTy::Enum { variants, .. } = ty {
                    // The variant is unknown here (no name in the
                    // pattern's type position); be conservative: a
                    // heap field anywhere in any variant counts.
                    args.iter().any(|p| {
                        matches!(p, Pattern::Ident(_))
                            && variants
                                .iter()
                                .flatten()
                                .any(Self::is_heap_ty)
                    })
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// B0a: `match` on a user enum (tag + payload extraction).
    /// Mirrors `lower_match_enum` (`Option`/`Result`) with two
    /// differences: a variant has an arbitrary number of payload
    /// fields (each bound separately, at its flattened slot offset
    /// in the box), and the tag is the variant's declaration index.
    /// Ownership mirrors the borrow checker: the scrutinee moves
    /// when some arm binds the whole enum or a heap payload field;
    /// a temporary scrutinee's box is freed in the arms regardless.
    /// Supported arm patterns: `_`, a whole-enum binding, a bare
    /// unit variant, and `Enum::Variant(...)` with one pattern per
    /// payload field (binding, `_`, a tuple pattern over a tuple
    /// field, or — for a single-field variant — an int/bool
    /// literal). Nested enum patterns and literal payloads in a
    /// multi-field variant are rejected: bind the payload and
    /// match on it separately.
    fn lower_match_user_enum(
        &mut self,
        st: Temp,
        sty: &IrTy,
        scrutinee: &Expr,
        arms: &[MatchArm],
        ctx: UseCtx,
    ) -> Result<(Temp, IrTy), String> {
        let mut consumes = false;
        for arm in arms {
            match &arm.pattern {
                Pattern::Ident(name) => {
                    match self.bare_user_enum_variant(sty, name)? {
                        Some((_, fields)) => {
                            if fields.iter().any(Self::is_heap_ty) {
                                consumes = true;
                            }
                        }
                        // A binding of the whole (Move) enum.
                        None => consumes = true,
                    }
                }
                Pattern::EnumVariant { name, args } => {
                    let (_, fields) = self.user_enum_variant(sty, name)?;
                    if args.len() != fields.len() {
                        return err(format!(
                            "pattern `{name}` takes {} argument(s), got {}",
                            fields.len(),
                            args.len()
                        ));
                    }
                    for (pat, fty) in args.iter().zip(fields.iter()) {
                        if Self::pattern_binds_heap(pat, fty) {
                            consumes = true;
                        }
                    }
                }
                _ => {}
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
                Pattern::Ident(name) => match self.bare_user_enum_variant(sty, name)? {
                    // A bare unit variant: tag test.
                    Some((variant_tag, fields)) if fields.is_empty() => {
                        self.emit_tag_test(tag, variant_tag, arm_labels[i]);
                    }
                    // A bare variant with payloads: must be called.
                    Some(_) => {
                        return err(format!(
                            "pattern `{name}` without a payload is not supported in codegen v0.1; write `{name}(x)` or `{name}(_)`"
                        ));
                    }
                    // A binding (whole enum): always matches.
                    None => {
                        self.emit(IrInstr::Jump {
                            label: arm_labels[i],
                        });
                    }
                },
                Pattern::EnumVariant { name, args } => {
                    let (variant_tag, fields) = self.user_enum_variant(sty, name)?;
                    if args.len() != fields.len() {
                        return err(format!(
                            "pattern `{name}` takes {} argument(s), got {}",
                            fields.len(),
                            args.len()
                        ));
                    }
                    // A single-field variant with an int/bool
                    // literal payload: the tag AND the payload must
                    // both match.
                    let literal = if fields.len() == 1
                        && matches!(args[0], Pattern::Int(_) | Pattern::Bool(_))
                    {
                        Some(match &args[0] {
                            Pattern::Int(s) => parse_int_literal(s)?,
                            Pattern::Bool(b) => {
                                if *b { 1 } else { 0 }
                            }
                            _ => unreachable!(),
                        })
                    } else {
                        None
                    };
                    match literal {
                        Some(lit) => {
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
                        None => {
                            // Reject literal / nested-enum payload
                            // patterns that a tag test cannot decide;
                            // anything else is decided by the tag.
                            for pat in args {
                                match pat {
                                    Pattern::Int(_)
                                    | Pattern::Bool(_)
                                    | Pattern::EnumVariant { .. } => {
                                        return err(
                                            "this `match` pattern is not supported in codegen v0.1; bind the payload and match on it separately".to_string()
                                        );
                                    }
                                    Pattern::Tuple(pats) => {
                                        for p in pats {
                                            if matches!(
                                                p,
                                                Pattern::Int(_)
                                                    | Pattern::Bool(_)
                                                    | Pattern::EnumVariant { .. }
                                            ) {
                                                return err(
                                                    "this `match` pattern is not supported in codegen v0.1; bind the payload and match on it separately".to_string()
                                                );
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            self.emit_tag_test(tag, variant_tag, arm_labels[i]);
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
            let whole_binding = matches!(&arm.pattern, Pattern::Ident(name) if self.bare_user_enum_variant(sty, name).map(|v| v.is_none()).unwrap_or(false));
            if whole_binding {
                let Pattern::Ident(name) = &arm.pattern else {
                    unreachable!()
                };
                // The binding aliases the box itself and owns it:
                // it drops at the arm's scope end.
                self.declare_var(name.clone(), st, sty.clone(), true);
            } else {
                // Bind each payload field the arm's pattern names.
                let bindings = self.user_enum_arm_bindings(&arm.pattern, sty)?;
                for (bname, bty, slot_off) in bindings {
                    let base = self.alloc_for_ty(&bty);
                    for s in 0..slot_count(&bty) {
                        self.emit(IrInstr::LoadOff {
                            dest: base + s as u32,
                            base: st,
                            offset: (8 + (slot_off + s) * 8) as i64,
                        });
                    }
                    let owned = Self::is_heap_ty(&bty);
                    self.declare_var(bname, base, bty, owned);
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
                        let r = self.alloc_for_ty(&bty);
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

    /// B0a: the payload bindings an enum-match arm declares:
    /// (name, field type, flattened payload-slot offset) per bound
    /// field. Tuple patterns over a tuple-typed field bind its
    /// elements individually. Field types come from `sty`'s
    /// variant layouts (same declaration order as the tables).
    fn user_enum_arm_bindings(
        &self,
        pat: &Pattern,
        sty: &IrTy,
    ) -> Result<Vec<(String, IrTy, usize)>, String> {
        let mut out = Vec::new();
        if let Pattern::EnumVariant { name, args } = pat {
            let short = name.split("::").last().unwrap_or(name);
            let enum_name = match sty {
                IrTy::Enum { name, .. } => name.clone(),
                _ => unreachable!(),
            };
            let IrTy::Enum { variants, .. } = sty.clone() else {
                unreachable!()
            };
            let def = self
                .tables
                .enums
                .get(&enum_name)
                .cloned()
                .ok_or_else(|| format!("unknown enum `{enum_name}`"))?;
            let idx = def
                .iter()
                .position(|(v, _)| v == short)
                .ok_or_else(|| {
                    format!("enum `{enum_name}` has no variant `{short}`")
                })?;
            let fields = variants[idx].clone();
            if args.len() != fields.len() {
                return err(format!(
                    "pattern `{name}` takes {} argument(s), got {}",
                    fields.len(),
                    args.len()
                ));
            }
            let offsets = field_offsets(&fields);
            for (i, (arg_pat, fty)) in args.iter().zip(fields.iter()).enumerate() {
                match arg_pat {
                    Pattern::Ident(bname) => {
                        out.push((bname.clone(), fty.clone(), offsets[i]));
                    }
                    Pattern::Wildcard
                    | Pattern::Int(_)
                    | Pattern::Bool(_) => {}
                    Pattern::Tuple(pats) => {
                        let IrTy::Tuple(elems) = fty else {
                            return err(format!(
                                "tuple pattern cannot match a payload of type `{fty}`"
                            ));
                        };
                        if pats.len() != elems.len() {
                            return err(format!(
                                "tuple pattern has {} element(s), but the payload is a tuple of {} element(s)",
                                pats.len(),
                                elems.len()
                            ));
                        }
                        let eoffsets = field_offsets(elems);
                        for (j, (p, ety)) in pats.iter().zip(elems.iter()).enumerate() {
                            if let Pattern::Ident(bname) = p {
                                out.push((
                                    bname.clone(),
                                    ety.clone(),
                                    offsets[i] + eoffsets[j],
                                ));
                            }
                        }
                    }
                    Pattern::EnumVariant { .. } => {
                        return err(
                            "nested enum patterns are not supported in codegen v0.1; bind the payload and match on it separately"
                                .to_string(),
                        );
                    }
                }
            }
        }
        Ok(out)
    }

    /// B0a: `match` on a struct/tuple value. Only binding,
    /// wildcard and (for tuples) tuple patterns are supported —
    /// a struct has no literal form to test against, and a tuple
    /// pattern's literal elements are compared slot by slot.
    /// A whole-value binding (or a heap element binding) moves the
    /// scrutinee, like a field move out of a struct.
    fn lower_match_composite(
        &mut self,
        st: Temp,
        sty: &IrTy,
        scrutinee: &Expr,
        arms: &[MatchArm],
        ctx: UseCtx,
    ) -> Result<(Temp, IrTy), String> {
        let elem_tys: Vec<IrTy> = match sty {
            IrTy::Struct { fields, .. } => fields.clone(),
            IrTy::Tuple(elems) => elems.clone(),
            // v4.8: a SIMD scrutinee only supports binding /
            // wildcard patterns (tuple patterns are rejected
            // below); its two slots are the "elements" here.
            IrTy::Simd(_) => vec![IrTy::Int, IrTy::Int],
            _ => unreachable!(),
        };
        let offsets = field_offsets(&elem_tys);
        // Does any arm bind a non-Copy value? Then the scrutinee
        // moves (the borrow checker already decided this).
        let mut consumes = false;
        for arm in arms {
            match &arm.pattern {
                Pattern::Ident(_) => {
                    if Self::is_heap_ty(sty) {
                        consumes = true;
                    }
                }
                Pattern::Tuple(pats) => {
                    for (p, t) in pats.iter().zip(elem_tys.iter()) {
                        if Self::pattern_binds_heap(p, t) {
                            consumes = true;
                        }
                    }
                }
                _ => {}
            }
        }
        if consumes {
            if let Expr::Ident(name) = scrutinee {
                self.mark_moved(name);
            }
        }
        let end = self.fresh_label();
        let arm_labels: Vec<LabelId> = arms.iter().map(|_| self.fresh_label()).collect();
        // Emit the tests first: a tuple pattern with literal
        // elements compares each literal slot; a failing comparison
        // falls through to the next arm's test.
        for (i, arm) in arms.iter().enumerate() {
            match &arm.pattern {
                Pattern::Wildcard | Pattern::Ident(_) => {
                    self.emit(IrInstr::Jump {
                        label: arm_labels[i],
                    });
                }
                Pattern::Tuple(pats) => {
                    if !matches!(sty, IrTy::Tuple(_)) {
                        return err(
                            "tuple pattern cannot match a value of this type in codegen v0.1"
                                .to_string(),
                        );
                    }
                    if pats.len() != elem_tys.len() {
                        return err(format!(
                            "tuple pattern has {} element(s), but the matched value is a tuple of {} element(s)",
                            pats.len(),
                            elem_tys.len()
                        ));
                    }
                    let fail = self.fresh_label();
                    for (j, p) in pats.iter().enumerate() {
                        match p {
                            Pattern::Int(_) | Pattern::Bool(_) => {
                                let lit = match p {
                                    Pattern::Int(s) => parse_int_literal(s)?,
                                    Pattern::Bool(b) => {
                                        if *b { 1 } else { 0 }
                                    }
                                    _ => unreachable!(),
                                };
                                let want = self.fresh_temp();
                                self.emit(IrInstr::Const {
                                    dest: want,
                                    val: lit,
                                });
                                let cmp = self.fresh_temp();
                                self.emit(IrInstr::Bin {
                                    dest: cmp,
                                    op: IrBinOp::Eq,
                                    lhs: st + offsets[j] as u32,
                                    rhs: want,
                                });
                                self.emit(IrInstr::JumpIfNot {
                                    cond: cmp,
                                    label: fail,
                                });
                            }
                            Pattern::Tuple(_) | Pattern::EnumVariant { .. } => {
                                return err(
                                    "nested patterns in a tuple pattern are not supported in codegen v0.1; bind the elements and match on them separately"
                                        .to_string(),
                                );
                            }
                            _ => {}
                        }
                    }
                    self.emit(IrInstr::Jump {
                        label: arm_labels[i],
                    });
                    self.emit(IrInstr::Label(fail));
                }
                _ => {
                    return err(format!(
                        "this `match` pattern is not supported for a value of type `{sty}` in codegen v0.1; only bindings, `_` and tuple patterns are"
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
            match &arm.pattern {
                Pattern::Ident(name) => {
                    // The binding aliases the scrutinee's slots and
                    // owns them (the scrutinee moved, above).
                    self.declare_var(name.clone(), st, sty.clone(), Self::is_heap_ty(sty));
                }
                Pattern::Tuple(pats) => {
                    // Bind each named element to its slot; drop the
                    // heap elements this arm does not bind (the
                    // scrutinee moved as a whole, so they would
                    // otherwise leak).
                    let mut bound: Vec<bool> = vec![false; pats.len()];
                    for (j, p) in pats.iter().enumerate() {
                        if let Pattern::Ident(bname) = p {
                            bound[j] = true;
                            let ety = &elem_tys[j];
                            self.declare_var(
                                bname.clone(),
                                st + offsets[j] as u32,
                                ety.clone(),
                                Self::is_heap_ty(ety),
                            );
                        }
                    }
                    for (j, ety) in elem_tys.iter().enumerate() {
                        // Only when the scrutinee moved: otherwise
                        // it still owns its unbound heap elements
                        // and drops them at scope end.
                        if consumes && !bound[j] && Self::is_heap_ty(ety) {
                            self.emit_drop_value(st + offsets[j] as u32, ety);
                        }
                    }
                }
                _ => {}
            }
            let (bt, bty) = self.lower_expr_ctx(&arm.body, ctx)?;
            if bty != IrTy::Unit {
                match result {
                    Some((r, _)) => {
                        self.emit_copy_value(r, bt, &bty);
                    }
                    None => {
                        let r = self.alloc_for_ty(&bty);
                        self.emit_copy_value(r, bt, &bty);
                        result = Some((r, bty));
                    }
                }
            }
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

    /// B0a: the temp to pass as a call argument for a value in `t`
    /// of type `ty`: struct/tuple values are passed by pointer
    /// (the address of the value's base slot), everything else by
    /// its single temp (see the B0a ABI note in docs/self-hosting/BOOTSTRAP.md).
    fn call_arg_temp(&mut self, t: Temp, ty: &IrTy) -> Temp {
        if matches!(ty, IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Simd(_)) {
            let addr = self.fresh_temp();
            self.emit(IrInstr::AddrOf { dest: addr, src: t });
            addr
        } else {
            t
        }
    }

    /// B0a: emit a `Call` whose callee returns `ret`: a struct /
    /// tuple return allocates the caller's result slots and passes
    /// their address as a hidden last argument (the `Call` itself
    /// has no destination — `%rax` is ignored); a unit return has
    /// no destination; any other return lands in a fresh temp.
    /// Returns (result temp, result type) or `None` for `()`.
    fn emit_call_with_ret(
        &mut self,
        name: &str,
        args: &mut Vec<Temp>,
        ret: &IrTy,
    ) -> Option<(Temp, IrTy)> {
        match ret {
            IrTy::Unit => {
                self.emit(IrInstr::Call {
                    dest: None,
                    name: name.to_string(),
                    args: std::mem::take(args),
                });
                None
            }
            IrTy::Struct { .. } | IrTy::Tuple(_) | IrTy::Simd(_) => {
                let dest = self.alloc_for_ty(ret);
                let addr = self.fresh_temp();
                self.emit(IrInstr::AddrOf { dest: addr, src: dest });
                args.push(addr);
                self.emit(IrInstr::Call {
                    dest: None,
                    name: name.to_string(),
                    args: std::mem::take(args),
                });
                Some((dest, ret.clone()))
            }
            _ => {
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: name.to_string(),
                    args: std::mem::take(args),
                });
                Some((dest, ret.clone()))
            }
        }
    }

    // ---------- B0b: string building / string methods ----------

    /// B0b: call a `ferra_*` runtime helper, returning its result
    /// in a fresh temp. Both emitters (`codegen.rs`, `elf.rs`)
    /// implement every helper used here.
    fn call_runtime(&mut self, name: &str, args: Vec<Temp>) -> Temp {
        let dest = self.fresh_temp();
        self.emit(IrInstr::Call {
            dest: Some(dest),
            name: name.to_string(),
            args,
        });
        dest
    }

    /// v1.1 (floats): convert the f64 in `t` to an owned `String`
    /// via the Ferra prelude function `__ferra_f64_to_string`
    /// (injected by `expand::expand_program`, see
    /// `src/prelude.rs`). The caller owns the result and must drop
    /// it when it is no longer needed.
    fn float_to_string(&mut self, t: Temp) -> Temp {
        self.call_runtime("__ferra_f64_to_string", vec![t])
    }

    /// B0b: a fresh temp holding the constant `v`.
    fn const_val(&mut self, v: i64) -> Temp {
        let dest = self.fresh_temp();
        self.emit(IrInstr::Const { dest, val: v });
        dest
    }

    /// B0b: append `piece` to the owned `String` in `result`
    /// (v4.10: amortized `ferra_str_append`, which frees the old
    /// buffer itself when it grows).
    fn append_str(&mut self, result: Temp, piece: Temp) {
        let new = self.call_runtime("ferra_str_append", vec![result, piece]);
        self.emit(IrInstr::Copy {
            dest: result,
            src: new,
        });
    }

    /// v4.10: write a possibly-moved heap value (`String` after
    /// append/reserve, `Vec` after insert/reserve) back to its
    /// place WITHOUT dropping the old value — the runtime helper
    /// already freed it if it moved, and it may be the same
    /// buffer. A temporary place drops the value instead.
    fn write_back_moved(
        &mut self,
        base: &Expr,
        new: Temp,
        ty: &IrTy,
    ) -> Result<(), String> {
        match base {
            Expr::Ident(name) => {
                let slot = self.lookup_var(name).ok_or_else(|| {
                    format!(
                        "internal error: unknown variable `{name}` reached codegen"
                    )
                })?;
                if slot.temp != new {
                    self.emit(IrInstr::Copy {
                        dest: slot.temp,
                        src: new,
                    });
                }
                if Self::is_heap_ty(ty) {
                    self.set_owned(name, true);
                }
                Ok(())
            }
            Expr::Field { base: inner, name } => {
                // v4.11: `v[i].0 += "x"` — write back into the
                // element box (the append helper already freed
                // the old buffer; no drop here).
                if let Expr::Index { base: ib, index } = inner.as_ref() {
                    if let Some((boxed, fields)) =
                        self.lower_index_tuple_box(ib, index)?
                    {
                        let idx: usize = name.parse().map_err(|_| {
                            format!("tuple field `{name}` is not a valid index; use `.0`, `.1`, ...")
                        })?;
                        if idx >= fields.len() {
                            return err(format!(
                                "tuple has no field `{name}`"
                            ));
                        }
                        self.emit(IrInstr::StoreOff {
                            base: boxed,
                            offset: (8 + idx * 8) as i64,
                            src: new,
                        });
                        return Ok(());
                    }
                }
                let (loc, fty, root, _) = self.field_loc(inner, name)?;
                self.store_field_value(loc, new, &fty);
                if let Some(root) = root {
                    self.set_owned(&root, true);
                }
                Ok(())
            }
            Expr::Index { .. } => self.lower_store(base, new),
            Expr::Unary {
                op: UnOp::Deref,
                expr,
            } => {
                let (at, aty) = self.lower_expr(expr)?;
                if matches!(aty, IrTy::Guard(_)) {
                    self.emit(IrInstr::StoreOff {
                        base: at,
                        offset: 8,
                        src: new,
                    });
                } else {
                    self.emit(IrInstr::Store { addr: at, src: new });
                }
                Ok(())
            }
            _ => {
                self.emit_drop_value(new, ty);
                Ok(())
            }
        }
    }

    /// v4.10: `v.sort_by(cmp)` — stable bottom-up merge sort
    /// generated in IR. `cmp` is a bare function name taking
    /// `(&T, &T) -> i32`; element slot addresses are passed.
    /// The Vec header never moves.
    fn lower_sort_by(
        &mut self,
        vec: Temp,
        callable: &Callable,
        elem: &IrTy,
    ) {
        let n = self.fresh_temp();
        self.emit(IrInstr::VecLen { dest: n, src: vec });
        // aux: Vec with n zero slots.
        let aux = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest: aux });
        let zero = self.const_val(0);
        let one = self.const_val(1);
        let i = self.const_val(0);
        let fill_top = self.fresh_label();
        let fill_done = self.fresh_label();
        self.emit(IrInstr::Label(fill_top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: i,
            rhs: n,
        });
        self.emit(IrInstr::JumpIfNot {
            cond,
            label: fill_done,
        });
        self.emit(IrInstr::VecPush {
            vec: aux,
            elem: zero,
        });
        let i_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i_next,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy {
            dest: i,
            src: i_next,
        });
        self.emit(IrInstr::Jump { label: fill_top });
        self.emit(IrInstr::Label(fill_done));
        // width = 1; while width < n { merge passes; width *= 2 }
        let width = self.const_val(1);
        let w_top = self.fresh_label();
        let w_done = self.fresh_label();
        self.emit(IrInstr::Label(w_top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: width,
            rhs: n,
        });
        self.emit(IrInstr::JumpIfNot {
            cond,
            label: w_done,
        });
        // lo = 0; while lo < n { mid = min(lo+width, n);
        // hi = min(lo+2*width, n); merge vec[lo..mid)+vec[mid..hi)
        // into aux[lo..hi); lo += 2*width }
        let lo = self.const_val(0);
        let lo_top = self.fresh_label();
        let lo_done = self.fresh_label();
        self.emit(IrInstr::Label(lo_top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: lo,
            rhs: n,
        });
        self.emit(IrInstr::JumpIfNot {
            cond,
            label: lo_done,
        });
        let two_w = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: two_w,
            op: IrBinOp::Add,
            lhs: width,
            rhs: width,
        });
        let mid = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: mid,
            op: IrBinOp::Add,
            lhs: lo,
            rhs: width,
        });
        self.clamp_temp(mid, n);
        let hi = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: hi,
            op: IrBinOp::Add,
            lhs: lo,
            rhs: two_w,
        });
        self.clamp_temp(hi, n);
        // a = lo, b = mid, k = lo
        let a = self.fresh_temp();
        self.emit(IrInstr::Copy { dest: a, src: lo });
        let b = self.fresh_temp();
        self.emit(IrInstr::Copy { dest: b, src: mid });
        let k = self.fresh_temp();
        self.emit(IrInstr::Copy { dest: k, src: lo });
        let m_top = self.fresh_label();
        let m_done = self.fresh_label();
        let take_left = self.fresh_label();
        let take_right = self.fresh_label();
        let m_next = self.fresh_label();
        self.emit(IrInstr::Label(m_top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: k,
            rhs: hi,
        });
        self.emit(IrInstr::JumpIfNot {
            cond,
            label: m_done,
        });
        // if b >= hi -> left; else if a >= mid -> right;
        // else cmp(&vec[a], &vec[b]) <= 0 -> left (stable).
        let b_done = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: b_done,
            op: IrBinOp::Ge,
            lhs: b,
            rhs: hi,
        });
        self.emit(IrInstr::JumpIf {
            cond: b_done,
            label: take_left,
        });
        let a_done = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: a_done,
            op: IrBinOp::Ge,
            lhs: a,
            rhs: mid,
        });
        self.emit(IrInstr::JumpIf {
            cond: a_done,
            label: take_right,
        });
        let a_addr = self.fresh_temp();
        self.emit(IrInstr::VecIndexAddr {
            dest: a_addr,
            base: vec,
            index: a,
        });
        let b_addr = self.fresh_temp();
        self.emit(IrInstr::VecIndexAddr {
            dest: b_addr,
            base: vec,
            index: b,
        });
        // A `&String` value is the data pointer itself, not
        // the slot address (unlike `&i32`): load it.
        let (a_arg, b_arg) = if *elem == IrTy::String {
            let a_val = self.fresh_temp();
            self.emit(IrInstr::Load {
                dest: a_val,
                addr: a_addr,
            });
            let b_val = self.fresh_temp();
            self.emit(IrInstr::Load {
                dest: b_val,
                addr: b_addr,
            });
            (a_val, b_val)
        } else {
            (a_addr, b_addr)
        };
        let cmp = self.fresh_temp();
        self.emit_callable_call(cmp, callable, vec![a_arg, b_arg]);
        let le = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: le,
            op: IrBinOp::Le,
            lhs: cmp,
            rhs: zero,
        });
        self.emit(IrInstr::JumpIf {
            cond: le,
            label: take_left,
        });
        self.emit(IrInstr::Label(take_right));
        let val = self.map_vec_elem(vec, b);
        self.map_vec_set(aux, k, val);
        let b_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: b_next,
            op: IrBinOp::Add,
            lhs: b,
            rhs: one,
        });
        self.emit(IrInstr::Copy {
            dest: b,
            src: b_next,
        });
        self.emit(IrInstr::Jump { label: m_next });
        self.emit(IrInstr::Label(take_left));
        let val = self.map_vec_elem(vec, a);
        self.map_vec_set(aux, k, val);
        let a_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: a_next,
            op: IrBinOp::Add,
            lhs: a,
            rhs: one,
        });
        self.emit(IrInstr::Copy {
            dest: a,
            src: a_next,
        });
        self.emit(IrInstr::Label(m_next));
        let k_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: k_next,
            op: IrBinOp::Add,
            lhs: k,
            rhs: one,
        });
        self.emit(IrInstr::Copy {
            dest: k,
            src: k_next,
        });
        self.emit(IrInstr::Jump { label: m_top });
        self.emit(IrInstr::Label(m_done));
        // lo += 2*width
        let lo_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: lo_next,
            op: IrBinOp::Add,
            lhs: lo,
            rhs: two_w,
        });
        self.emit(IrInstr::Copy {
            dest: lo,
            src: lo_next,
        });
        self.emit(IrInstr::Jump { label: lo_top });
        self.emit(IrInstr::Label(lo_done));
        // copy aux back into vec
        let i2 = self.const_val(0);
        let c_top = self.fresh_label();
        let c_done = self.fresh_label();
        self.emit(IrInstr::Label(c_top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: i2,
            rhs: n,
        });
        self.emit(IrInstr::JumpIfNot {
            cond,
            label: c_done,
        });
        let val = self.map_vec_elem(aux, i2);
        self.map_vec_set(vec, i2, val);
        let i2_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i2_next,
            op: IrBinOp::Add,
            lhs: i2,
            rhs: one,
        });
        self.emit(IrInstr::Copy {
            dest: i2,
            src: i2_next,
        });
        self.emit(IrInstr::Jump { label: c_top });
        self.emit(IrInstr::Label(c_done));
        // width *= 2
        let w_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: w_next,
            op: IrBinOp::Add,
            lhs: width,
            rhs: width,
        });
        self.emit(IrInstr::Copy {
            dest: width,
            src: w_next,
        });
        self.emit(IrInstr::Jump { label: w_top });
        self.emit(IrInstr::Label(w_done));
        // aux holds slot copies only (elements stay owned by
        // vec): free the header, never the elements.
        self.emit(IrInstr::Drop {
            src: aux,
            kind: DropKind::Vec,
        });
    }

    /// v4.10 helper for sort_by: `t = min(t, cap)`.
    fn clamp_temp(&mut self, t: Temp, cap: Temp) {
        let over = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: over,
            op: IrBinOp::Gt,
            lhs: t,
            rhs: cap,
        });
        let done = self.fresh_label();
        self.emit(IrInstr::JumpIfNot {
            cond: over,
            label: done,
        });
        self.emit(IrInstr::Copy { dest: t, src: cap });
        self.emit(IrInstr::Label(done));
    }

    /// B0b: lower `format!(fmt, args...)` to a `String`. The format
    /// string is parsed with the same `parse_format` as
    /// `println!` (only `{}` placeholders, `{{`/`}}` escapes).
    /// Each argument is converted to a `String` first — integers
    /// and `bool` via runtime helpers, `String`/`&str` used
    /// directly, a `char` *literal* as the character itself — and
    /// appended to an accumulating result. A `char` *variable*
    /// cannot be told apart from an integer at IR level (both are
    /// `IrTy::Int`), so it formats as its numeric code, exactly
    /// like `println!`; build a one-character string with
    /// `String::push(c)` instead.
    fn lower_format(&mut self, args: &[Expr]) -> Result<(Temp, IrTy), String> {
        let fmt = match args.first() {
            Some(Expr::Str(s)) => s.clone(),
            _ => {
                return err(
                    "first argument to `format!` must be a string literal".to_string(),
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
        // Start from an empty owned `String`.
        let empty_label = self.intern_str("");
        let empty = self.fresh_temp();
        self.emit(IrInstr::StrConst {
            dest: empty,
            label: empty_label,
        });
        let result = self.fresh_temp();
        self.emit(IrInstr::StrFrom {
            dest: result,
            src: empty,
        });
        let mut arg_iter = args[1..].iter();
        for seg in &segments.parts {
            match seg {
                FormatPart::Lit(text) => {
                    if !text.is_empty() {
                        let label = self.intern_str(text);
                        let piece = self.fresh_temp();
                        self.emit(IrInstr::StrConst {
                            dest: piece,
                            label,
                        });
                        self.append_str(result, piece);
                    }
                }
                FormatPart::Arg => {
                    let arg = arg_iter.next().ok_or_else(|| {
                        "internal error: format argument missing".to_string()
                    })?;
                    // A `char` literal formats as the character.
                    let (piece, owned) = if let Expr::Char(c) = arg {
                        let code = self.const_val(*c as i64);
                        (
                            self.call_runtime("ferra_string_from_char", vec![code]),
                            true,
                        )
                    } else {
                        let (t, ty) = self.lower_expr(arg)?;
                        match ty {
                            IrTy::Int => (
                                self.call_runtime("ferra_int_to_string", vec![t]),
                                true,
                            ),
                            IrTy::Bool => (
                                self.call_runtime("ferra_bool_to_string", vec![t]),
                                true,
                            ),
                            // v1.1 (floats): convert via the prelude
                            // (owned — dropped below by `owned`).
                            IrTy::Float => (self.float_to_string(t), true),
                            // A `String` produced by a call (e.g.
                            // `String::from`, another `format!`,
                            // `.trim()`) is a fresh heap value with
                            // no owner, so drop it once its bytes
                            // have been copied into the result. A
                            // variable or a `&str` is borrowed, never
                            // dropped. Any other value type cannot
                            // be formatted, like in `println!`.
                            IrTy::Str | IrTy::String => {
                                let owned = ty == IrTy::String
                                    && matches!(arg, Expr::Call { .. });
                                (t, owned)
                            }
                            _ => {
                                return err(format!(
                                    "cannot print a value of type `{ty}` with `{{}}` in codegen v0.1"
                                ))
                            }
                        }
                    };
                    self.append_str(result, piece);
                    if owned {
                        self.emit_drop_value(piece, &IrTy::String);
                    }
                }
            }
        }
        Ok((result, IrTy::String))
    }

    /// B0b: `1` if the byte in `byte` is ASCII whitespace
    /// (`' '`, `'\t'`, `'\n'`, `0x0B`, `0x0C`, `'\r'`), else `0`.
    /// Computed as `(b == 32) | (b >= 9 & b <= 13)`; booleans are
    /// 0/1 integers, so bitwise ops are the logical ones.
    fn str_is_ws(&mut self, byte: Temp) -> Temp {
        let c32 = self.const_val(32);
        let eq32 = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: eq32,
            op: IrBinOp::Eq,
            lhs: byte,
            rhs: c32,
        });
        let c9 = self.const_val(9);
        let ge9 = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: ge9,
            op: IrBinOp::Ge,
            lhs: byte,
            rhs: c9,
        });
        let c13 = self.const_val(13);
        let le13 = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: le13,
            op: IrBinOp::Le,
            lhs: byte,
            rhs: c13,
        });
        let range = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: range,
            op: IrBinOp::BitAnd,
            lhs: ge9,
            rhs: le13,
        });
        let is_ws = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: is_ws,
            op: IrBinOp::BitOr,
            lhs: eq32,
            rhs: range,
        });
        is_ws
    }

    /// B0b: `s.trim()` / `.trim_start()` / `.trim_end()` — find
    /// the first/last non-whitespace byte with index loops, then
    /// return the slice between them. Returns a fresh `String`.
    fn lower_str_trim(
        &mut self,
        base: Temp,
        trim_start: bool,
        trim_end: bool,
    ) -> Result<(Temp, IrTy), String> {
        let len = self.fresh_temp();
        self.emit(IrInstr::StrLen { dest: len, src: base });
        let start = self.const_val(0);
        let end = self.fresh_temp();
        self.emit(IrInstr::Copy { dest: end, src: len });
        if trim_start {
            let top = self.fresh_label();
            let done = self.fresh_label();
            self.emit(IrInstr::Label(top));
            let cond = self.fresh_temp();
            self.emit(IrInstr::Bin {
                dest: cond,
                op: IrBinOp::Lt,
                lhs: start,
                rhs: end,
            });
            self.emit(IrInstr::JumpIfNot { cond, label: done });
            let byte = self.fresh_temp();
            self.emit(IrInstr::StrIndex {
                dest: byte,
                base,
                index: start,
            });
            let is_ws = self.str_is_ws(byte);
            self.emit(IrInstr::JumpIfNot {
                cond: is_ws,
                label: done,
            });
            let one = self.const_val(1);
            let next = self.fresh_temp();
            self.emit(IrInstr::Bin {
                dest: next,
                op: IrBinOp::Add,
                lhs: start,
                rhs: one,
            });
            self.emit(IrInstr::Copy {
                dest: start,
                src: next,
            });
            self.emit(IrInstr::Jump { label: top });
            self.emit(IrInstr::Label(done));
        }
        if trim_end {
            let top = self.fresh_label();
            let done = self.fresh_label();
            self.emit(IrInstr::Label(top));
            let cond = self.fresh_temp();
            self.emit(IrInstr::Bin {
                dest: cond,
                op: IrBinOp::Gt,
                lhs: end,
                rhs: start,
            });
            self.emit(IrInstr::JumpIfNot { cond, label: done });
            let one = self.const_val(1);
            let last = self.fresh_temp();
            self.emit(IrInstr::Bin {
                dest: last,
                op: IrBinOp::Sub,
                lhs: end,
                rhs: one,
            });
            let byte = self.fresh_temp();
            self.emit(IrInstr::StrIndex {
                dest: byte,
                base,
                index: last,
            });
            let is_ws = self.str_is_ws(byte);
            self.emit(IrInstr::JumpIfNot {
                cond: is_ws,
                label: done,
            });
            self.emit(IrInstr::Copy {
                dest: end,
                src: last,
            });
            self.emit(IrInstr::Jump { label: top });
            self.emit(IrInstr::Label(done));
        }
        let dest = self.call_runtime("ferra_str_slice", vec![base, start, end]);
        Ok((dest, IrTy::String))
    }

    /// B0b: `s.starts_with(p)` / `s.ends_with(p)` — `false` when
    /// the affix is longer than `s`, else compare the matching
    /// slice with `StrEq`. The slice is dropped after the compare.
    fn lower_str_affix(
        &mut self,
        base: Temp,
        affix: Temp,
        suffix: bool,
    ) -> Result<(Temp, IrTy), String> {
        let result = self.const_val(0);
        let done = self.fresh_label();
        let len = self.fresh_temp();
        self.emit(IrInstr::StrLen { dest: len, src: base });
        let alen = self.fresh_temp();
        self.emit(IrInstr::StrLen {
            dest: alen,
            src: affix,
        });
        let too_long = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: too_long,
            op: IrBinOp::Gt,
            lhs: alen,
            rhs: len,
        });
        self.emit(IrInstr::JumpIf {
            cond: too_long,
            label: done,
        });
        let (slice_start, slice_end) = if suffix {
            let s = self.fresh_temp();
            self.emit(IrInstr::Bin {
                dest: s,
                op: IrBinOp::Sub,
                lhs: len,
                rhs: alen,
            });
            (s, len)
        } else {
            (self.const_val(0), alen)
        };
        let piece = self.call_runtime(
            "ferra_str_slice",
            vec![base, slice_start, slice_end],
        );
        let eq = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: eq,
            op: IrBinOp::StrEq,
            lhs: piece,
            rhs: affix,
        });
        self.emit_drop_value(piece, &IrTy::String);
        self.emit(IrInstr::Copy {
            dest: result,
            src: eq,
        });
        self.emit(IrInstr::Label(done));
        Ok((result, IrTy::Bool))
    }

    /// B0b: `s.split(sep)` -> `Vec<String>`. Scans `s` left to
    /// right for `sep` (compared as a slice, so a multi-byte
    /// separator works), pushing the text between matches; the
    /// tail after the last match is always pushed, so `"a,"`
    /// splits to `["a", ""]` and `""` to `[""]`, like Rust. An
    /// empty separator splits into one-character strings (the
    /// empty string then gives an empty `Vec`, a documented
    /// deviation from Rust's `["", ""]`).
    fn lower_str_split(
        &mut self,
        base: Temp,
        sep: Temp,
    ) -> Result<(Temp, IrTy), String> {
        let dest = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest });
        let len = self.fresh_temp();
        self.emit(IrInstr::StrLen { dest: len, src: base });
        let sep_len = self.fresh_temp();
        self.emit(IrInstr::StrLen {
            dest: sep_len,
            src: sep,
        });
        let zero = self.const_val(0);
        let one = self.const_val(1);
        let sep_empty = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: sep_empty,
            op: IrBinOp::Eq,
            lhs: sep_len,
            rhs: zero,
        });
        let empty_label = self.fresh_label();
        let end_label = self.fresh_label();
        self.emit(IrInstr::JumpIf {
            cond: sep_empty,
            label: empty_label,
        });
        // Main loop: `start` is the start of the current piece,
        // `i` the scan position.
        let start = self.const_val(0);
        let i = self.const_val(0);
        let top = self.fresh_label();
        let done = self.fresh_label();
        let next = self.fresh_label();
        self.emit(IrInstr::Label(top));
        let i_plus = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i_plus,
            op: IrBinOp::Add,
            lhs: i,
            rhs: sep_len,
        });
        let past_end = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: past_end,
            op: IrBinOp::Gt,
            lhs: i_plus,
            rhs: len,
        });
        self.emit(IrInstr::JumpIf {
            cond: past_end,
            label: done,
        });
        let cand = self.call_runtime("ferra_str_slice", vec![base, i, i_plus]);
        let is_sep = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: is_sep,
            op: IrBinOp::StrEq,
            lhs: cand,
            rhs: sep,
        });
        self.emit_drop_value(cand, &IrTy::String);
        self.emit(IrInstr::JumpIfNot {
            cond: is_sep,
            label: next,
        });
        // Match at `i`: push `s[start..i]`, skip past the separator.
        let piece = self.call_runtime("ferra_str_slice", vec![base, start, i]);
        self.emit(IrInstr::VecPush { vec: dest, elem: piece });
        self.emit(IrInstr::Copy {
            dest: start,
            src: i_plus,
        });
        self.emit(IrInstr::Copy {
            dest: i,
            src: i_plus,
        });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(next));
        let i_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i_next,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy {
            dest: i,
            src: i_next,
        });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
        let tail = self.call_runtime("ferra_str_slice", vec![base, start, len]);
        self.emit(IrInstr::VecPush { vec: dest, elem: tail });
        self.emit(IrInstr::Jump { label: end_label });
        // Empty separator: one string per byte.
        self.emit(IrInstr::Label(empty_label));
        let ei = self.const_val(0);
        let etop = self.fresh_label();
        let edone = self.fresh_label();
        self.emit(IrInstr::Label(etop));
        let econd = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: econd,
            op: IrBinOp::Lt,
            lhs: ei,
            rhs: len,
        });
        self.emit(IrInstr::JumpIfNot {
            cond: econd,
            label: edone,
        });
        let ei_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: ei_next,
            op: IrBinOp::Add,
            lhs: ei,
            rhs: one,
        });
        let ch = self.call_runtime("ferra_str_slice", vec![base, ei, ei_next]);
        self.emit(IrInstr::VecPush { vec: dest, elem: ch });
        self.emit(IrInstr::Copy {
            dest: ei,
            src: ei_next,
        });
        self.emit(IrInstr::Jump { label: etop });
        self.emit(IrInstr::Label(edone));
        self.emit(IrInstr::Label(end_label));
        Ok((dest, IrTy::Vec(Box::new(IrTy::String))))
    }

    /// v1.1 (DOGFOOD item 8): `s.lines()` — like `split("\n")`,
    /// but a trailing newline yields no trailing empty line (so
    /// `"a\nb\n"` gives `["a", "b"]` and `""` gives `[]`), and a
    /// trailing `\r` is stripped from each line (CRLF files).
    /// An empty line in the middle is a real line and is kept.
    fn lower_str_lines(&mut self, base: Temp) -> Result<(Temp, IrTy), String> {
        let dest = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest });
        let len = self.fresh_temp();
        self.emit(IrInstr::StrLen { dest: len, src: base });
        let one = self.const_val(1);
        // Scan for `\n`, pushing `s[start..i]` (minus a trailing
        // `\r`) at each match.
        let start = self.const_val(0);
        let i = self.const_val(0);
        let top = self.fresh_label();
        let done = self.fresh_label();
        let next = self.fresh_label();
        self.emit(IrInstr::Label(top));
        let past_end = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: past_end,
            op: IrBinOp::Ge,
            lhs: i,
            rhs: len,
        });
        self.emit(IrInstr::JumpIf {
            cond: past_end,
            label: done,
        });
        let byte = self.fresh_temp();
        self.emit(IrInstr::StrIndex {
            dest: byte,
            base,
            index: i,
        });
        let nl = self.const_val(10);
        let is_nl = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: is_nl,
            op: IrBinOp::Eq,
            lhs: byte,
            rhs: nl,
        });
        self.emit(IrInstr::JumpIfNot {
            cond: is_nl,
            label: next,
        });
        let piece = self.lower_str_slice_strip_cr(base, start, i);
        self.emit(IrInstr::VecPush { vec: dest, elem: piece });
        let i_plus = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i_plus,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy {
            dest: start,
            src: i_plus,
        });
        self.emit(IrInstr::Copy { dest: i, src: i_plus });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(next));
        let i_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i_next,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy {
            dest: i,
            src: i_next,
        });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
        // The tail after the last newline is a line only when there
        // is text left (`start < len`): a trailing newline yields
        // no extra empty line.
        let has_tail = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: has_tail,
            op: IrBinOp::Lt,
            lhs: start,
            rhs: len,
        });
        let end_label = self.fresh_label();
        self.emit(IrInstr::JumpIfNot {
            cond: has_tail,
            label: end_label,
        });
        let tail = self.lower_str_slice_strip_cr(base, start, len);
        self.emit(IrInstr::VecPush { vec: dest, elem: tail });
        self.emit(IrInstr::Label(end_label));
        Ok((dest, IrTy::Vec(Box::new(IrTy::String))))
    }

    /// Slice `s[start..end]` as a fresh `String`, with a trailing
    /// `\r` removed when present (the CRLF half of `.lines()`).
    fn lower_str_slice_strip_cr(
        &mut self,
        base: Temp,
        start: Temp,
        end: Temp,
    ) -> Temp {
        let end2 = self.fresh_temp();
        self.emit(IrInstr::Copy { dest: end2, src: end });
        let done = self.fresh_label();
        let nonempty = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: nonempty,
            op: IrBinOp::Gt,
            lhs: end,
            rhs: start,
        });
        self.emit(IrInstr::JumpIfNot {
            cond: nonempty,
            label: done,
        });
        let one = self.const_val(1);
        let last_idx = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: last_idx,
            op: IrBinOp::Sub,
            lhs: end,
            rhs: one,
        });
        let byte = self.fresh_temp();
        self.emit(IrInstr::StrIndex {
            dest: byte,
            base,
            index: last_idx,
        });
        let cr = self.const_val(13);
        let is_cr = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: is_cr,
            op: IrBinOp::Eq,
            lhs: byte,
            rhs: cr,
        });
        self.emit(IrInstr::JumpIfNot {
            cond: is_cr,
            label: done,
        });
        self.emit(IrInstr::Copy {
            dest: end2,
            src: last_idx,
        });
        self.emit(IrInstr::Label(done));
        self.call_runtime("ferra_str_slice", vec![base, start, end2])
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
        for arg in args {
            let (t, ty) = self.lower_expr_ctx(arg, UseCtx::Move)?;
            arg_temps.push((t, ty));
        }
        self.lower_generic_call_temps(gf, arg_temps)
    }

    /// Monomorphize a generic function for already-lowered
    /// (temp, type) arguments — the second half of
    /// `lower_generic_call`, shared with the trait-call fallback
    /// path (whose receiver is a temp, not an expression).
    fn lower_generic_call_temps(
        &mut self,
        gf: &FnItem,
        arg_temps: Vec<(Temp, IrTy)>,
    ) -> Result<(Temp, IrTy), String> {
        if arg_temps.len() != gf.params.len() {
            return err(format!(
                "internal error: wrong argument count for generic `{}` reached codegen",
                gf.name
            ));
        }
        let arg_tys: Vec<IrTy> =
            arg_temps.iter().map(|(_, ty)| ty.clone()).collect();
        let mut subst: HashMap<String, Type> = HashMap::new();
        let tp_names = type_param_names(&gf.type_params);
        for (param, arg_ty) in gf.params.iter().zip(arg_tys.iter()) {
            unify_generic_arg(
                &param.ty,
                &ir_ty_to_ast(arg_ty),
                &tp_names,
                &mut subst,
                &mut self.tables,
            )?;
        }
        for tp in &gf.type_params {
            if !subst.contains_key(&tp.name) {
                return err(format!(
                    "internal error: type parameter `{}` of `{}` was not determined by its arguments",
                    tp.name, gf.name
                ));
            }
        }
        // v4.0: associated-type projections in the generic
        // function's signature (`T::Item`) resolve through the
        // impl of the bound trait for the concrete type (§3):
        // for each type parameter and each of its bounds, look
        // up the impl and record `"Param::Assoc" -> def`, so
        // `subst_in_fn` (via `subst_ast_ty`) substitutes the
        // projection in the parameters and the return type.
        for tp in &gf.type_params {
            let Some(concrete) = subst.get(&tp.name).cloned() else {
                continue;
            };
            for bound in &tp.bounds {
                for ti in &self.trait_impls {
                    if ti.trait_name == *bound && ti.target == concrete {
                        for (aname, aty) in &ti.assoc_types {
                            subst.insert(
                                format!("{}::{aname}", tp.name),
                                aty.clone(),
                            );
                        }
                    }
                }
            }
        }
        let mut mono = subst_in_fn(gf, &subst);
        // v4.0: a generic function returning `impl Trait`
        // resolves to the concrete type the type checker
        // recorded (§8.5); the concrete type may itself
        // mention the type parameters, so the same
        // substitution applies.
        if let Some(Type::ImplTrait(tr)) = &mono.ret {
            let concrete = self
                .impl_trait_concrete
                .get(&gf.name)
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "internal error: generic fn `{}` returns `impl {tr}` but the type checker recorded no concrete type for it",
                        gf.name
                    )
                })?;
            mono.ret = Some(subst_ast_ty(&concrete, &subst));
        }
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
            Some(t) => resolve_ty(t, &mut self.tables)?,
            None => IrTy::Unit,
        };
        // v4.0: a concrete argument where the monomorphized
        // parameter is `dyn Trait` — box it (§8.2). This
        // happens here, after unification, because the
        // parameter type is only known once the type arguments
        // are substituted. `arg_tys` is recomputed so the
        // monomorphized-signature check below sees the coerced
        // (dyn) argument types.
        let arg_temps: Vec<(Temp, IrTy)> = {
            let mut coerced = Vec::with_capacity(arg_temps.len());
            for (i, (t, ty)) in arg_temps.into_iter().enumerate() {
                let param_ty =
                    resolve_ty(&mono.params[i].ty, &mut self.tables)?;
                let (t, ty) = self.maybe_coerce_to_dyn(t, ty, &param_ty)?;
                coerced.push((t, ty));
            }
            coerced
        };
        let arg_tys: Vec<IrTy> =
            arg_temps.iter().map(|(_, ty)| ty.clone()).collect();
        if !self.mono_seen.contains(&mono_name) {
            self.mono_seen.insert(mono_name.clone());
            let mut sig_params = Vec::new();
            for (p, aty) in mono.params.iter().zip(arg_tys.iter()) {
                let pty = resolve_ty(&p.ty, &mut self.tables)?;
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
        // B0a: struct/tuple arguments are passed by pointer and a
        // struct/tuple return uses the hidden out-pointer (see
        // `emit_call_with_ret`).
        let mut call_args: Vec<Temp> = arg_temps
            .into_iter()
            .map(|(t, ty)| self.call_arg_temp(t, &ty))
            .collect();
        match self.emit_call_with_ret(&mono_name, &mut call_args, &ret_ty) {
            Some(v) => Ok(v),
            None => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
        }
    }

    // ---------- B0c (G-10): `HashMap<String, V>` lowering ----------
    //
    // A map value is one temp holding a pointer to a heap header box
    // (allocated by `EnumNewMulti`, tag 0 — see the `IrTy::Map` doc
    // comment for the layout). All operations below are IR
    // instruction sequences over the header's four internal `Vec`s,
    // so both emitters support them with no new instructions.
    // Field offsets in the header box (payload `i` is at `8 + 8*i`):
    const MAP_BUCKETS_OFF: i64 = 8;
    const MAP_KEYS_OFF: i64 = 16;
    const MAP_VALS_OFF: i64 = 24;
    const MAP_NEXT_OFF: i64 = 32;
    const MAP_LIVE_OFF: i64 = 40;
    const MAP_LEN_OFF: i64 = 48;
    const MAP_CAP_OFF: i64 = 56;
    /// Initial bucket count (a power of two); doubles at load
    /// factor 3/4 (see `map_insert`).
    const MAP_INIT_CAP: i64 = 16;

    /// Load one field of a map header box.
    fn map_load(&mut self, map: Temp, offset: i64) -> Temp {
        let t = self.fresh_temp();
        self.emit(IrInstr::LoadOff {
            dest: t,
            base: map,
            offset,
        });
        t
    }

    /// Store one field of a map header box.
    fn map_store(&mut self, map: Temp, offset: i64, src: Temp) {
        self.emit(IrInstr::StoreOff {
            base: map,
            offset,
            src,
        });
    }

    /// Load element `idx` of the `Vec` in `vec` (bounds-checked).
    fn map_vec_elem(&mut self, vec: Temp, idx: Temp) -> Temp {
        let addr = self.fresh_temp();
        self.emit(IrInstr::VecIndexAddr {
            dest: addr,
            base: vec,
            index: idx,
        });
        let dest = self.fresh_temp();
        self.emit(IrInstr::Load { dest, addr });
        dest
    }

    /// Store `src` into element `idx` of the `Vec` in `vec`.
    fn map_vec_set(&mut self, vec: Temp, idx: Temp, src: Temp) {
        let addr = self.fresh_temp();
        self.emit(IrInstr::VecIndexAddr {
            dest: addr,
            base: vec,
            index: idx,
        });
        self.emit(IrInstr::Store { addr, src });
    }

    /// Push `elem` onto the `Vec` stored in map field `offset` of
    /// `map`, storing the possibly-moved `Vec` back into the field
    /// (`VecPush` may realloc, so the field must be updated).
    fn map_vec_push(&mut self, map: Temp, offset: i64, elem: Temp) {
        let vec = self.map_load(map, offset);
        self.emit(IrInstr::VecPush { vec, elem });
        self.map_store(map, offset, vec);
    }

    /// FNV-1a 64-bit hash of the `String`/`&str` in `key`: `h =
    /// 14695981039346656037`; for each byte `b`: `h ^= b; h *=
    /// 1099511628211` (wrapping 64-bit arithmetic, like all Ferra
    /// integers). The bucket index is `h & (cap - 1)` (cap is a
    /// power of two), so only the low bits of the hash matter —
    /// FNV-1a's low bits are well distributed for short strings.
    fn map_hash(&mut self, key: Temp) -> Temp {
        let len = self.fresh_temp();
        self.emit(IrInstr::StrLen { dest: len, src: key });
        // The FNV offset basis, as a signed 64-bit value.
        let h = self.const_val(14695981039346656037u64 as i64);
        let prime = self.const_val(1099511628211);
        let i = self.const_val(0);
        let one = self.const_val(1);
        let top = self.fresh_label();
        let done = self.fresh_label();
        self.emit(IrInstr::Label(top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: i,
            rhs: len,
        });
        self.emit(IrInstr::JumpIfNot { cond, label: done });
        let byte = self.fresh_temp();
        self.emit(IrInstr::StrIndex {
            dest: byte,
            base: key,
            index: i,
        });
        let x = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: x,
            op: IrBinOp::BitXor,
            lhs: h,
            rhs: byte,
        });
        self.emit(IrInstr::Copy { dest: h, src: x });
        let m = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: m,
            op: IrBinOp::Mul,
            lhs: h,
            rhs: prime,
        });
        self.emit(IrInstr::Copy { dest: h, src: m });
        let ni = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: ni,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: i, src: ni });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
        h
    }

    /// Walk the chain for `key` in `map`, whose hash is `h`:
    /// returns `(found, idx)` where `found` is 1/0 and `idx` is the
    /// entry index when found (0 otherwise). Tombstones (`live ==
    /// 0`) are skipped but stay chained, so the walk follows their
    /// `next` links. The bucket index is recomputed here from the
    /// header's current `cap`, so callers must not reuse a bucket
    /// computed before a `map_grow`.
    fn map_find(&mut self, map: Temp, key: Temp, h: Temp) -> (Temp, Temp) {
        let zero = self.const_val(0);
        let one = self.const_val(1);
        let cap = self.map_load(map, Self::MAP_CAP_OFF);
        let capm1 = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: capm1,
            op: IrBinOp::Sub,
            lhs: cap,
            rhs: one,
        });
        let bucket = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: bucket,
            op: IrBinOp::BitAnd,
            lhs: h,
            rhs: capm1,
        });
        let buckets = self.map_load(map, Self::MAP_BUCKETS_OFF);
        let keys = self.map_load(map, Self::MAP_KEYS_OFF);
        let next = self.map_load(map, Self::MAP_NEXT_OFF);
        let live = self.map_load(map, Self::MAP_LIVE_OFF);
        let found = self.const_val(0);
        let idx = self.const_val(0);
        let e = self.map_vec_elem(buckets, bucket);
        let top = self.fresh_label();
        let done = self.fresh_label();
        self.emit(IrInstr::Label(top));
        // End of chain (`e == 0`): not found.
        let is_end = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: is_end,
            op: IrBinOp::Eq,
            lhs: e,
            rhs: zero,
        });
        self.emit(IrInstr::JumpIf {
            cond: is_end,
            label: done,
        });
        // `idx = e - 1`; tombstones are skipped.
        let idx_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: idx_next,
            op: IrBinOp::Sub,
            lhs: e,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: idx, src: idx_next });
        let is_live = self.map_vec_elem(live, idx);
        let is_dead = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: is_dead,
            op: IrBinOp::Eq,
            lhs: is_live,
            rhs: zero,
        });
        let skip = self.fresh_label();
        self.emit(IrInstr::JumpIfNot {
            cond: is_dead,
            label: skip,
        });
        let e_next = self.map_vec_elem(next, idx);
        self.emit(IrInstr::Copy { dest: e, src: e_next });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(skip));
        // Live entry: compare keys by contents (`StrEq`).
        let cand = self.map_vec_elem(keys, idx);
        let eq = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: eq,
            op: IrBinOp::StrEq,
            lhs: cand,
            rhs: key,
        });
        let hit = self.fresh_label();
        self.emit(IrInstr::JumpIfNot {
            cond: eq,
            label: hit,
        });
        self.emit(IrInstr::Copy {
            dest: found,
            src: one,
        });
        self.emit(IrInstr::Jump { label: done });
        self.emit(IrInstr::Label(hit));
        let e_next = self.map_vec_elem(next, idx);
        self.emit(IrInstr::Copy { dest: e, src: e_next });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
        (found, idx)
    }

    /// Double the bucket array of `map` and rehash every live entry
    /// into it (tombstones are dropped: the entry `Vec`s are not
    /// rebuilt, only the bucket heads and `next` links change, so
    /// entry indices stay valid). The old buckets `Vec` is freed.
    /// Callers must recompute any bucket index afterwards: `cap`
    /// has changed.
    fn map_grow(&mut self, map: Temp) {
        let old_buckets = self.map_load(map, Self::MAP_BUCKETS_OFF);
        let keys = self.map_load(map, Self::MAP_KEYS_OFF);
        let next = self.map_load(map, Self::MAP_NEXT_OFF);
        let live = self.map_load(map, Self::MAP_LIVE_OFF);
        let cap = self.map_load(map, Self::MAP_CAP_OFF);
        let two = self.const_val(2);
        let new_cap = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: new_cap,
            op: IrBinOp::Mul,
            lhs: cap,
            rhs: two,
        });
        // New buckets, all zero.
        let new_buckets = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest: new_buckets });
        let zero = self.const_val(0);
        let one = self.const_val(1);
        let i = self.const_val(0);
        let top = self.fresh_label();
        let done = self.fresh_label();
        self.emit(IrInstr::Label(top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: i,
            rhs: new_cap,
        });
        self.emit(IrInstr::JumpIfNot { cond, label: done });
        self.emit(IrInstr::VecPush {
            vec: new_buckets,
            elem: zero,
        });
        let ni = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: ni,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: i, src: ni });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
        // Rehash every live entry.
        let n = self.fresh_temp();
        self.emit(IrInstr::VecLen { dest: n, src: keys });
        let j = self.const_val(0);
        let top2 = self.fresh_label();
        let done2 = self.fresh_label();
        self.emit(IrInstr::Label(top2));
        let cond2 = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond2,
            op: IrBinOp::Lt,
            lhs: j,
            rhs: n,
        });
        self.emit(IrInstr::JumpIfNot {
            cond: cond2,
            label: done2,
        });
        let is_live = self.map_vec_elem(live, j);
        let is_dead = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: is_dead,
            op: IrBinOp::Eq,
            lhs: is_live,
            rhs: zero,
        });
        let live_label = self.fresh_label();
        self.emit(IrInstr::JumpIfNot {
            cond: is_dead,
            label: live_label,
        });
        let nj = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: nj,
            op: IrBinOp::Add,
            lhs: j,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: j, src: nj });
        self.emit(IrInstr::Jump { label: top2 });
        self.emit(IrInstr::Label(live_label));
        let key_j = self.map_vec_elem(keys, j);
        let h = self.map_hash(key_j);
        let capm1 = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: capm1,
            op: IrBinOp::Sub,
            lhs: new_cap,
            rhs: one,
        });
        let b = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: b,
            op: IrBinOp::BitAnd,
            lhs: h,
            rhs: capm1,
        });
        let head = self.map_vec_elem(new_buckets, b);
        self.map_vec_set(next, j, head);
        let entry = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: entry,
            op: IrBinOp::Add,
            lhs: j,
            rhs: one,
        });
        self.map_vec_set(new_buckets, b, entry);
        let nj = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: nj,
            op: IrBinOp::Add,
            lhs: j,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: j, src: nj });
        self.emit(IrInstr::Jump { label: top2 });
        self.emit(IrInstr::Label(done2));
        // Install the new buckets and cap; free the old buckets.
        self.map_store(map, Self::MAP_BUCKETS_OFF, new_buckets);
        self.map_store(map, Self::MAP_CAP_OFF, new_cap);
        self.emit_drop_value(old_buckets, &IrTy::Vec(Box::new(IrTy::Int)));
    }

    /// `HashMap::new()` with value type `val_ty`: an empty map —
    /// 16 zero buckets, empty entry `Vec`s, `len` 0, `cap` 16.
    fn map_new(&mut self, val_ty: &IrTy) -> (Temp, IrTy) {
        let _ = val_ty;
        let buckets = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest: buckets });
        let zero = self.const_val(0);
        let cap = self.const_val(Self::MAP_INIT_CAP);
        let i = self.const_val(0);
        let one = self.const_val(1);
        let top = self.fresh_label();
        let done = self.fresh_label();
        self.emit(IrInstr::Label(top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: i,
            rhs: cap,
        });
        self.emit(IrInstr::JumpIfNot { cond, label: done });
        self.emit(IrInstr::VecPush {
            vec: buckets,
            elem: zero,
        });
        let ni = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: ni,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: i, src: ni });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
        let keys = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest: keys });
        let vals = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest: vals });
        let next = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest: next });
        let live = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest: live });
        let len = self.const_val(0);
        let dest = self.fresh_temp();
        self.emit(IrInstr::EnumNewMulti {
            dest,
            tag: 0,
            payloads: vec![buckets, keys, vals, next, live, len, cap],
        });
        (dest, IrTy::Map(Box::new(val_ty.clone())))
    }

    /// `m.insert(key, value)`: `key` is a `String`/`&str` temp of
    /// type `key_ty` (a `&str` key is copied into the map first —
    /// the map owns its keys); `value` moves in. An existing key
    /// keeps its entry and its value is replaced (the old `String`
    /// value is freed); a new key appends an entry, growing the
    /// buckets first when the load factor would pass 3/4.
    fn map_insert(
        &mut self,
        map: Temp,
        key: Temp,
        key_ty: &IrTy,
        val: Temp,
        val_ty: &IrTy,
    ) {
        let key = match key_ty {
            IrTy::Str => {
                let owned = self.fresh_temp();
                self.emit(IrInstr::StrFrom {
                    dest: owned,
                    src: key,
                });
                owned
            }
            _ => key,
        };
        let h = self.map_hash(key);
        let (found, idx) = self.map_find(map, key, h);
        let found_label = self.fresh_label();
        let done_label = self.fresh_label();
        self.emit(IrInstr::JumpIf {
            cond: found,
            label: found_label,
        });
        // Not found: grow when (len + 1) * 4 > cap * 3.
        let len = self.map_load(map, Self::MAP_LEN_OFF);
        let cap = self.map_load(map, Self::MAP_CAP_OFF);
        let one = self.const_val(1);
        let four = self.const_val(4);
        let three = self.const_val(3);
        let len1 = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: len1,
            op: IrBinOp::Add,
            lhs: len,
            rhs: one,
        });
        let lhs = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: lhs,
            op: IrBinOp::Mul,
            lhs: len1,
            rhs: four,
        });
        let rhs = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: rhs,
            op: IrBinOp::Mul,
            lhs: cap,
            rhs: three,
        });
        let need_grow = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: need_grow,
            op: IrBinOp::Gt,
            lhs,
            rhs,
        });
        let grow_label = self.fresh_label();
        let grown_label = self.fresh_label();
        self.emit(IrInstr::JumpIf {
            cond: need_grow,
            label: grow_label,
        });
        self.emit(IrInstr::Jump { label: grown_label });
        self.emit(IrInstr::Label(grow_label));
        self.map_grow(map);
        self.emit(IrInstr::Label(grown_label));
        // Recompute the bucket with the (possibly new) cap, then
        // append the entry: the new entry's `next` is the old head
        // of its chain, and the bucket head becomes the new entry.
        let cap2 = self.map_load(map, Self::MAP_CAP_OFF);
        let capm1 = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: capm1,
            op: IrBinOp::Sub,
            lhs: cap2,
            rhs: one,
        });
        let bucket = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: bucket,
            op: IrBinOp::BitAnd,
            lhs: h,
            rhs: capm1,
        });
        let buckets = self.map_load(map, Self::MAP_BUCKETS_OFF);
        let keys = self.map_load(map, Self::MAP_KEYS_OFF);
        let count = self.fresh_temp();
        self.emit(IrInstr::VecLen {
            dest: count,
            src: keys,
        });
        let head = self.map_vec_elem(buckets, bucket);
        self.map_vec_push(map, Self::MAP_KEYS_OFF, key);
        self.map_vec_push(map, Self::MAP_VALS_OFF, val);
        self.map_vec_push(map, Self::MAP_NEXT_OFF, head);
        self.map_vec_push(map, Self::MAP_LIVE_OFF, one);
        let entry = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: entry,
            op: IrBinOp::Add,
            lhs: count,
            rhs: one,
        });
        self.map_vec_set(buckets, bucket, entry);
        let new_len = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: new_len,
            op: IrBinOp::Add,
            lhs: len,
            rhs: one,
        });
        self.map_store(map, Self::MAP_LEN_OFF, new_len);
        self.emit(IrInstr::Jump { label: done_label });
        // Found: replace the value in place (freeing the old
        // `String` value first, so it does not leak).
        self.emit(IrInstr::Label(found_label));
        let vals = self.map_load(map, Self::MAP_VALS_OFF);
        if *val_ty == IrTy::String {
            let old = self.map_vec_elem(vals, idx);
            self.emit_drop_value(old, &IrTy::String);
        }
        self.map_vec_set(vals, idx, val);
        self.emit(IrInstr::Label(done_label));
    }

    /// `m.get(key)` -> `Option<V>`: a found `String` value is
    /// cloned into the `Some` (the map keeps its own copy); an
    /// `i32`/`bool` value is copied.
    fn map_get(
        &mut self,
        map: Temp,
        key: Temp,
        val_ty: &IrTy,
    ) -> (Temp, IrTy) {
        let h = self.map_hash(key);
        let (found, idx) = self.map_find(map, key, h);
        let dest = self.fresh_temp();
        let some_label = self.fresh_label();
        let done_label = self.fresh_label();
        self.emit(IrInstr::JumpIf {
            cond: found,
            label: some_label,
        });
        let payload0 = self.const_val(0);
        self.emit(IrInstr::EnumNew {
            dest,
            tag: 0,
            payload: payload0,
        });
        self.emit(IrInstr::Jump { label: done_label });
        self.emit(IrInstr::Label(some_label));
        let vals = self.map_load(map, Self::MAP_VALS_OFF);
        let v = self.map_vec_elem(vals, idx);
        let payload = if *val_ty == IrTy::String {
            let cloned = self.fresh_temp();
            self.emit(IrInstr::StrFrom {
                dest: cloned,
                src: v,
            });
            cloned
        } else {
            v
        };
        self.emit(IrInstr::EnumNew {
            dest,
            tag: 1,
            payload,
        });
        self.emit(IrInstr::Label(done_label));
        (dest, IrTy::Option(Box::new(val_ty.clone())))
    }

    /// v1.1 (DOGFOOD item 4): `m.keys()` — the live keys in
    /// insertion order, each cloned into a fresh `Vec<String>`.
    /// Tombstoned entries are skipped via the `live` vector.
    fn map_keys(&mut self, map: Temp) -> (Temp, IrTy) {
        let dest = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest });
        let keys = self.map_load(map, Self::MAP_KEYS_OFF);
        let live = self.map_load(map, Self::MAP_LIVE_OFF);
        let n = self.fresh_temp();
        self.emit(IrInstr::VecLen { dest: n, src: keys });
        let one = self.const_val(1);
        let i = self.const_val(0);
        let top = self.fresh_label();
        let done = self.fresh_label();
        let next = self.fresh_label();
        self.emit(IrInstr::Label(top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: i,
            rhs: n,
        });
        self.emit(IrInstr::JumpIfNot { cond, label: done });
        let is_live = self.map_vec_elem(live, i);
        self.emit(IrInstr::JumpIfNot {
            cond: is_live,
            label: next,
        });
        let k = self.map_vec_elem(keys, i);
        let cloned = self.fresh_temp();
        self.emit(IrInstr::StrFrom {
            dest: cloned,
            src: k,
        });
        self.emit(IrInstr::VecPush { vec: dest, elem: cloned });
        self.emit(IrInstr::Label(next));
        let i_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i_next,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: i, src: i_next });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
        (dest, IrTy::Vec(Box::new(IrTy::String)))
    }

    /// v4.7 (DOGFOOD 4): `m.values()` — the live values in
    /// insertion order (pairing with `keys()[i]`); `String`
    /// values are cloned, scalars copied.
    fn map_values(&mut self, map: Temp, val_ty: &IrTy) -> (Temp, IrTy) {
        let dest = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest });
        let vals = self.map_load(map, Self::MAP_VALS_OFF);
        let live = self.map_load(map, Self::MAP_LIVE_OFF);
        let n = self.fresh_temp();
        self.emit(IrInstr::VecLen { dest: n, src: vals });
        let one = self.const_val(1);
        let i = self.const_val(0);
        let top = self.fresh_label();
        let done = self.fresh_label();
        let next = self.fresh_label();
        self.emit(IrInstr::Label(top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: i,
            rhs: n,
        });
        self.emit(IrInstr::JumpIfNot { cond, label: done });
        let is_live = self.map_vec_elem(live, i);
        self.emit(IrInstr::JumpIfNot {
            cond: is_live,
            label: next,
        });
        let v = self.map_vec_elem(vals, i);
        let elem = if *val_ty == IrTy::String {
            let cloned = self.fresh_temp();
            self.emit(IrInstr::StrFrom {
                dest: cloned,
                src: v,
            });
            cloned
        } else {
            v
        };
        self.emit(IrInstr::VecPush { vec: dest, elem });
        self.emit(IrInstr::Label(next));
        let i_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i_next,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: i, src: i_next });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
        (dest, IrTy::Vec(Box::new(val_ty.clone())))
    }


    /// v4.11: the field types of a boxed-tuple Vec element, when
    /// `ty` is a `Vec<(...)>` element type.
    fn tuple_fields(ty: &IrTy) -> Option<Vec<IrTy>> {
        match ty {
            IrTy::Tuple(fields) => Some(fields.clone()),
            _ => None,
        }
    }

    /// v4.11: box the tuple value at `src` (flattened slots) into
    /// one heap allocation `[tag:8][field0][field1]...` — the
    /// single slot a `Vec<(String, V)>` element occupies. The
    /// fields move into the box.
    fn box_tuple_value(&mut self, src: Temp, fields: &[IrTy]) -> Temp {
        let offsets = field_offsets(fields);
        let payloads: Vec<Temp> =
            offsets.iter().map(|o| src + *o as u32).collect();
        let dest = self.fresh_temp();
        self.emit(IrInstr::EnumNewMulti {
            dest,
            tag: 0,
            payloads,
        });
        dest
    }

    /// v4.11: load the tuple in the box `boxed` into fresh
    /// flattened slots. With `clone_strings`, `String` fields are
    /// cloned (the box keeps its own copies — an index read);
    /// without, they move out (the caller frees the box shell).
    fn unbox_tuple_value(
        &mut self,
        boxed: Temp,
        fields: &[IrTy],
        clone_strings: bool,
    ) -> Temp {
        let base = self.alloc_for_ty(&IrTy::Tuple(fields.to_vec()));
        let offsets = field_offsets(fields);
        for (i, fty) in fields.iter().enumerate() {
            let raw = self.fresh_temp();
            self.emit(IrInstr::LoadOff {
                dest: raw,
                base: boxed,
                offset: (8 + offsets[i] * 8) as i64,
            });
            if clone_strings && *fty == IrTy::String {
                self.emit(IrInstr::StrFrom {
                    dest: base + offsets[i] as u32,
                    src: raw,
                });
            } else {
                self.emit(IrInstr::Copy {
                    dest: base + offsets[i] as u32,
                    src: raw,
                });
            }
        }
        base
    }

    /// v4.11: drop one boxed tuple element: its heap fields,
    /// then the box itself.
    fn drop_boxed_tuple(&mut self, boxed: Temp, fields: &[IrTy]) {
        let offsets = field_offsets(fields);
        for (i, fty) in fields.iter().enumerate().rev() {
            if Self::is_heap_ty(fty) {
                let raw = self.fresh_temp();
                self.emit(IrInstr::LoadOff {
                    dest: raw,
                    base: boxed,
                    offset: (8 + offsets[i] * 8) as i64,
                });
                self.emit_drop_value(raw, fty);
            }
        }
        self.emit(IrInstr::Drop {
            src: boxed,
            kind: DropKind::Enum,
        });
    }

    /// v4.11: drop the boxed tuple elements of `vec` from index
    /// `from` (default 0) to its length. The Vec header and its
    /// length are left alone (the caller truncates / frees it).
    fn drop_vec_tuple_elems(
        &mut self,
        vec: Temp,
        fields: &[IrTy],
        from: Option<Temp>,
    ) {
        let n = self.fresh_temp();
        self.emit(IrInstr::VecLen { dest: n, src: vec });
        let one = self.const_val(1);
        let i = match from {
            Some(f) => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Copy { dest: t, src: f });
                t
            }
            None => self.const_val(0),
        };
        let top = self.fresh_label();
        let done = self.fresh_label();
        self.emit(IrInstr::Label(top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: i,
            rhs: n,
        });
        self.emit(IrInstr::JumpIfNot { cond, label: done });
        let boxed = self.map_vec_elem(vec, i);
        self.drop_boxed_tuple(boxed, fields);
        let i_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i_next,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: i, src: i_next });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
    }

    /// v4.11: `m.entries()` — the live (key, value) pairs in
    /// insertion order (pairing with `keys()[i]` / `values()[i]`),
    /// each cloned into a boxed tuple element of a fresh
    /// `Vec<(String, V)>`. Tombstoned entries are skipped via
    /// the `live` vector, exactly like `keys()` / `values()`.
    fn map_entries(&mut self, map: Temp, val_ty: &IrTy) -> (Temp, IrTy) {
        let dest = self.fresh_temp();
        self.emit(IrInstr::VecNew { dest });
        let keys = self.map_load(map, Self::MAP_KEYS_OFF);
        let vals = self.map_load(map, Self::MAP_VALS_OFF);
        let live = self.map_load(map, Self::MAP_LIVE_OFF);
        let n = self.fresh_temp();
        self.emit(IrInstr::VecLen { dest: n, src: keys });
        let one = self.const_val(1);
        let i = self.const_val(0);
        let top = self.fresh_label();
        let done = self.fresh_label();
        let next = self.fresh_label();
        self.emit(IrInstr::Label(top));
        let cond = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: cond,
            op: IrBinOp::Lt,
            lhs: i,
            rhs: n,
        });
        self.emit(IrInstr::JumpIfNot { cond, label: done });
        let is_live = self.map_vec_elem(live, i);
        self.emit(IrInstr::JumpIfNot {
            cond: is_live,
            label: next,
        });
        let k = self.map_vec_elem(keys, i);
        let key = self.fresh_temp();
        self.emit(IrInstr::StrFrom { dest: key, src: k });
        let v = self.map_vec_elem(vals, i);
        let val = if *val_ty == IrTy::String {
            let cloned = self.fresh_temp();
            self.emit(IrInstr::StrFrom {
                dest: cloned,
                src: v,
            });
            cloned
        } else {
            v
        };
        let boxed = self.fresh_temp();
        self.emit(IrInstr::EnumNewMulti {
            dest: boxed,
            tag: 0,
            payloads: vec![key, val],
        });
        self.emit(IrInstr::VecPush { vec: dest, elem: boxed });
        self.emit(IrInstr::Label(next));
        let i_next = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: i_next,
            op: IrBinOp::Add,
            lhs: i,
            rhs: one,
        });
        self.emit(IrInstr::Copy { dest: i, src: i_next });
        self.emit(IrInstr::Jump { label: top });
        self.emit(IrInstr::Label(done));
        (
            dest,
            IrTy::Vec(Box::new(IrTy::Tuple(vec![
                IrTy::String,
                val_ty.clone(),
            ]))),
        )
    }

    /// `m.remove(key)` -> `bool`: a found entry is tombstoned
    /// (`live = 0`) and its `String` key/value are freed and their
    /// slots zeroed, so the later `Vec<String>` drop of the keys /
    /// values does not free them twice; `len` drops by one.
    fn map_remove(&mut self, map: Temp, key: Temp, val_ty: &IrTy) -> Temp {
        let h = self.map_hash(key);
        let (found, idx) = self.map_find(map, key, h);
        let result = self.const_val(0);
        let one = self.const_val(1);
        let found_label = self.fresh_label();
        let done_label = self.fresh_label();
        self.emit(IrInstr::JumpIf {
            cond: found,
            label: found_label,
        });
        self.emit(IrInstr::Jump { label: done_label });
        self.emit(IrInstr::Label(found_label));
        let live = self.map_load(map, Self::MAP_LIVE_OFF);
        let zero = self.const_val(0);
        self.map_vec_set(live, idx, zero);
        let keys = self.map_load(map, Self::MAP_KEYS_OFF);
        let old_key = self.map_vec_elem(keys, idx);
        self.emit_drop_value(old_key, &IrTy::String);
        self.map_vec_set(keys, idx, zero);
        if *val_ty == IrTy::String {
            let vals = self.map_load(map, Self::MAP_VALS_OFF);
            let old_val = self.map_vec_elem(vals, idx);
            self.emit_drop_value(old_val, &IrTy::String);
            self.map_vec_set(vals, idx, zero);
        }
        let len = self.map_load(map, Self::MAP_LEN_OFF);
        let new_len = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: new_len,
            op: IrBinOp::Sub,
            lhs: len,
            rhs: one,
        });
        self.map_store(map, Self::MAP_LEN_OFF, new_len);
        self.emit(IrInstr::Copy {
            dest: result,
            src: one,
        });
        self.emit(IrInstr::Label(done_label));
        result
    }

    /// `std::net`: (data pointer, length) for a `Vec<u8>` value
    /// or a `&[u8]` slice — the byte source of `write_all` /
    /// `send_to`. The pointer addresses 8-byte slots (one per
    /// byte, like `std::fs::write_bytes`); the runtime helper
    /// packs the low byte of each slot before writing.
    fn net_data_len(
        &mut self,
        t: Temp,
        ty: &IrTy,
    ) -> Result<(Temp, Temp), String> {
        match ty {
            IrTy::Vec(inner) if **inner == IrTy::Int => {
                let data = self.fresh_temp();
                self.emit(IrInstr::VecData { dest: data, src: t });
                let len = self.fresh_temp();
                self.emit(IrInstr::VecLen { dest: len, src: t });
                Ok((data, len))
            }
            IrTy::Slice(inner) if **inner == IrTy::Int => {
                let data = self.fresh_temp();
                self.emit(IrInstr::SliceData { dest: data, src: t });
                let len = self.fresh_temp();
                self.emit(IrInstr::SliceLen { dest: len, src: t });
                Ok((data, len))
            }
            IrTy::Ptr(inner) => {
                let v = self.load_vec_ptr(t);
                self.net_data_len(v, inner)
            }
            _ => err(format!(
                "expected `Vec<u8>` or `&[u8]`, found `{ty}`"
            )),
        }
    }

    /// A whole-`&Vec<u8>` borrow as a byte source (`&v`, `v` a
    /// variable): read (data, len) straight from the Vec, with no
    /// slice box at all. The box `&v` would build is
    /// `[data, len]` — exactly the pair read back out of it — so
    /// allocating it just to unpack it is pure waste, and the box
    /// was never freed (docs/design/NET.md §7 Q15). Only a plain `&v` borrow
    /// of a `Vec<i32>` variable qualifies: `&mut v` is rejected
    /// by `lower_ref`, ranged borrows (`&v[a..b]`) need the box's
    /// bounds check, and anything else falls through to
    /// `lower_net_data_arg`'s normal path.
    fn net_whole_vec_borrow(&mut self, arg: &Expr) -> Option<(Temp, Temp)> {
        let Expr::Unary { op, expr } = arg else {
            return None;
        };
        if *op != UnOp::Ref {
            return None;
        }
        let Expr::Ident(name) = expr.as_ref() else {
            return None;
        };
        let slot = self.lookup_var(name)?;
        let IrTy::Vec(elem) = &slot.ty else {
            return None;
        };
        if **elem != IrTy::Int {
            return None;
        }
        let data = self.fresh_temp();
        self.emit(IrInstr::VecData {
            dest: data,
            src: slot.temp,
        });
        let len = self.fresh_temp();
        self.emit(IrInstr::VecLen {
            dest: len,
            src: slot.temp,
        });
        Some((data, len))
    }

    /// Whether the instructions emitted since `mark` created temp
    /// `dest` as a fresh slice box (`SliceNew` / `SliceOfArray`
    /// with that destination). A slice the caller already owns (a
    /// variable, a parameter, a reborrow) creates no box, so it
    /// must not be dropped here — its owner drops it exactly once.
    fn slice_box_created_since(&self, mark: usize, dest: Temp) -> bool {
        self.instrs[mark..].iter().any(|i| {
            matches!(
                i,
                IrInstr::SliceNew { dest: d, .. }
                    | IrInstr::SliceOfArray { dest: d, .. }
                    if *d == dest
            )
        })
    }

    /// Lower the byte-source argument of `write_all` / `send_to` /
    /// `std::fs::write_bytes`: (data pointer, length, fresh slice
    /// box to drop after the call, if any). A whole-`&Vec<u8>`
    /// borrow allocates nothing (`net_whole_vec_borrow`); every
    /// other source is lowered normally, and when that creates a
    /// fresh slice box (`&v[a..b]`, `&a`, a slice-returning call)
    /// the box is returned for the caller to drop after the
    /// helper call — the helper itself only receives (data, len)
    /// and can never free it, which is the docs/design/NET.md §7 Q15 leak
    /// (16 bytes per call). The drop runs on both the `Ok` and
    /// the `Err` path: the helper returns a `Result` box, it
    /// never aborts, so straight-line code after the `Call`
    /// always executes.
    fn lower_net_data_arg(
        &mut self,
        arg: &Expr,
    ) -> Result<(Temp, Temp, Option<Temp>), String> {
        if let Some((data, len)) = self.net_whole_vec_borrow(arg) {
            return Ok((data, len, None));
        }
        let mark = self.instrs.len();
        let (dt, dty) = self.lower_expr(arg)?;
        let (data, len) = self.net_data_len(dt, &dty)?;
        let fresh =
            matches!(dty, IrTy::Slice(_)) && self.slice_box_created_since(mark, dt);
        Ok((data, len, fresh.then_some(dt)))
    }

    /// Drop a fresh slice box returned by `lower_net_data_arg`,
    /// if any. The box holds `[data_ptr, len]` only — the data
    /// itself belongs to the Vec/array and is never freed.
    fn drop_net_slice_box(&mut self, slice_box: Option<Temp>) {
        if let Some(t) = slice_box {
            self.emit_drop_value(t, &IrTy::Slice(Box::new(IrTy::Int)));
        }
    }

    /// v3.1.0: lower a method call on a raw-pointer receiver.
    fn lower_raw_ptr_method(
        &mut self,
        base: &Expr,
        name: &str,
        args: &[Expr],
    ) -> Result<(Temp, IrTy), String> {
        let (bt, bty) = self.lower_expr(base)?;
        let IrTy::RawPtr {
            inner,
            size,
            signed,
        } = bty
        else {
            return err(format!(
                "type `{bty}` has no method `{name}()`"
            ));
        };
        match name {
            "is_null" => {
                if !args.is_empty() {
                    return err("`is_null` takes 0 arguments".to_string());
                }
                let zero = self.fresh_temp();
                self.emit(IrInstr::Const { dest: zero, val: 0 });
                let dest = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest,
                    op: IrBinOp::Eq,
                    lhs: bt,
                    rhs: zero,
                });
                Ok((dest, IrTy::Bool))
            }
            "offset" | "add" | "sub" => {
                if args.len() != 1 {
                    return err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (nt, _) = self.lower_expr(&args[0])?;
                let scaled = if size == 1 {
                    nt
                } else {
                    let ct = self.fresh_temp();
                    self.emit(IrInstr::Const {
                        dest: ct,
                        val: size as i64,
                    });
                    let mt = self.fresh_temp();
                    self.emit(IrInstr::Bin {
                        dest: mt,
                        op: IrBinOp::Mul,
                        lhs: nt,
                        rhs: ct,
                    });
                    mt
                };
                let dest = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest,
                    op: if name == "sub" {
                        IrBinOp::Sub
                    } else {
                        IrBinOp::Add
                    },
                    lhs: bt,
                    rhs: scaled,
                });
                Ok((
                    dest,
                    IrTy::RawPtr {
                        inner,
                        size,
                        signed,
                    },
                ))
            }
            "read" => {
                if !args.is_empty() {
                    return err("`read` takes 0 arguments".to_string());
                }
                self.load_through_raw(bt, &inner, size, signed)
            }
            "write" => {
                if args.len() != 1 {
                    return err("`write` takes 1 argument".to_string());
                }
                let (vt, _) = self.lower_expr(&args[0])?;
                self.store_through_raw(bt, vt, &inner, size)?;
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            "read_volatile" => {
                if !args.is_empty() {
                    return err(
                        "`read_volatile` takes 0 arguments".to_string(),
                    );
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::VolatileLoad {
                    dest,
                    src: bt,
                    size: size as u8,
                    signed,
                });
                Ok((dest, *inner))
            }
            "write_volatile" => {
                if args.len() != 1 {
                    return err(
                        "`write_volatile` takes 1 argument".to_string(),
                    );
                }
                let (vt, _) = self.lower_expr(&args[0])?;
                self.emit(IrInstr::VolatileStore {
                    src: bt,
                    val: vt,
                    size: size as u8,
                });
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            _ => unreachable!(),
        }
    }


    // ---------- v4.8: SIMD lowering (docs/design/V4.8.md) ----------

    /// Emit a panic block (print `index out of bounds`, exit 101;
    /// freestanding: `ferra_panic_halt`) and jump to it when the
    /// bool temp `ok` is false. Falls through when `ok` is true.
    fn emit_index_panic_if_not(&mut self, ok: Temp) {
        let panic_label = self.fresh_label();
        let done_label = self.fresh_label();
        self.emit(IrInstr::JumpIfNot {
            cond: ok,
            label: panic_label,
        });
        self.emit(IrInstr::Jump { label: done_label });
        self.emit(IrInstr::Label(panic_label));
        if self.freestanding {
            let label = self.intern_str("index out of bounds");
            let msg = self.fresh_temp();
            self.emit(IrInstr::StrConst { dest: msg, label });
            let len = self.const_val("index out of bounds".len() as i64);
            self.emit(IrInstr::Call {
                dest: None,
                name: "ferra_panic_halt".to_string(),
                args: vec![msg, len],
            });
        } else {
            let label = self.intern_str("index out of bounds");
            self.emit(IrInstr::PrintLit {
                label,
                stderr: true,
            });
            self.emit(IrInstr::PrintNewline { stderr: true });
            self.emit(IrInstr::Exit { code: 101 });
        }
        self.emit(IrInstr::Label(done_label));
    }

    /// Bounds-check a lane index temp: `0 <= index < lanes`.
    fn emit_lane_bounds_check(&mut self, index: Temp, lanes: usize) {
        let zero = self.const_val(0);
        let ge = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: ge,
            op: IrBinOp::Ge,
            lhs: index,
            rhs: zero,
        });
        self.emit_index_panic_if_not(ge);
        let lanes_t = self.const_val(lanes as i64);
        let lt = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: lt,
            op: IrBinOp::Lt,
            lhs: index,
            rhs: lanes_t,
        });
        self.emit_index_panic_if_not(lt);
    }

    /// Bounds-check a load/store element offset:
    /// `0 <= offset` and `offset + lanes <= len` (checked as
    /// `len - offset >= lanes` after `offset <= len`, so a huge
    /// offset cannot wrap past the check).
    fn emit_simd_range_check(&mut self, offset: Temp, len: Temp, lanes: usize) {
        let zero = self.const_val(0);
        let ge = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: ge,
            op: IrBinOp::Ge,
            lhs: offset,
            rhs: zero,
        });
        self.emit_index_panic_if_not(ge);
        let le = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: le,
            op: IrBinOp::Le,
            lhs: offset,
            rhs: len,
        });
        self.emit_index_panic_if_not(le);
        let remaining = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: remaining,
            op: IrBinOp::Sub,
            lhs: len,
            rhs: offset,
        });
        let lanes_t = self.const_val(lanes as i64);
        let enough = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: enough,
            op: IrBinOp::Ge,
            lhs: remaining,
            rhs: lanes_t,
        });
        self.emit_index_panic_if_not(enough);
    }

    /// Lower a SIMD `load`/`store` data argument to
    /// (data pointer temp, length temp). Accepts the shapes the
    /// type checker accepts: `&[lane]` (a slice box), `&Vec<lane>`
    /// / `&mut Vec<lane>` (pointer to the Vec slot — the expected
    /// type is set so `&v` / `&mut v` lower to that pointer with
    /// no slice-box allocation).
    fn lower_simd_data(
        &mut self,
        arg: &Expr,
        kind: SimdKind,
    ) -> Result<(Temp, Temp), String> {
        let lane_ty = kind.lane_ir_ty();
        let expected = IrTy::Ptr(Box::new(IrTy::Vec(Box::new(lane_ty.clone()))));
        let (t, ty) = self.with_expected(Some(expected), |s| s.lower_expr(arg))?;
        match &ty {
            IrTy::Slice(elem) if **elem == lane_ty => {
                let data = self.fresh_temp();
                self.emit(IrInstr::SliceData { dest: data, src: t });
                let len = self.fresh_temp();
                self.emit(IrInstr::SliceLen { dest: len, src: t });
                Ok((data, len))
            }
            IrTy::Ptr(inner) => match inner.as_ref() {
                IrTy::Vec(elem) if **elem == lane_ty => {
                    let vec = self.load_vec_ptr(t);
                    let data = self.fresh_temp();
                    self.emit(IrInstr::VecData { dest: data, src: vec });
                    let len = self.fresh_temp();
                    self.emit(IrInstr::VecLen { dest: len, src: vec });
                    Ok((data, len))
                }
                _ => err(format!(
                    "SIMD load/store data argument has type `{ty}` in codegen; expected `&[{}]` or `&Vec<{}>`",
                    kind.name(),
                    kind.name()
                )),
            },
            _ => err(format!(
                "SIMD load/store data argument has type `{ty}` in codegen; expected a slice or Vec reference"
            )),
        }
    }

    /// v4.8: `f32x4::splat` / `::new` / `::load` lowering.
    /// Returns `Ok(None)` when `name` is not a SIMD associated
    /// function.
    fn lower_simd_assoc(
        &mut self,
        name: &str,
        args: &[Expr],
    ) -> Result<Option<(Temp, IrTy)>, String> {
        let Some((vname, method)) = name.split_once("::") else {
            return Ok(None);
        };
        let Some(kind) = SimdKind::from_name(vname) else {
            return Ok(None);
        };
        if method.contains("::") {
            return Ok(None);
        }
        let vty = IrTy::Simd(kind);
        match method {
            "splat" => {
                if args.len() != 1 {
                    return err(format!("`{name}` takes 1 argument, got {}", args.len()));
                }
                let (at, _) = self.lower_expr(&args[0])?;
                let dest = self.alloc_for_ty(&vty);
                self.emit(IrInstr::Simd {
                    dest,
                    op: SimdOp::Splat,
                    kind,
                    a: at,
                    b: 0,
                    c: 0,
                });
                Ok(Some((dest, vty)))
            }
            "new" => {
                if args.len() != kind.lanes() {
                    return err(format!(
                        "`{name}` takes {} lane arguments, got {}",
                        kind.lanes(),
                        args.len()
                    ));
                }
                // Splat lane 0, then insert the rest (constant
                // indices — no bounds check needed, but the
                // insert path is shared; emit the check-free
                // form by using known-good constant temps).
                let (first, _) = self.lower_expr(&args[0])?;
                let mut cur = self.alloc_for_ty(&vty);
                self.emit(IrInstr::Simd {
                    dest: cur,
                    op: SimdOp::Splat,
                    kind,
                    a: first,
                    b: 0,
                    c: 0,
                });
                for (i, arg) in args.iter().enumerate().skip(1) {
                    let (at, _) = self.lower_expr(arg)?;
                    let idx = self.const_val(i as i64);
                    let dest = self.alloc_for_ty(&vty);
                    self.emit(IrInstr::Simd {
                        dest,
                        op: SimdOp::Insert,
                        kind,
                        a: cur,
                        b: idx,
                        c: at,
                    });
                    cur = dest;
                }
                Ok(Some((cur, vty)))
            }
            "load" => {
                if args.len() != 2 {
                    return err(format!(
                        "`{name}` takes 2 arguments (data, offset), got {}",
                        args.len()
                    ));
                }
                let (data, len) = self.lower_simd_data(&args[0], kind)?;
                let (offset, _) = self.lower_expr(&args[1])?;
                self.emit_simd_range_check(offset, len, kind.lanes());
                let dest = self.alloc_for_ty(&vty);
                self.emit(IrInstr::Simd {
                    dest,
                    op: SimdOp::Load,
                    kind,
                    a: data,
                    b: offset,
                    c: 0,
                });
                Ok(Some((dest, vty)))
            }
            _ => err(format!(
                "type `{vname}` has no associated function `{method}` in codegen; SIMD vectors provide `splat`, `new` and `load`"
            )),
        }
    }

    /// v4.8: SIMD vector method lowering. The receiver base has
    /// already been identified as a vector by `base_ir_ty`.
    fn lower_simd_method(
        &mut self,
        base: &Expr,
        kind: SimdKind,
        name: &str,
        args: &[Expr],
    ) -> Result<(Temp, IrTy), String> {
        let vty = IrTy::Simd(kind);
        let (bt, bty) = self.lower_expr(base)?;
        // A `&f32x4` receiver: load both slots through the pointer.
        let bt = match &bty {
            IrTy::Simd(_) => bt,
            IrTy::Ptr(inner) if **inner == vty => {
                let dest = self.alloc_for_ty(&vty);
                for i in 0..2 {
                    self.emit(IrInstr::LoadOff {
                        dest: dest + i,
                        base: bt,
                        offset: -((i * 8) as i64),
                    });
                }
                dest
            }
            _ => {
                return err(format!(
                    "type `{bty}` has no method `{name}()` in codegen"
                ))
            }
        };
        match name {
            "extract" => {
                if args.len() != 1 {
                    return err(format!("`extract` takes 1 argument, got {}", args.len()));
                }
                let (idx, _) = self.lower_expr(&args[0])?;
                self.emit_lane_bounds_check(idx, kind.lanes());
                let dest = self.fresh_temp();
                self.emit(IrInstr::Simd {
                    dest,
                    op: SimdOp::Extract,
                    kind,
                    a: bt,
                    b: idx,
                    c: 0,
                });
                Ok((dest, kind.lane_ir_ty()))
            }
            "insert" => {
                if args.len() != 2 {
                    return err(format!("`insert` takes 2 arguments, got {}", args.len()));
                }
                let (idx, _) = self.lower_expr(&args[0])?;
                let (val, _) = self.lower_expr(&args[1])?;
                self.emit_lane_bounds_check(idx, kind.lanes());
                let dest = self.alloc_for_ty(&vty);
                self.emit(IrInstr::Simd {
                    dest,
                    op: SimdOp::Insert,
                    kind,
                    a: bt,
                    b: idx,
                    c: val,
                });
                Ok((dest, vty))
            }
            "reduce_add" | "any" | "all" => {
                if !args.is_empty() {
                    return err(format!("`{name}` takes 0 arguments, got {}", args.len()));
                }
                let op = match name {
                    "reduce_add" => SimdOp::ReduceAdd,
                    "any" => SimdOp::Any,
                    _ => SimdOp::All,
                };
                let dest = self.fresh_temp();
                self.emit(IrInstr::Simd {
                    dest,
                    op,
                    kind,
                    a: bt,
                    b: 0,
                    c: 0,
                });
                let ty = if name == "reduce_add" {
                    kind.lane_ir_ty()
                } else {
                    IrTy::Bool
                };
                Ok((dest, ty))
            }
            "cmp_eq" | "cmp_ne" | "cmp_lt" | "cmp_le" | "cmp_gt" | "cmp_ge" => {
                if args.len() != 1 {
                    return err(format!("`{name}` takes 1 argument, got {}", args.len()));
                }
                let (at, aty) = self.lower_expr(&args[0])?;
                if aty != vty {
                    return err(format!(
                        "`{name}` on `{}` with `{aty}` is {NOT_SUPPORTED}",
                        kind.name()
                    ));
                }
                let op = match name {
                    "cmp_eq" => SimdOp::CmpEq,
                    "cmp_ne" => SimdOp::CmpNe,
                    "cmp_lt" => SimdOp::CmpLt,
                    "cmp_le" => SimdOp::CmpLe,
                    "cmp_gt" => SimdOp::CmpGt,
                    _ => SimdOp::CmpGe,
                };
                let dest = self.alloc_for_ty(&vty);
                self.emit(IrInstr::Simd {
                    dest,
                    op,
                    kind,
                    a: bt,
                    b: at,
                    c: 0,
                });
                Ok((dest, vty))
            }
            "select" => {
                if args.len() != 2 {
                    return err(format!("`select` takes 2 arguments, got {}", args.len()));
                }
                let (tt, tty) = self.lower_expr(&args[0])?;
                let (et, ety) = self.lower_expr(&args[1])?;
                if tty != vty || ety != vty {
                    return err(format!(
                        "`select` on `{}` expects `{}` arguments, found `{tty}` and `{ety}`",
                        kind.name(),
                        kind.name()
                    ));
                }
                let dest = self.alloc_for_ty(&vty);
                self.emit(IrInstr::Simd {
                    dest,
                    op: SimdOp::Select,
                    kind,
                    a: bt,
                    b: tt,
                    c: et,
                });
                Ok((dest, vty))
            }
            "store" => {
                if args.len() != 2 {
                    return err(format!(
                        "`store` takes 2 arguments (data, offset), got {}",
                        args.len()
                    ));
                }
                let (data, len) = self.lower_simd_data(&args[0], kind)?;
                let (offset, _) = self.lower_expr(&args[1])?;
                self.emit_simd_range_check(offset, len, kind.lanes());
                self.emit(IrInstr::Simd {
                    dest: 0,
                    op: SimdOp::Store,
                    kind,
                    a: bt,
                    b: data,
                    c: offset,
                });
                let dest = self.const_val(0);
                Ok((dest, IrTy::Unit))
            }
            _ => err(format!(
                "type `{}` has no method `{name}()` in codegen",
                kind.name()
            )),
        }
    }

    fn lower_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
    ) -> Result<(Temp, IrTy), String> {
        // v4.11: calling a closure/function value — a closure
        // variable, a struct field or Vec element holding one,
        // an immediately-called closure literal, or a call
        // result. The environment is borrowed (only a literal /
        // call-result environment is dropped after the call).
        match callee {
            Expr::Ident(name) => {
                if let Some(slot) = self.lookup_var(name) {
                    if let IrTy::Fn(params, ret) = slot.ty {
                        return self.lower_fn_value_call(
                            slot.temp, &params, &ret, args, false,
                        );
                    }
                }
            }
            Expr::Closure { .. } => {
                let (env, ty) =
                    self.lower_expr_ctx(callee, UseCtx::Move)?;
                if let IrTy::Fn(params, ret) = ty {
                    return self.lower_fn_value_call(
                        env, &params, &ret, args, true,
                    );
                }
            }
            Expr::Field { .. }
            | Expr::Index { .. }
            // v4.11: `(*b)(args)` — a boxed closure.
            | Expr::Unary {
                op: UnOp::Deref,
                ..
            } => {
                if let Some(IrTy::Fn(params, ret)) =
                    self.base_ir_ty(callee)?
                {
                    let (env, _) = self.lower_expr(callee)?;
                    return self.lower_fn_value_call(
                        env, &params, &ret, args, false,
                    );
                }
            }
            Expr::Call { .. }
            | Expr::Block(_)
            | Expr::If { .. }
            | Expr::Match { .. } => {
                let owned = matches!(callee, Expr::Call { .. });
                let (env, ty) = self.lower_expr(callee)?;
                if let IrTy::Fn(params, ret) = ty {
                    return self.lower_fn_value_call(
                        env, &params, &ret, args, owned,
                    );
                }
                return err(format!(
                    "value of type `{ty}` is not callable"
                ));
            }
            _ => {}
        }
        // v4.8: SIMD associated functions and vector methods.
        if let Expr::Ident(name) = callee {
            if let Some(r) = self.lower_simd_assoc(name, args)? {
                return Ok(r);
            }
        }
        if let Expr::Field { base, name } = callee {
            let base_kind = match self.base_ir_ty(base)? {
                Some(IrTy::Simd(kind)) => Some(kind),
                Some(IrTy::Ptr(inner)) => match inner.as_ref() {
                    IrTy::Simd(kind) => Some(*kind),
                    _ => None,
                },
                _ => None,
            };
            if let Some(kind) = base_kind {
                return self.lower_simd_method(base, kind, name, args);
            }
        }
        // Phase 5b: `.len()` is supported on arrays, strings, Vecs
        // and slices. The base is only borrowed, so a heap value is
        // not moved. `.push(x)` mutates a Vec in place.
        if let Expr::Field { base, name } = callee {
            // v3.1.0: raw-pointer methods (see docs/design/V3.1.md §2/§4).
            if matches!(
                name.as_str(),
                "is_null" | "offset" | "add" | "sub" | "read" | "write"
                    | "read_volatile" | "write_volatile"
            ) {
                // v4.7: `BufWriter::write` is handled below.
                let is_buf_writer = matches!(
                    self.base_ir_ty(base)?,
                    Some(IrTy::Struct { ref name, .. })
                        if name == "BufWriter"
                ) || matches!(
                    self.base_ir_ty(base)?,
                    Some(IrTy::Ptr(ref inner))
                        if matches!(
                            inner.as_ref(),
                            IrTy::Struct { name, .. } if name == "BufWriter"
                        )
                );
                if !is_buf_writer {
                    return self.lower_raw_ptr_method(base, name, args);
                }
            }
            if name == "into_raw" && args.is_empty() {
                let (bt, bty) = self.lower_expr_ctx(base, UseCtx::Move)?;
                if let IrTy::Box(inner) = bty {
                    let size = raw_ptr_elem_size_ast(&inner);
                    return Ok((
                        bt,
                        IrTy::RawPtr {
                            inner,
                            size,
                            signed: false,
                        },
                    ));
                }
                return err(format!(
                    "type `{bty}` has no method `into_raw()`"
                ));
            }
            // v1.2: `m.lock()` spins until the mutex is free and
            // returns a guard holding the box pointer;
            // `h.join()` consumes the handle, blocks until the
            // thread exits, and returns its return value.
            if name == "lock" && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Mutex(inner) => {
                        let dest = self.fresh_temp();
                        // v3.2: `Mutex::lock` goes through the
                        // poison-checking entry point (a poisoned
                        // mutex panics, docs/design/V3.2.md §5.2);
                        // the channel boxes keep calling
                        // `ferra_mutex_lock` directly.
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_mutex_lock_poisoned".to_string(),
                            args: vec![bt],
                        });
                        Ok((dest, IrTy::Guard(inner)))
                    }
                    _ => err(format!("type `{bty}` has no method `lock()`")),
                };
            }
            // v4.0: `cv.wait(guard)` — atomically release the
            // mutex and wait on the condition variable, then
            // re-acquire the mutex and return the guard (§6/§8.4,
            // Mesa semantics — the caller re-checks its condition
            // in a loop). `notify_one` / `notify_all` wake one /
            // all waiters. All three go through the
            // `ferra_condvar_*` runtime helpers; `wait` takes the
            // guard by value (the mutex box pointer) and returns
            // it re-locked.
            if name == "wait" && args.len() == 1 {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Condvar => {
                        let (gt, gty) =
                            self.lower_expr_ctx(&args[0], UseCtx::Move)?;
                        match gty {
                            IrTy::Guard(inner) => {
                                let dest = self.fresh_temp();
                                self.emit(IrInstr::Call {
                                    dest: Some(dest),
                                    name: "ferra_condvar_wait".to_string(),
                                    args: vec![bt, gt],
                                });
                                Ok((dest, IrTy::Guard(inner)))
                            }
                            _ => err(format!(
                                "`Condvar::wait` expects a `MutexGuard`, found `{gty}`"
                            )),
                        }
                    }
                    _ => err(format!("type `{bty}` has no method `wait()`")),
                };
            }
            if (name == "notify_one" || name == "notify_all") && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Condvar => {
                        let helper = if name == "notify_one" {
                            "ferra_condvar_notify_one"
                        } else {
                            "ferra_condvar_notify_all"
                        };
                        self.emit(IrInstr::Call {
                            dest: None,
                            name: helper.to_string(),
                            args: vec![bt],
                        });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Const { dest, val: 0 });
                        Ok((dest, IrTy::Unit))
                    }
                    _ => err(format!("type `{bty}` has no method `{name}()`")),
                };
            }
            // v3.2: `m.try_lock() -> Option<MutexGuard<T>>` — one
            // non-blocking attempt: `None` when the mutex is
            // contended or poisoned, `Some(guard)` when the lock
            // was taken. The poison check runs first (the helper
            // itself only attempts the lock), and both failures
            // build the same `None` box.
            if name == "try_lock" && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Mutex(inner) => {
                        let dest = self.fresh_temp();
                        let none_label = self.fresh_label();
                        let done_label = self.fresh_label();
                        let poisoned = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(poisoned),
                            name: "ferra_mutex_is_poisoned".to_string(),
                            args: vec![bt],
                        });
                        self.emit(IrInstr::JumpIf {
                            cond: poisoned,
                            label: none_label,
                        });
                        let got = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(got),
                            name: "ferra_mutex_try_lock".to_string(),
                            args: vec![bt],
                        });
                        self.emit(IrInstr::JumpIfNot {
                            cond: got,
                            label: none_label,
                        });
                        self.emit(IrInstr::EnumNew {
                            dest,
                            tag: 1,
                            payload: got,
                        });
                        self.emit(IrInstr::Jump { label: done_label });
                        self.emit(IrInstr::Label(none_label));
                        let zero = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: zero, val: 0 });
                        self.emit(IrInstr::EnumNew {
                            dest,
                            tag: 0,
                            payload: zero,
                        });
                        self.emit(IrInstr::Label(done_label));
                        Ok((
                            dest,
                            IrTy::Option(Box::new(IrTy::Guard(inner))),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `try_lock()`"
                    )),
                };
            }
            // v3.2: `m.is_poisoned() -> bool` — the poisoned word
            // at box offset 16 (currently always false: no path
            // can poison a mutex yet, docs/design/V3.2.md §5.2).
            if name == "is_poisoned" && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Mutex(_) => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_mutex_is_poisoned".to_string(),
                            args: vec![bt],
                        });
                        Ok((dest, IrTy::Bool))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `is_poisoned()`"
                    )),
                };
            }
            if name == "join" && args.is_empty() {
                let (bt, bty) = self.lower_expr_ctx(base, UseCtx::Move)?;
                return match bty {
                    IrTy::Handle(inner) => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_thread_join".to_string(),
                            args: vec![bt],
                        });
                        Ok((dest, *inner))
                    }
                    _ => err(format!("type `{bty}` has no method `join()`")),
                };
            }
            // v1.3: `tx.send(v)` — the value moves into the
            // channel (`ferra_channel_send` blocks while the
            // queue is full and panics on a closed channel); the
            // handle is only read. `rx.recv()` returns the
            // `Option<T>` box the helper builds itself
            // (`ferra_channel_recv`), so no branching in the IR.
            if name == "send" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Sender(_) => {
                        if args.len() != 1 {
                            return err(
                                "`send` takes 1 argument".to_string()
                            );
                        }
                        let (at, _) =
                            self.lower_expr_ctx(&args[0], UseCtx::Move)?;
                        self.emit(IrInstr::Call {
                            dest: None,
                            name: "ferra_channel_send".to_string(),
                            args: vec![bt, at],
                        });
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: t, val: 0 });
                        Ok((t, IrTy::Unit))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `send()` in codegen v0.1"
                    )),
                };
            }
            if name == "recv" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Receiver(inner) => {
                        if !args.is_empty() {
                            return err(format!(
                                "`recv` takes 0 arguments, got {}",
                                args.len()
                            ));
                        }
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_channel_recv".to_string(),
                            args: vec![bt],
                        });
                        Ok((dest, IrTy::Option(inner)))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `recv()` in codegen v0.1"
                    )),
                };
            }
            // v3.2: `tx.try_send(v) -> bool` — one non-blocking
            // attempt (`ferra_channel_try_send`): `true` after
            // enqueueing, `false` when the bounded queue is full.
            // The value is lowered as a move (the checker treats
            // it as moved whatever the result — see
            // docs/design/V3.2.md §4.1).
            if name == "try_send" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Sender(_) => {
                        if args.len() != 1 {
                            return err(
                                "`try_send` takes 1 argument".to_string()
                            );
                        }
                        let (at, _) =
                            self.lower_expr_ctx(&args[0], UseCtx::Move)?;
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_channel_try_send".to_string(),
                            args: vec![bt, at],
                        });
                        Ok((dest, IrTy::Bool))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `try_send()` in codegen v0.1"
                    )),
                };
            }
            // v3.2: `rx.try_recv() -> Option<T>` — the `recv`
            // shape, without the wait (`ferra_channel_try_recv`
            // builds the `Option` box itself).
            if name == "try_recv" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Receiver(inner) => {
                        if !args.is_empty() {
                            return err(format!(
                                "`try_recv` takes 0 arguments, got {}",
                                args.len()
                            ));
                        }
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_channel_try_recv".to_string(),
                            args: vec![bt],
                        });
                        Ok((dest, IrTy::Option(inner)))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `try_recv()` in codegen v0.1"
                    )),
                };
            }
            // v3.2: atomics (docs/design/V3.2.md §1) — one helper
            // call each; the payload type was validated at the
            // constructor, so the methods only check arity and
            // argument shape. `load` returns the payload type,
            // `store` returns `()`, `compare_exchange` returns
            // `bool`.
            if name == "load" && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::AtomicBool => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_atomic_load".to_string(),
                            args: vec![bt],
                        });
                        Ok((dest, IrTy::Bool))
                    }
                    IrTy::AtomicI32 | IrTy::AtomicUsize => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_atomic_load".to_string(),
                            args: vec![bt],
                        });
                        Ok((dest, IrTy::Int))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `load()`"
                    )),
                };
            }
            if name == "store" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::AtomicBool | IrTy::AtomicI32 | IrTy::AtomicUsize => {
                        if args.len() != 1 {
                            return err(
                                "`store` takes 1 argument".to_string()
                            );
                        }
                        let (at, aty) = self.lower_expr(&args[0])?;
                        match (&bty, &aty) {
                            (IrTy::AtomicBool, IrTy::Bool)
                            | (IrTy::AtomicI32, IrTy::Int)
                            | (IrTy::AtomicUsize, IrTy::Int) => {}
                            _ => {
                                return err(format!(
                                    "`store` on `{bty}` expects a value of the atomic's payload type, found `{aty}`"
                                ))
                            }
                        }
                        self.emit(IrInstr::Call {
                            dest: None,
                            name: "ferra_atomic_store".to_string(),
                            args: vec![bt, at],
                        });
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: t, val: 0 });
                        Ok((t, IrTy::Unit))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `store()`"
                    )),
                };
            }
            if name == "compare_exchange" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::AtomicBool | IrTy::AtomicI32 | IrTy::AtomicUsize => {
                        if args.len() != 2 {
                            return err(format!(
                                "`compare_exchange` takes 2 arguments, got {}",
                                args.len()
                            ));
                        }
                        let (et, ety) = self.lower_expr(&args[0])?;
                        let (dt, dty) = self.lower_expr(&args[1])?;
                        match (&bty, &ety, &dty) {
                            (IrTy::AtomicBool, IrTy::Bool, IrTy::Bool)
                            | (IrTy::AtomicI32, IrTy::Int, IrTy::Int)
                            | (IrTy::AtomicUsize, IrTy::Int, IrTy::Int) => {}
                            _ => {
                                return err(format!(
                                    "`compare_exchange` on `{bty}` expects two values of the atomic's payload type, found `{ety}` and `{dty}`"
                                ))
                            }
                        }
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_atomic_compare_exchange".to_string(),
                            args: vec![bt, et, dt],
                        });
                        Ok((dest, IrTy::Bool))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `compare_exchange()`"
                    )),
                };
            }
            // is one runtime-helper call returning the `Result`
            // box directly (the `ferra_channel_recv` precedent),
            // so no branching in the IR. The receiver is only
            // borrowed, so it stays live for the next call.
            if name == "accept" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::TcpListener => {
                        if !args.is_empty() {
                            return err(
                                "`accept` takes 0 arguments".to_string()
                            );
                        }
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_tcp_accept".to_string(),
                            args: vec![bt],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::TcpStream),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `accept()` in codegen v0.1"
                    )),
                };
            }
            if name == "read_up_to" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::TcpStream => {
                        if args.len() != 1 {
                            return err(
                                "`read_up_to` takes 1 argument".to_string()
                            );
                        }
                        let (mt, _) = self.lower_expr(&args[0])?;
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_tcp_read".to_string(),
                            args: vec![bt, mt],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::Vec(Box::new(IrTy::Int))),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `read_up_to()` in codegen v0.1"
                    )),
                };
            }
            if name == "write_all" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::TcpStream => {
                        if args.len() != 1 {
                            return err(
                                "`write_all` takes 1 argument".to_string()
                            );
                        }
                        let (data, len, slice_box) =
                            self.lower_net_data_arg(&args[0])?;
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_tcp_write_all".to_string(),
                            args: vec![bt, data, len],
                        });
                        self.drop_net_slice_box(slice_box);
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::Unit),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `write_all()` in codegen v0.1"
                    )),
                };
            }
            if name == "write_all_str" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::TcpStream => {
                        if args.len() != 1 {
                            return err(
                                "`write_all_str` takes 1 argument".to_string()
                            );
                        }
                        let (st, sty) = self.lower_expr(&args[0])?;
                        match sty {
                            IrTy::Str | IrTy::String => {}
                            _ => {
                                return err(format!(
                                    "`write_all_str` expects `&str` or `String`, found `{sty}`"
                                ))
                            }
                        }
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_tcp_write_str".to_string(),
                            args: vec![bt, st],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::Unit),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `write_all_str()` in codegen v0.1"
                    )),
                };
            }
            if name == "send_to" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::UdpSocket => {
                        if args.len() != 2 {
                            return err(
                                "`send_to` takes 2 arguments".to_string()
                            );
                        }
                        let (data, len, slice_box) =
                            self.lower_net_data_arg(&args[0])?;
                        let (at, aty) = self.lower_expr(&args[1])?;
                        match aty {
                            IrTy::Str | IrTy::String => {}
                            _ => {
                                return err(format!(
                                    "`send_to` expects `&str` as its second argument, found `{aty}`"
                                ))
                            }
                        }
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_udp_send_to".to_string(),
                            args: vec![bt, data, len, at],
                        });
                        self.drop_net_slice_box(slice_box);
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::Int),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `send_to()` in codegen v0.1"
                    )),
                };
            }
            if name == "recv_from" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::UdpSocket => {
                        if args.len() != 1 {
                            return err(
                                "`recv_from` takes 1 argument".to_string()
                            );
                        }
                        let (mt, _) = self.lower_expr(&args[0])?;
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_udp_recv_from".to_string(),
                            args: vec![bt, mt],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::Tuple(vec![
                                    IrTy::Vec(Box::new(IrTy::Int)),
                                    IrTy::String,
                                ])),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `recv_from()` in codegen v0.1"
                    )),
                };
            }
            // v4.2 (docs/design/V4.2.md §1.5/§4.1): the socket
            // extensions. Each is one runtime-helper call
            // returning the `Result` box directly; the receiver
            // is only borrowed. `try_clone` returns the
            // receiver's own socket type.
            if name == "shutdown" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::TcpStream => {
                        if args.len() != 1 {
                            return err(
                                "`shutdown` takes 1 argument".to_string()
                            );
                        }
                        let (mt, _) = self.lower_expr(&args[0])?;
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_shutdown".to_string(),
                            args: vec![bt, mt],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::Unit),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `shutdown()` in codegen v0.1"
                    )),
                };
            }
            if name == "try_clone" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::TcpListener | IrTy::TcpStream | IrTy::UdpSocket => {
                        if !args.is_empty() {
                            return err(
                                "`try_clone` takes 0 arguments".to_string()
                            );
                        }
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_clone".to_string(),
                            args: vec![bt],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(bty.clone()),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `try_clone()` in codegen v0.1"
                    )),
                };
            }
            if name == "set_read_timeout" || name == "set_write_timeout" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::TcpStream | IrTy::UdpSocket => {
                        if args.len() != 1 {
                            return err(format!(
                                "`{name}` takes 1 argument"
                            ));
                        }
                        let (mt, _) = self.lower_expr(&args[0])?;
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: format!("ferra_net_{name}"),
                            args: vec![bt, mt],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::Unit),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `{name}()` in codegen v0.1"
                    )),
                };
            }
            if name == "set_nonblocking" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::TcpListener | IrTy::TcpStream | IrTy::UdpSocket => {
                        if args.len() != 1 {
                            return err(
                                "`set_nonblocking` takes 1 argument"
                                    .to_string(),
                            );
                        }
                        let (mt, _) = self.lower_expr(&args[0])?;
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_set_nonblocking".to_string(),
                            args: vec![bt, mt],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::Unit),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `set_nonblocking()` in codegen v0.1"
                    )),
                };
            }
            if name == "local_addr" {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::TcpListener | IrTy::TcpStream | IrTy::UdpSocket => {
                        if !args.is_empty() {
                            return err(
                                "`local_addr` takes 0 arguments".to_string()
                            );
                        }
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_local_addr".to_string(),
                            args: vec![bt],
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
                        "type `{bty}` has no method `local_addr()` in codegen v0.1"
                    )),
                };
            }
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
                    // B0c (G-29): `.len()` through a `&Vec<T>` /
                    // `&mut Vec<T>` receiver — load the Vec first.
                    IrTy::Ptr(inner)
                        if matches!(inner.as_ref(), IrTy::Vec(_)) =>
                    {
                        let vec = self.load_vec_ptr(bt);
                        let t = self.fresh_temp();
                        self.emit(IrInstr::VecLen { dest: t, src: vec });
                        Ok((t, IrTy::Int))
                    }
                    // B0c (G-10): `.len()` on a map is its live
                    // entry count (the header's `len` field); through
                    // a `&HashMap` / `&mut HashMap`, load the map
                    // pointer first.
                    IrTy::Map(_) => {
                        let t = self.map_load(bt, Self::MAP_LEN_OFF);
                        Ok((t, IrTy::Int))
                    }
                    IrTy::Ptr(inner)
                        if matches!(inner.as_ref(), IrTy::Map(_)) =>
                    {
                        let map = self.load_vec_ptr(bt);
                        let t = self.map_load(map, Self::MAP_LEN_OFF);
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
                    IrTy::Vec(ref elem) => {
                        let elem = (**elem).clone();
                        // v4.11: the element type is the
                        // expected type, so `fs.push(double)`
                        // coerces the bare function name.
                        let elem_expected = elem.clone();
                        let (at, _) = self.with_expected(
                            Some(elem_expected),
                            |s| {
                                s.lower_expr_ctx(&args[0], UseCtx::Move)
                            },
                        )?;
                        // v4.11: box a tuple element.
                        let at = match Self::tuple_fields(&elem) {
                            Some(fields) => {
                                self.box_tuple_value(at, &fields)
                            }
                            None => at,
                        };
                        self.emit(IrInstr::VecPush { vec: bt, elem: at });
                        // DOGFOOD 15 (v4.7): `VecPush` updates the
                        // header in the base temp. For a variable
                        // that temp IS the variable, but for a
                        // field/index/deref place it is a copy —
                        // write the header back to the place
                        // (without dropping: it is the same Vec),
                        // or the push silently does not persist.
                        match base.as_ref() {
                            Expr::Ident(_) => {}
                            Expr::Field { base: inner, name } => {
                                let (loc, fty, root, _) =
                                    self.field_loc(inner, name)?;
                                self.store_field_value(loc, bt, &fty);
                                if let Some(root) = root {
                                    self.set_owned(&root, true);
                                }
                            }
                            Expr::Index { .. } => {
                                self.lower_store(base, bt)?;
                            }
                            Expr::Unary {
                                op: UnOp::Deref,
                                expr,
                            } => {
                                let (at2, aty) = self.lower_expr(expr)?;
                                if matches!(aty, IrTy::Guard(_)) {
                                    for s in 0..slot_count(&bty) {
                                        self.emit(IrInstr::StoreOff {
                                            base: at2,
                                            offset: 8 - (s * 8) as i64,
                                            src: bt + s as u32,
                                        });
                                    }
                                } else {
                                    for s in 0..slot_count(&bty) {
                                        let addr = self.fresh_temp();
                                        let off =
                                            self.const_val((s * 8) as i64);
                                        self.emit(IrInstr::Bin {
                                            dest: addr,
                                            op: IrBinOp::Add,
                                            lhs: at2,
                                            rhs: off,
                                        });
                                        self.emit(IrInstr::Store {
                                            addr,
                                            src: bt + s as u32,
                                        });
                                    }
                                }
                            }
                            // A temporary Vec (e.g.
                            // `make_vec().push(1)`) has no owner:
                            // free it now that the push is done.
                            // Phase 7: a `Vec<String>` temporary
                            // drops its elements too.
                            _ => {
                                self.emit_drop_value(bt, &bty);
                            }
                        }
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: t, val: 0 });
                        return Ok((t, IrTy::Unit));
                    }
                    // B0c (G-29): `self.push(x)` through a
                    // `&mut Vec<T>` receiver — load the Vec, push
                    // (which may move it), and store the possibly
                    // moved Vec back through the pointer.
                    IrTy::Ptr(inner)
                        if matches!(inner.as_ref(), IrTy::Vec(_)) =>
                    {
                        let elem = match inner.as_ref() {
                            IrTy::Vec(e) => (**e).clone(),
                            _ => unreachable!(),
                        };
                        let vec = self.load_vec_ptr(bt);
                        let (at, _) =
                            self.lower_expr_ctx(&args[0], UseCtx::Move)?;
                        let at = match Self::tuple_fields(&elem) {
                            Some(fields) => {
                                self.box_tuple_value(at, &fields)
                            }
                            None => at,
                        };
                        self.emit(IrInstr::VecPush { vec, elem: at });
                        self.emit(IrInstr::Store { addr: bt, src: vec });
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: t, val: 0 });
                        return Ok((t, IrTy::Unit));
                    }
                    // B0b: `s.push(c)` appends one `char` to a
                    // `String` — convert the char to a one-byte
                    // string, concatenate, store back (which drops
                    // the old buffer), and drop the one-byte string.
                    IrTy::String => {
                        // v4.10: amortized append (capacity in
                        // the allocator header); the helper frees
                        // the old buffer itself when it grows.
                        let (at, _) = self.lower_expr(&args[0])?;
                        let new = self.call_runtime(
                            "ferra_str_append_byte",
                            vec![bt, at],
                        );
                        self.write_back_moved(base, new, &IrTy::String)?;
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
            // v1.1 (DOGFOOD item 4): `HashMap::keys()` — the live
            // keys in insertion order, each cloned into a fresh
            // `Vec<String>`.
            if name == "keys" && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                let map = match &bty {
                    IrTy::Map(_) => bt,
                    IrTy::Ptr(inner)
                        if matches!(inner.as_ref(), IrTy::Map(_)) =>
                    {
                        self.load_vec_ptr(bt)
                    }
                    _ => {
                        return err(format!(
                            "type `{bty}` has no method `keys()` in codegen v0.1"
                        ))
                    }
                };
                return Ok(self.map_keys(map));
            }
            // v4.7 (DOGFOOD 4): `HashMap::values()`.
            if name == "values" && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                let (map, val_ty) = match &bty {
                    IrTy::Map(v) => (bt, (**v).clone()),
                    IrTy::Ptr(inner) => match inner.as_ref() {
                        IrTy::Map(v) => {
                            (self.load_vec_ptr(bt), (**v).clone())
                        }
                        _ => {
                            return err(format!(
                                "type `{bty}` has no method `values()` in codegen v0.1"
                            ))
                        }
                    },
                    _ => {
                        return err(format!(
                            "type `{bty}` has no method `values()` in codegen v0.1"
                        ))
                    }
                };
                return Ok(self.map_values(map, &val_ty));
            }
            // v4.11: `HashMap::entries()` — live (key, value)
            // pairs as boxed tuples in a fresh `Vec<(String, V)>`.
            if name == "entries" && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                let (map, val_ty) = match &bty {
                    IrTy::Map(v) => (bt, (**v).clone()),
                    IrTy::Ptr(inner) => match inner.as_ref() {
                        IrTy::Map(v) => {
                            (self.load_vec_ptr(bt), (**v).clone())
                        }
                        _ => {
                            return err(format!(
                                "type `{bty}` has no method `entries()` in codegen v0.1"
                            ))
                        }
                    },
                    _ => {
                        return err(format!(
                            "type `{bty}` has no method `entries()` in codegen v0.1"
                        ))
                    }
                };
                return Ok(self.map_entries(map, &val_ty));
            }
            // v4.7: `v.sort()` — call the prelude merge sort
            // with `&mut Vec<T>` (the address of the Vec place;
            // the header never moves, elements are permuted in
            // the existing buffer). A temporary Vec is dropped
            // after sorting.
            if name == "sort" && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                let elem = match &bty {
                    IrTy::Vec(elem) => (**elem).clone(),
                    IrTy::Ptr(inner) => match inner.as_ref() {
                        IrTy::Vec(elem) => (**elem).clone(),
                        _ => {
                            return err(format!(
                                "type `{bty}` has no method `sort()` in codegen v0.1"
                            ))
                        }
                    },
                    _ => {
                        return err(format!(
                            "type `{bty}` has no method `sort()` in codegen v0.1"
                        ))
                    }
                };
                let helper = match elem {
                    IrTy::Int => "__ferra_sort_i32",
                    IrTy::Float => "__ferra_sort_f64",
                    IrTy::String => "__ferra_sort_string",
                    IrTy::Bool => "__ferra_sort_bool",
                    _ => {
                        return err(format!(
                            "`sort()` is not supported for element type `{elem}`"
                        ))
                    }
                };
                // Address of the Vec place.
                let (addr, drop_after) = match base.as_ref() {
                    Expr::Ident(var) => {
                        match self.lookup_var(var) {
                            Some(slot)
                                if matches!(slot.ty, IrTy::Vec(_)) =>
                            {
                                let dest = self.fresh_temp();
                                self.emit(IrInstr::AddrOf {
                                    dest,
                                    src: slot.temp,
                                });
                                (dest, None)
                            }
                            // `&mut Vec<T>` parameter: bt is
                            // already the place address.
                            _ => (bt, None),
                        }
                    }
                    Expr::Field { base: inner, name: fname } => {
                        let (loc, fty, root, _) =
                            self.field_loc(inner, fname)?;
                        match loc {
                            FieldLoc::Slot(t) => {
                                let dest = self.fresh_temp();
                                self.emit(IrInstr::AddrOf {
                                    dest,
                                    src: t,
                                });
                                (dest, None)
                            }
                            FieldLoc::Ptr { ptr, off } => {
                                let dest = self.fresh_temp();
                                let off_t = self.const_val(off);
                                self.emit(IrInstr::Bin {
                                    dest,
                                    op: IrBinOp::Add,
                                    lhs: ptr,
                                    rhs: off_t,
                                });
                                let _ = (fty, root);
                                (dest, None)
                            }
                        }
                    }
                    Expr::Unary {
                        op: UnOp::Deref,
                        expr,
                    } => {
                        let (pt, pty) = self.lower_expr(expr)?;
                        if matches!(pty, IrTy::Guard(_)) {
                            // Guard value sits at offset 8
                            // (see Vec push write-back).
                            let dest = self.fresh_temp();
                            let off_t = self.const_val(8);
                            self.emit(IrInstr::Bin {
                                dest,
                                op: IrBinOp::Sub,
                                lhs: pt,
                                rhs: off_t,
                            });
                            (dest, None)
                        } else {
                            (pt, None)
                        }
                    }
                    _ => {
                        // Temporary (or index place): sort a
                        // holder copy; the header does not
                        // move, so the place stays valid.
                        let holder = self.fresh_temp();
                        self.emit(IrInstr::Copy {
                            dest: holder,
                            src: bt,
                        });
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::AddrOf {
                            dest,
                            src: holder,
                        });
                        let drop_ty = if matches!(
                            base.as_ref(),
                            Expr::Index { .. }
                        ) {
                            None
                        } else {
                            Some((holder, bty.clone()))
                        };
                        (dest, drop_ty)
                    }
                };
                self.emit(IrInstr::Call {
                    dest: None,
                    name: helper.to_string(),
                    args: vec![addr],
                });
                if let Some((holder, hty)) = drop_after {
                    self.emit_drop_value(holder, &hty);
                }
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                return Ok((t, IrTy::Unit));
            }
            // v4.7: BufReader/BufWriter methods — call the io
            // prelude with `&mut` receiver place address.
            if matches!(
                name.as_str(),
                "read_line" | "read_bytes" | "write" | "write_line" | "flush"
            ) {
                let recv_name = match self.base_ir_ty(base)? {
                    Some(IrTy::Struct { name: n, .. }) => Some(n),
                    Some(IrTy::Ptr(inner)) => match *inner {
                        IrTy::Struct { name: n, .. } => Some(n),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(recv) = recv_name {
                    if recv == "BufReader" || recv == "BufWriter" {
                        let helper = match (recv.as_str(), name.as_str()) {
                            ("BufReader", "read_line") => {
                                "__ferra_buf_read_line"
                            }
                            ("BufReader", "read_bytes") => {
                                "__ferra_buf_read_bytes"
                            }
                            ("BufWriter", "write") => "__ferra_buf_write",
                            ("BufWriter", "write_line") => {
                                "__ferra_buf_write_line"
                            }
                            ("BufWriter", "flush") => "__ferra_buf_flush",
                            _ => {
                                return err(format!(
                                    "type `{recv}` has no method `{name}()` in codegen"
                                ))
                            }
                        };
                        let (bt, bty) = self.lower_expr(base)?;
                        let addr = match base.as_ref() {
                            Expr::Ident(var) => {
                                match self.lookup_var(var) {
                                    Some(slot)
                                        if matches!(
                                            slot.ty,
                                            IrTy::Struct { .. }
                                        ) =>
                                    {
                                        let dest = self.fresh_temp();
                                        self.emit(IrInstr::AddrOf {
                                            dest,
                                            src: slot.temp,
                                        });
                                        dest
                                    }
                                    _ => bt,
                                }
                            }
                            Expr::Field {
                                base: inner,
                                name: fname,
                            } => {
                                let (loc, _, _, _) =
                                    self.field_loc(inner, fname)?;
                                match loc {
                                    FieldLoc::Slot(t) => {
                                        let dest = self.fresh_temp();
                                        self.emit(IrInstr::AddrOf {
                                            dest,
                                            src: t,
                                        });
                                        dest
                                    }
                                    FieldLoc::Ptr { ptr, off } => {
                                        let dest = self.fresh_temp();
                                        let off_t = self.const_val(off);
                                        self.emit(IrInstr::Bin {
                                            dest,
                                            op: IrBinOp::Add,
                                            lhs: ptr,
                                            rhs: off_t,
                                        });
                                        dest
                                    }
                                }
                            }
                            Expr::Unary {
                                op: UnOp::Deref,
                                expr,
                            } => {
                                let (pt, _) = self.lower_expr(expr)?;
                                pt
                            }
                            _ => {
                                // Temporary struct: mutate a
                                // holder copy (first slot only
                                // is copied by lower_expr, so
                                // this only works for places;
                                // typecheck requires a mutable
                                // place, so temporaries are
                                // already rejected there).
                                let _ = bty;
                                bt
                            }
                        };
                        let mut call_args = vec![addr];
                        for a in args {
                            let (at, _) = self.lower_expr(a)?;
                            call_args.push(at);
                        }
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: helper.to_string(),
                            args: call_args,
                        });
                        let ok_ty = if recv == "BufReader" {
                            IrTy::String
                        } else {
                            IrTy::Unit
                        };
                        return Ok((
                            dest,
                            IrTy::Result(
                                Box::new(ok_ty),
                                Box::new(IrTy::String),
                            ),
                        ));
                    }
                }
            }
            // v4.11: `xs.collect()` — a fresh Vec with the
            // same elements (String elements cloned). The
            // adapters are eager and already return a Vec;
            // `collect()` is the explicit-copy form.
            if name == "collect" {
                if !args.is_empty() {
                    return err("`collect()` takes 0 arguments".to_string());
                }
                let (bt, bty) = self.lower_expr(base)?;
                let (vec, elem) = match &bty {
                    IrTy::Vec(e) => (bt, (**e).clone()),
                    IrTy::Ptr(inner) => match inner.as_ref() {
                        IrTy::Vec(e) => {
                            (self.load_vec_ptr(bt), (**e).clone())
                        }
                        _ => {
                            return err(format!(
                                "type `{bty}` has no method `collect()` in codegen"
                            ))
                        }
                    },
                    _ => {
                        return err(format!(
                            "type `{bty}` has no method `collect()` in codegen"
                        ))
                    }
                };
                let n = self.fresh_temp();
                self.emit(IrInstr::VecLen { dest: n, src: vec });
                let one = self.const_val(1);
                let i = self.const_val(0);
                let top = self.fresh_label();
                let done = self.fresh_label();
                let dest = self.fresh_temp();
                self.emit(IrInstr::VecNew { dest });
                self.emit(IrInstr::Label(top));
                let cond = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest: cond,
                    op: IrBinOp::Lt,
                    lhs: i,
                    rhs: n,
                });
                self.emit(IrInstr::JumpIfNot { cond, label: done });
                let raw = self.map_vec_elem(vec, i);
                let pushed = if elem == IrTy::String {
                    let cloned = self.fresh_temp();
                    self.emit(IrInstr::StrFrom {
                        dest: cloned,
                        src: raw,
                    });
                    cloned
                } else {
                    raw
                };
                self.emit(IrInstr::VecPush {
                    vec: dest,
                    elem: pushed,
                });
                let i_next = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest: i_next,
                    op: IrBinOp::Add,
                    lhs: i,
                    rhs: one,
                });
                self.emit(IrInstr::Copy { dest: i, src: i_next });
                self.emit(IrInstr::Jump { label: top });
                self.emit(IrInstr::Label(done));
                return Ok((dest, IrTy::Vec(Box::new(elem))));
            }
            // v4.7: iterator adapters map/filter/fold; v4.11:
            // the callable may be a bare function name, a
            // closure literal, or a closure value. Source Vec
            // is borrowed; String elements are cloned into
            // the callable.
            if matches!(name.as_str(), "map" | "filter" | "fold") {
                let (bt, bty) = self.lower_expr(base)?;
                let (vec, elem) = match &bty {
                    IrTy::Vec(e) => (bt, (**e).clone()),
                    IrTy::Ptr(inner) => match inner.as_ref() {
                        IrTy::Vec(e) => {
                            (self.load_vec_ptr(bt), (**e).clone())
                        }
                        _ => {
                            return err(format!(
                                "type `{bty}` has no method `{name}()` in codegen"
                            ))
                        }
                    },
                    _ => {
                        return err(format!(
                            "type `{bty}` has no method `{name}()` in codegen"
                        ))
                    }
                };
                let (init, farg) = if name == "fold" {
                    if args.len() != 2 {
                        return err(
                            "`fold()` takes 2 arguments".to_string(),
                        );
                    }
                    let (it, ity) =
                        self.lower_expr_ctx(&args[0], UseCtx::Move)?;
                    (Some((it, ity)), &args[1])
                } else {
                    if args.len() != 1 {
                        return err(format!(
                            "`{name}()` takes 1 argument"
                        ));
                    }
                    (None, &args[0])
                };
                let (callable, ret_ty) =
                    self.lower_callable(farg, name)?;
                let n = self.fresh_temp();
                self.emit(IrInstr::VecLen { dest: n, src: vec });
                let one = self.const_val(1);
                let i = self.const_val(0);
                let top = self.fresh_label();
                let done = self.fresh_label();
                let next = self.fresh_label();
                let dest = self.fresh_temp();
                if name != "fold" {
                    self.emit(IrInstr::VecNew { dest });
                }
                let acc = init.as_ref().map(|(t, _)| *t);
                self.emit(IrInstr::Label(top));
                let cond = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest: cond,
                    op: IrBinOp::Lt,
                    lhs: i,
                    rhs: n,
                });
                self.emit(IrInstr::JumpIfNot { cond, label: done });
                let raw = self.map_vec_elem(vec, i);
                let elem_arg = if elem == IrTy::String {
                    let cloned = self.fresh_temp();
                    self.emit(IrInstr::StrFrom {
                        dest: cloned,
                        src: raw,
                    });
                    cloned
                } else {
                    raw
                };
                if name == "map" {
                    let mapped = self.fresh_temp();
                    self.emit_callable_call(
                        mapped,
                        &callable,
                        vec![elem_arg],
                    );
                    self.emit(IrInstr::VecPush {
                        vec: dest,
                        elem: mapped,
                    });
                } else if name == "filter" {
                    let keep = self.fresh_temp();
                    self.emit_callable_call(
                        keep,
                        &callable,
                        vec![elem_arg],
                    );
                    self.emit(IrInstr::JumpIfNot {
                        cond: keep,
                        label: next,
                    });
                    let raw2 = self.map_vec_elem(vec, i);
                    let pushed = if elem == IrTy::String {
                        let cloned = self.fresh_temp();
                        self.emit(IrInstr::StrFrom {
                            dest: cloned,
                            src: raw2,
                        });
                        cloned
                    } else {
                        raw2
                    };
                    self.emit(IrInstr::VecPush {
                        vec: dest,
                        elem: pushed,
                    });
                } else {
                    let acc_t = acc.unwrap();
                    let new_acc = self.fresh_temp();
                    self.emit_callable_call(
                        new_acc,
                        &callable,
                        vec![acc_t, elem_arg],
                    );
                    self.emit(IrInstr::Copy {
                        dest: acc_t,
                        src: new_acc,
                    });
                }
                self.emit(IrInstr::Label(next));
                let i_next = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest: i_next,
                    op: IrBinOp::Add,
                    lhs: i,
                    rhs: one,
                });
                self.emit(IrInstr::Copy { dest: i, src: i_next });
                self.emit(IrInstr::Jump { label: top });
                self.emit(IrInstr::Label(done));
                // v4.11: drop a closure-literal environment
                // the adapter created.
                self.drop_callable(&callable);
                if name == "fold" {
                    let (at, aty) = init.unwrap();
                    return Ok((at, aty));
                }
                let out_elem = if name == "map" {
                    ret_ty
                } else {
                    elem
                };
                return Ok((dest, IrTy::Vec(Box::new(out_elem))));
            }
            // B0c (G-10): `HashMap` methods. The base is a map value
            // or a `&HashMap` / `&mut HashMap` (a free function
            // taking one, or a `&mut self` receiver) — either way
            // the header box is mutated through its pointer, never
            // moved, so a reference base needs only a load first.
            // A non-map base (e.g. a `String` for `.contains()`)
            // falls through to the string methods below.
            if matches!(name.as_str(), "insert" | "get" | "contains" | "remove") {
                let (bt, bty) = self.lower_expr(base)?;
                let map_and_val: Option<(Temp, IrTy)> = match &bty {
                    IrTy::Map(v) => Some((bt, (**v).clone())),
                    IrTy::Ptr(inner) => match inner.as_ref() {
                        IrTy::Map(v) => Some((self.load_vec_ptr(bt), (**v).clone())),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some((map, val_ty)) = map_and_val {
                if name == "insert" {
                    if args.len() != 2 {
                        return err(format!(
                            "`insert` takes 2 arguments, got {}",
                            args.len()
                        ));
                    }
                    let (kt, kty) = self.lower_expr_ctx(&args[0], UseCtx::Move)?;
                    if !matches!(kty, IrTy::Str | IrTy::String) {
                        return err(format!(
                            "`insert` expects a `String` or `&str` key, found `{kty}`"
                        ));
                    }
                    // v4.11: the value type is the expected
                    // type, so `m.insert(k, double)` coerces
                    // the bare function name.
                    let val_expected = val_ty.clone();
                    let (vt, vty) = self.with_expected(
                        Some(val_expected),
                        |s| s.lower_expr_ctx(&args[1], UseCtx::Move),
                    )?;
                    if vty != val_ty {
                        return err(format!(
                            "`insert` argument has wrong type: expected `{val_ty}`, found `{vty}`"
                        ));
                    }
                    self.map_insert(map, kt, &kty, vt, &val_ty);
                    let t = self.fresh_temp();
                    self.emit(IrInstr::Const { dest: t, val: 0 });
                    return Ok((t, IrTy::Unit));
                }
                if args.len() != 1 {
                    return err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (kt, kty) = self.lower_expr(&args[0])?;
                if !matches!(kty, IrTy::Str | IrTy::String) {
                    return err(format!(
                        "`{name}` expects a `String` or `&str` key, found `{kty}`"
                    ));
                }
                if name == "get" {
                    return Ok(self.map_get(map, kt, &val_ty));
                }
                if name == "contains" {
                    let h = self.map_hash(kt);
                    let (found, _) = self.map_find(map, kt, h);
                    return Ok((found, IrTy::Bool));
                }
                // `remove`
                let removed = self.map_remove(map, kt, &val_ty);
                return Ok((removed, IrTy::Bool));
                }
            }
            // v4.10 stdlib batch (docs/design/V4.10.md): Vec
            // pop/insert/remove/swap_remove/truncate/clear/
            // reserve/capacity/sort_by, String reserve/capacity/
            // push_byte. insert/remove reach here only for Vec
            // bases (HashMap handled above).
            if matches!(
                name.as_str(),
                "pop" | "insert" | "remove" | "swap_remove"
                    | "truncate" | "clear" | "reserve" | "capacity"
                    | "push_byte" | "sort_by"
            ) {
                let (bt, bty) = self.lower_expr(base)?;
                let is_place = matches!(
                    base.as_ref(),
                    Expr::Ident(_)
                        | Expr::Field { .. }
                        | Expr::Index { .. }
                        | Expr::Unary {
                            op: UnOp::Deref,
                            ..
                        }
                );
                // String capacity/reserve/push_byte.
                if bty == IrTy::String
                    || matches!(&bty, IrTy::Ptr(inner)
                        if **inner == IrTy::String)
                {
                    match name.as_str() {
                        "capacity" if args.is_empty() => {
                            let dest = self.call_runtime(
                                "ferra_str_capacity",
                                vec![bt],
                            );
                            if bty == IrTy::String && !is_place {
                                self.emit_drop_value(bt, &IrTy::String);
                            }
                            return Ok((dest, IrTy::Int));
                        }
                        "reserve" | "push_byte" if args.len() == 1 => {
                            if bty != IrTy::String {
                                return err(format!(
                                    "type `{bty}` has no method `{name}()` in codegen"
                                ));
                            }
                            let (at, _) = self.lower_expr(&args[0])?;
                            let helper = if name == "reserve" {
                                "ferra_str_reserve"
                            } else {
                                "ferra_str_append_byte"
                            };
                            let new =
                                self.call_runtime(helper, vec![bt, at]);
                            self.write_back_moved(
                                base,
                                new,
                                &IrTy::String,
                            )?;
                            let t = self.fresh_temp();
                            self.emit(IrInstr::Const { dest: t, val: 0 });
                            return Ok((t, IrTy::Unit));
                        }
                        _ => {
                            return err(format!(
                                "type `{bty}` has no method `{name}()` in codegen"
                            ));
                        }
                    }
                }
                // Vec base, possibly behind &mut.
                let (vec, elem, ptr_base) = match &bty {
                    IrTy::Vec(elem) => (bt, (**elem).clone(), None),
                    IrTy::Ptr(inner) => match inner.as_ref() {
                        IrTy::Vec(elem) => (
                            self.load_vec_ptr(bt),
                            (**elem).clone(),
                            Some(bt),
                        ),
                        _ => {
                            return err(format!(
                                "type `{bty}` has no method `{name}()` in codegen"
                            ));
                        }
                    },
                    _ => {
                        return err(format!(
                            "type `{bty}` has no method `{name}()` in codegen"
                        ));
                    }
                };
                let vec_ty = IrTy::Vec(Box::new(elem.clone()));
                let unit = |s: &mut Self| {
                    let t = s.fresh_temp();
                    s.emit(IrInstr::Const { dest: t, val: 0 });
                    (t, IrTy::Unit)
                };
                match name.as_str() {
                    "capacity" if args.is_empty() => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::LoadOff {
                            dest,
                            base: vec,
                            offset: 8,
                        });
                        if ptr_base.is_none() && !is_place {
                            self.emit_drop_value(vec, &vec_ty);
                        }
                        return Ok((dest, IrTy::Int));
                    }
                    "pop" if args.is_empty() => {
                        let dest =
                            self.call_runtime("ferra_vec_pop", vec![vec]);
                        if ptr_base.is_none() && !is_place {
                            self.emit_drop_value(vec, &vec_ty);
                        }
                        // v4.11: the runtime returns
                        // `Option<box>`; reshape to the
                        // `Option<(String, V)>` multi-slot layout
                        // `[tag][field0][field1]`, freeing both
                        // box shells.
                        if let Some(fields) = Self::tuple_fields(&elem) {
                            let tag = self.fresh_temp();
                            self.emit(IrInstr::EnumTag {
                                dest: tag,
                                src: dest,
                            });
                            let result = self.fresh_temp();
                            let some_label = self.fresh_label();
                            let done_label = self.fresh_label();
                            self.emit(IrInstr::JumpIf {
                                cond: tag,
                                label: some_label,
                            });
                            let zero_payloads: Vec<Temp> = fields
                                .iter()
                                .map(|_| self.const_val(0))
                                .collect();
                            self.emit(IrInstr::EnumNewMulti {
                                dest: result,
                                tag: 0,
                                payloads: zero_payloads,
                            });
                            self.emit(IrInstr::Jump {
                                label: done_label,
                            });
                            self.emit(IrInstr::Label(some_label));
                            let boxed = self.fresh_temp();
                            self.emit(IrInstr::EnumPayload {
                                dest: boxed,
                                src: dest,
                            });
                            let base = self.unbox_tuple_value(
                                boxed, &fields, false,
                            );
                            let offsets = field_offsets(&fields);
                            let payloads: Vec<Temp> = offsets
                                .iter()
                                .map(|o| base + *o as u32)
                                .collect();
                            self.emit(IrInstr::EnumNewMulti {
                                dest: result,
                                tag: 1,
                                payloads,
                            });
                            self.emit(IrInstr::Drop {
                                src: boxed,
                                kind: DropKind::Enum,
                            });
                            self.emit(IrInstr::Label(done_label));
                            self.emit(IrInstr::Drop {
                                src: dest,
                                kind: DropKind::Enum,
                            });
                            return Ok((
                                result,
                                IrTy::Option(Box::new(elem)),
                            ));
                        }
                        return Ok((
                            dest,
                            IrTy::Option(Box::new(elem)),
                        ));
                    }
                    "remove" | "swap_remove" if args.len() == 1 => {
                        let (it, _) = self.lower_expr(&args[0])?;
                        let helper = if name == "remove" {
                            "ferra_vec_remove"
                        } else {
                            "ferra_vec_swap_remove"
                        };
                        let dest =
                            self.call_runtime(helper, vec![vec, it]);
                        if ptr_base.is_none() && !is_place {
                            self.emit_drop_value(vec, &vec_ty);
                        }
                        // v4.11: unbox the removed tuple (fields
                        // move out; free the box shell).
                        if let Some(fields) = Self::tuple_fields(&elem) {
                            let base = self.unbox_tuple_value(
                                dest, &fields, false,
                            );
                            self.emit(IrInstr::Drop {
                                src: dest,
                                kind: DropKind::Enum,
                            });
                            return Ok((base, elem));
                        }
                        return Ok((dest, elem));
                    }
                    "truncate" | "clear" => {
                        let nt = if name == "clear" {
                            if !args.is_empty() {
                                return err(
                                    "`clear` takes 0 arguments".to_string(),
                                );
                            }
                            self.const_val(0)
                        } else {
                            if args.len() != 1 {
                                return err(
                                    "`truncate` takes 1 argument"
                                        .to_string(),
                                );
                            }
                            self.lower_expr(&args[0])?.0
                        };
                        // v4.11: drop boxed tuple elements in
                        // the truncated tail first (the runtime
                        // helper only knows String elements).
                        if let Some(fields) = Self::tuple_fields(&elem) {
                            self.drop_vec_tuple_elems(
                                vec,
                                &fields,
                                Some(nt),
                            );
                        }
                        let kind = self.const_val(
                            if elem == IrTy::String { 1 } else { 0 },
                        );
                        self.call_runtime(
                            "ferra_vec_truncate",
                            vec![vec, nt, kind],
                        );
                        if ptr_base.is_none() && !is_place {
                            self.emit_drop_value(vec, &vec_ty);
                        }
                        return Ok(unit(self));
                    }
                    "insert" if args.len() == 2 => {
                        let (it, _) = self.lower_expr(&args[0])?;
                        let (at, _) =
                            self.lower_expr_ctx(&args[1], UseCtx::Move)?;
                        let at = match Self::tuple_fields(&elem) {
                            Some(fields) => {
                                self.box_tuple_value(at, &fields)
                            }
                            None => at,
                        };
                        let new = self.call_runtime(
                            "ferra_vec_insert",
                            vec![vec, it, at],
                        );
                        if let Some(ptr) = ptr_base {
                            self.emit(IrInstr::Store {
                                addr: ptr,
                                src: new,
                            });
                        } else {
                            self.write_back_moved(base, new, &vec_ty)?;
                        }
                        return Ok(unit(self));
                    }
                    "reserve" if args.len() == 1 => {
                        let (at, _) = self.lower_expr(&args[0])?;
                        let new = self.call_runtime(
                            "ferra_vec_reserve",
                            vec![vec, at],
                        );
                        if let Some(ptr) = ptr_base {
                            self.emit(IrInstr::Store {
                                addr: ptr,
                                src: new,
                            });
                        } else {
                            self.write_back_moved(base, new, &vec_ty)?;
                        }
                        return Ok(unit(self));
                    }
                    "sort_by" if args.len() == 1 => {
                        if Self::tuple_fields(&elem).is_some() {
                            return err(format!(
                                "`sort_by()` is not supported for `Vec<{elem}>` (tuple elements are boxed; compare via `entries()[i].0` in a manual sort)"
                            ));
                        }
                        // v4.11: bare function, closure literal,
                        // or closure value.
                        let (callable, _) =
                            self.lower_callable(&args[0], "sort_by")?;
                        self.lower_sort_by(vec, &callable, &elem);
                        self.drop_callable(&callable);
                        if ptr_base.is_none() && !is_place {
                            self.emit_drop_value(vec, &vec_ty);
                        }
                        return Ok(unit(self));
                    }
                    _ => {
                        return err(format!(
                            "type `{bty}` has no method `{name}()` with {} argument(s) in codegen",
                            args.len()
                        ));
                    }
                }
            }
            // B0b: `s.push_str(x)` appends `&str`/`String` `x` to a
            // `String` in place — concatenate and store back (which
            // drops the old buffer). A temporary base (not a place)
            // is concatenated and then dropped, like `Vec::push`.
            if name == "push_str" {
                if args.len() != 1 {
                    return err(format!(
                        "`push_str` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (bt, bty) = self.lower_expr(base)?;
                match bty {
                    IrTy::String => {
                        let (at, _) = self.lower_expr(&args[0])?;
                        let new = self
                            .call_runtime("ferra_str_append", vec![bt, at]);
                        self.write_back_moved(base, new, &IrTy::String)?;
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Const { dest: t, val: 0 });
                        return Ok((t, IrTy::Unit));
                    }
                    _ => {
                        return err(format!(
                            "type `{bty}` has no method `push_str()` in codegen v0.1 (only `String` does)"
                        ))
                    }
                }
            }
            // B0b: read-only `String`/`&str` methods. The base is
            // only borrowed.
            if name == "is_empty" && args.is_empty() {
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Str | IrTy::String => {
                        let len = self.fresh_temp();
                        self.emit(IrInstr::StrLen { dest: len, src: bt });
                        let zero = self.const_val(0);
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Bin {
                            dest: t,
                            op: IrBinOp::Eq,
                            lhs: len,
                            rhs: zero,
                        });
                        Ok((t, IrTy::Bool))
                    }
                    IrTy::Ptr(inner)
                        if matches!(inner.as_ref(), IrTy::String) =>
                    {
                        let len = self.fresh_temp();
                        self.emit(IrInstr::StrLen { dest: len, src: bt });
                        let zero = self.const_val(0);
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Bin {
                            dest: t,
                            op: IrBinOp::Eq,
                            lhs: len,
                            rhs: zero,
                        });
                        Ok((t, IrTy::Bool))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `is_empty()` in codegen v0.1"
                    )),
                };
            }
            if matches!(name.as_str(), "starts_with" | "ends_with") {
                if args.len() != 1 {
                    return err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (bt, bty) = self.lower_str_base(base)?;
                return match bty {
                    IrTy::Str | IrTy::String => {
                        let (at, _) = self.lower_expr(&args[0])?;
                        self.lower_str_affix(bt, at, name == "ends_with")
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `{name}()` in codegen v0.1"
                    )),
                }
            } else if name == "contains" {
                if args.len() != 1 {
                    return err(format!(
                        "`contains` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (bt, bty) = self.lower_str_base(base)?;
                return match bty {
                    IrTy::Str | IrTy::String => {
                        let (at, _) = self.lower_expr(&args[0])?;
                        let t = self.call_runtime(
                            "ferra_str_contains",
                            vec![bt, at],
                        );
                        Ok((t, IrTy::Bool))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `contains()` in codegen v0.1"
                    )),
                }
            } else if name == "find" {
                if args.len() != 1 {
                    return err(format!(
                        "`find` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (bt, bty) = self.lower_str_base(base)?;
                return match bty {
                    IrTy::Str | IrTy::String => {
                        let (at, _) = self.lower_expr(&args[0])?;
                        let t =
                            self.call_runtime("ferra_str_find", vec![bt, at]);
                        Ok((t, IrTy::Int))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `find()` in codegen v0.1"
                    )),
                }
            } else if matches!(name.as_str(), "trim" | "trim_start" | "trim_end")
                && args.is_empty()
            {
                let (bt, bty) = self.lower_str_base(base)?;
                return match bty {
                    IrTy::Str | IrTy::String => self.lower_str_trim(
                        bt,
                        name == "trim" || name == "trim_start",
                        name == "trim" || name == "trim_end",
                    ),
                    _ => err(format!(
                        "type `{bty}` has no method `{name}()` in codegen v0.1"
                    )),
                }
            } else if name == "split" {
                if args.len() != 1 {
                    return err(format!(
                        "`split` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (bt, bty) = self.lower_str_base(base)?;
                return match bty {
                    IrTy::Str | IrTy::String => {
                        let (at, _) = self.lower_expr(&args[0])?;
                        self.lower_str_split(bt, at)
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `split()` in codegen v0.1"
                    )),
                }
            } else if matches!(name.as_str(), "to_lowercase" | "to_uppercase")
                && args.is_empty()
            {
                // v1.1 (DOGFOOD item 3): ASCII case conversion, via
                // a runtime helper (non-ASCII bytes pass through).
                let (bt, bty) = self.lower_str_base(base)?;
                return match bty {
                    IrTy::Str | IrTy::String => {
                        let helper = if name == "to_lowercase" {
                            "ferra_str_lower"
                        } else {
                            "ferra_str_upper"
                        };
                        let t = self.call_runtime(helper, vec![bt]);
                        Ok((t, IrTy::String))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `{name}()` in codegen v0.1"
                    )),
                };
            } else if matches!(
                name.as_str(),
                "to_ascii_lowercase" | "to_ascii_uppercase"
            ) && args.is_empty()
            {
                // v1.1 (DOGFOOD item 3): ASCII case mapping on a
                // `char` (an `IrTy::Int` code point here).
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Int => {
                        let helper = if name == "to_ascii_lowercase" {
                            "ferra_char_lower"
                        } else {
                            "ferra_char_upper"
                        };
                        let t = self.call_runtime(helper, vec![bt]);
                        Ok((t, IrTy::Int))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `{name}()` in codegen v0.1"
                    )),
                };
            } else if name == "clone" && args.is_empty() {
                // v1.1 (DOGFOOD item 9): `.clone()` on a `String`
                // / `&str` is a heap copy — the same `StrFrom` as
                // `.to_string()` on a string.
                // v1.3: `.clone()` on a `Sender<T>` makes a second
                // sender on the same channel
                // (`ferra_channel_clone_sender`).
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Sender(inner) => {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(t),
                            name: "ferra_channel_clone_sender".to_string(),
                            args: vec![bt],
                        });
                        Ok((t, IrTy::Sender(inner)))
                    }
                    IrTy::Str | IrTy::String => {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::StrFrom { dest: t, src: bt });
                        Ok((t, IrTy::String))
                    }
                    IrTy::Ptr(inner)
                        if matches!(inner.as_ref(), IrTy::String) =>
                    {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::StrFrom { dest: t, src: bt });
                        Ok((t, IrTy::String))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `clone()` in codegen v0.1"
                    )),
                };
            } else if name == "lines" && args.is_empty() {
                // v1.1 (DOGFOOD item 8): like `split("\n")`, but a
                // trailing newline yields no trailing empty line,
                // and a trailing `\r` is stripped from each line.
                let (bt, bty) = self.lower_str_base(base)?;
                return match bty {
                    IrTy::Str | IrTy::String => self.lower_str_lines(bt),
                    _ => err(format!(
                        "type `{bty}` has no method `lines()` in codegen v0.1"
                    )),
                };
            } else if name == "to_string" && args.is_empty() {
                // A `char` *literal* receiver converts to the
                // character itself; a `char` variable is `IrTy::Int`
                // here, so it converts as its numeric code (like
                // `println!` — see `lower_format`).
                if let Expr::Char(c) = base.as_ref() {
                    let code = self.const_val(*c as i64);
                    let t = self.call_runtime(
                        "ferra_string_from_char",
                        vec![code],
                    );
                    return Ok((t, IrTy::String));
                }
                let (bt, bty) = self.lower_expr(base)?;
                return match bty {
                    IrTy::Int => {
                        let t = self.call_runtime(
                            "ferra_int_to_string",
                            vec![bt],
                        );
                        Ok((t, IrTy::String))
                    }
                    IrTy::Bool => {
                        let t = self.call_runtime(
                            "ferra_bool_to_string",
                            vec![bt],
                        );
                        Ok((t, IrTy::String))
                    }
                    // v1.1 (floats): convert via the prelude.
                    IrTy::Float => {
                        let t = self.float_to_string(bt);
                        Ok((t, IrTy::String))
                    }
                    IrTy::Str | IrTy::String => {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::StrFrom { dest: t, src: bt });
                        Ok((t, IrTy::String))
                    }
                    IrTy::Ptr(inner)
                        if matches!(inner.as_ref(), IrTy::String) =>
                    {
                        let t = self.fresh_temp();
                        self.emit(IrInstr::StrFrom { dest: t, src: bt });
                        Ok((t, IrTy::String))
                    }
                    // v1.1: `.to_string()` on a reference to a
                    // scalar (`self.to_string()` in a `&self`
                    // method on `i32`/`bool`/`f64`) — load through
                    // the pointer, then convert the value. (The
                    // type checker already strips references for
                    // `to_string`, so without this the IR rejected
                    // it.)
                    IrTy::Ptr(inner)
                        if matches!(
                            inner.as_ref(),
                            IrTy::Int | IrTy::Bool | IrTy::Float
                        ) =>
                    {
                        let val = self.fresh_temp();
                        self.emit(IrInstr::Load {
                            dest: val,
                            addr: bt,
                        });
                        let t = match inner.as_ref() {
                            IrTy::Int => self.call_runtime(
                                "ferra_int_to_string",
                                vec![val],
                            ),
                            IrTy::Bool => self.call_runtime(
                                "ferra_bool_to_string",
                                vec![val],
                            ),
                            IrTy::Float => self.float_to_string(val),
                            _ => unreachable!(),
                        };
                        Ok((t, IrTy::String))
                    }
                    _ => err(format!(
                        "type `{bty}` has no method `to_string()` in codegen v0.1"
                    )),
                };
            }
            // v1.1 (real traits): a field call that is none of the
            // builtins above may be a trait method call — resolved
            // by receiver type against the trait declarations and
            // impls. If no trait provides the method, fall through
            // to the usual "no method" error below.
            if let Some(result) = self.try_lower_trait_call(base, name, args)? {
                return Ok(result);
            }
            return err(format!(
                "no method `{name}` for this type in codegen v0.1 (only `.len()` on arrays, strings, Vecs and slices, `.push()` on Vecs, `.push_str()`/`.push()` on `String`, and the `String` methods `.is_empty()`, `.starts_with()`, `.ends_with()`, `.contains()`, `.find()`, `.trim()`/`.trim_start()`/`.trim_end()`, `.split()`, `.to_string()`, and methods defined in `impl` blocks on i32, bool, String, Vec<T> and Box<T>)"
            ));
        }
        let Expr::Ident(name) = callee else {
            return err(format!(
                "calling a non-function expression is {NOT_SUPPORTED}"
            ));
        };
        match name.as_str() {
            "println!" => {
                self.lower_print(args, false, false)?;
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            "print!" => {
                self.lower_print(args, true, false)?;
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            // v1.1 (DOGFOOD item 5): `eprintln!` / `eprint!` — the
            // stderr twins of `println!` / `print!`.
            "eprintln!" => {
                self.lower_print(args, false, true)?;
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            "eprint!" => {
                self.lower_print(args, true, true)?;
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
            // v4.5 (docs/design/V4.5.md §5): assert macros.
            "assert!" => {
                self.lower_assert(args)?;
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
            "assert_eq!" => {
                self.lower_assert_eq(args)?;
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
                // (`vec![String::from("a")]` is a `Vec<String>`);
                // v1.1 adds `f64`/`f32` elements.
                let dest = self.fresh_temp();
                self.emit(IrInstr::VecNew { dest });
                // v4.11: the expected element type (from a
                // `let` annotation etc.) flows into the
                // elements, so `let fs: Vec<fn(i64) -> i64> =
                // vec![double, |x| x + 1];` coerces/infers.
                let mut elem_ty: Option<IrTy> = match &self.expected {
                    Some(IrTy::Vec(e)) => Some((**e).clone()),
                    _ => None,
                };
                for arg in args {
                    let expected = elem_ty.clone();
                    let (t, ty) = self.with_expected(expected, |s| {
                        s.lower_expr_ctx(arg, UseCtx::Move)
                    })?;
                    match &ty {
                        IrTy::Int | IrTy::Bool | IrTy::String | IrTy::Float => {}
                        // v4.11: closure elements.
                        IrTy::Fn(_, _) => {}
                        // v4.11: tuple elements, boxed per element.
                        IrTy::Tuple(fields)
                            if fields.len() >= 2
                                && fields.iter().all(|f| {
                                    matches!(
                                        f,
                                        IrTy::Int
                                            | IrTy::Bool
                                            | IrTy::String
                                            | IrTy::Float
                                    )
                                }) => {}
                        _ => {
                            return err(format!(
                                "`vec!` element type `{ty}` is {NOT_SUPPORTED} (Phase 7 supports `vec!` of `i32`/`bool`/`String` only; v1.1 adds `f64`/`f32`; v4.11 adds tuple elements with single-slot fields)"
                            ))
                        }
                    }
                    match &elem_ty {
                        None => elem_ty = Some(ty.clone()),
                        Some(prev) if *prev != ty => {
                            return err(
                                "`vec!` elements must all have the same type".to_string(),
                            )
                        }
                        _ => {}
                    }
                    let t = match Self::tuple_fields(&ty) {
                        Some(fields) => self.box_tuple_value(t, &fields),
                        None => t,
                    };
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
                // The expected `Vec<T>` (a struct field, argument,
                // return type) gives the element type.
                let ety = match &self.expected {
                    Some(IrTy::Vec(e)) => (**e).clone(),
                    _ => IrTy::Int,
                };
                Ok((dest, IrTy::Vec(Box::new(ety))))
            }
            // B0c (G-10): `HashMap::new()` — the value type comes
            // from the expected type when there is one (a `let`
            // annotation, a parameter or a return type) and
            // defaults to `i32`, like `Vec::new`; a `let`
            // annotation overrides it (see Stmt::Let).
            "HashMap::new" => {
                if !args.is_empty() {
                    return err(format!(
                        "`HashMap::new` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let val_ty = match &self.expected {
                    Some(IrTy::Map(v)) => (**v).clone(),
                    _ => IrTy::Int,
                };
                Ok(self.map_new(&val_ty))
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
            // v4.10: `String::new()` / `String::with_capacity(n)`.
            "String::new" => {
                if !args.is_empty() {
                    return err("`String::new` takes 0 arguments".to_string());
                }
                let zero = self.const_val(0);
                let dest = self.call_runtime(
                    "ferra_string_with_capacity",
                    vec![zero],
                );
                Ok((dest, IrTy::String))
            }
            "String::with_capacity" => {
                if args.len() != 1 {
                    return err(
                        "`String::with_capacity` takes 1 argument".to_string(),
                    );
                }
                let (t, ty) = self.lower_expr(&args[0])?;
                if ty != IrTy::Int {
                    return err(format!(
                        "`String::with_capacity` expects `i32`, found `{ty}`"
                    ));
                }
                let dest = self
                    .call_runtime("ferra_string_with_capacity", vec![t]);
                Ok((dest, IrTy::String))
            }
            // `std::net` (docs/design/NET.md §1.7): `String::from_utf8`
            // moves a `Vec<u8>` in; `ferra_string_from_utf8`
            // validates it and repacks it into a `String`
            // (or `Err("invalid utf-8")`).
            "String::from_utf8" => {
                if args.len() != 1 {
                    return err(
                        "`String::from_utf8` takes 1 argument".to_string()
                    );
                }
                let (t, ty) =
                    self.lower_expr_ctx(&args[0], UseCtx::Move)?;
                match ty {
                    IrTy::Vec(inner) if *inner == IrTy::Int => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_string_from_utf8".to_string(),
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
                        "`String::from_utf8` expects `Vec<u8>`, found `{ty}`"
                    )),
                }
            }
            // v3.1.0: `Box::from_raw(p)` is a no-op type change
            // (the pointer temp becomes the box temp).
            "Box::from_raw" => {
                if args.len() != 1 {
                    return err("`Box::from_raw` takes 1 argument".to_string());
                }
                let (t, ty) = self.lower_expr(&args[0])?;
                match ty {
                    IrTy::RawPtr { inner, .. } => {
                        Ok((t, IrTy::Box(inner)))
                    }
                    _ => err(format!(
                        "`Box::from_raw` expects a `*mut T`, found `{ty}`"
                    )),
                }
            }
            // v3.1.0: `ferra_boot_info()` reads the saved boot-info
            // pointer (freestanding only; the type checker rejects
            // it in hosted mode).
            "ferra_boot_info" => {
                if !args.is_empty() {
                    return err(
                        "`ferra_boot_info` takes 0 arguments".to_string(),
                    );
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_boot_info".to_string(),
                    args: vec![],
                });
                Ok((dest, IrTy::Int))
            }
            "Box::new" => {
                if args.len() != 1 {
                    return err("`Box::new` takes 1 argument".to_string());
                }
                // The argument moves into the box. v4.11: the
                // expected inner type flows in, so
                // `Box::new(|x| x + 1)` / `Box::new(double)`
                // infer/coerce against `Box<fn(...) -> ...>`.
                let inner_expected = match &self.expected {
                    Some(IrTy::Box(t)) => Some((**t).clone()),
                    _ => None,
                };
                let (t, ty) = self.with_expected(inner_expected, |s| {
                    s.lower_expr_ctx(&args[0], UseCtx::Move)
                })?;
                match ty {
                    IrTy::Int | IrTy::Bool | IrTy::Fn(_, _) => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::BoxNew { dest, src: t });
                        Ok((dest, IrTy::Box(Box::new(ty))))
                    }
                    _ => err(format!(
                        "`Box::new` with a value of type `{ty}` is {NOT_SUPPORTED} (Phase 5a supports `Box<i32>` and `Box<bool>` only)"
                    )),
                }
            }
            // v1.2: `Mutex::new(v)` moves `v` into a mutex box
            // `[lock:8][value:8]` via `ferra_mutex_new`. The
            // protected type comes from the expected type when
            // there is one (a `let` annotation, a parameter or a
            // return type) and is inferred from `v` otherwise.
            "Mutex::new" => {
                if args.len() != 1 {
                    return err("`Mutex::new` takes 1 argument".to_string());
                }
                let inner_expected = match &self.expected {
                    Some(IrTy::Mutex(t)) => Some((**t).clone()),
                    _ => None,
                };
                let (t, ty) = self.with_expected(inner_expected, |s| {
                    s.lower_expr_ctx(&args[0], UseCtx::Move)
                })?;
                match ty {
                    IrTy::Int | IrTy::Bool | IrTy::String | IrTy::Float => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_mutex_new".to_string(),
                            args: vec![t],
                        });
                        Ok((dest, IrTy::Mutex(Box::new(ty))))
                    }
                    _ => err(format!(
                        "`Mutex::new` with a value of type `{ty}` is {NOT_SUPPORTED} (v1.2 supports integer, `bool`, `String` and `f32`/`f64` mutex values only)"
                    )),
                }
            }
            // v1.3: `std::sync::mpsc::channel(cap)` — one
            // `ferra_channel_new` call, then the 2-slot tuple
            // `(Sender<T>, Receiver<T>)` with BOTH slots holding
            // the same box pointer (slot 0 = the `Sender`, slot 1
            // = the `Receiver`). The sender count starts at 1 and
            // `closed` at 0. `T` comes from the expected type
            // (the annotation / call context, else `i32`); the
            // type checker already validated it.
            "std::sync::mpsc::channel" => {
                if args.len() != 1 {
                    return err(
                        "`std::sync::mpsc::channel` takes 1 argument"
                            .to_string(),
                    );
                }
                let inner_expected = match &self.expected {
                    Some(IrTy::Tuple(elems)) if elems.len() == 2 => {
                        match &elems[0] {
                            IrTy::Sender(t) => Some((**t).clone()),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let (ct, _) = self.lower_expr(&args[0])?;
                let boxed = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(boxed),
                    name: "ferra_channel_new".to_string(),
                    args: vec![ct],
                });
                let inner = inner_expected.unwrap_or(IrTy::Int);
                let tuple_ty = IrTy::Tuple(vec![
                    IrTy::Sender(Box::new(inner.clone())),
                    IrTy::Receiver(Box::new(inner)),
                ]);
                let base = self.alloc_for_ty(&tuple_ty);
                self.emit(IrInstr::Copy {
                    dest: base,
                    src: boxed,
                });
                self.emit(IrInstr::Copy {
                    dest: base + 1,
                    src: boxed,
                });
                Ok((base, tuple_ty))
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
                // A tuple/struct payload's slot count, taken
                // before `aty` moves into `full_ty` below.
                let tuple_len = match &aty {
                    IrTy::Tuple(_) | IrTy::Struct { .. } => {
                        Some(slot_count(&aty))
                    }
                    _ => None,
                };
                let full_ty = match (name.as_str(), expected_enum) {
                    (_, Some(t)) => t,
                    ("Some", None) => IrTy::Option(Box::new(aty)),
                    ("Ok", None) => IrTy::Result(Box::new(aty), Box::new(IrTy::Int)),
                    ("Err", None) => IrTy::Result(Box::new(IrTy::Int), Box::new(aty)),
                    _ => unreachable!(),
                };
                let dest = self.fresh_temp();
                // A tuple payload (`Ok((v, s))` — the `recv_from`
                // shape) goes in the multi-slot box layout
                // (`EnumNewMulti`), matching the runtime helper's
                // box; anything else is the single-slot `EnumNew`.
                match tuple_len {
                    Some(n) => {
                        let payloads: Vec<Temp> = (0..n)
                            .map(|i| at + i as u32)
                            .collect();
                        self.emit(IrInstr::EnumNewMulti {
                            dest,
                            tag,
                            payloads,
                        });
                    }
                    None => {
                        self.emit(IrInstr::EnumNew {
                            dest,
                            tag,
                            payload: at,
                        });
                    }
                }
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
            // v1.2: `std::thread::spawn(f, arg)` — the thread
            // function `f` is passed by address (`FnAddr`) to the
            // `ferra_thread_spawn` runtime helper, which clones a
            // thread with its own stack and returns a handle box.
            // The type checker already validated `f` (a plain
            // one-argument free function) and the argument's
            // `Send` / single-slot properties.
            "std::thread::spawn" => {
                if args.len() != 2 {
                    return err(
                        "`std::thread::spawn` takes 2 arguments".to_string()
                    );
                }
                let fname = match &args[0] {
                    Expr::Ident(n) => n.clone(),
                    _ => {
                        return err(
                            "`std::thread::spawn` expects a function name as its first argument"
                                .to_string(),
                        )
                    }
                };
                let ret_ty = match self.sigs.get(&fname) {
                    Some(sig) => sig.ret.clone(),
                    None => {
                        return err(format!(
                            "internal error: thread function `{fname}` has no signature"
                        ))
                    }
                };
                let fn_temp = self.fresh_temp();
                self.emit(IrInstr::FnAddr {
                    dest: fn_temp,
                    name: fname,
                });
                let (at, _) = self.lower_expr_ctx(&args[1], UseCtx::Move)?;
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_thread_spawn".to_string(),
                    args: vec![fn_temp, at],
                });
                Ok((dest, IrTy::Handle(Box::new(ret_ty))))
            }
            // v3.2: `std::thread::scope(f, arg)` — the scoped-thread
            // primitive (docs/design/V3.2.md §3): spawn the thread
            // function `f` with the borrow's pointer as its one
            // argument, then join at once and return the join's
            // value. The type checker already validated `f` (a
            // plain one-argument free function taking a borrow)
            // and the argument (a borrow of a named place); the
            // checks here are defence in depth for IR built
            // without it. The borrow is lowered with the thread
            // function's parameter type as the expected type, so
            // `&v` yields a `&Vec<T>` pointer when the parameter
            // is one (and a slice view when it is `&[T]`).
            "std::thread::scope" => {
                if args.len() != 2 {
                    return err(format!(
                        "`std::thread::scope` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let fname = match &args[0] {
                    Expr::Ident(n) => n.clone(),
                    _ => {
                        return err(
                            "`std::thread::scope` expects a function name as its first argument"
                                .to_string(),
                        )
                    }
                };
                // The second argument must be a borrow of a named
                // place (a local, a parameter, or a field of one)
                // — never a borrow of a call result or other
                // temporary (docs/design/V3.2.md §3.5 case 4).
                match &args[1] {
                    Expr::Unary { expr, .. } => match expr.as_ref() {
                        Expr::Ident(_)
                        | Expr::Field { .. }
                        | Expr::Index { .. } => {}
                        _ => {
                            return err(
                                "`std::thread::scope` expects a borrowed argument: pass `&x` or `&mut x`"
                                    .to_string(),
                            )
                        }
                    },
                    _ => {
                        return err(
                            "`std::thread::scope` expects a borrowed argument: pass `&x` or `&mut x`"
                                .to_string(),
                        )
                    }
                }
                let (param_ir, ret_ty) = match self.sigs.get(&fname) {
                    Some(sig) => {
                        if sig.params.len() != 1 {
                            return err(format!(
                                "thread function `{fname}` takes 1 argument, got {}",
                                sig.params.len()
                            ));
                        }
                        (sig.params[0].1.clone(), sig.ret.clone())
                    }
                    None => {
                        return err(format!(
                            "internal error: thread function `{fname}` has no signature"
                        ))
                    }
                };
                let fn_temp = self.fresh_temp();
                self.emit(IrInstr::FnAddr {
                    dest: fn_temp,
                    name: fname,
                });
                let (at, _) = self.with_expected(Some(param_ir), |s| {
                    s.lower_expr(&args[1])
                })?;
                let handle = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(handle),
                    name: "ferra_thread_spawn".to_string(),
                    args: vec![fn_temp, at],
                });
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_thread_join".to_string(),
                    args: vec![handle],
                });
                Ok((dest, ret_ty))
            }
            // v3.2: atomics (docs/design/V3.2.md §1) — one
            // `ferra_atomic_new` call. The payload type is
            // validated here: `bool` for `AtomicBool`, an integer
            // for `AtomicI32` / `AtomicUsize` (any width — the
            // doc's own example passes the literal `0` to both).
            "std::sync::atomic::AtomicBool::new"
            | "std::sync::atomic::AtomicI32::new"
            | "std::sync::atomic::AtomicUsize::new" => {
                if args.len() != 1 {
                    return err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (t, ty) = self.lower_expr(&args[0])?;
                let atomic_ty = match name.as_str() {
                    "std::sync::atomic::AtomicBool::new" => {
                        if ty != IrTy::Bool {
                            return err(format!(
                                "`AtomicBool::new` expects a `bool`, found `{ty}`"
                            ));
                        }
                        IrTy::AtomicBool
                    }
                    "std::sync::atomic::AtomicI32::new" => {
                        if ty != IrTy::Int {
                            return err(format!(
                                "`AtomicI32::new` expects an integer, found `{ty}`"
                            ));
                        }
                        IrTy::AtomicI32
                    }
                    _ => {
                        if ty != IrTy::Int {
                            return err(format!(
                                "`AtomicUsize::new` expects an integer, found `{ty}`"
                            ));
                        }
                        IrTy::AtomicUsize
                    }
                };
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_atomic_new".to_string(),
                    args: vec![t],
                });
                Ok((dest, atomic_ty))
            }
            // v3.2: `std::thread::sleep(ms)` / `yield_now()` —
            // one helper call each (`ferra_thread_sleep` /
            // `ferra_thread_yield`); `sleep` takes an `i32` count
            // of milliseconds.
            "std::thread::sleep" => {
                if args.len() != 1 {
                    return err(format!(
                        "`std::thread::sleep` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (t, ty) = self.lower_expr(&args[0])?;
                if ty != IrTy::Int {
                    return err(format!(
                        "`std::thread::sleep` expects an integer, found `{ty}`"
                    ));
                }
                self.emit(IrInstr::Call {
                    dest: None,
                    name: "ferra_thread_sleep".to_string(),
                    args: vec![t],
                });
                let dest = self.fresh_temp();
                self.emit(IrInstr::Const { dest, val: 0 });
                Ok((dest, IrTy::Unit))
            }
            "std::thread::yield_now" => {
                if !args.is_empty() {
                    return err(format!(
                        "`std::thread::yield_now` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                self.emit(IrInstr::Call {
                    dest: None,
                    name: "ferra_thread_yield".to_string(),
                    args: vec![],
                });
                let dest = self.fresh_temp();
                self.emit(IrInstr::Const { dest, val: 0 });
                Ok((dest, IrTy::Unit))
            }
            // v4.0: `std::sync::Condvar::new()` — one
            // `ferra_condvar_new` call returning the `[seq:8]`
            // box (§6/§8.4). The bare `Condvar::new` spelling
            // is accepted too (the prelude re-exports it — the
            // same pattern as `Mutex::new` above).
            "std::sync::Condvar::new" | "Condvar::new" => {
                if !args.is_empty() {
                    return err(format!(
                        "`Condvar::new` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_condvar_new".to_string(),
                    args: vec![],
                });
                Ok((dest, IrTy::Condvar))
            }
            // v4.0: `std::future::block_on(fut)` — join the
            // task's thread handle and return its result (§1).
            // `block_on` is the single executor entry point;
            // the `Future<T>` unwraps to `T`.
            "std::future::block_on" => {
                if args.len() != 1 {
                    return err(format!(
                        "`std::future::block_on` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (t, ty) = self.lower_expr_ctx(&args[0], UseCtx::Move)?;
                let inner = match ty {
                    IrTy::Future(inner) => (*inner).clone(),
                    _ => {
                        return err(format!(
                            "internal error: `std::future::block_on` on a value of type `{ty}` reached codegen; the type checker should have rejected this"
                        ));
                    }
                };
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_thread_join".to_string(),
                    args: vec![t],
                });
                Ok((dest, inner))
            }
            // v4.0: `std::future::sleep(ms)` — an async sleep
            // (§1.5): the call spawns the synthesized
            // `__ferra_future_sleep_body` through the
            // `__async_tramp_future_sleep` trampoline and returns
            // a `Future<()>`, exactly like calling an `async fn`.
            // The body is only synthesized when this is actually
            // used (see `lower_with_opts`).
            "std::future::sleep" => {
                if args.len() != 1 {
                    return err(format!(
                        "`std::future::sleep` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                self.used_future_sleep = true;
                self.lower_async_call(
                    args,
                    &[IrTy::Int],
                    IrTy::Unit,
                    "__async_tramp_future_sleep",
                    None,
                )
            }
            // v3.2: `std::sync::mpsc::unbounded_channel()` — the
            // `channel()` shape with no capacity argument and the
            // `ferra_channel_new_unbounded` helper (a 72-byte
            // header, `cap = -1`, no ring buffer).
            "std::sync::mpsc::unbounded_channel" => {
                if !args.is_empty() {
                    return err(format!(
                        "`std::sync::mpsc::unbounded_channel` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let inner_expected = match &self.expected {
                    Some(IrTy::Tuple(elems)) if elems.len() == 2 => {
                        match &elems[0] {
                            IrTy::Sender(t) => Some((**t).clone()),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let boxed = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(boxed),
                    name: "ferra_channel_new_unbounded".to_string(),
                    args: vec![],
                });
                let inner = inner_expected.unwrap_or(IrTy::Int);
                let tuple_ty = IrTy::Tuple(vec![
                    IrTy::Sender(Box::new(inner.clone())),
                    IrTy::Receiver(Box::new(inner)),
                ]);
                let base = self.alloc_for_ty(&tuple_ty);
                self.emit(IrInstr::Copy {
                    dest: base,
                    src: boxed,
                });
                self.emit(IrInstr::Copy {
                    dest: base + 1,
                    src: boxed,
                });
                Ok((base, tuple_ty))
            }
            // v3.2: `std::sync::mpsc::select(&rx1, &rx2)` — the
            // helper returns the ready receiver's index (0/1);
            // the IR then `try_recv`s the chosen receiver and
            // builds the `(i32, Option<T>)` tuple (see
            // docs/design/V3.2.md §7.4). Each borrow lowers to a
            // pointer to the receiver's slot, so the box pointer
            // is loaded out of it first. `T` comes from the first
            // receiver's type; the type checker already enforced
            // that both receivers share it.
            "std::sync::mpsc::select" => {
                if args.len() != 2 {
                    return err(format!(
                        "`std::sync::mpsc::select` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let mut boxes = [0u32; 2];
                let mut payload: Option<IrTy> = None;
                for (i, arg) in args.iter().enumerate() {
                    let (at, aty) = self.lower_expr(arg)?;
                    let inner = match aty {
                        IrTy::Ptr(inner) => match *inner {
                            IrTy::Receiver(t) => *t,
                            _ => {
                                return err(
                                    "`std::sync::mpsc::select` expects borrowed receivers (`&rx1`, `&rx2`)"
                                        .to_string(),
                                )
                            }
                        },
                        _ => {
                            return err(
                                "`std::sync::mpsc::select` expects borrowed receivers (`&rx1`, `&rx2`)"
                                    .to_string(),
                            )
                        }
                    };
                    if i == 0 {
                        payload = Some(inner);
                    }
                    let b = self.fresh_temp();
                    self.emit(IrInstr::Load { dest: b, addr: at });
                    boxes[i] = b;
                }
                let inner = payload
                    .expect("select payload from the first receiver");
                let idx = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(idx),
                    name: "ferra_channel_select2".to_string(),
                    args: vec![boxes[0], boxes[1]],
                });
                let tuple_ty = IrTy::Tuple(vec![
                    IrTy::Int,
                    IrTy::Option(Box::new(inner)),
                ]);
                let base = self.alloc_for_ty(&tuple_ty);
                self.emit(IrInstr::Copy {
                    dest: base,
                    src: idx,
                });
                let first_label = self.fresh_label();
                let done_label = self.fresh_label();
                let zero = self.fresh_temp();
                self.emit(IrInstr::Const { dest: zero, val: 0 });
                let is_first = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest: is_first,
                    op: IrBinOp::Eq,
                    lhs: idx,
                    rhs: zero,
                });
                self.emit(IrInstr::JumpIf {
                    cond: is_first,
                    label: first_label,
                });
                let opt2 = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(opt2),
                    name: "ferra_channel_try_recv".to_string(),
                    args: vec![boxes[1]],
                });
                self.emit(IrInstr::Copy {
                    dest: base + 1,
                    src: opt2,
                });
                self.emit(IrInstr::Jump { label: done_label });
                self.emit(IrInstr::Label(first_label));
                let opt1 = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(opt1),
                    name: "ferra_channel_try_recv".to_string(),
                    args: vec![boxes[0]],
                });
                self.emit(IrInstr::Copy {
                    dest: base + 1,
                    src: opt1,
                });
                self.emit(IrInstr::Label(done_label));
                Ok((base, tuple_ty))
            }
            "format!" => {
                // B0b: `format!("...", args)` builds a `String`
                // (see `lower_format`).
                let (t, _) = self.lower_format(args)?;
                Ok((t, IrTy::String))
            }
            "std::fs::write" | "std::fs::append" => {
                // B0b: `std::fs::write(path, content)` -> the
                // `ferra_write_to_string` helper, which returns a
                // v4.6: `std::fs::append` is the same shape via
                // `ferra_append_to_string` (append semantics).
                // `Result<(), String>` box directly (`Ok` tag 0 with
                // an unused payload, `Err` tag 1 with the message).
                // The path and the content are only borrowed.
                if args.len() != 2 {
                    return err(format!(
                        "`{name}` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let (pt, pty) = self.lower_expr(&args[0])?;
                match pty {
                    IrTy::Str | IrTy::String => {}
                    _ => {
                        return err(format!(
                            "`{name}` expects `&str`, found `{pty}`"
                        ))
                    }
                }
                let (ct, cty) = self.lower_expr(&args[1])?;
                match cty {
                    IrTy::Str | IrTy::String => {}
                    _ => {
                        return err(format!(
                            "`{name}` expects `&str` or `String`, found `{cty}`"
                        ))
                    }
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: if name == "std::fs::append" {
                        "ferra_append_to_string".to_string()
                    } else {
                        "ferra_write_to_string".to_string()
                    },
                    args: vec![pt, ct],
                });
                Ok((
                    dest,
                    IrTy::Result(Box::new(IrTy::Unit), Box::new(IrTy::String)),
                ))
            }
            "std::fs::write_bytes" | "std::fs::append_bytes" => {
                // B0b: `std::fs::write_bytes(path, bytes)` writes
                // v4.6: `append_bytes` via `ferra_append_bytes`.
                // the low byte of each element of a `Vec<u8>` (any
                // integer element type) or a `&[u8]` slice, via
                // `ferra_write_bytes(path, data, len)`. Returns a
                // `Result<(), String>` box. The byte source goes
                // through `lower_net_data_arg`, like `write_all` /
                // `send_to`: a whole-`&Vec<u8>` borrow allocates no
                // slice box, and any other fresh box is dropped
                // after the call (docs/design/NET.md §7 Q15). This also accepts
                // a `&Vec<u8>` variable, which the old inline
                // extraction rejected at codegen after passing the
                // type checker.
                if args.len() != 2 {
                    return err(format!(
                        "`{name}` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let (pt, pty) = self.lower_expr(&args[0])?;
                match pty {
                    IrTy::Str | IrTy::String => {}
                    _ => {
                        return err(format!(
                            "`{name}` expects `&str`, found `{pty}`"
                        ))
                    }
                }
                let (data, len, slice_box) =
                    self.lower_net_data_arg(&args[1])?;
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: if name == "std::fs::append_bytes" {
                        "ferra_append_bytes".to_string()
                    } else {
                        "ferra_write_bytes".to_string()
                    },
                    args: vec![pt, data, len],
                });
                self.drop_net_slice_box(slice_box);
                Ok((
                    dest,
                    IrTy::Result(Box::new(IrTy::Unit), Box::new(IrTy::String)),
                ))
            }
            "std::fs::set_executable" => {
                // B0b: `std::fs::set_executable(path)` -> the
                // `ferra_set_executable` helper (chmod 0o755),
                // returning a `Result<(), String>` box.
                if args.len() != 1 {
                    return err(format!(
                        "`std::fs::set_executable` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (pt, pty) = self.lower_expr(&args[0])?;
                match pty {
                    IrTy::Str | IrTy::String => {}
                    _ => {
                        return err(format!(
                            "`std::fs::set_executable` expects `&str`, found `{pty}`"
                        ))
                    }
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_set_executable".to_string(),
                    args: vec![pt],
                });
                Ok((
                    dest,
                    IrTy::Result(Box::new(IrTy::Unit), Box::new(IrTy::String)),
                ))
            }
            "std::fs::create_dir_all" => {
                // v2.0 port (P0): `std::fs::create_dir_all(path)` ->
                // the `ferra_create_dir_all` helper (mkdir -p),
                // returning a `Result<(), String>` box.
                if args.len() != 1 {
                    return err(format!(
                        "`std::fs::create_dir_all` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (pt, pty) = self.lower_expr(&args[0])?;
                match pty {
                    IrTy::Str | IrTy::String => {}
                    _ => {
                        return err(format!(
                            "`std::fs::create_dir_all` expects `&str`, found `{pty}`"
                        ))
                    }
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_create_dir_all".to_string(),
                    args: vec![pt],
                });
                Ok((
                    dest,
                    IrTy::Result(Box::new(IrTy::Unit), Box::new(IrTy::String)),
                ))
            }
            "std::fs::remove_file" | "std::fs::remove_dir" => {
                // v3.4 (docs/design/V3.4.md §7): `std::fs::remove_file`
                // / `remove_dir` -> the `ferra_remove_file` /
                // `ferra_remove_dir` helper, returning a
                // `Result<(), String>` box.
                let helper = if name == "std::fs::remove_file" {
                    "ferra_remove_file"
                } else {
                    "ferra_remove_dir"
                };
                if args.len() != 1 {
                    return err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (pt, pty) = self.lower_expr(&args[0])?;
                match pty {
                    IrTy::Str | IrTy::String => {}
                    _ => {
                        return err(format!(
                            "`{name}` expects `&str`, found `{pty}`"
                        ))
                    }
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: helper.to_string(),
                    args: vec![pt],
                });
                Ok((
                    dest,
                    IrTy::Result(Box::new(IrTy::Unit), Box::new(IrTy::String)),
                ))
            }
            "std::fs::read_dir" => {
                // v2.0 port (P0): `std::fs::read_dir(path)` -> the
                // `ferra_read_dir` helper, returning a
                // `Result<Vec<String>, String>` box.
                if args.len() != 1 {
                    return err(format!(
                        "`std::fs::read_dir` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (pt, pty) = self.lower_expr(&args[0])?;
                match pty {
                    IrTy::Str | IrTy::String => {}
                    _ => {
                        return err(format!(
                            "`std::fs::read_dir` expects `&str`, found `{pty}`"
                        ))
                    }
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_read_dir".to_string(),
                    args: vec![pt],
                });
                Ok((
                    dest,
                    IrTy::Result(
                        Box::new(IrTy::Vec(Box::new(IrTy::String))),
                        Box::new(IrTy::String),
                    ),
                ))
            }
            "std::env::current_dir" => {
                // v2.0 port (P0): `std::env::current_dir()` -> the
                // `ferra_current_dir` helper, returning a
                // `Result<String, String>` box.
                if !args.is_empty() {
                    return err(format!(
                        "`std::env::current_dir` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_current_dir".to_string(),
                    args: vec![],
                });
                Ok((
                    dest,
                    IrTy::Result(
                        Box::new(IrTy::String),
                        Box::new(IrTy::String),
                    ),
                ))
            }
            "std::io::read_stdin_line" => {
                // LSP port (P0): `std::io::read_stdin_line()` ->
                // the `ferra_read_stdin_line` helper, returning a
                // `Result<String, String>` box.
                if !args.is_empty() {
                    return err(format!(
                        "`std::io::read_stdin_line` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_read_stdin_line".to_string(),
                    args: vec![],
                });
                Ok((
                    dest,
                    IrTy::Result(
                        Box::new(IrTy::String),
                        Box::new(IrTy::String),
                    ),
                ))
            }
            "std::io::read_stdin_bytes" => {
                // LSP port (P0): `std::io::read_stdin_bytes(n)` ->
                // the `ferra_read_stdin_bytes` helper, returning a
                // `Result<String, String>` box. The type checker
                // already validated the argument is `i32`.
                if args.len() != 1 {
                    return err(format!(
                        "`std::io::read_stdin_bytes` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (nt, _) = self.lower_expr(&args[0])?;
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_read_stdin_bytes".to_string(),
                    args: vec![nt],
                });
                Ok((
                    dest,
                    IrTy::Result(
                        Box::new(IrTy::String),
                        Box::new(IrTy::String),
                    ),
                ))
            }
            // `std::net` (docs/design/NET.md §1.1): the socket associated
            // functions — one runtime-helper call each, returning
            // the `Result` box directly. The address is only
            // borrowed.
            "std::net::TcpListener::bind" => {
                if args.len() != 1 {
                    return err(
                        "`std::net::TcpListener::bind` takes 1 argument"
                            .to_string(),
                    );
                }
                let (t, ty) = self.lower_expr(&args[0])?;
                match ty {
                    IrTy::Str | IrTy::String => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_tcp_bind".to_string(),
                            args: vec![t],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::TcpListener),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "`std::net::TcpListener::bind` expects `&str`, found `{ty}`"
                    )),
                }
            }
            "std::net::TcpStream::connect" => {
                if args.len() != 1 {
                    return err(
                        "`std::net::TcpStream::connect` takes 1 argument"
                            .to_string(),
                    );
                }
                let (t, ty) = self.lower_expr(&args[0])?;
                match ty {
                    IrTy::Str | IrTy::String => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_tcp_connect".to_string(),
                            args: vec![t],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::TcpStream),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "`std::net::TcpStream::connect` expects `&str`, found `{ty}`"
                    )),
                }
            }
            "std::net::UdpSocket::bind" => {
                if args.len() != 1 {
                    return err(
                        "`std::net::UdpSocket::bind` takes 1 argument"
                            .to_string(),
                    );
                }
                let (t, ty) = self.lower_expr(&args[0])?;
                match ty {
                    IrTy::Str | IrTy::String => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_net_udp_bind".to_string(),
                            args: vec![t],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::UdpSocket),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "`std::net::UdpSocket::bind` expects `&str`, found `{ty}`"
                    )),
                }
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
            "std::fs::read_bytes" => {
                // v4.2: `std::fs::read_bytes(path: &str)` ->
                // `Result<Vec<u8>, String>` via the
                // `ferra_read_bytes` runtime helper (binary-safe).
                if args.len() != 1 {
                    return err(format!(
                        "`std::fs::read_bytes` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (t, ty) = self.lower_expr(&args[0])?;
                match ty {
                    IrTy::Str | IrTy::String => {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::Call {
                            dest: Some(dest),
                            name: "ferra_read_bytes".to_string(),
                            args: vec![t],
                        });
                        Ok((
                            dest,
                            IrTy::Result(
                                Box::new(IrTy::Vec(Box::new(IrTy::Int))),
                                Box::new(IrTy::String),
                            ),
                        ))
                    }
                    _ => err(format!(
                        "`std::fs::read_bytes` expects `&str`, found `{ty}`"
                    )),
                }
            }
            "std::fs::read_up_to" => {
                // v4.2: `std::fs::read_up_to(path: &str, n: i32)`
                // -> `Result<Vec<u8>, String>` via the
                // `ferra_read_up_to` runtime helper (at most `n`
                // bytes; stops at EOF). The `n` argument is an
                // `i32` lowered as a 64-bit int temp.
                if args.len() != 2 {
                    return err(format!(
                        "`std::fs::read_up_to` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let (t, ty) = self.lower_expr(&args[0])?;
                match ty {
                    IrTy::Str | IrTy::String => {
                        let (tn, tyn) = self.lower_expr(&args[1])?;
                        match tyn {
                            IrTy::Int => {
                                let dest = self.fresh_temp();
                                self.emit(IrInstr::Call {
                                    dest: Some(dest),
                                    name: "ferra_read_up_to".to_string(),
                                    args: vec![t, tn],
                                });
                                Ok((
                                    dest,
                                    IrTy::Result(
                                        Box::new(IrTy::Vec(Box::new(
                                            IrTy::Int,
                                        ))),
                                        Box::new(IrTy::String),
                                    ),
                                ))
                            }
                            _ => err(format!(
                                "`std::fs::read_up_to` expects `i32`, found `{tyn}`"
                            )),
                        }
                    }
                    _ => err(format!(
                        "`std::fs::read_up_to` expects `&str`, found `{ty}`"
                    )),
                }
            }
            "std::time::unix_now" => {
                // v4.2: `std::time::unix_now()` -> `i64` via the
                // `ferra_unix_now` runtime helper.
                if !args.is_empty() {
                    return err(format!(
                        "`std::time::unix_now` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_unix_now".to_string(),
                    args: vec![],
                });
                Ok((dest, IrTy::Int))
            }
            // v4.6 (docs/design/V4.6.md §1): the rest of
            // `std::time`, lowered from the one runtime helper
            // `ferra_clock_nanos(kind)` (0 = wall clock, 1 =
            // monotonic; total nanoseconds as `i64`).
            "std::time::unix_now_parts" => {
                if !args.is_empty() {
                    return err(format!(
                        "`std::time::unix_now_parts` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let total = self.fresh_temp();
                let kind = self.fresh_temp();
                self.emit(IrInstr::Const { dest: kind, val: 0 });
                self.emit(IrInstr::Call {
                    dest: Some(total),
                    name: "ferra_clock_nanos".to_string(),
                    args: vec![kind],
                });
                let tuple_ty =
                    IrTy::Tuple(vec![IrTy::Int, IrTy::Int]);
                let base = self.alloc_for_ty(&tuple_ty);
                let billion = self.fresh_temp();
                self.emit(IrInstr::Const {
                    dest: billion,
                    val: 1_000_000_000,
                });
                self.emit(IrInstr::Bin {
                    dest: base,
                    op: IrBinOp::Div,
                    lhs: total,
                    rhs: billion,
                });
                self.emit(IrInstr::Bin {
                    dest: base + 1,
                    op: IrBinOp::Mod,
                    lhs: total,
                    rhs: billion,
                });
                Ok((base, tuple_ty))
            }
            "std::time::unix_now_millis"
            | "std::time::monotonic_nanos" => {
                if !args.is_empty() {
                    return err(format!(
                        "`{name}` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let kind = self.fresh_temp();
                self.emit(IrInstr::Const {
                    dest: kind,
                    val: if name == "std::time::monotonic_nanos" {
                        1
                    } else {
                        0
                    },
                });
                let total = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(total),
                    name: "ferra_clock_nanos".to_string(),
                    args: vec![kind],
                });
                if name == "std::time::monotonic_nanos" {
                    return Ok((total, IrTy::Int));
                }
                let million = self.fresh_temp();
                self.emit(IrInstr::Const {
                    dest: million,
                    val: 1_000_000,
                });
                let dest = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest,
                    op: IrBinOp::Div,
                    lhs: total,
                    rhs: million,
                });
                Ok((dest, IrTy::Int))
            }
            "std::time::elapsed_nanos"
            | "std::time::elapsed_millis" => {
                if args.len() != 1 {
                    return err(format!(
                        "`{name}` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (start, sty) = self.lower_expr(&args[0])?;
                if sty != IrTy::Int {
                    return err(format!(
                        "`{name}` expects `i64`, found `{sty}`"
                    ));
                }
                let kind = self.fresh_temp();
                self.emit(IrInstr::Const { dest: kind, val: 1 });
                let now = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(now),
                    name: "ferra_clock_nanos".to_string(),
                    args: vec![kind],
                });
                let diff = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest: diff,
                    op: IrBinOp::Sub,
                    lhs: now,
                    rhs: start,
                });
                if name == "std::time::elapsed_nanos" {
                    return Ok((diff, IrTy::Int));
                }
                let million = self.fresh_temp();
                self.emit(IrInstr::Const {
                    dest: million,
                    val: 1_000_000,
                });
                let dest = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest,
                    op: IrBinOp::Div,
                    lhs: diff,
                    rhs: million,
                });
                Ok((dest, IrTy::Int))
            }
            "std::io::read_fd" => {
                if args.len() != 2 {
                    return err(format!(
                        "`std::io::read_fd` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let (fd, _) = self.lower_expr(&args[0])?;
                let (n, _) = self.lower_expr(&args[1])?;
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_io_read_fd".to_string(),
                    args: vec![fd, n],
                });
                Ok((
                    dest,
                    IrTy::Result(
                        Box::new(IrTy::String),
                        Box::new(IrTy::String),
                    ),
                ))
            }
            "std::io::write_fd" => {
                if args.len() != 2 {
                    return err(format!(
                        "`std::io::write_fd` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let (fd, _) = self.lower_expr(&args[0])?;
                let (st0, sty) = self.lower_expr(&args[1])?;
                let st = match &sty {
                    IrTy::Str | IrTy::String => st0,
                    IrTy::Ptr(inner)
                        if matches!(
                            inner.as_ref(),
                            IrTy::Str | IrTy::String
                        ) =>
                    {
                        self.load_vec_ptr(st0)
                    }
                    _ => {
                        return err(format!(
                            "`std::io::write_fd` expects `&str`, found `{sty}`"
                        ))
                    }
                };
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_io_write_fd".to_string(),
                    args: vec![fd, st],
                });
                Ok((
                    dest,
                    IrTy::Result(
                        Box::new(IrTy::Unit),
                        Box::new(IrTy::String),
                    ),
                ))
            }
            "std::io::close_fd" => {
                if args.len() != 1 {
                    return err(format!(
                        "`std::io::close_fd` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (fd, _) = self.lower_expr(&args[0])?;
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_io_close_fd".to_string(),
                    args: vec![fd],
                });
                Ok((
                    dest,
                    IrTy::Result(
                        Box::new(IrTy::Unit),
                        Box::new(IrTy::String),
                    ),
                ))
            }
            "__ferra_io_open" => {
                if args.len() != 2 {
                    return err(
                        "`__ferra_io_open` takes 2 arguments".to_string(),
                    );
                }
                let (pt, _) = self.lower_expr(&args[0])?;
                let (mt, _) = self.lower_expr(&args[1])?;
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_io_open".to_string(),
                    args: vec![pt, mt],
                });
                Ok((dest, IrTy::Int))
            }
            "std::process::spawn" | "std::process::spawn_pipe" => {
                if args.len() != 2 {
                    return err(format!(
                        "`{name}` takes 2 arguments, got {}",
                        args.len()
                    ));
                }
                let mut temps = Vec::new();
                for a in args {
                    let (t, ty) = self.lower_expr(a)?;
                    match ty {
                        IrTy::Str | IrTy::String => temps.push(t),
                        _ => {
                            return err(format!(
                                "`{name}` expects `&str`, found `{ty}`"
                            ))
                        }
                    }
                }
                let pipe = self.const_val(
                    if name == "std::process::spawn_pipe" {
                        1
                    } else {
                        0
                    },
                );
                temps.push(pipe);
                let packed = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(packed),
                    name: "ferra_process_spawn".to_string(),
                    args: temps,
                });
                // packed = (pid << 32) | (fd & 0xffffffff), -1 fail
                let neg_one = self.const_val(-1);
                let failed = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest: failed,
                    op: IrBinOp::Eq,
                    lhs: packed,
                    rhs: neg_one,
                });
                let err_label = self.fresh_label();
                let done_label = self.fresh_label();
                let result = self.fresh_temp();
                self.emit(IrInstr::JumpIf {
                    cond: failed,
                    label: err_label,
                });
                let c32 = self.const_val(32);
                let pid = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest: pid,
                    op: IrBinOp::Shr,
                    lhs: packed,
                    rhs: c32,
                });
                if name == "std::process::spawn" {
                    self.emit(IrInstr::EnumNew {
                        dest: result,
                        tag: 0,
                        payload: pid,
                    });
                } else {
                    let mask = self.const_val(0xFFFF_FFFF);
                    let fd = self.fresh_temp();
                    self.emit(IrInstr::Bin {
                        dest: fd,
                        op: IrBinOp::BitAnd,
                        lhs: packed,
                        rhs: mask,
                    });
                    self.emit(IrInstr::EnumNewMulti {
                        dest: result,
                        tag: 0,
                        payloads: vec![pid, fd],
                    });
                }
                self.emit(IrInstr::Jump { label: done_label });
                self.emit(IrInstr::Label(err_label));
                let (lit, _) = self.lower_expr(&Expr::Str(
                    "cannot spawn process".to_string(),
                ))?;
                let msg = self.fresh_temp();
                self.emit(IrInstr::StrFrom {
                    dest: msg,
                    src: lit,
                });
                if name == "std::process::spawn" {
                    self.emit(IrInstr::EnumNew {
                        dest: result,
                        tag: 1,
                        payload: msg,
                    });
                } else {
                    // Err box for Result<(i64,i32),String>:
                    // [tag][msg][unused] to match multi layout.
                    let zero = self.const_val(0);
                    self.emit(IrInstr::EnumNewMulti {
                        dest: result,
                        tag: 1,
                        payloads: vec![msg, zero],
                    });
                }
                self.emit(IrInstr::Label(done_label));
                if name == "std::process::spawn" {
                    Ok((
                        result,
                        IrTy::Result(
                            Box::new(IrTy::Int),
                            Box::new(IrTy::String),
                        ),
                    ))
                } else {
                    Ok((
                        result,
                        IrTy::Result(
                            Box::new(IrTy::Tuple(vec![
                                IrTy::Int,
                                IrTy::Int,
                            ])),
                            Box::new(IrTy::String),
                        ),
                    ))
                }
            }
            "std::process::wait" => {
                if args.len() != 1 {
                    return err(format!(
                        "`std::process::wait` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (pid, _) = self.lower_expr(&args[0])?;
                let code = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(code),
                    name: "ferra_process_wait".to_string(),
                    args: vec![pid],
                });
                let neg_one = self.const_val(-1);
                let failed = self.fresh_temp();
                self.emit(IrInstr::Bin {
                    dest: failed,
                    op: IrBinOp::Eq,
                    lhs: code,
                    rhs: neg_one,
                });
                let err_label = self.fresh_label();
                let done_label = self.fresh_label();
                let result = self.fresh_temp();
                self.emit(IrInstr::JumpIf {
                    cond: failed,
                    label: err_label,
                });
                self.emit(IrInstr::EnumNew {
                    dest: result,
                    tag: 0,
                    payload: code,
                });
                self.emit(IrInstr::Jump { label: done_label });
                self.emit(IrInstr::Label(err_label));
                let (lit, _) = self.lower_expr(&Expr::Str(
                    "cannot wait for process".to_string(),
                ))?;
                let msg = self.fresh_temp();
                self.emit(IrInstr::StrFrom {
                    dest: msg,
                    src: lit,
                });
                self.emit(IrInstr::EnumNew {
                    dest: result,
                    tag: 1,
                    payload: msg,
                });
                self.emit(IrInstr::Label(done_label));
                Ok((
                    result,
                    IrTy::Result(
                        Box::new(IrTy::Int),
                        Box::new(IrTy::String),
                    ),
                ))
            }
            "std::process::id" => {
                if !args.is_empty() {
                    return err(format!(
                        "`std::process::id` takes 0 arguments, got {}",
                        args.len()
                    ));
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_process_id".to_string(),
                    args: vec![],
                });
                Ok((dest, IrTy::Int))
            }
            "std::process::exit" => {
                if args.len() != 1 {
                    return err(format!(
                        "`std::process::exit` takes 1 argument, got {}",
                        args.len()
                    ));
                }
                let (code, _) = self.lower_expr(&args[0])?;
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_process_exit".to_string(),
                    args: vec![code],
                });
                Ok((dest, IrTy::Int))
            }
            "std::process::run_capture" => {
                // v4.5 (§7): run a child process with stdout+
                // stderr captured to a file; returns the exit
                // code (128+signal, or -1 on spawn failure).
                if args.len() != 3 {
                    return err(format!(
                        "`std::process::run_capture` takes 3 arguments, got {}",
                        args.len()
                    ));
                }
                let mut temps = Vec::new();
                for a in args {
                    let (t, ty) = self.lower_expr(a)?;
                    match ty {
                        IrTy::Str | IrTy::String => temps.push(t),
                        _ => {
                            return err(format!(
                                "`std::process::run_capture` expects `&str`, found `{ty}`"
                            ))
                        }
                    }
                }
                let dest = self.fresh_temp();
                self.emit(IrInstr::Call {
                    dest: Some(dest),
                    name: "ferra_process_run_capture".to_string(),
                    args: temps,
                });
                Ok((dest, IrTy::Int))
            }
            _ => {
                if name.ends_with('!') {
                    return err(format!("unknown macro `{name}`"));
                }
                // B0a: a user-enum variant constructor
                // (`Shape::Circle(5)`, `Color::Red()`): the tag is
                // the variant's index, the payload is the variant's
                // fields flattened into the box (see the B0a ABI
                // note in docs/self-hosting/BOOTSTRAP.md).
                if name.contains("::") {
                    let (enum_name, variant) = name
                        .split_once("::")
                        .ok_or_else(|| format!("internal error: bad variant name `{name}`"))?;
                    let variants = self
                        .tables
                        .enums
                        .get(enum_name)
                        .cloned()
                        .ok_or_else(|| format!("unknown enum `{enum_name}`"))?;
                    let (tag, field_tys) = variants
                        .iter()
                        .enumerate()
                        .find(|(_, (v, _))| v == variant)
                        .map(|(i, (_, f))| (i as i64, f.clone()))
                        .ok_or_else(|| {
                            format!("enum `{enum_name}` has no variant `{variant}`")
                        })?;
                    if args.len() != field_tys.len() {
                        return err(format!(
                            "enum variant `{name}` takes {} argument(s), got {}",
                            field_tys.len(),
                            args.len()
                        ));
                    }
                    // Resolve the variant's field types to IR (the
                    // definition is in AST form).
                    let mut payload_tys: Vec<IrTy> = Vec::new();
                    for ft in &field_tys {
                        payload_tys.push(resolve_field_ty(ft, &mut self.tables)?);
                    }
                    let mut payloads: Vec<Temp> = Vec::new();
                    for (i, arg) in args.iter().enumerate() {
                        let (t, aty) = self.with_expected(
                            Some(payload_tys[i].clone()),
                            |s| s.lower_expr_ctx(arg, UseCtx::Move),
                        )?;
                        if aty != payload_tys[i] {
                            return err(format!(
                                "enum variant `{name}` argument {} has wrong type: expected `{}`, found `{aty}`",
                                i + 1,
                                payload_tys[i]
                            ));
                        }
                        // A multi-slot payload field (a struct, a
                        // tuple) contributes all of its slots.
                        for s in 0..slot_count(&aty) {
                            payloads.push(t + s as u32);
                        }
                    }
                    let dest = self.fresh_temp();
                    self.emit(IrInstr::EnumNewMulti {
                        dest,
                        tag,
                        payloads,
                    });
                    let ty = self.enum_ty(enum_name)?;
                    return Ok((dest, ty));
                }
                // v4.0: calling an `async fn` — the call does not
                // run the body; it spawns the trampoline and
                // returns a `Future<R>` (§8.1). `async fn` names
                // are not in `sigs` (only their `__async_body_*`
                // bodies are), so this must intercept before the
                // plain-call fall-through.
                if self.async_fns.contains_key(name) {
                    let body_name = format!("__async_body_{name}");
                    let body_sig = self.sigs.get(&body_name).cloned().ok_or_else(|| {
                        format!(
                            "internal error: missing signature for `{body_name}`"
                        )
                    })?;
                    if args.len() != body_sig.params.len() {
                        return err(format!(
                            "internal error: wrong argument count for async fn `{name}` reached codegen"
                        ));
                    }
                    let param_tys: Vec<IrTy> = body_sig
                        .params
                        .iter()
                        .map(|(_, t)| t.clone())
                        .collect();
                    let ret_ty = body_sig.ret.clone();
                    return self.lower_async_call(
                        args,
                        &param_tys,
                        ret_ty,
                        &format!("__async_tramp_{name}"),
                        Some(name),
                    );
                }
                // Phase 8: a generic function is monomorphized for
                // this call's argument types; otherwise a plain
                // call by name (also used for trait method calls,
                // which resolve to a `__trait_...` free function —
                // see `try_lower_trait_call`).
                return self.lower_plain_call(name, args);
            }
        }
    }

    /// Lower a plain call `name(args)` by name: a generic function
    /// is monomorphized for this call's argument types, otherwise
    /// the callee's signature is looked up and the arguments are
    /// lowered as moves. Shared by the identifier-callee path of
    /// `lower_call` and the trait-call path.
    fn lower_plain_call(
        &mut self,
        name: &str,
        args: &[Expr],
    ) -> Result<(Temp, IrTy), String> {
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
            let (t, ty) = self.with_expected(expected.clone(), |s| {
                s.lower_expr_ctx(arg, UseCtx::Move)
            })?;
            // B0c (G-29): a `&Vec<T>` argument coerces to a
            // `&[T]` parameter (see `coerce_vec_ptr_to_slice`).
            let (t, ty) = match &expected {
                Some(IrTy::Slice(_)) => {
                    self.coerce_vec_ptr_to_slice(t, &ty)
                }
                _ => (t, ty),
            };
            // v4.0: a concrete argument where the parameter is
            // `dyn Trait` — box it (§8.2).
            let (t, ty) = match &expected {
                Some(exp) => self.maybe_coerce_to_dyn(t, ty, exp)?,
                None => (t, ty),
            };
            // B0a: struct/tuple arguments are passed by
            // pointer (see `call_arg_temp`).
            arg_temps.push(self.call_arg_temp(t, &ty));
        }
        let ret = sig.ret.clone();
        match self.emit_call_with_ret(name, &mut arg_temps, &ret) {
            Some(v) => Ok(v),
            None => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
        }
    }

    /// The IR type of a block: the type of its last statement when
    /// that statement is an expression, `()` otherwise (v1.1).
    fn block_ir_ty(&mut self, stmts: &[Stmt]) -> Result<Option<IrTy>, String> {
        match stmts.last() {
            Some(Stmt::Expr(e, _, _)) => self.base_ir_ty(e),
            _ => Ok(Some(IrTy::Unit)),
        }
    }

    /// The IR type of an expression, without lowering it (v1.1).
    /// Used to resolve a trait method call's receiver type before
    /// deciding how to lower the receiver argument: a `&mut self`
    /// receiver must borrow the receiver's PLACE (`lower_ref`),
    /// not a loaded copy — a mutation through a copy would be
    /// lost, and the variable would never see it. Returns `None`
    /// for expressions whose type cannot be determined statically
    /// here (a generic call whose return type needs its arguments
    /// unified, an `Option`/`Result` constructor without context)
    /// — the caller falls back to lowering the receiver as a value
    /// first (see `try_lower_trait_call`).
    fn base_ir_ty(&mut self, e: &Expr) -> Result<Option<IrTy>, String> {
        Ok(match e {
            Expr::Int(_) => Some(IrTy::Int),
            Expr::Float(_) => Some(IrTy::Float),
            Expr::Str(_) => Some(IrTy::Str),
            Expr::Char(_) => Some(IrTy::Int),
            Expr::Bool(_) => Some(IrTy::Bool),
            Expr::Ident(name) => self.lookup_var(name).map(|s| s.ty),
            Expr::Tuple(elems) => {
                let mut tys = Vec::with_capacity(elems.len());
                for el in elems {
                    match self.base_ir_ty(el)? {
                        Some(t) => tys.push(t),
                        None => return Ok(None),
                    }
                }
                Some(IrTy::Tuple(tys))
            }
            Expr::Array(elems) => match elems.first() {
                Some(first) => match self.base_ir_ty(first)? {
                    Some(t) => {
                        Some(IrTy::Array(Box::new(t), elems.len()))
                    }
                    None => None,
                },
                None => None,
            },
            Expr::Struct { name, .. } => {
                if self.tables.generic_structs.contains_key(name) {
                    None
                } else {
                    Some(resolve_ty(
                        &Type::Named(name.clone(), vec![]),
                        &mut self.tables,
                    )?)
                }
            }
            Expr::Unary { op, expr } => match op {
                UnOp::Neg | UnOp::Not => self.base_ir_ty(expr)?,
                UnOp::Deref => match self.base_ir_ty(expr)? {
                    Some(IrTy::Ptr(inner)) | Some(IrTy::Box(inner)) => {
                        Some(*inner)
                    }
                    Some(IrTy::RawPtr { inner, .. }) => Some(*inner),
                    _ => None,
                },
                UnOp::Ref | UnOp::RefMut => match self.base_ir_ty(expr)? {
                    Some(inner) => Some(IrTy::Ptr(Box::new(inner))),
                    None => None,
                },
            },
            Expr::Binary { op, left, .. } => match op {
                BinOp::And
                | BinOp::Or
                | BinOp::Eq
                | BinOp::NotEq
                | BinOp::Lt
                | BinOp::LtEq
                | BinOp::Gt
                | BinOp::GtEq => Some(IrTy::Bool),
                _ => self.base_ir_ty(left)?,
            },
            Expr::Field { base, name: fname } => {
                let Some(bt) = self.base_ir_ty(base)? else {
                    return Ok(None);
                };
                let bt = match bt {
                    IrTy::Ptr(inner) => *inner,
                    t => t,
                };
                match bt {
                    IrTy::Struct { name, args, .. } => {
                        let field_ty = if let Some(fields) =
                            self.tables.structs.get(&name).cloned()
                        {
                            fields
                                .iter()
                                .find(|(n, _)| n == fname)
                                .map(|(_, t)| t.clone())
                        } else if let Some((params, fields)) = self
                            .tables
                            .generic_structs
                            .get(&name)
                            .cloned()
                        {
                            fields
                                .iter()
                                .find(|(n, _)| n == fname)
                                .map(|(_, t)| {
                                    let mut subst = HashMap::new();
                                    for (p, a) in params.iter().zip(args.iter())
                                    {
                                        subst.insert(
                                            p.clone(),
                                            ir_ty_to_ast(a),
                                        );
                                    }
                                    subst_ast_ty(t, &subst)
                                })
                        } else {
                            None
                        };
                        match field_ty {
                            Some(t) => {
                                Some(resolve_ty(&t, &mut self.tables)?)
                            }
                            None => None,
                        }
                    }
                    IrTy::Tuple(elems) => match fname.parse::<usize>() {
                        Ok(i) => elems.get(i).cloned(),
                        Err(_) => None,
                    },
                    _ => None,
                }
            }
            Expr::Index { base, .. } => {
                let Some(bt) = self.base_ir_ty(base)? else {
                    return Ok(None);
                };
                let bt = match bt {
                    IrTy::Ptr(inner) => *inner,
                    t => t,
                };
                match bt {
                    IrTy::Vec(elem)
                    | IrTy::Array(elem, _)
                    | IrTy::Slice(elem) => Some(*elem),
                    IrTy::Str | IrTy::String => Some(IrTy::Int),
                    _ => None,
                }
            }
            Expr::Cast { ty, .. } => {
                Some(resolve_ty(ty, &mut self.tables)?)
            }
            Expr::Try(inner) => match self.base_ir_ty(inner)? {
                Some(IrTy::Option(ok)) | Some(IrTy::Result(ok, _)) => {
                    Some(*ok)
                }
                _ => None,
            },
            // v4.0: `.await` on a `Future<T>` has type `T`.
            Expr::Await(inner) => match self.base_ir_ty(inner)? {
                Some(IrTy::Future(inner)) => Some(*inner),
                _ => None,
            },
            Expr::Range { .. } => None,
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => match else_branch {
                Some(eb) => {
                    // Both branches agree (checked); the then
                    // branch's type is the `if`'s type.
                    let _ = eb;
                    self.block_ir_ty(then_branch)?
                }
                None => Some(IrTy::Unit),
            },
            Expr::Block(stmts) => self.block_ir_ty(stmts)?,
            Expr::UnsafeBlock(stmts) => self.block_ir_ty(stmts)?,
            Expr::RawAddr { mutable, place } => {
                match self.base_ir_ty(place)? {
                    Some(inner) => {
                        let _ = mutable;
                        Some(IrTy::RawPtr {
                            size: ir_ty_byte_size(&inner),
                            signed: false,
                            inner: Box::new(inner),
                        })
                    }
                    None => None,
                }
            }
            Expr::Asm { .. } => Some(IrTy::Unit),
            Expr::Loop(_) | Expr::While { .. } | Expr::For { .. } => {
                Some(IrTy::Unit)
            }
            Expr::Match { arms, .. } => match arms.first() {
                Some(arm) => self.base_ir_ty(&arm.body)?,
                None => None,
            },
            Expr::Call { callee, args } => {
                return self.call_ir_ty(callee, args);
            }
            // v4.11: a closure literal's type, from the type
            // checker's record.
            Expr::Closure { id, .. } => match self.closures.get(id) {
                Some(info) => {
                    let mut params = Vec::new();
                    for (_, pty, _) in &info.params {
                        params.push(resolve_ty(pty, &mut self.tables)?);
                    }
                    let ret = resolve_ty(&info.ret, &mut self.tables)?;
                    Some(IrTy::Fn(params, Box::new(ret)))
                }
                None => None,
            },
        })
    }

    /// The IR type of a call expression, without lowering it (v1.1).
    /// A plain function call looks up its signature (generic
    /// functions unify their arguments first); a builtin method
    /// call has a fixed return type by name; a trait method call
    /// resolves through the trait declarations and impls, like
    /// `try_lower_trait_call` does for lowering.
    fn call_ir_ty(
        &mut self,
        callee: &Expr,
        args: &[Expr],
    ) -> Result<Option<IrTy>, String> {
        // v4.11: calling a closure value — the return type is
        // the `fn` type's return type.
        match callee {
            Expr::Ident(name) => {
                if let Some(slot) = self.lookup_var(name) {
                    if let IrTy::Fn(_, ret) = slot.ty {
                        return Ok(Some(*ret));
                    }
                }
            }
            Expr::Field { .. } | Expr::Index { .. } => {
                if let Some(IrTy::Fn(_, ret)) =
                    self.base_ir_ty(callee)?
                {
                    return Ok(Some(*ret));
                }
            }
            Expr::Closure { id, .. } => {
                if let Some(info) = self.closures.get(id).cloned() {
                    return Ok(Some(resolve_ty(
                        &info.ret,
                        &mut self.tables,
                    )?));
                }
            }
            _ => {}
        }
        Ok(match callee {
            Expr::Ident(name) => {
                match name.as_str() {
                    "String::from" | "format!" => Some(IrTy::String),
                    "vec!" => match args.first() {
                        Some(first) => match self.base_ir_ty(first)? {
                            Some(t) => Some(IrTy::Vec(Box::new(t))),
                            None => None,
                        },
                        None => Some(IrTy::Vec(Box::new(IrTy::Int))),
                    },
                    "Box::from_raw" => match args.first() {
                        Some(first) => match self.base_ir_ty(first)? {
                            Some(IrTy::RawPtr { inner, .. }) => {
                                Some(IrTy::Box(inner))
                            }
                            _ => None,
                        },
                        None => None,
                    },
                    "ferra_boot_info" => Some(IrTy::Int),
                    "Box::new" => match args.first() {
                        Some(first) => match self.base_ir_ty(first)? {
                            Some(t) => Some(IrTy::Box(Box::new(t))),
                            None => None,
                        },
                        None => None,
                    },
                    "std::env::args" => {
                        Some(IrTy::Vec(Box::new(IrTy::String)))
                    }
                    "std::fs::read_to_string" => Some(IrTy::Result(
                        Box::new(IrTy::String),
                        Box::new(IrTy::String),
                    )),
                    // v4.2: `std::fs::read_bytes` and
                    // `std::time::unix_now`.
                    "std::fs::read_bytes" => Some(IrTy::Result(
                        Box::new(IrTy::Vec(Box::new(IrTy::Int))),
                        Box::new(IrTy::String),
                    )),
                    // v4.2: `std::fs::read_up_to` (at most `n`
                    // bytes; see the lowering arm above).
                    "std::fs::read_up_to" => Some(IrTy::Result(
                        Box::new(IrTy::Vec(Box::new(IrTy::Int))),
                        Box::new(IrTy::String),
                    )),
                    "std::time::unix_now"
                    | "std::time::unix_now_millis"
                    | "std::time::monotonic_nanos"
                    | "std::time::elapsed_nanos"
                    | "std::time::elapsed_millis" => Some(IrTy::Int),
                    "std::time::unix_now_parts" => Some(IrTy::Tuple(
                        vec![IrTy::Int, IrTy::Int],
                    )),
                    // `std::net` (docs/design/NET.md §1.1/§1.7).
                    "std::net::TcpListener::bind" => Some(IrTy::Result(
                        Box::new(IrTy::TcpListener),
                        Box::new(IrTy::String),
                    )),
                    "std::net::TcpStream::connect" => {
                        Some(IrTy::Result(
                            Box::new(IrTy::TcpStream),
                            Box::new(IrTy::String),
                        ))
                    }
                    "std::net::UdpSocket::bind" => Some(IrTy::Result(
                        Box::new(IrTy::UdpSocket),
                        Box::new(IrTy::String),
                    )),
                    "String::from_utf8" => Some(IrTy::Result(
                        Box::new(IrTy::String),
                        Box::new(IrTy::String),
                    )),
                    "std::fs::write"
                    | "std::fs::write_bytes"
                    | "std::fs::append"
                    | "std::fs::append_bytes"
                    | "std::fs::set_executable" => Some(IrTy::Result(
                        Box::new(IrTy::Unit),
                        Box::new(IrTy::String),
                    )),
                    "println!" | "print!" | "eprintln!" | "eprint!"
                    | "assert!" | "assert_eq!" => Some(IrTy::Unit),
                    "std::process::run_capture"
                    | "std::process::id"
                    | "std::process::exit"
                    | "__ferra_io_open" => Some(IrTy::Int),
                    "std::io::read_fd" => Some(IrTy::Result(
                        Box::new(IrTy::String),
                        Box::new(IrTy::String),
                    )),
                    "std::io::write_fd" | "std::io::close_fd" => {
                        Some(IrTy::Result(
                            Box::new(IrTy::Unit),
                            Box::new(IrTy::String),
                        ))
                    }
                    "std::process::spawn" | "std::process::wait" => {
                        Some(IrTy::Result(
                            Box::new(IrTy::Int),
                            Box::new(IrTy::String),
                        ))
                    }
                    "std::process::spawn_pipe" => Some(IrTy::Result(
                        Box::new(IrTy::Tuple(vec![IrTy::Int, IrTy::Int])),
                        Box::new(IrTy::String),
                    )),
                    _ => {
                        // v4.8: SIMD associated functions return
                        // the vector type.
                        if let Some((vname, method)) = name.split_once("::") {
                            if let Some(kind) = SimdKind::from_name(vname) {
                                if matches!(method, "splat" | "new" | "load") {
                                    return Ok(Some(IrTy::Simd(kind)));
                                }
                            }
                        }
                        if let Some((enum_name, _)) = name.split_once("::") {
                            if self.tables.enums.contains_key(enum_name) {
                                return Ok(Some(self.enum_ty(enum_name)?));
                            }
                        }
                        if let Some(sig) = self.sigs.get(name).cloned() {
                            Some(sig.ret)
                        } else if let Some(gf) =
                            self.generic_fns.get(name).cloned()
                        {
                            // A generic call's return type: unify the
                            // argument types with the parameters,
                            // then substitute into the return type.
                            let mut subst: HashMap<String, Type> =
                                HashMap::new();
                            let tp_names =
                                type_param_names(&gf.type_params);
                            for (param, arg) in
                                gf.params.iter().zip(args.iter())
                            {
                                let Some(aty) = self.base_ir_ty(arg)? else {
                                    return Ok(None);
                                };
                                unify_generic_arg(
                                    &param.ty,
                                    &ir_ty_to_ast(&aty),
                                    &tp_names,
                                    &mut subst,
                                    &mut self.tables,
                                )?;
                            }
                            match &gf.ret {
                                Some(ret) => {
                                    let ret =
                                        subst_ast_ty(ret, &subst);
                                    Some(resolve_ty(
                                        &ret,
                                        &mut self.tables,
                                    )?)
                                }
                                None => Some(IrTy::Unit),
                            }
                        } else {
                            None
                        }
                    }
                }
            }
            Expr::Field { base, name } => {
                // v4.8: SIMD vector method return types (so
                // chains like `a.cmp_eq(b).all()` resolve).
                {
                    let bt = self.base_ir_ty(base)?;
                    let kind = match &bt {
                        Some(IrTy::Simd(k)) => Some(*k),
                        Some(IrTy::Ptr(inner)) => match inner.as_ref() {
                            IrTy::Simd(k) => Some(*k),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(kind) = kind {
                        return Ok(match name.as_str() {
                            "extract" | "reduce_add" => {
                                Some(kind.lane_ir_ty())
                            }
                            "any" | "all" => Some(IrTy::Bool),
                            "store" => Some(IrTy::Unit),
                            "insert" | "select" | "cmp_eq" | "cmp_ne"
                            | "cmp_lt" | "cmp_le" | "cmp_gt" | "cmp_ge" => {
                                Some(IrTy::Simd(kind))
                            }
                            _ => None,
                        });
                    }
                }
                match name.as_str() {
                    // v3.1.0: raw-pointer methods.
                    "is_null" => Some(IrTy::Bool),
                    "offset" | "add" | "sub" => {
                        match self.base_ir_ty(base)? {
                            Some(t) => Some(t),
                            None => None,
                        }
                    }
                    "read" | "read_volatile" => {
                        match self.base_ir_ty(base)? {
                            Some(IrTy::RawPtr { inner, .. }) => {
                                Some(*inner)
                            }
                            _ => None,
                        }
                    }
                    "write" | "write_volatile" => Some(IrTy::Unit),
                    "into_raw" => match self.base_ir_ty(base)? {
                        Some(IrTy::Box(inner)) => {
                            let size = raw_ptr_elem_size_ast(&inner);
                            Some(IrTy::RawPtr {
                                inner,
                                size,
                                signed: false,
                            })
                        }
                        _ => None,
                    },
                    "len" | "find" => Some(IrTy::Int),
                    "to_string"
                    | "to_lowercase"
                    | "to_uppercase"
                    | "trim"
                    | "trim_start"
                    | "trim_end" => Some(IrTy::String),
                    "lines" | "split" | "keys" => {
                        Some(IrTy::Vec(Box::new(IrTy::String)))
                    }
                    "values" => match self.base_ir_ty(base)? {
                        Some(IrTy::Map(val)) => {
                            Some(IrTy::Vec(val))
                        }
                        Some(IrTy::Ptr(inner)) => match *inner {
                            IrTy::Map(val) => Some(IrTy::Vec(val)),
                            _ => None,
                        },
                        _ => None,
                    },
                    "entries" => match self.base_ir_ty(base)? {
                        Some(IrTy::Map(val)) => Some(IrTy::Vec(
                            Box::new(IrTy::Tuple(vec![
                                IrTy::String,
                                *val,
                            ])),
                        )),
                        Some(IrTy::Ptr(inner)) => match *inner {
                            IrTy::Map(val) => Some(IrTy::Vec(
                                Box::new(IrTy::Tuple(vec![
                                    IrTy::String,
                                    *val,
                                ])),
                            )),
                            _ => None,
                        },
                        _ => None,
                    },
                    "sort" => Some(IrTy::Unit),
                    "read_line" | "read_bytes" => Some(IrTy::Result(
                        Box::new(IrTy::String),
                        Box::new(IrTy::String),
                    )),
                    "write_line" | "flush" => Some(IrTy::Result(
                        Box::new(IrTy::Unit),
                        Box::new(IrTy::String),
                    )),
                    "map" | "filter" | "collect" => match self.base_ir_ty(base)? {
                        Some(IrTy::Vec(elem)) => {
                            Some(IrTy::Vec(elem))
                        }
                        Some(IrTy::Ptr(inner)) => match *inner {
                            IrTy::Vec(elem) => Some(IrTy::Vec(elem)),
                            _ => None,
                        },
                        _ => None,
                    },
                    // v4.11: `fold` returns the accumulator
                    // (the init argument's type).
                    "fold" => match args.first() {
                        Some(init) => self.base_ir_ty(init)?,
                        None => None,
                    },
                    "is_empty"
                    | "starts_with"
                    | "ends_with"
                    | "contains" => Some(IrTy::Bool),
                    "to_ascii_lowercase" | "to_ascii_uppercase" => {
                        Some(IrTy::Int)
                    }
                    "clone" => match self.base_ir_ty(base)? {
                        // v1.3: `tx.clone()` is a second
                        // `Sender<T>`, not a `String` (any other
                        // base keeps the `String::clone` type).
                        Some(IrTy::Sender(inner)) => {
                            Some(IrTy::Sender(inner))
                        }
                        _ => Some(IrTy::String),
                    },
                    // v1.3: `tx.send(v)` returns `()`; `rx.recv()`
                    // returns `Option<T>` for a `Receiver<T>` base.
                    "send" => Some(IrTy::Unit),
                    "recv" => match self.base_ir_ty(base)? {
                        Some(IrTy::Receiver(inner)) => {
                            Some(IrTy::Option(inner))
                        }
                        _ => None,
                    },
                    // `std::net` (docs/design/NET.md §1.1): the socket methods.
                    "accept" => Some(IrTy::Result(
                        Box::new(IrTy::TcpStream),
                        Box::new(IrTy::String),
                    )),
                    "read_up_to" => Some(IrTy::Result(
                        Box::new(IrTy::Vec(Box::new(IrTy::Int))),
                        Box::new(IrTy::String),
                    )),
                    "write_all" | "write_all_str" => Some(IrTy::Result(
                        Box::new(IrTy::Unit),
                        Box::new(IrTy::String),
                    )),
                    "send_to" => Some(IrTy::Result(
                        Box::new(IrTy::Int),
                        Box::new(IrTy::String),
                    )),
                    "recv_from" => Some(IrTy::Result(
                        Box::new(IrTy::Tuple(vec![
                            IrTy::Vec(Box::new(IrTy::Int)),
                            IrTy::String,
                        ])),
                        Box::new(IrTy::String),
                    )),
                    // v4.2 (docs/design/V4.2.md §1.5/§4.1): the
                    // socket extensions. `try_clone`'s payload
                    // type depends on the receiver, so it is
                    // resolved by the lowering arm above, not here.
                    "shutdown" | "set_read_timeout"
                    | "set_write_timeout" | "set_nonblocking" => {
                        Some(IrTy::Result(
                            Box::new(IrTy::Unit),
                            Box::new(IrTy::String),
                        ))
                    }
                    "local_addr" => Some(IrTy::Result(
                        Box::new(IrTy::String),
                        Box::new(IrTy::String),
                    )),
                    "push" | "push_str" | "insert" => Some(IrTy::Unit),
                    "capacity" => Some(IrTy::Int),
                    "truncate" | "clear" | "reserve" | "push_byte"
                    | "sort_by" => Some(IrTy::Unit),
                    "pop" => match self.base_ir_ty(base)? {
                        Some(IrTy::Vec(elem)) => {
                            Some(IrTy::Option(elem))
                        }
                        Some(IrTy::Ptr(inner)) => match *inner {
                            IrTy::Vec(elem) => {
                                Some(IrTy::Option(elem))
                            }
                            _ => None,
                        },
                        _ => None,
                    },
                    "remove" | "swap_remove" => {
                        match self.base_ir_ty(base)? {
                            Some(IrTy::Vec(elem)) => Some(*elem),
                            Some(IrTy::Ptr(inner)) => match *inner {
                                IrTy::Vec(elem) => Some(*elem),
                                _ => None,
                            },
                            // HashMap::remove -> bool.
                            _ => Some(IrTy::Bool),
                        }
                    }
                    "get" => {
                        // `m.get(k)` returns `Option<V>`; the map's
                        // value type comes from the base.
                        match self.base_ir_ty(base)? {
                            Some(IrTy::Map(val)) => {
                                Some(IrTy::Option(val))
                            }
                            _ => None,
                        }
                    }
                    _ => {
                        // A trait method call: resolve it and take
                        // its return type (with `Self` replaced by
                        // the receiver type).
                        let Some(bt) = self.base_ir_ty(base)? else {
                            return Ok(None);
                        };
                        let recv_ty = match bt {
                            IrTy::Ptr(inner) => *inner,
                            t => t,
                        };
                        let recv_ast = ir_ty_to_ast(&recv_ty);
                        let resolved =
                            crate::traits::resolve_trait_method(
                                &self.traits,
                                &self.trait_impls,
                                name,
                                &recv_ast,
                            )
                            .map_err(|m| m)?;
                        match resolved {
                            Some((_, method)) => {
                                let (_, ret) =
                                    crate::traits::subst_trait_sig(
                                        &method, &recv_ast,
                                    );
                                match ret {
                                    Some(t) => Some(resolve_ty(
                                        &t,
                                        &mut self.tables,
                                    )?),
                                    None => Some(IrTy::Unit),
                                }
                            }
                            None => None,
                        }
                    }
                }
            }
            _ => None,
        })
    }

    /// Lower a string base expression for a read-only string method
    /// (v1.1): a `&String` base (`IrTy::Ptr(String)`) holds the heap
    /// pointer directly (callers pass `&s` as a `&str`, and a
    /// `&String` parameter receives that pointer), so it is
    /// normalized to `IrTy::String` here — the runtime helpers and
    /// `Str*` instructions take the heap pointer either way. (The
    /// type checker already strips references for these methods, so
    /// without this the IR rejected `self.to_lowercase()` inside a
    /// `&self` method on `String`.)
    fn lower_str_base(&mut self, base: &Expr) -> Result<(Temp, IrTy), String> {
        let (bt, bty) = self.lower_expr(base)?;
        match bty {
            IrTy::Ptr(inner) if matches!(inner.as_ref(), IrTy::String) => {
                Ok((bt, IrTy::String))
            }
            t => Ok((bt, t)),
        }
    }

    /// Lower a trait method call `recv.method(args)` (v1.1).
    /// Returns `Ok(None)` when no trait provides the method for
    /// the receiver's type (the caller then reports its usual "no
    /// method" error), and `Err` on an ambiguous or mismatched
    /// call. The receiver is lowered by value for a `self` method,
    /// or borrowed (`lower_ref`, i.e. the receiver's PLACE) for a
    /// `&self` / `&mut self` method — never as a loaded copy, so a
    /// `&mut self` mutation reaches the receiver's variable. When
    /// the receiver's type cannot be determined without lowering
    /// (see `base_ir_ty`), the receiver is lowered as a value
    /// first and the call is dispatched from temps (see
    /// `lower_call_from_temps`); a `&mut self` method on such a
    /// receiver is rejected, since the mutation would be lost.
    fn try_lower_trait_call(
        &mut self,
        base: &Expr,
        name: &str,
        args: &[Expr],
    ) -> Result<Option<(Temp, IrTy)>, String> {
        // The receiver's type, without lowering it when possible.
        let (recv_ast, recv_is_ref, fallback) = match self.base_ir_ty(base)? {
            Some(bt) => {
                let (recv, is_ref) = match bt {
                    IrTy::Ptr(inner) => (*inner, true),
                    t => (t, false),
                };
                (ir_ty_to_ast(&recv), is_ref, None)
            }
            None => {
                // Fallback: lower the receiver as a value to learn
                // its type. The lowered temp is reused below as the
                // receiver argument (by value, or borrowed through
                // its address for `&self`).
                let (bt, bty) = self.lower_expr_ctx(base, UseCtx::Move)?;
                let (recv, is_ref) = match bty.clone() {
                    IrTy::Ptr(inner) => (*inner, true),
                    t => (t, false),
                };
                (ir_ty_to_ast(&recv), is_ref, Some((bt, bty)))
            }
        };
        // v4.0: a `dyn Trait` receiver — dynamic dispatch through
        // the vtable (§8.2). Intercepted here, before
        // `resolve_trait_method` (which only knows concrete
        // impls and would find nothing for a trait-object
        // receiver).
        if let Type::Dyn(tr) = &recv_ast {
            return Ok(Some(
                self.try_lower_dyn_call(base, &tr, name, args, fallback)?,
            ));
        }
        let resolved = crate::traits::resolve_trait_method(
            &self.traits,
            &self.trait_impls,
            name,
            &recv_ast,
        )
        .map_err(|m| m)?;
        let Some((trait_name, method)) = resolved else {
            return Ok(None);
        };
        let Some(kind) = crate::traits::trait_self_kind(&method) else {
            return err(format!(
                "internal error: trait method `{name}` of trait `{trait_name}` has no `self` parameter"
            ));
        };
        if kind == SelfKind::ByValue && recv_is_ref {
            return err(format!(
                "method `{name}` takes `self` by value, but the receiver is a reference; dereference it first"
            ));
        }
        if kind == SelfKind::RefMut && fallback.is_some() {
            return err(format!(
                "cannot call a `&mut self` trait method `{name}` on this receiver in codegen v0.1; bind it to a variable first"
            ));
        }
        let mangled = trait_method_fn_name(&trait_name, &recv_ast, name);
        if let Some((recv_temp, recv_ty)) = fallback {
            // The receiver is already a temp: build the receiver
            // argument from it (by value, or borrowed through its
            // address for `&self` — a reference temp is passed
            // through as-is) and dispatch from temps.
            let recv_arg: (Temp, IrTy) = match kind {
                SelfKind::ByValue => (recv_temp, recv_ty),
                SelfKind::Ref => {
                    if recv_is_ref {
                        (recv_temp, recv_ty)
                    } else if recv_ty == IrTy::String {
                        // v4.10.1: a `&String` receiver is the
                        // heap pointer itself, not the address of
                        // the temp holding it (see `lower_ref`).
                        (recv_temp, IrTy::Ptr(Box::new(recv_ty)))
                    } else {
                        let dest = self.fresh_temp();
                        self.emit(IrInstr::AddrOf {
                            dest,
                            src: recv_temp,
                        });
                        (dest, IrTy::Ptr(Box::new(recv_ty)))
                    }
                }
                SelfKind::RefMut => unreachable!(),
            };
            let mut arg_temps = vec![recv_arg];
            for arg in args {
                let (t, ty) = self.lower_expr_ctx(arg, UseCtx::Move)?;
                arg_temps.push((t, ty));
            }
            return Ok(Some(self.lower_call_from_temps(&mangled, arg_temps)?));
        }
        // Build the receiver argument as an expression: by value
        // as-is, `&self` / `&mut self` by borrowing the receiver
        // (or passing the reference through when the base already
        // is one), then lower as a plain call.
        let recv_expr: Expr = match kind {
            SelfKind::ByValue => (*base).clone(),
            SelfKind::Ref => {
                if recv_is_ref {
                    (*base).clone()
                } else {
                    Expr::Unary {
                        op: UnOp::Ref,
                        expr: Box::new((*base).clone()),
                    }
                }
            }
            SelfKind::RefMut => {
                if recv_is_ref {
                    (*base).clone()
                } else {
                    Expr::Unary {
                        op: UnOp::RefMut,
                        expr: Box::new((*base).clone()),
                    }
                }
            }
        };
        let mut call_args: Vec<Expr> = Vec::with_capacity(args.len() + 1);
        call_args.push(recv_expr);
        call_args.extend(args.iter().cloned());
        Ok(Some(self.lower_plain_call(&mangled, &call_args)?))
    }

    /// v4.0: lower a method call on a `dyn Trait` receiver through
    /// the vtable (docs/design/V4.0.md §8.2): the method's index
    /// in the trait's declaration order is its vtable slot (slot
    /// 0 is the drop function), so `fn_ptr = *(vtable + 8 *
    /// (1 + idx))` and the receiver argument is the data pointer
    /// (`box + 8`) — the method's `&self`/`&mut self` parameter.
    /// The receiver lowers in `Read` context: the box itself is
    /// not moved by the call (a `&mut self` method mutates
    /// through the data pointer). The method's parameter and
    /// return types come from the trait declaration directly —
    /// object safety forbids `Self` (other than the receiver),
    /// generics and associated types there, so no substitution
    /// is needed.
    fn try_lower_dyn_call(
        &mut self,
        base: &Expr,
        tr: &str,
        name: &str,
        args: &[Expr],
        fallback: Option<(Temp, IrTy)>,
    ) -> Result<(Temp, IrTy), String> {
        let methods = self.traits.get(tr).cloned().ok_or_else(|| {
            format!("internal error: unknown trait `{tr}` reached codegen")
        })?;
        let Some(idx) = methods.iter().position(|m| m.name == name) else {
            return err(format!(
                "method `{name}` is not a method of trait `{tr}`"
            ));
        };
        let method = methods[idx].clone();
        let Some(kind) = crate::traits::trait_self_kind(&method) else {
            return err(format!(
                "internal error: trait method `{name}` of trait `{tr}` has no `self` parameter"
            ));
        };
        if kind == SelfKind::ByValue {
            return err(format!(
                "internal error: `dyn {tr}` method `{name}` takes `self` by value; the type checker should have rejected the trait as not object-safe"
            ));
        }
        let (bt, bty) = match fallback {
            Some((bt, bty)) => (bt, bty),
            None => self.lower_expr_ctx(base, UseCtx::Read)?,
        };
        if !matches!(bty, IrTy::Dyn(_)) {
            return err(format!(
                "internal error: expected a `dyn {tr}` receiver, found `{bty}`"
            ));
        }
        // vtable = *box; kind = *(vtable + 0); fn_ptr =
        // *(vtable + 8 * (2 + idx)) — the vtable layout is
        // `[kind, drop, method_0, ...]` (§8.2). The receiver
        // argument depends on the kind: 0 (every concrete type
        // except `String`) passes the ADDRESS of the data slot
        // (`box + 8`) — the method takes `&self` / `&mut self`,
        // a pointer to the concrete value, and the box owns that
        // value's slot, so a `&mut self` method mutates through
        // it. 1 (`String` only) passes the LOADED data value:
        // a `&String` IS the length-prefixed buffer pointer
        // itself (see `lower_ref`), so the address of the slot
        // holding it is the wrong shape — `self.len()` would
        // read the pointer as the length. (The data VALUE itself
        // is only the receiver for the drop function, which takes
        // it by value — see `ferra_dyn_drop`.)
        let vt = self.fresh_temp();
        self.emit(IrInstr::Load { dest: vt, addr: bt });
        let kind = self.fresh_temp();
        self.emit(IrInstr::LoadOff {
            dest: kind,
            base: vt,
            offset: 0,
        });
        let fn_ptr = self.fresh_temp();
        self.emit(IrInstr::LoadOff {
            dest: fn_ptr,
            base: vt,
            offset: 8 * (2 + idx) as i64,
        });
        let eight = self.const_val(8);
        let data = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: data,
            op: IrBinOp::Add,
            lhs: bt,
            rhs: eight,
        });
        // Branch on the kind: the receiver temp is assigned on
        // both paths and read after the join (a temp assigned
        // on two predecessor blocks is one slot, like an
        // if/else assignment).
        let is_str = self.fresh_temp();
        let one = self.const_val(1);
        self.emit(IrInstr::Bin {
            dest: is_str,
            op: IrBinOp::Eq,
            lhs: kind,
            rhs: one,
        });
        let str_label = self.fresh_label();
        let join_label = self.fresh_label();
        self.emit(IrInstr::JumpIf {
            cond: is_str,
            label: str_label,
        });
        let recv = self.fresh_temp();
        self.emit(IrInstr::Bin {
            dest: recv,
            op: IrBinOp::Add,
            lhs: bt,
            rhs: eight,
        });
        self.emit(IrInstr::Jump { label: join_label });
        self.emit(IrInstr::Label(str_label));
        self.emit(IrInstr::Load {
            dest: recv,
            addr: data,
        });
        self.emit(IrInstr::Label(join_label));
        let mut call_args: Vec<Temp> = vec![recv];
        for (i, arg) in args.iter().enumerate() {
            // The method's parameters after the receiver
            // (`method.params[0]` is `self`).
            let param_ty = match method.params.get(i + 1) {
                Some(p) => Some(resolve_ty(&p.ty, &mut self.tables)?),
                None => None,
            };
            let (t, ty) = self.with_expected(param_ty.clone(), |s| {
                s.lower_expr_ctx(arg, UseCtx::Move)
            })?;
            let (t, ty) = match &param_ty {
                Some(exp) => self.maybe_coerce_to_dyn(t, ty, exp)?,
                None => (t, ty),
            };
            call_args.push(self.call_arg_temp(t, &ty));
        }
        let ret_ty = match &method.ret {
            Some(t) => resolve_ty(t, &mut self.tables)?,
            None => IrTy::Unit,
        };
        if ret_ty == IrTy::Unit {
            self.emit(IrInstr::DynCall {
                dest: None,
                fn_ptr,
                args: call_args,
            });
            let t = self.fresh_temp();
            self.emit(IrInstr::Const { dest: t, val: 0 });
            Ok((t, IrTy::Unit))
        } else {
            let dest = self.fresh_temp();
            self.emit(IrInstr::DynCall {
                dest: Some(dest),
                fn_ptr,
                args: call_args,
            });
            Ok((dest, ret_ty))
        }
    }

    /// Lower a call by name from already-lowered (temp, type)
    /// arguments (v1.1): a generic function monomorphizes for the
    /// argument types, otherwise the callee's signature is looked
    /// up. Shared by the trait-call fallback path (whose receiver
    /// is a temp, not an expression).
    fn lower_call_from_temps(
        &mut self,
        name: &str,
        arg_temps: Vec<(Temp, IrTy)>,
    ) -> Result<(Temp, IrTy), String> {
        if let Some(gf) = self.generic_fns.get(name).cloned() {
            return self.lower_generic_call_temps(&gf, arg_temps);
        }
        let sig = self.sigs.get(name).cloned().ok_or_else(|| {
            format!("internal error: unknown function `{name}` reached codegen")
        })?;
        if arg_temps.len() != sig.params.len() {
            return err(format!(
                "internal error: wrong argument count for `{name}` reached codegen"
            ));
        }
        let mut call_args = Vec::with_capacity(arg_temps.len());
        for ((t, ty), (_, pty)) in
            arg_temps.into_iter().zip(sig.params.iter())
        {
            // B0c (G-29): a `&Vec<T>` argument coerces to a `&[T]`
            // parameter (see `coerce_vec_ptr_to_slice`).
            let (t, ty) = match pty {
                IrTy::Slice(_) => self.coerce_vec_ptr_to_slice(t, &ty),
                _ => (t, ty),
            };
            // v4.0: a concrete argument where the parameter is
            // `dyn Trait` — box it (§8.2).
            let (t, ty) = self.maybe_coerce_to_dyn(t, ty, pty)?;
            call_args.push(self.call_arg_temp(t, &ty));
        }
        let ret = sig.ret.clone();
        match self.emit_call_with_ret(name, &mut call_args, &ret) {
            Some(v) => Ok(v),
            None => {
                let t = self.fresh_temp();
                self.emit(IrInstr::Const { dest: t, val: 0 });
                Ok((t, IrTy::Unit))
            }
        }
    }

    /// Lower `println!`/`print!` (and the stderr twins
    /// `eprintln!`/`eprint!`). The first argument is the format
    /// string literal; each `{}` is replaced by one argument, printed
    /// according to its type. `{{`/`}}` escape to literal braces.
    fn lower_print(&mut self, args: &[Expr], no_newline: bool, stderr: bool) -> Result<(), String> {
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
                        self.emit(IrInstr::PrintLit { label, stderr });
                    }
                }
                FormatPart::Arg => {
                    let arg = arg_iter.next().ok_or_else(|| {
                        "internal error: format argument missing".to_string()
                    })?;
                    let (t, ty) = self.lower_expr(arg)?;
                    // v1.1 (floats): convert to a `String` first
                    // (owned — drop it after printing).
                    let (t, ty, drop_after) = if ty == IrTy::Float {
                        let s = self.float_to_string(t);
                        (s, IrTy::String, Some(s))
                    } else {
                        (t, ty, None)
                    };
                    let kind = match ty {
                        IrTy::Int => PrintKind::Int,
                        IrTy::Bool => PrintKind::Bool,
                        IrTy::Str | IrTy::String => PrintKind::Str,
                        IrTy::Ptr(_) | IrTy::RawPtr { .. } => {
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
                        | IrTy::Map(_)
                        | IrTy::Slice(_)
                        | IrTy::Option(_)
                        | IrTy::Result(_, _)
                        | IrTy::Struct { .. }
                        | IrTy::Tuple(_)
                        | IrTy::Enum { .. }
                        | IrTy::Mutex(_)
                        | IrTy::Guard(_)
                        | IrTy::Handle(_)
                        | IrTy::Dyn(_)
                        | IrTy::Future(_)
                        | IrTy::Sender(_)
                        | IrTy::Receiver(_)
                        | IrTy::AtomicBool
                        | IrTy::AtomicI32
                        | IrTy::AtomicUsize
                        | IrTy::Condvar
                        | IrTy::TcpListener
                        | IrTy::TcpStream
                        | IrTy::UdpSocket
                        | IrTy::Fn(_, _)
                        | IrTy::Simd(_) => {
                            return err(format!(
                                "cannot print a value of type `{ty}` with `{{}}` in codegen v0.1 (print its fields (`p.x`, `t.0`) instead)"
                            ))
                        }
                        IrTy::Float => unreachable!(),
                    };
                    self.emit(IrInstr::Print {
                        kind,
                        src: t,
                        stderr,
                    });
                    if let Some(s) = drop_after {
                        self.emit_drop_value(s, &IrTy::String);
                    }
                }
            }
        }
        if !no_newline {
            self.emit(IrInstr::PrintNewline { stderr });
        }
        Ok(())
    }

    /// Lower `panic!`: like `println!` but to stderr, then exit(101).
    /// With no arguments, prints a default message.
    fn lower_panic(&mut self, args: &[Expr]) -> Result<(), String> {
        // v3.1.0: in freestanding mode a panic records the message
        // into `__ferra_panic_info` and halts (docs/design/V3.1.md §6.5) —
        // there is no stderr to print to and no exit code to
        // return. The literal template is recorded (format
        // arguments are still evaluated for their side effects).
        if self.freestanding {
            let fmt = match args.first() {
                Some(Expr::Str(s)) => s.clone(),
                None => "panic".to_string(),
                _ => {
                    return err(
                        "first argument to `panic!` must be a string literal in codegen v0.1"
                            .to_string(),
                    )
                }
            };
            for arg in args.iter().skip(1) {
                let _ = self.lower_expr(arg)?;
            }
            let label = self.intern_str(&fmt);
            let msg = self.fresh_temp();
            self.emit(IrInstr::StrConst { dest: msg, label });
            let len = self.fresh_temp();
            self.emit(IrInstr::Const {
                dest: len,
                val: fmt.len() as i64,
            });
            self.emit(IrInstr::Call {
                dest: None,
                name: "ferra_panic_halt".to_string(),
                args: vec![msg, len],
            });
            return Ok(());
        }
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
                    // v1.1 (floats): convert to a `String` first
                    // (owned — drop it after printing).
                    let (t, ty, drop_after) = if ty == IrTy::Float {
                        let s = self.float_to_string(t);
                        (s, IrTy::String, Some(s))
                    } else {
                        (t, ty, None)
                    };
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
                    if let Some(s) = drop_after {
                        self.emit_drop_value(s, &IrTy::String);
                    }
                }
            }
        }
        self.emit(IrInstr::PrintNewline { stderr: true });
        self.emit(IrInstr::Exit { code: 101 });
        Ok(())
    }

    /// v4.5 (§5.1): lower `assert!(cond[, "fmt", args...])`.
    /// The condition is evaluated once; message arguments only
    /// on failure. Failure is a panic (exit 101; freestanding:
    /// panic-to-halt via `lower_panic`).
    fn lower_assert(&mut self, args: &[Expr]) -> Result<(), String> {
        if args.is_empty() {
            return err("`assert!` takes at least 1 argument, got 0".to_string());
        }
        let (cond, _ty) = self.lower_expr(&args[0])?;
        let ok = self.fresh_label();
        self.emit(IrInstr::JumpIf { cond, label: ok });
        // Failure path.
        let mut panic_args: Vec<Expr> = Vec::new();
        if args.len() >= 2 {
            let fmt = match &args[1] {
                Expr::Str(s) => s.clone(),
                _ => {
                    return err(
                        "second argument to `assert!` must be a string literal message"
                            .to_string(),
                    )
                }
            };
            panic_args.push(Expr::Str(format!("assertion failed: {fmt}")));
            panic_args.extend(args[2..].iter().cloned());
        } else {
            panic_args.push(Expr::Str("assertion failed".to_string()));
        }
        self.lower_panic(&panic_args)?;
        self.emit(IrInstr::Label(ok));
        Ok(())
    }

    /// v4.5 (§5.2): lower `assert_eq!(left, right[, "fmt",
    /// args...])`. Operands are evaluated once, left first,
    /// and only borrowed. On inequality, prints the left/right
    /// values (println `{}` rules) and exits 101.
    fn lower_assert_eq(&mut self, args: &[Expr]) -> Result<(), String> {
        if args.len() < 2 {
            return err(format!(
                "`assert_eq!` takes at least 2 arguments, got {}",
                args.len()
            ));
        }
        let (lt, lty) = self.lower_expr(&args[0])?;
        let (rt, rty) = self.lower_expr(&args[1])?;
        // Equality on already-lowered temps: exactly the `==`
        // lowering rules (floats, strings, aggregates rejected).
        if matches!(
            lty,
            IrTy::Array(..)
                | IrTy::Box(_)
                | IrTy::Vec(_)
                | IrTy::Slice(_)
                | IrTy::Option(_)
                | IrTy::Result(_, _)
                | IrTy::Struct { .. }
                | IrTy::Tuple(_)
                | IrTy::Enum { .. }
        ) || matches!(
            rty,
            IrTy::Array(..)
                | IrTy::Box(_)
                | IrTy::Vec(_)
                | IrTy::Slice(_)
                | IrTy::Option(_)
                | IrTy::Result(_, _)
                | IrTy::Struct { .. }
                | IrTy::Tuple(_)
                | IrTy::Enum { .. }
        ) {
            return err(format!(
                "equality on `{lty}` is {NOT_SUPPORTED} in codegen v0.1; compare the fields (`p.x`, `t.0`) or the elements (`arr[i]`, `v[i]`) or the dereferenced values (`*a == *b`) instead"
            ));
        }
        let cond = self.fresh_temp();
        let ir_op = if lty == IrTy::Float || rty == IrTy::Float {
            if lty != IrTy::Float || rty != IrTy::Float {
                return err(format!(
                    "operator `Eq` on `{lty}` and `{rty}` is {NOT_SUPPORTED}"
                ));
            }
            IrBinOp::FEq
        } else if matches!(lty, IrTy::Str | IrTy::String)
            && matches!(rty, IrTy::Str | IrTy::String)
        {
            IrBinOp::StrEq
        } else {
            IrBinOp::Eq
        };
        self.emit(IrInstr::Bin {
            dest: cond,
            op: ir_op,
            lhs: lt,
            rhs: rt,
        });
        let ok = self.fresh_label();
        self.emit(IrInstr::JumpIf { cond, label: ok });
        // Failure path.
        if self.freestanding {
            // No stderr in freestanding mode: record the
            // template and halt, like `panic!` (values are not
            // recorded — docs/design/V4.5.md §5).
            let mut panic_args: Vec<Expr> =
                vec![Expr::Str("assertion failed: left == right".to_string())];
            if args.len() >= 3 {
                // Still evaluate message arguments for side
                // effects, like freestanding `panic!`.
                panic_args.extend(args[3..].iter().cloned());
            }
            self.lower_panic(&panic_args)?;
            self.emit(IrInstr::Label(ok));
            return Ok(());
        }
        if args.len() >= 3 {
            let fmt = match &args[2] {
                Expr::Str(s) => s.clone(),
                _ => {
                    return err(
                        "third argument to `assert_eq!` must be a string literal message"
                            .to_string(),
                    )
                }
            };
            let mut print_args: Vec<Expr> = vec![Expr::Str(format!(
                "assertion failed: left == right: {fmt}"
            ))];
            print_args.extend(args[3..].iter().cloned());
            self.lower_print(&print_args, false, true)?;
        } else {
            let label = self.intern_str("assertion failed: left == right");
            self.emit(IrInstr::PrintLit { label, stderr: true });
            self.emit(IrInstr::PrintNewline { stderr: true });
        }
        for (caption, t, ty) in [("  left: ", lt, &lty), (" right: ", rt, &rty)] {
            let label = self.intern_str(caption);
            self.emit(IrInstr::PrintLit { label, stderr: true });
            self.print_value_temp(t, ty)?;
            self.emit(IrInstr::PrintNewline { stderr: true });
        }
        self.emit(IrInstr::Exit { code: 101 });
        self.emit(IrInstr::Label(ok));
        Ok(())
    }

    /// Print one already-lowered temp to stderr with the
    /// `println!` `{}` rules (v4.5 assert_eq failure output).
    fn print_value_temp(&mut self, t: Temp, ty: &IrTy) -> Result<(), String> {
        let (t, ty, drop_after) = if *ty == IrTy::Float {
            let s = self.float_to_string(t);
            (s, IrTy::String, Some(s))
        } else {
            (t, ty.clone(), None)
        };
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
        if let Some(s) = drop_after {
            self.emit_drop_value(s, &IrTy::String);
        }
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

/// v1.1 (floats): parse a float literal (`1.5`, `2.0f32`) to its
/// f64 bit pattern. An `f32` literal is NOT pre-rounded: the
/// decimal text parses as f64 (see the `IrTy::Float` doc); only an
/// explicit `as f32` rounds. A literal whose value overflows f64
/// (e.g. hundreds of digits) parses to infinity in Rust, so it is
/// rejected here instead of silently becoming `inf`.
fn parse_float_literal(s: &str) -> Result<u64, String> {
    let idx = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
    let (digits, _) = s.split_at(idx);
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    match clean.parse::<f64>() {
        Ok(v) if v.is_infinite() => {
            err(format!("float literal `{s}` is out of range"))
        }
        Ok(v) => Ok(v.to_bits()),
        Err(_) => err(format!("float literal `{s}` is out of range")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    fn lower_src(src: &str) -> Result<IrProgram, String> {
        let prog = parser::parse(src).unwrap();
        lower(&prog).map_err(|e| e.message)
    }

    #[test]
    fn const_fn_lowers_to_const_and_return() {
        let ir = lower_src("fn main() -> i32 { 42 }").unwrap();
        // v1.1: the float prelude is injected as a second function.
        assert_eq!(ir.fns.len(), 2);
        assert!(ir.fns.iter().any(|f| f.name == "__ferra_f64_to_string"));
        let f = ir.fns.iter().find(|f| f.name == "main").unwrap();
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
        // "a=" and " b=" are interned (the v1.1 float prelude adds
        // its own string literals, so the total is no longer 2).
        assert!(ir.strings.iter().any(|s| s.bytes == b"a="));
        assert!(ir.strings.iter().any(|s| s.bytes == b" b="));
    }

    // B0b: string concatenation lowers to a `ferra_str_concat`
    // call, and `format!` lowers to int/bool conversions plus
    // concatenations.
    #[test]
    fn string_concat_and_format_lower_to_runtime_calls() {
        let ir = lower_src(
            "fn main() { let a = String::from(\"x\"); let b = a + \"y\"; let f = format!(\"n={}\", 42); println!(\"{}{}\", b, f); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        let calls: Vec<&str> = main
            .instrs
            .iter()
            .filter_map(|i| match i {
                IrInstr::Call { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert!(calls.contains(&"ferra_str_concat"), "{calls:?}");
        assert!(calls.contains(&"ferra_int_to_string"), "{calls:?}");
        assert_eq!(main.ret, IrTy::Unit);
        // A placeholder/argument mismatch is a lowering error.
        assert!(lower_src("fn main() { let f = format!(\"{}\", 1, 2); }").is_err());
    }

    // B0b: `split` lowers to a `Vec::new` plus slice/push
    // instructions, and `std::fs::write` lowers to a
    // `ferra_write_to_string` call returning `Result<(), String>`.
    #[test]
    fn string_split_and_fs_write_lower() {
        let ir = lower_src(
            "fn main() { let s = String::from(\"a,b\"); let v = s.split(\",\"); println!(\"{}\", v.len()); }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::VecNew { .. })));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Call { name, .. } if name == "ferra_str_slice"
        )));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::VecPush { .. }
        )));
        let ir = lower_src(
            "fn main() { let r = std::fs::write(\"o.txt\", \"hi\"); match r { Ok(()) => {}, Err(e) => println!(\"{}\", e), } }",
        )
        .unwrap();
        let main = &ir.fns[0];
        assert_eq!(main.ret, IrTy::Unit);
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Call { name, .. } if name == "ferra_write_to_string"
        )));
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
        // `Bin` instruction for the folded arithmetic. (Checked on
        // `main` only: the v1.1 float prelude has its own `+`/`*`
        // instructions.)
        let ir = lower_src("fn main() { let x = 1 + 2 * 3; println!(\"{}\", x); }")
            .unwrap();
        let main = ir.fns.iter().find(|f| f.name == "main").unwrap();
        let text = format!("{main}");
        assert!(text.contains(" = 7"), "{text}");
        assert!(!text.contains(" + t"), "{text}");
        assert!(!text.contains(" * t"), "{text}");
        // ...but division by zero is NOT folded, so the runtime
        // panic still fires (see the e2e div-by-zero test).
        let ir = lower_src("fn main() { let x = 1 / 0; println!(\"{}\", x); }").unwrap();
        let main = ir.fns.iter().find(|f| f.name == "main").unwrap();
        let text = format!("{main}");
        assert!(text.contains(" / t"), "{text}");
    }

    #[test]
    fn floats_lower_to_float_ir() {
        // v1.1: float literals, arithmetic, comparisons, casts and
        // negation lower to the float IR; the prelude printer is
        // injected as a second function.
        let ir = lower_src(
            "fn main() { let x = 1.5 + 2.5; let y = x as i32; let z = 3 as f64; let w = -x; let b = x > 2.0; let f = 0.1f64 as f32; let s = x.to_string(); println!(\"{}\", x); }",
        )
        .unwrap();
        let prelude = ir
            .fns
            .iter()
            .find(|f| f.name == "__ferra_f64_to_string")
            .unwrap();
        assert_eq!(prelude.ret, IrTy::String);
        assert_eq!(prelude.params, vec![("x".to_string(), IrTy::Float)]);
        let main = ir.fns.iter().find(|f| f.name == "main").unwrap();
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::FloatConst { bits, .. } if *bits == 0x3FF8_0000_0000_0000 // 1.5
        )));
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::Bin { op: IrBinOp::FAdd, .. })));
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::Bin { op: IrBinOp::FGt, .. })));
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::FloatToInt { .. })));
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::IntToFloat { .. })));
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::FloatToFloat { .. })));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Un {
                op: IrUnOp::NegFloat,
                ..
            }
        )));
        // `println!` on a float calls the prelude printer, and
        // `.to_string()` on a float does too.
        assert_eq!(
            main.instrs
                .iter()
                .filter(|i| matches!(
                    i,
                    IrInstr::Call {
                        name,
                        ..
                    } if name == "__ferra_f64_to_string"
                ))
                .count(),
            2
        );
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
        // v4.9 stage 0: deref load/store through a reference
        // move every slot via LoadOff/StoreOff (offset 0 for a
        // single-slot pointee), so multi-slot values are not
        // truncated to their first slot.
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::LoadOff { offset: 0, .. })));
        assert!(main
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::StoreOff { offset: 0, .. })));
    }

    #[test]
    fn unsupported_constructs_fail_with_clear_errors() {
        // v1.1: float literals lower fine now; `%` on floats is
        // still rejected with a clear error.
        let err = lower_src("fn main() { let x = 1.5 % 2.0; }").unwrap_err();
        assert!(err.contains("floats"), "{err}");
        // B0a supports struct literals (fields are stored in
        // declaration order regardless of literal order).
        let ir =
            lower_src("struct P { x: i32, y: i32 } fn main() { let p = P { y: 2, x: 1 }; }")
                .unwrap();
        assert!(ir.fns[0]
            .instrs
            .iter()
            .any(|i| matches!(i, IrInstr::Const { val: 1, .. })));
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
    fn user_enum_match_lowers_and_heap_main_is_a_clear_error() {
        // B0a: match on a user enum lowers to tag tests
        // (`EnumTag` + `JumpIf`); the payload is extracted per arm.
        let ir = lower_src(
            "enum Shape { Circle(i32), Rect(i32, i32) }\nfn a(s: Shape) -> i32 { match s { Shape::Circle(r) => r, Shape::Rect(_, _) => 2, } }\nfn main() {}",
        )
        .unwrap();
        let all: Vec<&IrInstr> = ir
            .fns
            .iter()
            .flat_map(|f| f.instrs.iter())
            .collect();
        assert!(
            all.iter().any(|i| matches!(i, IrInstr::EnumTag { .. })),
            "no EnumTag"
        );
        // The payload is read with `LoadOff` (offset 8 past the
        // tag), not `EnumPayload`: a user-enum payload may occupy
        // several slots.
        assert!(
            all.iter().any(|i| matches!(i, IrInstr::LoadOff { .. })),
            "no LoadOff"
        );
        let err = lower_src("fn main() -> String { String::from(\"x\") }").unwrap_err();
        assert!(err.contains("fn main"), "{err}");
    }

    #[test]
    fn struct_tuple_and_enum_construction_lower() {
        // B0a: a struct is passed by pointer and returned through
        // the hidden out-pointer (`ret_ptr_temp` is set, fields
        // move through `LoadOff`/`StoreOff`); a tuple literal
        // flattens to consecutive slots; a user-enum constructor
        // emits `EnumNewMulti` with the variant's index as tag.
        let ir = lower_src(
            "struct P { x: i32, y: i32 }
             enum E { A(i32), B(i32, i32) }
             fn mk(p: P) -> P { return P { x: p.x + 1, y: p.y }; }
             fn main() { let t = (1, 2); let e = E::B(t.0, t.1); let q = mk(P { x: 1, y: 2 }); }",
        )
        .unwrap();
        let mk = ir.fns.iter().find(|f| f.name == "mk").unwrap();
        assert!(mk.ret_ptr_temp.is_some(), "mk has no out-pointer");
        assert!(
            mk.instrs
                .iter()
                .any(|i| matches!(i, IrInstr::LoadOff { .. })),
            "no LoadOff in mk"
        );
        assert!(
            mk.instrs
                .iter()
                .any(|i| matches!(i, IrInstr::StoreOff { .. })),
            "no StoreOff in mk"
        );
        let all: Vec<&IrInstr> = ir
            .fns
            .iter()
            .flat_map(|f| f.instrs.iter())
            .collect();
        assert!(
            all.iter().any(|i| matches!(
                i,
                IrInstr::EnumNewMulti { tag: 1, .. }
            )),
            "no EnumNewMulti for E::B"
        );
        assert!(
            all.iter().any(|i| matches!(i, IrInstr::Call { .. })),
            "no Call for mk"
        );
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
    fn hashmap_lowers_to_header_box_and_chain_ops() {
        // B0c (G-10): a map lowers to an `EnumNewMulti` header box
        // with `VecNew` buckets, and its operations lower to IR
        // sequences over the header's `Vec`s (no new instructions).
        let ir = lower_src(
            "fn main() {
                let mut m: HashMap<String, i32> = HashMap::new();
                m.insert(\"a\", 1);
                let v = m.get(\"a\");
                let c = m.contains(\"a\");
                let r = m.remove(\"a\");
                println!(\"{} {} {}\", m.len(), c, r);
            }",
        )
        .unwrap();
        let main = ir.fns.iter().find(|f| f.name == "main").unwrap();
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::EnumNewMulti { .. }
        )));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Bin {
                op: IrBinOp::StrEq,
                ..
            }
        )));
        assert!(main.instrs.iter().any(|i| matches!(
            i,
            IrInstr::EnumNew { tag: 1, .. }
        )));
        // A `HashMap` of an unsupported value type is a clear
        // codegen error, not a miscompile.
        let err = lower_src(
            "fn main() { let m: HashMap<String, Vec<i32>> = HashMap::new(); }",
        )
        .unwrap_err();
        assert!(err.contains("HashMap<String, Vec"), "{err}");
        let err = lower_src(
            "fn main() { let m: HashMap<i32, i32> = HashMap::new(); }",
        )
        .unwrap_err();
        assert!(err.contains("keys must be `String`"), "{err}");
    }

    #[test]
    fn codegen_errors_carry_source_locations() {
        // B0c (G-35): a codegen rejection reports the enclosing
        // statement's line (and the function's line for a
        // signature-level rejection), not just the message.
        let lower_loc = |src: &str| {
            let prog = parser::parse(src).unwrap();
            lower(&prog).unwrap_err()
        };
        // Unsupported type in a `let` on line 2.
        let err = lower_loc("fn main() {\n    let v: Vec<Vec<i32>> = Vec::new();\n}");
        assert_eq!(err.line, 2, "{err:?}");
        assert_eq!(err.col, 1, "{err:?}");
        assert!(err.message.contains("Vec<Vec"), "{err:?}");
        // A float `%` on line 3, inside a nested block (v1.1:
        // float literals lower fine now; `%` on floats does not).
        let err = lower_loc(
            "fn main() {\n    if true {\n        let x = 1.5 % 2.0;\n    }\n}",
        );
        assert_eq!(err.line, 3, "{err:?}");
        assert!(err.message.contains("floats"), "{err:?}");
        // An unsupported construct in a helper fn on line 5, not in
        // `main` — the location is the construct's, not the entry
        // point's.
        let err = lower_loc(
            "fn helper() -> i32 {\n    let a = [1, 2, 3];\n    a[0]\n}\nfn main() {\n    let v: Vec<Vec<i32>> = Vec::new();\n}",
        );
        assert_eq!(err.line, 6, "{err:?}");
        // A signature-level rejection reports the fn's line (v1.1:
        // `f64` parameters are supported now, so this uses a
        // `Vec<Vec<i32>>` parameter instead).
        let err = lower_loc("fn f(x: Vec<Vec<i32>>) -> i32 { 0 }\nfn main() {}");
        assert_eq!(err.line, 1, "{err:?}");
        assert!(err.message.contains("Vec<Vec"), "{err:?}");
        // A missing `fn main` has no location (line 0).
        let err = lower_loc("fn f() {}");
        assert_eq!(err.line, 0, "{err:?}");
        assert!(err.message.contains("no `fn main`"), "{err:?}");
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
        // B0c (G-29): `&Vec<T>` as a written type is supported now
        // (a `&self` / `&mut self` method receiver): it lowers to a
        // pointer to the Vec value's slot.
        let ir = lower_src("fn f(v: &Vec<i32>) -> i32 { v[0] } fn main() {}").unwrap();
        let f = ir.fns.iter().find(|f| f.name == "f").unwrap();
        assert_eq!(
            f.params,
            vec![(
                "v".to_string(),
                IrTy::Ptr(Box::new(IrTy::Vec(Box::new(IrTy::Int))))
            )]
        );
        assert!(f.instrs.iter().any(|i| matches!(
            i,
            IrInstr::VecIndexAddr { .. }
        )));
    }

    #[test]
    fn net_write_all_slice_box_is_freed_or_never_built() {
        // docs/design/NET.md §7 Q15: the `&Vec<u8>` -> `&[u8]` slice box was
        // never freed — 16 bytes leaked per `write_all` call.
        // A whole-`&v` borrow now reads (data, len) straight from
        // the Vec, so no box is allocated at all; a ranged borrow
        // still builds one, but it is dropped right after the call.
        let slice_news = |f: &crate::ir::IrFn| {
            f.instrs
                .iter()
                .filter(|i| {
                    matches!(
                        i,
                        IrInstr::SliceNew { .. } | IrInstr::SliceOfArray { .. }
                    )
                })
                .count()
        };
        let slice_drops = |f: &crate::ir::IrFn| {
            f.instrs
                .iter()
                .filter(|i| {
                    matches!(i, IrInstr::Drop { kind: DropKind::Slice, .. })
                })
                .count()
        };

        // Whole borrow: no slice box, `write_all` reads the Vec.
        let ir = lower_src(
            "fn f(s: TcpStream, v: Vec<i32>) { let _ = s.write_all(&v); } fn main() {}",
        )
        .unwrap();
        let f = ir.fns.iter().find(|f| f.name == "f").unwrap();
        assert_eq!(slice_news(f), 0, "{ir}");
        assert_eq!(slice_drops(f), 0, "{ir}");
        assert!(f.instrs.iter().any(|i| matches!(
            i,
            IrInstr::Call { name, .. } if name == "ferra_net_tcp_write_all"
        )));

        // Ranged borrow: one box, dropped right after the call,
        // and the dropped temp is the box itself.
        let ir = lower_src(
            "fn f(s: TcpStream, v: Vec<i32>) { let _ = s.write_all(&v[0..2]); } fn main() {}",
        )
        .unwrap();
        let f = ir.fns.iter().find(|f| f.name == "f").unwrap();
        assert_eq!(slice_news(f), 1, "{ir}");
        assert_eq!(slice_drops(f), 1, "{ir}");
        let box_dest = f.instrs.iter().find_map(|i| match i {
            IrInstr::SliceNew { dest, .. } => Some(*dest),
            _ => None,
        });
        let drop_src = f.instrs.iter().find_map(|i| match i {
            IrInstr::Drop {
                src,
                kind: DropKind::Slice,
            } => Some(*src),
            _ => None,
        });
        assert_eq!(box_dest, drop_src, "{ir}");
        let call_pos = f
            .instrs
            .iter()
            .position(|i| {
                matches!(i, IrInstr::Call { name, .. } if name == "ferra_net_tcp_write_all")
            })
            .unwrap();
        let drop_pos = f
            .instrs
            .iter()
            .position(|i| matches!(i, IrInstr::Drop { kind: DropKind::Slice, .. }))
            .unwrap();
        assert!(drop_pos > call_pos, "{ir}");

        // An owned slice is dropped exactly once, by its owner —
        // not by the `write_all` call that borrowed it.
        let ir = lower_src(
            "fn f(s: TcpStream, v: Vec<i32>) { let t = &v; let _ = s.write_all(t); } fn main() {}",
        )
        .unwrap();
        let f = ir.fns.iter().find(|f| f.name == "f").unwrap();
        assert_eq!(slice_news(f), 1, "{ir}");
        assert_eq!(slice_drops(f), 1, "{ir}");

        // A `&Vec<u8>` parameter never builds a box either (the
        // `Ptr` path loads the Vec directly), so nothing is dropped.
        let ir = lower_src(
            "fn f(s: TcpStream, v: &Vec<i32>) { let _ = s.write_all(v); } fn main() {}",
        )
        .unwrap();
        let f = ir.fns.iter().find(|f| f.name == "f").unwrap();
        assert_eq!(slice_news(f), 0, "{ir}");
        assert_eq!(slice_drops(f), 0, "{ir}");
    }

    #[test]
    fn net_send_to_and_write_bytes_share_the_slice_box_fix() {
        // Same leak class as `write_all` (docs/design/NET.md §7 Q15):
        // `send_to` and `std::fs::write_bytes` consumed a fresh
        // slice box and never freed it either.
        let slice_news = |f: &crate::ir::IrFn| {
            f.instrs
                .iter()
                .filter(|i| {
                    matches!(
                        i,
                        IrInstr::SliceNew { .. } | IrInstr::SliceOfArray { .. }
                    )
                })
                .count()
        };
        let slice_drops = |f: &crate::ir::IrFn| {
            f.instrs
                .iter()
                .filter(|i| {
                    matches!(i, IrInstr::Drop { kind: DropKind::Slice, .. })
                })
                .count()
        };
        let ir = lower_src(
            "fn g(u: UdpSocket, v: Vec<i32>) { let _ = u.send_to(&v, \"127.0.0.1:1\"); let _ = u.send_to(&v[0..1], \"127.0.0.1:1\"); } fn main() {}",
        )
        .unwrap();
        let g = ir.fns.iter().find(|f| f.name == "g").unwrap();
        assert_eq!(slice_news(g), 1, "{ir}");
        assert_eq!(slice_drops(g), 1, "{ir}");
        let ir = lower_src(
            "fn h(v: Vec<i32>) { let _ = std::fs::write_bytes(\"x\", &v); let _ = std::fs::write_bytes(\"x\", &v[0..1]); } fn main() {}",
        )
        .unwrap();
        let h = ir.fns.iter().find(|f| f.name == "h").unwrap();
        assert_eq!(slice_news(h), 1, "{ir}");
        assert_eq!(slice_drops(h), 1, "{ir}");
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
