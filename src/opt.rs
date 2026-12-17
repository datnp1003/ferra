// Ferra IR optimiser — v4.9 (docs/design/V4.9.md).
//
// One pass pipeline over `IrProgram`, run after lowering and
// before codegen, mirrored exactly by
// `ferra-src-clean/ir_opt.fer` (`ir_optimise`) in the
// Ferra-written compiler. No new IR instruction kinds: every
// transform is expressed with existing instructions, so no
// emitter needs a new case.
//
// Stage 1 (this file's first version): per function, iterated
// to a fixed point —
//   * constant folding/propagation (never div/mod by zero:
//     the runtime panic must still fire; shifts fold only
//     for counts in 0..64),
//   * copy propagation within a basic block,
//   * algebraic simplification (wrapping-integer safe,
//     never floats),
//   * dead-code elimination (pure instructions whose dest
//     temp has no uses anywhere in the function, iterated),
//   * unreachable-block elimination, jump threading, and
//     fallthrough jump removal.
//
// Correctness rules (V4.9.md §2): temps are mutable slots,
// not SSA. A fact about a temp is valid only until the temp
// is redefined, control merges (a label), or an instruction
// that can write through a pointer runs (call, store, asm,
// volatile, drop — a drop zeroes its slot — `VecPush`,
// which rewrites the Vec temp). Multi-slot values occupy
// consecutive temps; a `Simd` instruction defines/uses both
// slots of its vector operands. Side-effecting instructions
// (calls, stores, drops, prints, pushes, volatile, asm,
// exit, and anything that can panic) are never removed.

use crate::ir::{IrBinOp, IrFn, IrInstr, IrProgram, IrUnOp, LabelId, SimdOp, Temp};
use std::collections::HashMap;

/// Optimise a whole program in place.
pub fn optimise(prog: &mut IrProgram) {
    for f in &mut prog.fns {
        optimise_fn(f);
    }
    // Fresh label ids for inlining must not collide with
    // existing ones (labels are program-unique from
    // lowering).
    let mut next_label: LabelId = 0;
    for f in &prog.fns {
        for ins in &f.instrs {
            let l = match ins {
                IrInstr::Jump { label }
                | IrInstr::JumpIf { label, .. }
                | IrInstr::JumpIfNot { label, .. }
                | IrInstr::Label(label) => Some(*label),
                _ => None,
            };
            if let Some(l) = l {
                if l >= next_label {
                    next_label = l + 1;
                }
            }
        }
    }
    for _ in 0..3 {
        let changed = inline_round(prog, &mut next_label);
        if changed.iter().all(|c| !*c) {
            break;
        }
        for (f, c) in prog.fns.iter_mut().zip(changed.iter()) {
            if *c {
                optimise_fn(f);
            }
        }
    }
    // Stage 5 layout runs last: rotation removes the
    // unconditional back-edge jump that BCE/LICM recognise
    // loops by, so it must not feed back into optimise_fn.
    for f in &mut prog.fns {
        panic_layout(f);
        rotate_loops(f, &mut next_label);
    }
}

fn optimise_fn(f: &mut IrFn) {
    // Fixed point, bounded: each round must shrink the
    // instruction list or change it; stop when a round
    // changes nothing (tracked by instruction count + a
    // cheap fingerprint of kinds/dests).
    for _ in 0..8 {
        let before = fingerprint(&f.instrs);
        local_simplify(f);
        bounds_check_elim(f);
        licm(f);
        copy_back_elim(f);
        remove_unreachable(f);
        thread_jumps(f);
        dead_code_elim(f);
        if fingerprint(&f.instrs) == before {
            break;
        }
    }
}

fn fingerprint(instrs: &[IrInstr]) -> (usize, u64) {
    // Cheap structural hash (kind discriminant + def/use
    // temps + immediate payloads): enough to detect whether
    // a round changed anything, without formatting.
    let mut h: u64 = 0xcbf29ce484222325;
    let mut mix = |h: &mut u64, v: u64| {
        *h ^= v.wrapping_add(0x9e3779b97f4a7c15);
        *h = h.wrapping_mul(0x100000001b3);
    };
    let mut buf = Vec::new();
    for ins in instrs {
        mix(&mut h, {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            std::mem::discriminant(ins).hash(&mut hasher);
            hasher.finish()
        });
        buf.clear();
        defs(ins, &mut buf);
        for t in &buf {
            mix(&mut h, *t as u64 + 1);
        }
        buf.clear();
        uses(ins, &mut buf);
        for t in &buf {
            mix(&mut h, *t as u64 + 0x10001);
        }
        match ins {
            IrInstr::Const { val, .. } => mix(&mut h, *val as u64),
            IrInstr::FloatConst { bits, .. } => mix(&mut h, *bits),
            IrInstr::Bin { op, .. } => mix(&mut h, *op as u64),
            IrInstr::Un { op, .. } => mix(&mut h, *op as u64),
            IrInstr::Jump { label }
            | IrInstr::JumpIf { label, .. }
            | IrInstr::JumpIfNot { label, .. }
            | IrInstr::Label(label) => mix(&mut h, *label as u64),
            IrInstr::LoadOff { offset, .. }
            | IrInstr::StoreOff { offset, .. } => mix(&mut h, *offset as u64),
            IrInstr::IndexAddr { len, .. } => mix(&mut h, *len as u64),
            IrInstr::Simd { op, kind, .. } => {
                mix(&mut h, *op as u64);
                mix(&mut h, *kind as u64);
            }
            IrInstr::Call { name, .. } | IrInstr::FnAddr { name, .. } => {
                for b in name.bytes() {
                    mix(&mut h, b as u64);
                }
            }
            _ => {}
        }
    }
    (instrs.len(), h)
}

// ---------- instruction classification ----------

/// Temps defined by an instruction (written slots). A `Drop`
/// zeroes its slot and `VecPush` rewrites the Vec temp, so
/// both count as definitions of those temps.
pub fn defs(ins: &IrInstr, out: &mut Vec<Temp>) {
    match ins {
        IrInstr::Const { dest, .. }
        | IrInstr::FloatConst { dest, .. }
        | IrInstr::IntToFloat { dest, .. }
        | IrInstr::FloatToInt { dest, .. }
        | IrInstr::FloatToFloat { dest, .. }
        | IrInstr::StrConst { dest, .. }
        | IrInstr::Copy { dest, .. }
        | IrInstr::Bin { dest, .. }
        | IrInstr::Un { dest, .. }
        | IrInstr::Load { dest, .. }
        | IrInstr::LoadOff { dest, .. }
        | IrInstr::AddrOf { dest, .. }
        | IrInstr::FnAddr { dest, .. }
        | IrInstr::VTableAddr { dest, .. }
        | IrInstr::StrFrom { dest, .. }
        | IrInstr::BoxNew { dest, .. }
        | IrInstr::IndexAddr { dest, .. }
        | IrInstr::StrLen { dest, .. }
        | IrInstr::VecNew { dest }
        | IrInstr::VecLen { dest, .. }
        | IrInstr::VecData { dest, .. }
        | IrInstr::VecIndexAddr { dest, .. }
        | IrInstr::SliceNew { dest, .. }
        | IrInstr::SliceLen { dest, .. }
        | IrInstr::SliceData { dest, .. }
        | IrInstr::SliceIndexAddr { dest, .. }
        | IrInstr::EnumNew { dest, .. }
        | IrInstr::EnumTag { dest, .. }
        | IrInstr::EnumPayload { dest, .. }
        | IrInstr::EnumNewMulti { dest, .. }
        | IrInstr::StrIndex { dest, .. }
        | IrInstr::SliceOfArray { dest, .. }
        | IrInstr::LoadSized { dest, .. }
        | IrInstr::VolatileLoad { dest, .. } => out.push(*dest),
        IrInstr::Call { dest, .. } | IrInstr::DynCall { dest, .. } => {
            if let Some(d) = dest {
                out.push(*d);
            }
        }
        IrInstr::Drop { src, .. } => out.push(*src),
        IrInstr::VecPush { vec, .. } => out.push(*vec),
        IrInstr::Simd { dest, op, .. } => {
            if *op != SimdOp::Store {
                out.push(*dest);
                // Vector results occupy two slots; scalar
                // results (extract/reduce/any/all) one.
                if !matches!(
                    op,
                    SimdOp::Extract | SimdOp::ReduceAdd | SimdOp::Any | SimdOp::All
                ) {
                    out.push(dest + 1);
                }
            }
        }
        // An asm block writes through the address temps of
        // its out/inout operands; it defines no temp itself
        // (and is a barrier, so facts do not cross it).
        IrInstr::Asm { .. } => {}
        IrInstr::Store { .. }
        | IrInstr::StoreOff { .. }
        | IrInstr::StoreSized { .. }
        | IrInstr::VolatileStore { .. }
        | IrInstr::Print { .. }
        | IrInstr::PrintLit { .. }
        | IrInstr::PrintNewline { .. }
        | IrInstr::Jump { .. }
        | IrInstr::JumpIf { .. }
        | IrInstr::JumpIfNot { .. }
        | IrInstr::Label(_)
        | IrInstr::Return { .. }
        | IrInstr::Exit { .. } => {}
    }
}

/// Temps read by an instruction. `AddrOf`'s source and
/// `Drop`'s source count as uses (the slot must stay), even
/// though copy propagation must not rewrite them (see
/// `map_uses`).
pub fn uses(ins: &IrInstr, out: &mut Vec<Temp>) {
    match ins {
        IrInstr::Copy { src, .. }
        | IrInstr::Un { src, .. }
        | IrInstr::IntToFloat { src, .. }
        | IrInstr::FloatToInt { src, .. }
        | IrInstr::FloatToFloat { src, .. }
        | IrInstr::StrFrom { src, .. }
        | IrInstr::BoxNew { src, .. }
        | IrInstr::StrLen { src, .. }
        | IrInstr::VecLen { src, .. }
        | IrInstr::VecData { src, .. }
        | IrInstr::SliceLen { src, .. }
        | IrInstr::SliceData { src, .. }
        | IrInstr::EnumTag { src, .. }
        | IrInstr::EnumPayload { src, .. }
        | IrInstr::AddrOf { src, .. }
        | IrInstr::Drop { src, .. }
        | IrInstr::Print { src, .. } => out.push(*src),
        IrInstr::Bin { lhs, rhs, .. } => {
            out.push(*lhs);
            out.push(*rhs);
        }
        IrInstr::Load { addr, .. }
        | IrInstr::LoadSized { addr, .. }
        | IrInstr::VolatileLoad { src: addr, .. } => out.push(*addr),
        IrInstr::Store { addr, src } | IrInstr::StoreSized { addr, src, .. } => {
            out.push(*addr);
            out.push(*src);
        }
        IrInstr::LoadOff { base, .. } => out.push(*base),
        IrInstr::StoreOff { base, src, .. } => {
            out.push(*base);
            out.push(*src);
        }
        IrInstr::VolatileStore { src, val, .. } => {
            out.push(*src);
            out.push(*val);
        }
        IrInstr::IndexAddr { base, index, .. }
        | IrInstr::VecIndexAddr { base, index, .. }
        | IrInstr::SliceIndexAddr { base, index, .. }
        | IrInstr::StrIndex { base, index, .. } => {
            out.push(*base);
            out.push(*index);
        }
        IrInstr::VecPush { vec, elem } => {
            out.push(*vec);
            out.push(*elem);
        }
        IrInstr::SliceNew {
            data,
            len,
            start,
            end,
            ..
        }
        | IrInstr::SliceOfArray {
            data,
            len,
            start,
            end,
            ..
        } => {
            out.push(*data);
            out.push(*len);
            out.push(*start);
            out.push(*end);
        }
        IrInstr::EnumNew { payload, .. } => out.push(*payload),
        IrInstr::EnumNewMulti { payloads, .. } => out.extend(payloads.iter().copied()),
        IrInstr::Call { args, .. } => out.extend(args.iter().copied()),
        IrInstr::DynCall { fn_ptr, args, .. } => {
            out.push(*fn_ptr);
            out.extend(args.iter().copied());
        }
        IrInstr::JumpIf { cond, .. } | IrInstr::JumpIfNot { cond, .. } => {
            out.push(*cond)
        }
        IrInstr::Return { src } => {
            if let Some(s) = src {
                out.push(*s);
            }
        }
        IrInstr::Simd { op, a, b, c, .. } => {
            // Vector operands read both slots; scalar operands
            // (splat value, extract/insert index and value,
            // load/store offset) read one. Unused operands are
            // 0 and must not count as uses of temp 0.
            let vec2 = |out: &mut Vec<Temp>, t: Temp| {
                out.push(t);
                out.push(t + 1);
            };
            match op {
                SimdOp::Add
                | SimdOp::Sub
                | SimdOp::Mul
                | SimdOp::Div
                | SimdOp::BitAnd
                | SimdOp::BitOr
                | SimdOp::BitXor
                | SimdOp::CmpEq
                | SimdOp::CmpNe
                | SimdOp::CmpLt
                | SimdOp::CmpLe
                | SimdOp::CmpGt
                | SimdOp::CmpGe => {
                    vec2(out, *a);
                    vec2(out, *b);
                }
                SimdOp::Neg | SimdOp::ReduceAdd | SimdOp::Any | SimdOp::All => {
                    vec2(out, *a)
                }
                SimdOp::Splat => out.push(*a),
                SimdOp::Extract => {
                    vec2(out, *a);
                    out.push(*b);
                }
                SimdOp::Insert => {
                    vec2(out, *a);
                    out.push(*b);
                    out.push(*c);
                }
                SimdOp::Select => {
                    vec2(out, *a);
                    vec2(out, *b);
                    vec2(out, *c);
                }
                SimdOp::Load => {
                    out.push(*a);
                    out.push(*b);
                }
                SimdOp::Store => {
                    vec2(out, *a);
                    out.push(*b);
                    out.push(*c);
                }
            }
        }
        IrInstr::Asm { operands, .. } => {
            for o in operands {
                if o.kind != crate::ir::AsmIrOpKind::Const {
                    out.push(o.temp);
                }
            }
        }
        IrInstr::Const { .. }
        | IrInstr::FloatConst { .. }
        | IrInstr::StrConst { .. }
        | IrInstr::FnAddr { .. }
        | IrInstr::VTableAddr { .. }
        | IrInstr::VecNew { .. }
        | IrInstr::PrintLit { .. }
        | IrInstr::PrintNewline { .. }
        | IrInstr::Jump { .. }
        | IrInstr::Label(_)
        | IrInstr::Exit { .. } => {}
    }
}

/// Rewrite read operands through `f` (copy propagation).
/// `AddrOf`'s source (the slot's identity is the value),
/// `Drop`'s source (the slot is zeroed), and `VecPush`'s
/// Vec temp (the slot is rewritten) are never rewritten.
fn map_uses(ins: &mut IrInstr, f: &dyn Fn(Temp) -> Temp) {
    match ins {
        IrInstr::Copy { src, .. }
        | IrInstr::Un { src, .. }
        | IrInstr::IntToFloat { src, .. }
        | IrInstr::FloatToInt { src, .. }
        | IrInstr::FloatToFloat { src, .. }
        | IrInstr::StrFrom { src, .. }
        | IrInstr::BoxNew { src, .. }
        | IrInstr::StrLen { src, .. }
        | IrInstr::VecLen { src, .. }
        | IrInstr::VecData { src, .. }
        | IrInstr::SliceLen { src, .. }
        | IrInstr::SliceData { src, .. }
        | IrInstr::EnumTag { src, .. }
        | IrInstr::EnumPayload { src, .. }
        | IrInstr::Print { src, .. } => *src = f(*src),
        IrInstr::Bin { lhs, rhs, .. } => {
            *lhs = f(*lhs);
            *rhs = f(*rhs);
        }
        IrInstr::Load { addr, .. }
        | IrInstr::LoadSized { addr, .. }
        | IrInstr::VolatileLoad { src: addr, .. } => *addr = f(*addr),
        IrInstr::Store { addr, src } | IrInstr::StoreSized { addr, src, .. } => {
            *addr = f(*addr);
            *src = f(*src);
        }
        IrInstr::LoadOff { base, .. } => *base = f(*base),
        IrInstr::StoreOff { base, src, .. } => {
            *base = f(*base);
            *src = f(*src);
        }
        IrInstr::VolatileStore { src, val, .. } => {
            *src = f(*src);
            *val = f(*val);
        }
        // IndexAddr's base is the first slot of a stack
        // array: substituting a copy source would read the
        // wrong elements, so only the index is rewritten.
        IrInstr::IndexAddr { index, .. } => *index = f(*index),
        IrInstr::VecIndexAddr { base, index, .. }
        | IrInstr::SliceIndexAddr { base, index, .. }
        | IrInstr::StrIndex { base, index, .. } => {
            *base = f(*base);
            *index = f(*index);
        }
        IrInstr::VecPush { elem, .. } => *elem = f(*elem),
        IrInstr::SliceNew {
            data,
            len,
            start,
            end,
            ..
        } => {
            *data = f(*data);
            *len = f(*len);
            *start = f(*start);
            *end = f(*end);
        }
        // SliceOfArray's data is a stack array base (see
        // IndexAddr above): not rewritten.
        IrInstr::SliceOfArray {
            len, start, end, ..
        } => {
            *len = f(*len);
            *start = f(*start);
            *end = f(*end);
        }
        IrInstr::EnumNew { payload, .. } => *payload = f(*payload),
        IrInstr::EnumNewMulti { payloads, .. } => {
            for p in payloads.iter_mut() {
                *p = f(*p);
            }
        }
        IrInstr::Call { args, .. } => {
            for a in args.iter_mut() {
                *a = f(*a);
            }
        }
        IrInstr::DynCall { fn_ptr, args, .. } => {
            *fn_ptr = f(*fn_ptr);
            for a in args.iter_mut() {
                *a = f(*a);
            }
        }
        IrInstr::JumpIf { cond, .. } | IrInstr::JumpIfNot { cond, .. } => {
            *cond = f(*cond)
        }
        IrInstr::Return { src } => {
            if let Some(s) = src {
                *s = f(*s);
            }
        }
        IrInstr::Simd { op, a, b, c, .. } => match op {
            // Only scalar operands are rewritten: a vector
            // operand's two slots must stay consecutive, and
            // the copy source of one slot says nothing about
            // the next.
            SimdOp::Splat => *a = f(*a),
            SimdOp::Extract => *b = f(*b),
            SimdOp::Insert => {
                *b = f(*b);
                *c = f(*c);
            }
            SimdOp::Load => {
                *a = f(*a);
                *b = f(*b);
            }
            SimdOp::Store => {
                *b = f(*b);
                *c = f(*c);
            }
            _ => {}
        },
        IrInstr::Asm { operands, .. } => {
            for o in operands.iter_mut() {
                if o.kind == crate::ir::AsmIrOpKind::In {
                    o.temp = f(o.temp);
                }
            }
        }
        _ => {}
    }
}

/// True when the instruction can write through a pointer or
/// otherwise invalidate facts about temps (V4.9.md §2).
fn is_barrier(ins: &IrInstr) -> bool {
    matches!(
        ins,
        IrInstr::Call { .. }
            | IrInstr::DynCall { .. }
            | IrInstr::Store { .. }
            | IrInstr::StoreOff { .. }
            | IrInstr::StoreSized { .. }
            | IrInstr::VolatileStore { .. }
            | IrInstr::VolatileLoad { .. }
            | IrInstr::Asm { .. }
            | IrInstr::Drop { .. }
            | IrInstr::VecPush { .. }
    ) || matches!(ins, IrInstr::Simd { op: SimdOp::Store, .. })
}

/// True when the instruction has no side effect and cannot
/// panic, so it may be removed when its dest is unused.
fn is_pure(ins: &IrInstr) -> bool {
    match ins {
        IrInstr::Const { .. }
        | IrInstr::FloatConst { .. }
        | IrInstr::StrConst { .. }
        | IrInstr::Copy { .. }
        | IrInstr::Un { .. }
        | IrInstr::IntToFloat { .. }
        | IrInstr::FloatToInt { .. }
        | IrInstr::FloatToFloat { .. }
        | IrInstr::Load { .. }
        | IrInstr::LoadOff { .. }
        | IrInstr::LoadSized { .. }
        | IrInstr::AddrOf { .. }
        | IrInstr::FnAddr { .. }
        | IrInstr::VTableAddr { .. }
        | IrInstr::StrLen { .. }
        | IrInstr::VecLen { .. }
        | IrInstr::VecData { .. }
        | IrInstr::SliceLen { .. }
        | IrInstr::SliceData { .. }
        | IrInstr::EnumTag { .. }
        | IrInstr::EnumPayload { .. } => true,
        // Integer div/mod can panic (divisor zero).
        IrInstr::Bin { op, .. } => !matches!(op, IrBinOp::Div | IrBinOp::Mod),
        IrInstr::Simd { op, kind, .. } => {
            // Store writes memory; integer divide can panic.
            *op != SimdOp::Store && !(*op == SimdOp::Div && !kind.is_float())
        }
        _ => false,
    }
}

// ---------- stage 1: local simplify ----------

fn const_binop(op: IrBinOp, l: i64, r: i64) -> Option<i64> {
    use IrBinOp::*;
    Some(match op {
        Add => l.wrapping_add(r),
        Sub => l.wrapping_sub(r),
        Mul => l.wrapping_mul(r),
        Div => {
            if r == 0 {
                return None;
            }
            l.wrapping_div(r)
        }
        Mod => {
            if r == 0 {
                return None;
            }
            l.wrapping_rem(r)
        }
        Eq => (l == r) as i64,
        Ne => (l != r) as i64,
        Lt => (l < r) as i64,
        Le => (l <= r) as i64,
        Gt => (l > r) as i64,
        Ge => (l >= r) as i64,
        BitAnd => l & r,
        BitOr => l | r,
        BitXor => l ^ r,
        Shl => {
            if !(0..64).contains(&r) {
                return None;
            }
            l.wrapping_shl(r as u32)
        }
        Shr => {
            if !(0..64).contains(&r) {
                return None;
            }
            l.wrapping_shr(r as u32)
        }
        // String/float ops never fold here (operands are not
        // integer constants in the tracker's sense).
        StrEq | StrNe | StrCmp | FAdd | FSub | FMul | FDiv | FEq | FNe | FLt
        | FLe | FGt | FGe => return None,
    })
}

fn is_float_binop(op: IrBinOp) -> bool {
    matches!(
        op,
        IrBinOp::FAdd
            | IrBinOp::FSub
            | IrBinOp::FMul
            | IrBinOp::FDiv
            | IrBinOp::FEq
            | IrBinOp::FNe
            | IrBinOp::FLt
            | IrBinOp::FLe
            | IrBinOp::FGt
            | IrBinOp::FGe
    )
}

/// Basic-block-local constant/copy propagation, folding, and
/// algebraic simplification. Facts are keyed by an epoch that
/// increments at every label and barrier, so no fact crosses
/// a merge point or a possible write through a pointer.
fn local_simplify(f: &mut IrFn) {
    let n = (f.ntemps as usize).max(1);
    // known[temp] = (value, epoch); copy_of[temp] =
    // (source, epoch, source def-version).
    let mut known: Vec<Option<(i64, u32)>> = vec![None; n];
    let mut copy_of: Vec<Option<(Temp, u32, u32)>> = vec![None; n];
    let mut def_ver: Vec<u32> = vec![0; n];
    let mut epoch: u32 = 1;
    let mut i = 0;
    while i < f.instrs.len() {
        // Grow trackers if inlining (stage 2) raised ntemps
        // beyond the original allocation.
        let need = (f.ntemps as usize).max(1);
        if known.len() < need {
            known.resize(need, None);
            copy_of.resize(need, None);
            def_ver.resize(need, 0);
        }
        let ins = f.instrs[i].clone();
        match &ins {
            IrInstr::Label(_) => {
                epoch += 1;
                i += 1;
                continue;
            }
            _ => {}
        }
        // Copy-propagate read operands.
        {
            let epoch_c = epoch;
            let resolve = |t: Temp| -> Temp {
                let mut cur = t;
                for _ in 0..16 {
                    match copy_of.get(cur as usize).copied().flatten() {
                        Some((src, e, v))
                            if e == epoch_c
                                && def_ver.get(src as usize).copied().unwrap_or(0)
                                    == v
                                && src != cur =>
                        {
                            cur = src;
                        }
                        _ => break,
                    }
                }
                cur
            };
            map_uses(&mut f.instrs[i], &resolve);
        }
        let ins = f.instrs[i].clone();
        let known_of = |known: &Vec<Option<(i64, u32)>>, t: Temp| -> Option<i64> {
            match known.get(t as usize).copied().flatten() {
                Some((v, e)) if e == epoch => Some(v),
                _ => None,
            }
        };
        // Fold / simplify the instruction itself.
        let mut replacement: Option<Option<IrInstr>> = None; // Some(None) = remove
        match &ins {
            IrInstr::Copy { dest, src } => {
                if dest == src {
                    replacement = Some(None);
                } else if let Some(v) = known_of(&known, *src) {
                    replacement = Some(Some(IrInstr::Const {
                        dest: *dest,
                        val: v,
                    }));
                }
            }
            IrInstr::Bin {
                dest,
                op,
                lhs,
                rhs,
            } => {
                let lk = known_of(&known, *lhs);
                let rk = known_of(&known, *rhs);
                if let (Some(l), Some(r)) = (lk, rk) {
                    if let Some(v) = const_binop(*op, l, r) {
                        replacement = Some(Some(IrInstr::Const {
                            dest: *dest,
                            val: v,
                        }));
                    }
                }
                if replacement.is_none() && !is_float_binop(*op) {
                    use IrBinOp::*;
                    let ident = |t: Temp| {
                        Some(Some(IrInstr::Copy {
                            dest: *dest,
                            src: t,
                        }))
                    };
                    let zero = || {
                        Some(Some(IrInstr::Const {
                            dest: *dest,
                            val: 0,
                        }))
                    };
                    let one = || {
                        Some(Some(IrInstr::Const {
                            dest: *dest,
                            val: 1,
                        }))
                    };
                    replacement = match (op, lk, rk) {
                        (Add, _, Some(0)) | (Sub, _, Some(0)) | (BitOr, _, Some(0))
                        | (BitXor, _, Some(0)) | (Shl, _, Some(0))
                        | (Shr, _, Some(0)) => ident(*lhs),
                        (Add, Some(0), _) | (BitOr, Some(0), _)
                        | (BitXor, Some(0), _) => ident(*rhs),
                        (Mul, _, Some(1)) | (Div, _, Some(1)) => ident(*lhs),
                        (Mul, Some(1), _) => ident(*rhs),
                        (Mul, _, Some(0)) | (Mul, Some(0), _)
                        | (BitAnd, _, Some(0)) | (BitAnd, Some(0), _) => zero(),
                        (BitAnd, _, Some(-1)) => ident(*lhs),
                        (BitAnd, Some(-1), _) => ident(*rhs),
                        // Multiply by a power of two -> shift.
                        (Mul, _, Some(r)) if r > 1 && (r & (r - 1)) == 0 => {
                            // Materialise the shift count in the
                            // rhs temp itself is wrong (it may be
                            // a shared constant temp); only do
                            // this when rhs is a fresh constant
                            // we can rewrite — handled by
                            // rewriting the Const that defined
                            // it is not tracked, so skip here.
                            None
                        }
                        _ => None,
                    };
                    if replacement.is_none() && lhs == rhs {
                        replacement = match op {
                            Sub | BitXor | Ne | Lt | Gt => zero(),
                            Eq | Le | Ge => one(),
                            BitAnd | BitOr => ident(*lhs),
                            _ => None,
                        };
                    }
                }
            }
            IrInstr::Un { dest, op, src } => {
                if let Some(v) = known_of(&known, *src) {
                    let folded = match op {
                        IrUnOp::Neg => Some(v.wrapping_neg()),
                        IrUnOp::NotBool => Some((v == 0) as i64),
                        IrUnOp::NotInt => Some(!v),
                        IrUnOp::NegFloat => None,
                    };
                    if let Some(v) = folded {
                        replacement = Some(Some(IrInstr::Const {
                            dest: *dest,
                            val: v,
                        }));
                    }
                }
            }
            IrInstr::JumpIf { cond, label } => {
                if let Some(v) = known_of(&known, *cond) {
                    replacement = Some(if v != 0 {
                        Some(IrInstr::Jump { label: *label })
                    } else {
                        None
                    });
                }
            }
            IrInstr::JumpIfNot { cond, label } => {
                if let Some(v) = known_of(&known, *cond) {
                    replacement = Some(if v == 0 {
                        Some(IrInstr::Jump { label: *label })
                    } else {
                        None
                    });
                }
            }
            _ => {}
        }
        let barrier = is_barrier(&ins);
        match replacement {
            Some(None) => {
                f.instrs.remove(i);
                // The removed instruction defined nothing that
                // survives (copy-to-self / dead branch), but
                // be conservative about its dest version.
                let mut ds = Vec::new();
                defs(&ins, &mut ds);
                for d in ds {
                    if (d as usize) < def_ver.len() {
                        def_ver[d as usize] += 1;
                        known[d as usize] = None;
                        copy_of[d as usize] = None;
                    }
                }
                continue;
            }
            Some(Some(new_ins)) => {
                f.instrs[i] = new_ins;
            }
            None => {}
        }
        // Record facts from the (possibly rewritten)
        // instruction, then apply barrier invalidation.
        let ins = f.instrs[i].clone();
        let mut ds = Vec::new();
        defs(&ins, &mut ds);
        for d in &ds {
            if (*d as usize) < def_ver.len() {
                def_ver[*d as usize] += 1;
                known[*d as usize] = None;
                copy_of[*d as usize] = None;
            }
        }
        match &ins {
            IrInstr::Const { dest, val } => {
                if (*dest as usize) < known.len() {
                    known[*dest as usize] = Some((*val, epoch));
                }
            }
            IrInstr::Copy { dest, src } => {
                if (*dest as usize) < copy_of.len()
                    && (*src as usize) < def_ver.len()
                {
                    copy_of[*dest as usize] =
                        Some((*src, epoch, def_ver[*src as usize]));
                    if let Some(v) = known_of(&known, *src) {
                        known[*dest as usize] = Some((v, epoch));
                    }
                }
            }
            _ => {}
        }
        if barrier {
            epoch += 1;
        }
        // A jump ends the block for fact purposes (the next
        // instruction is reachable only via a label, which
        // bumps the epoch anyway; bump here too so fallthrough
        // after a conditional jump keeps no stale fact about
        // temps the taken path could have changed — the
        // fallthrough path itself did not change them, but
        // the merge at the target label is what matters and
        // it bumps. Conditional jumps therefore do not bump.)
        i += 1;
    }
}

// ---------- unreachable / jump threading / DCE ----------

fn label_positions(instrs: &[IrInstr]) -> HashMap<LabelId, usize> {
    let mut map = HashMap::new();
    for (i, ins) in instrs.iter().enumerate() {
        if let IrInstr::Label(l) = ins {
            map.insert(*l, i);
        }
    }
    map
}

fn remove_unreachable(f: &mut IrFn) {
    if f.instrs.is_empty() {
        return;
    }
    let labels = label_positions(&f.instrs);
    let mut reach = vec![false; f.instrs.len()];
    let mut stack = vec![0usize];
    while let Some(i) = stack.pop() {
        if i >= f.instrs.len() || reach[i] {
            continue;
        }
        reach[i] = true;
        match &f.instrs[i] {
            IrInstr::Jump { label } => {
                if let Some(&t) = labels.get(label) {
                    stack.push(t);
                }
            }
            IrInstr::JumpIf { label, .. } | IrInstr::JumpIfNot { label, .. } => {
                if let Some(&t) = labels.get(label) {
                    stack.push(t);
                }
                stack.push(i + 1);
            }
            IrInstr::Return { .. } | IrInstr::Exit { .. } => {}
            _ => stack.push(i + 1),
        }
    }
    let mut idx = 0;
    f.instrs.retain(|_| {
        let keep = reach[idx];
        idx += 1;
        keep
    });
}

fn thread_jumps(f: &mut IrFn) {
    // Retarget jumps through blocks that are a single
    // unconditional jump; remove jumps to the immediately
    // following label and labels nobody targets.
    for _ in 0..4 {
        let labels = label_positions(&f.instrs);
        let mut changed = false;
        for i in 0..f.instrs.len() {
            let target = match &f.instrs[i] {
                IrInstr::Jump { label }
                | IrInstr::JumpIf { label, .. }
                | IrInstr::JumpIfNot { label, .. } => *label,
                _ => continue,
            };
            // Follow a chain of label->jump, with a cycle cap.
            let mut cur = target;
            for _ in 0..16 {
                let Some(&pos) = labels.get(&cur) else { break };
                // Skip consecutive labels.
                let mut j = pos + 1;
                while j < f.instrs.len()
                    && matches!(f.instrs[j], IrInstr::Label(_))
                {
                    j += 1;
                }
                if j < f.instrs.len() {
                    if let IrInstr::Jump { label: next } = f.instrs[j] {
                        if next != cur {
                            cur = next;
                            continue;
                        }
                    }
                }
                break;
            }
            if cur != target {
                match &mut f.instrs[i] {
                    IrInstr::Jump { label }
                    | IrInstr::JumpIf { label, .. }
                    | IrInstr::JumpIfNot { label, .. } => *label = cur,
                    _ => {}
                }
                changed = true;
            }
        }
        // Remove fallthrough jumps and untargeted labels.
        let mut targeted: Vec<LabelId> = Vec::new();
        for ins in &f.instrs {
            match ins {
                IrInstr::Jump { label }
                | IrInstr::JumpIf { label, .. }
                | IrInstr::JumpIfNot { label, .. } => targeted.push(*label),
                _ => {}
            }
        }
        let mut i = 0;
        while i < f.instrs.len() {
            let remove = match &f.instrs[i] {
                IrInstr::Jump { label }
                | IrInstr::JumpIf { label, .. }
                | IrInstr::JumpIfNot { label, .. } => {
                    // Target label is the next non-label instr.
                    let mut j = i + 1;
                    let mut fall = false;
                    while j < f.instrs.len() {
                        if let IrInstr::Label(l) = f.instrs[j] {
                            if l == *label {
                                fall = true;
                            }
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    fall
                }
                IrInstr::Label(l) => !targeted.contains(l),
                _ => false,
            };
            if remove {
                f.instrs.remove(i);
                changed = true;
            } else {
                i += 1;
            }
        }
        if !changed {
            break;
        }
    }
}

/// Indirect slot uses for DCE: some instructions read slots
/// beyond the temp they name — a stack array's elements
/// (`IndexAddr` base + len, `SliceOfArray` data), and the
/// slots behind an `AddrOf` pointer (a struct/tuple/SIMD
/// value passed by pointer). Those slots must count as used
/// or DCE would delete the stores that initialise them.
/// For `AddrOf`, the extent is recovered from the offset
/// accesses through the pointer (and its copies); if the
/// pointer escapes (call argument, stored, returned, ...),
/// every temp defined before the `AddrOf` from the source
/// slot onward is conservatively marked used — the value's
/// slots were allocated consecutively before its address
/// was taken, so they lie in that range.
fn mark_indirect_uses(f: &IrFn, use_count: &mut [u32]) {
    let n = use_count.len();
    let mut mark = |use_count: &mut [u32], lo: Temp, hi_exclusive: Temp| {
        let mut t = lo;
        while t < hi_exclusive && (t as usize) < n {
            use_count[t as usize] += 1;
            t += 1;
        }
    };
    // max_def_before[i] = largest temp defined by instrs[..i]
    let mut max_def_before = vec![0 as Temp; f.instrs.len()];
    let mut cur_max: Temp = 0;
    let mut buf = Vec::new();
    for (i, ins) in f.instrs.iter().enumerate() {
        max_def_before[i] = cur_max;
        buf.clear();
        defs(ins, &mut buf);
        for d in &buf {
            if *d > cur_max {
                cur_max = *d;
            }
        }
    }
    // Pointer provenance: addr_root[t] = the AddrOf dest temp
    // t derives from (itself or through copies), or -1.
    // extent/escape are indexed by that root temp. One scan
    // plus a copy-edge fixpoint keeps this linear (the naive
    // per-AddrOf scan is quadratic on compiler-sized fns).
    let mut addr_root: Vec<i64> = vec![-1; n];
    let mut extent: Vec<Temp> = vec![1; n];
    let mut escape: Vec<bool> = vec![false; n];
    let mut addrofs: Vec<(usize, Temp, Temp)> = Vec::new();
    for (i, ins) in f.instrs.iter().enumerate() {
        match ins {
            IrInstr::IndexAddr { base, len, .. } => {
                mark(use_count, *base, base + (*len as Temp));
            }
            IrInstr::SliceOfArray { data, .. } => {
                mark(use_count, *data, max_def_before[i] + 1);
            }
            IrInstr::AddrOf { dest, src } => {
                if (*dest as usize) < n {
                    addr_root[*dest as usize] = *dest as i64;
                }
                addrofs.push((i, *dest, *src));
            }
            _ => {}
        }
    }
    if addrofs.is_empty() {
        return;
    }
    loop {
        let mut grew = false;
        for ins in &f.instrs {
            if let IrInstr::Copy { dest, src } = ins {
                if (*src as usize) < n && (*dest as usize) < n {
                    let r = addr_root[*src as usize];
                    if r >= 0 && addr_root[*dest as usize] != r {
                        addr_root[*dest as usize] = r;
                        grew = true;
                    }
                }
            }
        }
        if !grew {
            break;
        }
    }
    let root_of = |t: Temp| -> Option<usize> {
        if (t as usize) < n && addr_root[t as usize] >= 0 {
            Some(addr_root[t as usize] as usize)
        } else {
            None
        }
    };
    for ins in &f.instrs {
        match ins {
            IrInstr::LoadOff { base, offset, .. }
            | IrInstr::StoreOff { base, offset, .. } => {
                if let Some(r) = root_of(*base) {
                    if *offset < 0 {
                        if offset % 8 != 0 {
                            escape[r] = true;
                        } else {
                            let e = ((-offset) / 8 + 1) as Temp;
                            if e > extent[r] {
                                extent[r] = e;
                            }
                        }
                    }
                }
            }
            IrInstr::Copy { .. } => {}
            _ => {
                // Uses that only read the pointee's first slot
                // do not escape.
                let first_slot: Option<Temp> = match ins {
                    IrInstr::Load { addr, .. } => Some(*addr),
                    IrInstr::Store { addr, .. } => Some(*addr),
                    IrInstr::VecLen { src, .. }
                    | IrInstr::VecData { src, .. }
                    | IrInstr::SliceLen { src, .. }
                    | IrInstr::SliceData { src, .. }
                    | IrInstr::StrLen { src, .. } => Some(*src),
                    IrInstr::Simd {
                        op: SimdOp::Load,
                        a,
                        ..
                    } => Some(*a),
                    IrInstr::Simd {
                        op: SimdOp::Store,
                        b,
                        ..
                    } => Some(*b),
                    _ => None,
                };
                buf.clear();
                uses(ins, &mut buf);
                for t in &buf {
                    if Some(*t) == first_slot {
                        continue;
                    }
                    if let Some(r) = root_of(*t) {
                        escape[r] = true;
                    }
                }
            }
        }
    }
    for (i, dest, src) in addrofs {
        if (dest as usize) < n && escape[dest as usize] {
            mark(use_count, src, max_def_before[i] + 1);
        } else if (dest as usize) < n {
            mark(use_count, src, src + extent[dest as usize]);
        } else {
            mark(use_count, src, src + 1);
        }
    }
}

fn dead_code_elim(f: &mut IrFn) {
    // Use-count DCE, iterated: a pure instruction whose dest
    // temp(s) have no uses anywhere is removed, which may
    // make its operands dead too. Control-flow-insensitive
    // (a use in any branch keeps the def), hence sound for
    // mutable temps.
    loop {
        let n = (f.ntemps as usize).max(1);
        let mut use_count = vec![0u32; n];
        let mut buf = Vec::new();
        for ins in &f.instrs {
            buf.clear();
            uses(ins, &mut buf);
            for t in &buf {
                if (*t as usize) < n {
                    use_count[*t as usize] += 1;
                }
            }
        }
        mark_indirect_uses(f, &mut use_count);
        let mut removed = false;
        let mut i = 0;
        while i < f.instrs.len() {
            let ins = &f.instrs[i];
            if is_pure(ins) {
                let mut ds = Vec::new();
                defs(ins, &mut ds);
                if !ds.is_empty()
                    && ds.iter().all(|d| {
                        (*d as usize) >= n || use_count[*d as usize] == 0
                    })
                {
                    f.instrs.remove(i);
                    removed = true;
                    continue;
                }
            }
            i += 1;
        }
        if !removed {
            break;
        }
    }
}


// ---------- stage 2: inlining ----------
//
// IR-level inlining of direct calls to small functions
// defined in the same program (V4.9.md §5). Callee temps
// are offset above the caller's ntemps, arguments are
// copied into the mapped param temps (a multi-slot
// parameter's argument is the by-pointer slot and the
// callee prologue copies fields out — it works unchanged
// under the offset), the hidden ret-ptr argument likewise,
// callee labels are remapped to fresh program-unique
// labels, and each Return becomes a copy into the call
// dest plus a jump to a fresh end label. Drops inside the
// callee stay exactly where they were relative to its own
// control flow, so ownership semantics are preserved.
//
// Eligibility: at most 12 instructions (48 with a single
// call site), not main/kernel_main, not a synthesized
// async/dyn function, no Asm/Exit, and caller/callee in
// different SCCs of the call graph (no recursion cycles).
// Budget: at most 3 rounds, a caller grows by at most 192
// inlined instructions per round. (Tuned on the compiler
// itself: larger thresholds doubled the stage-2 binary
// and slowed the self-build.)

fn call_graph(prog: &IrProgram) -> (HashMap<String, usize>, Vec<Vec<usize>>) {
    let mut index: HashMap<String, usize> = HashMap::new();
    for (i, f) in prog.fns.iter().enumerate() {
        index.entry(f.name.clone()).or_insert(i);
    }
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); prog.fns.len()];
    for (i, f) in prog.fns.iter().enumerate() {
        for ins in &f.instrs {
            if let IrInstr::Call { name, .. } = ins {
                if let Some(&j) = index.get(name) {
                    if !adj[i].contains(&j) {
                        adj[i].push(j);
                    }
                }
            }
        }
    }
    (index, adj)
}

/// Kosaraju SCC ids (iterative; mirrors the Ferra port).
fn scc_ids(adj: &[Vec<usize>]) -> Vec<usize> {
    let n = adj.len();
    let mut radj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, outs) in adj.iter().enumerate() {
        for &j in outs {
            radj[j].push(i);
        }
    }
    let mut visited = vec![false; n];
    let mut order: Vec<usize> = Vec::new();
    for start in 0..n {
        if visited[start] {
            continue;
        }
        // (node, next edge index)
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        visited[start] = true;
        while let Some(&(v, ei)) = stack.last() {
            if ei < adj[v].len() {
                let to = adj[v][ei];
                stack.last_mut().unwrap().1 += 1;
                if !visited[to] {
                    visited[to] = true;
                    stack.push((to, 0));
                }
            } else {
                order.push(v);
                stack.pop();
            }
        }
    }
    let mut comp = vec![usize::MAX; n];
    let mut cid = 0usize;
    for &start in order.iter().rev() {
        if comp[start] != usize::MAX {
            continue;
        }
        let mut stack = vec![start];
        comp[start] = cid;
        while let Some(v) = stack.pop() {
            for &to in &radj[v] {
                if comp[to] == usize::MAX {
                    comp[to] = cid;
                    stack.push(to);
                }
            }
        }
        cid += 1;
    }
    comp
}

fn inline_eligible(f: &IrFn, sites: usize) -> bool {
    if f.name == "main" || f.name == "kernel_main" {
        return false;
    }
    if f.name.starts_with("__async") || f.name.starts_with("__dyn_drop") {
        return false;
    }
    let limit = if sites <= 1 { 48 } else { 12 };
    if f.instrs.len() > limit || f.instrs.is_empty() {
        return false;
    }
    !f.instrs
        .iter()
        .any(|i| matches!(i, IrInstr::Asm { .. } | IrInstr::Exit { .. }))
}

/// Offset every temp in an instruction by `base` and remap
/// labels through `labels` (allocating fresh ids from
/// `next_label`). Return is handled by the caller.
fn remap_instr(
    ins: &IrInstr,
    base: Temp,
    labels: &mut HashMap<LabelId, LabelId>,
    next_label: &mut LabelId,
) -> IrInstr {
    let mut out = ins.clone();
    // Most read operands.
    map_uses(&mut out, &|t| t + base);
    // Operands map_uses deliberately skips.
    match &mut out {
        IrInstr::AddrOf { src, .. } => *src += base,
        IrInstr::Drop { src, .. } => *src += base,
        IrInstr::VecPush { vec, .. } => *vec += base,
        IrInstr::IndexAddr { base: b, .. } => *b += base,
        IrInstr::SliceOfArray { data, .. } => *data += base,
        IrInstr::Simd { op, a, b, c, .. } => {
            // Vector operands (scalar ones already remapped
            // by map_uses; unused operands stay 0).
            match op {
                SimdOp::Splat | SimdOp::Load => {}
                SimdOp::Neg
                | SimdOp::ReduceAdd
                | SimdOp::Any
                | SimdOp::All
                | SimdOp::Extract
                | SimdOp::Insert => *a += base,
                SimdOp::Store => *a += base,
                SimdOp::Select => {
                    *a += base;
                    *b += base;
                    *c += base;
                }
                _ => {
                    *a += base;
                    *b += base;
                }
            }
        }
        _ => {}
    }
    // Dest temp.
    match &mut out {
        IrInstr::Const { dest, .. }
        | IrInstr::FloatConst { dest, .. }
        | IrInstr::IntToFloat { dest, .. }
        | IrInstr::FloatToInt { dest, .. }
        | IrInstr::FloatToFloat { dest, .. }
        | IrInstr::StrConst { dest, .. }
        | IrInstr::Copy { dest, .. }
        | IrInstr::Bin { dest, .. }
        | IrInstr::Un { dest, .. }
        | IrInstr::Load { dest, .. }
        | IrInstr::LoadOff { dest, .. }
        | IrInstr::AddrOf { dest, .. }
        | IrInstr::FnAddr { dest, .. }
        | IrInstr::VTableAddr { dest, .. }
        | IrInstr::StrFrom { dest, .. }
        | IrInstr::BoxNew { dest, .. }
        | IrInstr::IndexAddr { dest, .. }
        | IrInstr::StrLen { dest, .. }
        | IrInstr::VecNew { dest }
        | IrInstr::VecLen { dest, .. }
        | IrInstr::VecData { dest, .. }
        | IrInstr::VecIndexAddr { dest, .. }
        | IrInstr::SliceNew { dest, .. }
        | IrInstr::SliceLen { dest, .. }
        | IrInstr::SliceData { dest, .. }
        | IrInstr::SliceIndexAddr { dest, .. }
        | IrInstr::EnumNew { dest, .. }
        | IrInstr::EnumTag { dest, .. }
        | IrInstr::EnumPayload { dest, .. }
        | IrInstr::EnumNewMulti { dest, .. }
        | IrInstr::StrIndex { dest, .. }
        | IrInstr::SliceOfArray { dest, .. }
        | IrInstr::LoadSized { dest, .. }
        | IrInstr::VolatileLoad { dest, .. }
        | IrInstr::Simd { dest, .. } => *dest += base,
        IrInstr::Call { dest, .. } | IrInstr::DynCall { dest, .. } => {
            if let Some(d) = dest {
                *d += base;
            }
        }
        _ => {}
    }
    // Labels.
    let mut remap_label = |l: &mut LabelId| {
        let fresh = *labels.entry(*l).or_insert_with(|| {
            let v = *next_label;
            *next_label += 1;
            v
        });
        *l = fresh;
    };
    match &mut out {
        IrInstr::Jump { label }
        | IrInstr::JumpIf { label, .. }
        | IrInstr::JumpIfNot { label, .. }
        | IrInstr::Label(label) => remap_label(label),
        _ => {}
    }
    out
}

/// One inlining round over the whole program. Returns true
/// if anything was inlined.
fn inline_round(prog: &mut IrProgram, next_label: &mut LabelId) -> Vec<bool> {
    let (index, adj) = call_graph(prog);
    let comp = scc_ids(&adj);
    // Call-site counts per callee.
    let mut sites = vec![0usize; prog.fns.len()];
    for f in &prog.fns {
        for ins in &f.instrs {
            if let IrInstr::Call { name, .. } = ins {
                if let Some(&j) = index.get(name) {
                    sites[j] += 1;
                }
            }
        }
    }
    // Snapshot callee bodies/eligibility at round start.
    let callees: Vec<Option<IrFn>> = prog
        .fns
        .iter()
        .enumerate()
        .map(|(i, f)| {
            if inline_eligible(f, sites[i]) {
                Some(f.clone())
            } else {
                None
            }
        })
        .collect();
    let mut changed = vec![false; prog.fns.len()];
    for caller_idx in 0..prog.fns.len() {
        let mut budget: usize = 192;
        let mut i = 0;
        while i < prog.fns[caller_idx].instrs.len() {
            let (dest, name, args) = match &prog.fns[caller_idx].instrs[i] {
                IrInstr::Call { dest, name, args } => {
                    (*dest, name.clone(), args.clone())
                }
                _ => {
                    i += 1;
                    continue;
                }
            };
            let Some(&callee_idx) = index.get(&name) else {
                i += 1;
                continue;
            };
            if comp[caller_idx] == comp[callee_idx] {
                i += 1;
                continue;
            }
            let Some(callee) = &callees[callee_idx] else {
                i += 1;
                continue;
            };
            let expected_args =
                callee.params.len() + if callee.ret_ptr_temp.is_some() { 1 } else { 0 };
            if args.len() != expected_args || callee.instrs.len() > budget {
                i += 1;
                continue;
            }
            budget -= callee.instrs.len();
            changed[caller_idx] = true;
            let base = prog.fns[caller_idx].ntemps;
            prog.fns[caller_idx].ntemps += callee.ntemps;
            prog.fns[caller_idx]
                .multi
                .extend(callee.multi.iter().map(|(b, n)| (b + base, *n)));
            let end_label = *next_label;
            *next_label += 1;
            let mut labels: HashMap<LabelId, LabelId> = HashMap::new();
            let mut body: Vec<IrInstr> = Vec::new();
            for (pi, ptemp) in callee.param_temps.iter().enumerate() {
                body.push(IrInstr::Copy {
                    dest: ptemp + base,
                    src: args[pi],
                });
            }
            if let Some(rp) = callee.ret_ptr_temp {
                body.push(IrInstr::Copy {
                    dest: rp + base,
                    src: args[callee.params.len()],
                });
            }
            for ins in &callee.instrs {
                if let IrInstr::Return { src } = ins {
                    if let (Some(d), Some(s)) = (dest, src) {
                        body.push(IrInstr::Copy {
                            dest: d,
                            src: s + base,
                        });
                    }
                    body.push(IrInstr::Jump { label: end_label });
                } else {
                    body.push(remap_instr(ins, base, &mut labels, next_label));
                }
            }
            body.push(IrInstr::Label(end_label));
            let body_len = body.len();
            prog.fns[caller_idx].instrs.splice(i..i + 1, body);
            i += body_len;
        }
    }
    changed
}


// ---------- stage 3: bounds-check elimination ----------
//
// Only under a proof from facts the IR itself states
// (V4.9.md §6):
//   * a dominating guard `index < bound` (JumpIfNot to the
//     skip label) where bound is the length of the same
//     Vec/slice being indexed, or a constant equal to an
//     array's length;
//   * `index >= 0` by induction (initialised to a
//     non-negative constant before the loop, only ever
//     incremented by a positive constant inside it, address
//     never taken) or by a non-negative constant definition
//     for a non-loop guard;
//   * no barrier, no redefinition of index/base/bound, and
//     no jump into the guarded region from outside between
//     the guard and the use.
// The checked index instruction is rewritten to unchecked
// address arithmetic with existing instructions. SIMD
// load/store range checks (the three-check sequence
// lowering emits) are removed when a guard proves
// `offset + lanes <= len` for the same offset/length.
// Anything not proven keeps its check and its panic.

fn find_def(instrs: &[IrInstr], temp: Temp, before: usize, max_back: usize) -> Option<usize> {
    let mut buf = Vec::new();
    let mut i = before;
    let mut steps = 0;
    while i > 0 && steps < max_back {
        i -= 1;
        steps += 1;
        buf.clear();
        defs(&instrs[i], &mut buf);
        if buf.contains(&temp) {
            return Some(i);
        }
    }
    None
}

fn const_value(instrs: &[IrInstr], temp: Temp, before: usize) -> Option<i64> {
    // A temp whose only definition before `before` is a
    // constant (searching the whole prefix; redefinition
    // with a different value disqualifies).
    let mut value: Option<i64> = None;
    let mut buf = Vec::new();
    for ins in &instrs[..before.min(instrs.len())] {
        buf.clear();
        defs(ins, &mut buf);
        if buf.contains(&temp) {
            match ins {
                IrInstr::Const { val, .. } => value = Some(*val),
                IrInstr::Copy { src, .. } => {
                    // Copy of a constant temp: resolve one hop
                    // against definitions before this copy is
                    // not tracked; treat as unknown unless the
                    // source is the same temp.
                    if *src != temp {
                        value = None;
                    }
                }
                _ => value = None,
            }
        }
    }
    value
}

/// True when `idx` is provably >= 0 at `guard_pos`:
/// induction variable of the loop whose header label is
/// just before the guard, or a non-negative constant.
fn index_nonneg(f: &IrFn, idx: Temp, guard_pos: usize) -> bool {
    // Address taken anywhere: a store/call could write it.
    if f.instrs
        .iter()
        .any(|i| matches!(i, IrInstr::AddrOf { src, .. } if *src == idx))
    {
        return false;
    }
    // Loop header: nearest label before the guard (within a
    // few instructions — the cond computation).
    let mut header: Option<(usize, LabelId)> = None;
    let mut i = guard_pos;
    while i > 0 && guard_pos - i < 8 {
        i -= 1;
        if let IrInstr::Label(l) = f.instrs[i] {
            header = Some((i, l));
            break;
        }
    }
    if let Some((hpos, hlabel)) = header {
        // Back edge: a Jump to the header after the guard.
        let back = (guard_pos + 1..f.instrs.len()).rev().find(|&j| {
            matches!(&f.instrs[j], IrInstr::Jump { label } if *label == hlabel)
        });
        if let Some(back) = back {
            // Region extends to the guard's skip label: a
            // tail after a `continue` back edge is still in
            // the loop.
            let mut region_end = back + 1;
            if let IrInstr::JumpIfNot { label, .. } = f.instrs[guard_pos] {
                let labels = label_positions(&f.instrs);
                if let Some(&sp) = labels.get(&label) {
                    if sp > back {
                        region_end = sp;
                    }
                }
            }
            let back = region_end - 1;
            // Initial value: last def before the header must
            // be a non-negative constant.
            let init_ok = match find_def(&f.instrs, idx, hpos, hpos) {
                Some(d) => match &f.instrs[d] {
                    IrInstr::Const { val, .. } => *val >= 0,
                    IrInstr::Copy { src, .. } => {
                        const_value(&f.instrs, *src, d)
                            .map(|v| v >= 0)
                            .unwrap_or(false)
                    }
                    _ => false,
                },
                None => false,
            };
            if !init_ok {
                return false;
            }
            // Every def of idx inside the loop is an
            // increment by a positive constant.
            let mut buf = Vec::new();
            for j in hpos..=back {
                buf.clear();
                defs(&f.instrs[j], &mut buf);
                if !buf.contains(&idx) {
                    continue;
                }
                let inc_ok = match &f.instrs[j] {
                    IrInstr::Bin {
                        dest,
                        op: IrBinOp::Add,
                        lhs,
                        rhs,
                    } if *dest == idx && *lhs == idx => {
                        const_value(&f.instrs, *rhs, j)
                            .map(|v| v > 0)
                            .unwrap_or(false)
                    }
                    IrInstr::Copy { dest, src } if *dest == idx => {
                        // idx = t where t = idx + positive const
                        // just before.
                        match find_def(&f.instrs, *src, j, 4) {
                            Some(d) => match &f.instrs[d] {
                                IrInstr::Bin {
                                    op: IrBinOp::Add,
                                    lhs,
                                    rhs,
                                    ..
                                } if *lhs == idx => {
                                    const_value(&f.instrs, *rhs, d)
                                        .map(|v| v > 0)
                                        .unwrap_or(false)
                                }
                                _ => false,
                            },
                            None => false,
                        }
                    }
                    _ => false,
                };
                if !inc_ok {
                    return false;
                }
            }
            return true;
        }
    }
    // Non-loop guard: idx is a non-negative constant here.
    const_value(&f.instrs, idx, guard_pos)
        .map(|v| v >= 0)
        .unwrap_or(false)
}

/// What a guard bound temp represents.
enum Bound {
    VecLen(Temp),
    SliceLen(Temp),
    Const(i64),
}

fn bound_source(f: &IrFn, bound: Temp, before: usize) -> Option<Bound> {
    let d = find_def(&f.instrs, bound, before, 24)?;
    match &f.instrs[d] {
        IrInstr::VecLen { src, .. } => {
            Some(Bound::VecLen(resolve_vec_temp(f, *src, d)))
        }
        IrInstr::SliceLen { src, .. } => {
            Some(Bound::SliceLen(resolve_vec_temp(f, *src, d)))
        }
        IrInstr::Const { val, .. } => Some(Bound::Const(*val)),
        IrInstr::Copy { src, .. } => bound_source(f, *src, d),
        _ => None,
    }
}


/// Resolve a Vec/slice temp through copies and the
/// `&vec` load sequence (AddrOf + Load) to the underlying
/// local temp, so guard and use can be matched.
fn resolve_vec_temp(f: &IrFn, mut temp: Temp, before: usize) -> Temp {
    for _ in 0..4 {
        let Some(d) = find_def(&f.instrs, temp, before, 40) else {
            return temp;
        };
        match &f.instrs[d] {
            IrInstr::Copy { src, .. } => temp = *src,
            IrInstr::Load { addr, .. } => {
                match find_def(&f.instrs, *addr, d, 8) {
                    Some(ad) => match &f.instrs[ad] {
                        IrInstr::AddrOf { src, .. } => temp = *src,
                        _ => return temp,
                    },
                    None => return temp,
                }
            }
            _ => return temp,
        }
    }
    temp
}

fn bounds_check_elim(f: &mut IrFn) {
    // Collect transforms first (positions in the current
    // instruction list), then apply back-to-front.
    // (pos, remove_count, replacement)
    let mut transforms: Vec<(usize, usize, Vec<IrInstr>)> = Vec::new();
    let labels = label_positions(&f.instrs);
    let mut next_temp = f.ntemps;
    let mut fresh = || {
        let t = next_temp;
        next_temp += 1;
        t
    };
    for guard_pos in 0..f.instrs.len() {
        let (cond, skip_label) = match &f.instrs[guard_pos] {
            IrInstr::JumpIfNot { cond, label } => (*cond, *label),
            _ => continue,
        };
        let Some(cond_def) = find_def(&f.instrs, cond, guard_pos, 8) else {
            continue;
        };
        let (op, idx, bound) = match &f.instrs[cond_def] {
            IrInstr::Bin {
                op: op @ (IrBinOp::Lt | IrBinOp::Le),
                lhs,
                rhs,
                ..
            } => (*op, *lhs, *rhs),
            _ => continue,
        };
        let Some(&skip_pos) = labels.get(&skip_label) else {
            continue;
        };
        if skip_pos <= guard_pos {
            continue;
        }
        // SIMD case: cond is `offset + k <= len`, k >= lanes.
        // Scalar case: cond is `index < len`.
        let mut simd_offset: Option<(Temp, i64)> = None;
        let bound_src = if op == IrBinOp::Le {
            // lhs must be offset + const.
            match find_def(&f.instrs, idx, cond_def, 8) {
                Some(d) => match &f.instrs[d] {
                    IrInstr::Bin {
                        op: IrBinOp::Add,
                        lhs,
                        rhs,
                        ..
                    } => match const_value(&f.instrs, *rhs, d) {
                        Some(k) if k > 0 => {
                            simd_offset = Some((*lhs, k));
                            bound_source(f, bound, cond_def)
                        }
                        _ => None,
                    },
                    _ => None,
                },
                None => None,
            }
        } else {
            bound_source(f, bound, cond_def)
        };
        let Some(bound_src) = bound_src else { continue };
        let index_temp = simd_offset.map(|(t, _)| t).unwrap_or(idx);
        if !index_nonneg(f, index_temp, guard_pos) {
            continue;
        }
        // Scan uses in the guarded region.
        let mut j = guard_pos + 1;
        while j < skip_pos {
            // Region validity between guard and j: no barrier,
            // no redefinition of index/bound/base temps, no
            // jump into the region from outside.
            let mut valid = true;
            let mut buf = Vec::new();
            for k in guard_pos + 1..j {
                if is_barrier(&f.instrs[k]) {
                    valid = false;
                    break;
                }
                buf.clear();
                defs(&f.instrs[k], &mut buf);
                if buf.contains(&index_temp) || buf.contains(&bound) {
                    valid = false;
                    break;
                }
                if let IrInstr::Label(l) = f.instrs[k] {
                    // A jump to this label from outside
                    // [guard_pos, j] bypasses the guard.
                    for (p, ins) in f.instrs.iter().enumerate() {
                        let target = match ins {
                            IrInstr::Jump { label }
                            | IrInstr::JumpIf { label, .. }
                            | IrInstr::JumpIfNot { label, .. } => Some(*label),
                            _ => None,
                        };
                        if target == Some(l) && !(guard_pos..=j).contains(&p) {
                            valid = false;
                        }
                    }
                    if !valid {
                        break;
                    }
                }
            }
            if !valid {
                break;
            }
            match (&f.instrs[j], &bound_src, simd_offset) {
                (
                    IrInstr::VecIndexAddr { dest, base, index },
                    Bound::VecLen(v),
                    None,
                ) if base == v && *index == idx => {
                    let (dest, base) = (*dest, *base);
                    let data = fresh();
                    let eight = fresh();
                    let off = fresh();
                    transforms.push((
                        j,
                        1,
                        vec![
                            IrInstr::VecData { dest: data, src: base },
                            IrInstr::Const { dest: eight, val: 3 },
                            IrInstr::Bin {
                                dest: off,
                                op: IrBinOp::Shl,
                                lhs: idx,
                                rhs: eight,
                            },
                            IrInstr::Bin {
                                dest,
                                op: IrBinOp::Add,
                                lhs: data,
                                rhs: off,
                            },
                        ],
                    ));
                }
                (
                    IrInstr::SliceIndexAddr { dest, base, index },
                    Bound::SliceLen(v),
                    None,
                ) if base == v && *index == idx => {
                    let (dest, base) = (*dest, *base);
                    let data = fresh();
                    let eight = fresh();
                    let off = fresh();
                    transforms.push((
                        j,
                        1,
                        vec![
                            IrInstr::SliceData { dest: data, src: base },
                            IrInstr::Const { dest: eight, val: 3 },
                            IrInstr::Bin {
                                dest: off,
                                op: IrBinOp::Shl,
                                lhs: idx,
                                rhs: eight,
                            },
                            IrInstr::Bin {
                                dest,
                                op: IrBinOp::Add,
                                lhs: data,
                                rhs: off,
                            },
                        ],
                    ));
                }
                (
                    IrInstr::IndexAddr {
                        dest,
                        base,
                        index,
                        len,
                    },
                    Bound::Const(blen),
                    None,
                ) if *index == idx && *blen == *len as i64 => {
                    let (dest, base) = (*dest, *base);
                    let addr = fresh();
                    let eight = fresh();
                    let off = fresh();
                    transforms.push((
                        j,
                        1,
                        vec![
                            IrInstr::AddrOf { dest: addr, src: base },
                            IrInstr::Const { dest: eight, val: 3 },
                            IrInstr::Bin {
                                dest: off,
                                op: IrBinOp::Shl,
                                lhs: idx,
                                rhs: eight,
                            },
                            IrInstr::Bin {
                                dest,
                                op: IrBinOp::Sub,
                                lhs: addr,
                                rhs: off,
                            },
                        ],
                    ));
                }
                (
                    IrInstr::Simd {
                        op: sop @ (SimdOp::Load | SimdOp::Store),
                        kind,
                        a,
                        b,
                        c,
                        ..
                    },
                    _,
                    Some((offset, k)),
                ) => {
                    let lanes = kind.lanes() as i64;
                    let (data_temp, off_temp) = if *sop == SimdOp::Load {
                        (*a, *b)
                    } else {
                        (*b, *c)
                    };
                    if off_temp == offset && k >= lanes {
                        if let Some(remove) =
                            simd_check_sequence(f, j, offset, lanes, &bound_src)
                        {
                            for pos in remove {
                                transforms.push((pos, 1, Vec::new()));
                            }
                        }
                    }
                }
                _ => {}
            }
            j += 1;
        }
    }
    if transforms.is_empty() {
        return;
    }
    f.ntemps = next_temp;
    transforms.sort_by_key(|(pos, _, _)| *pos);
    transforms.dedup_by_key(|(pos, _, _)| *pos);
    for (pos, count, replacement) in transforms.into_iter().rev() {
        f.instrs.splice(pos..pos + count, replacement);
    }
}

/// Recognise the three-check SIMD range sequence immediately
/// before the Simd instruction at `j`; return the positions
/// to remove if it checks exactly `offset` against the
/// length of the same Vec/slice the guard proved.
fn simd_check_sequence(
    f: &IrFn,
    j: usize,
    offset: Temp,
    lanes: i64,
    bound_src: &Bound,
) -> Option<Vec<usize>> {
    // Data temp of the load/store and its Vec/slice source.
    let (data_temp, _off) = match &f.instrs[j] {
        IrInstr::Simd {
            op: SimdOp::Load,
            a,
            b,
            ..
        } => (*a, *b),
        IrInstr::Simd {
            op: SimdOp::Store,
            b,
            c,
            ..
        } => (*b, *c),
        _ => return None,
    };
    let data_def = find_def(&f.instrs, data_temp, j, 40)?;
    let data_src = match &f.instrs[data_def] {
        IrInstr::VecData { src, .. } => {
            Bound::VecLen(resolve_vec_temp(f, *src, data_def))
        }
        IrInstr::SliceData { src, .. } => {
            Bound::SliceLen(resolve_vec_temp(f, *src, data_def))
        }
        _ => return None,
    };
    let same = match (&data_src, bound_src) {
        (Bound::VecLen(a), Bound::VecLen(b)) => a == b,
        (Bound::SliceLen(a), Bound::SliceLen(b)) => a == b,
        _ => false,
    };
    if !same {
        return None;
    }
    // Walk backwards over: Label, panic block, Jump,
    // JumpIfNot, Bin — three times, with the Sub/Const
    // pieces of the third check in between.
    let mut remove: Vec<usize> = Vec::new();
    let mut p = j;
    // Helper closures cannot borrow mutably twice; inline
    // the checks with a small macro-like repetition via a
    // function on slices.
    fn expect_label(instrs: &[IrInstr], p: usize) -> Option<(usize, LabelId)> {
        if p == 0 {
            return None;
        }
        match instrs[p - 1] {
            IrInstr::Label(l) => Some((p - 1, l)),
            _ => None,
        }
    }
    fn expect_panic(
        instrs: &[IrInstr],
        p: usize,
        remove: &mut Vec<usize>,
    ) -> Option<usize> {
        // Exit 101, PrintNewline, PrintLit, Label (reverse).
        if p < 4 {
            return None;
        }
        if !matches!(instrs[p - 1], IrInstr::Exit { code: 101 }) {
            return None;
        }
        if !matches!(instrs[p - 2], IrInstr::PrintNewline { .. }) {
            return None;
        }
        if !matches!(instrs[p - 3], IrInstr::PrintLit { .. }) {
            return None;
        }
        let (lp, _l) = expect_label(instrs, p - 3)?;
        remove.extend([lp, p - 3, p - 2, p - 1]);
        Some(lp)
    }
    // Third check: Ge(remaining, lanes), remaining = len - offset.
    let (lok3, lok3_label) = expect_label(&f.instrs, p)?;
    remove.push(lok3);
    p = expect_panic(&f.instrs, lok3, &mut remove)?;
    // Jump lok3, JumpIfNot lp3, Bin Ge
    if p < 3 {
        return None;
    }
    match &f.instrs[p - 1] {
        IrInstr::Jump { label } if *label == lok3_label => remove.push(p - 1),
        _ => return None,
    }
    let enough = match &f.instrs[p - 2] {
        IrInstr::JumpIfNot { cond, .. } => {
            remove.push(p - 2);
            *cond
        }
        _ => return None,
    };
    let (rem, lanes_t) = match &f.instrs[p - 3] {
        IrInstr::Bin {
            dest,
            op: IrBinOp::Ge,
            lhs,
            rhs,
        } if *dest == enough => {
            remove.push(p - 3);
            (*lhs, *rhs)
        }
        _ => return None,
    };
    if const_value(&f.instrs, lanes_t, p - 3) != Some(lanes) {
        return None;
    }
    p -= 3;
    // Optional Const for lanes_t, then Sub rem = len - offset.
    if p > 0 {
        if let IrInstr::Const { dest, .. } = &f.instrs[p - 1] {
            if *dest == lanes_t {
                remove.push(p - 1);
                p -= 1;
            }
        }
    }
    if p == 0 {
        return None;
    }
    let len_temp = match &f.instrs[p - 1] {
        IrInstr::Bin {
            dest,
            op: IrBinOp::Sub,
            lhs,
            rhs,
        } if *dest == rem && *rhs == offset => {
            remove.push(p - 1);
            *lhs
        }
        _ => return None,
    };
    p -= 1;
    // Second check: Le(offset, len).
    let (lok2, lok2_label) = expect_label(&f.instrs, p)?;
    remove.push(lok2);
    p = expect_panic(&f.instrs, lok2, &mut remove)?;
    if p < 3 {
        return None;
    }
    match &f.instrs[p - 1] {
        IrInstr::Jump { label } if *label == lok2_label => remove.push(p - 1),
        _ => return None,
    }
    let le_cond = match &f.instrs[p - 2] {
        IrInstr::JumpIfNot { cond, .. } => {
            remove.push(p - 2);
            *cond
        }
        _ => return None,
    };
    match &f.instrs[p - 3] {
        IrInstr::Bin {
            dest,
            op: IrBinOp::Le,
            lhs,
            rhs,
        } if *dest == le_cond && *lhs == offset && *rhs == len_temp => {
            remove.push(p - 3);
        }
        _ => return None,
    }
    p -= 3;
    // First check: Ge(offset, 0).
    let (lok1, lok1_label) = expect_label(&f.instrs, p)?;
    remove.push(lok1);
    p = expect_panic(&f.instrs, lok1, &mut remove)?;
    if p < 3 {
        return None;
    }
    match &f.instrs[p - 1] {
        IrInstr::Jump { label } if *label == lok1_label => remove.push(p - 1),
        _ => return None,
    }
    let ge_cond = match &f.instrs[p - 2] {
        IrInstr::JumpIfNot { cond, .. } => {
            remove.push(p - 2);
            *cond
        }
        _ => return None,
    };
    let zero_t = match &f.instrs[p - 3] {
        IrInstr::Bin {
            dest,
            op: IrBinOp::Ge,
            lhs,
            rhs,
        } if *dest == ge_cond && *lhs == offset => {
            remove.push(p - 3);
            *rhs
        }
        _ => return None,
    };
    if const_value(&f.instrs, zero_t, p - 3) != Some(0) {
        return None;
    }
    p -= 3;
    if p > 0 {
        if let IrInstr::Const { dest, .. } = &f.instrs[p - 1] {
            if *dest == zero_t {
                remove.push(p - 1);
            }
        }
    }
    // The length temp must be the length of the same source.
    let len_def = find_def(&f.instrs, len_temp, j, 60)?;
    let len_ok = match (&f.instrs[len_def], &data_src) {
        (IrInstr::VecLen { src, .. }, Bound::VecLen(v)) => {
            resolve_vec_temp(f, *src, len_def) == *v
        }
        (IrInstr::SliceLen { src, .. }, Bound::SliceLen(v)) => {
            resolve_vec_temp(f, *src, len_def) == *v
        }
        _ => false,
    };
    if !len_ok {
        return None;
    }
    Some(remove)
}


// ---------- stage 4: LICM + copy-back elimination ----------
//
// Stack-slot traffic reduction without a register
// allocator (V4.9.md §7):
//   * Loop-invariant code motion: instructions whose
//     operands are not defined in the loop and which cannot
//     panic or observe mutation (constants, Vec/slice/str
//     len+data when the loop has no barrier, AddrOf,
//     invariant arithmetic except div/mod, copies) move to
//     the preheader. The dest temp must be defined once in
//     the whole function and used only inside the loop, so
//     hoisting past a zero-iteration loop changes nothing
//     observable. The header must be entered only by
//     fallthrough plus back edges.
//   * Copy-back elimination: `t = <op>; v = t` where t is
//     used only by that copy becomes `v = <op>` (including
//     the two-slot SIMD form). One stack store + load pair
//     disappears per assignment.

fn copy_back_elim(f: &mut IrFn) {
    // Single pass: use counts computed once; renames are
    // applied in place and copies marked for removal, so
    // positions stay stable while scanning.
    let mut use_count: HashMap<Temp, usize> = HashMap::new();
    let mut buf = Vec::new();
    for ins in &f.instrs {
        buf.clear();
        uses(ins, &mut buf);
        for t in &buf {
            *use_count.entry(*t).or_insert(0) += 1;
        }
    }
    let mut remove: Vec<bool> = vec![false; f.instrs.len()];
    let mut any = false;
    let mut i = 0;
    while i < f.instrs.len() {
        let (v, t) = match &f.instrs[i] {
            IrInstr::Copy { dest, src } if dest != src => (*dest, *src),
            _ => {
                i += 1;
                continue;
            }
        };
        let two_slot = i + 1 < f.instrs.len()
            && !remove[i + 1]
            && matches!(&f.instrs[i + 1],
                IrInstr::Copy { dest, src } if *dest == v + 1 && *src == t + 1);
        if use_count.get(&t).copied().unwrap_or(0) != 1
            || (two_slot && use_count.get(&(t + 1)).copied().unwrap_or(0) != 1)
        {
            i += 1;
            continue;
        }
        let Some(d) = find_def(&f.instrs, t, i, 6) else {
            i += 1;
            continue;
        };
        if remove[d] {
            i += 1;
            continue;
        }
        let mut ok = true;
        for k in d + 1..i {
            if remove[k] {
                continue;
            }
            if is_barrier(&f.instrs[k])
                || matches!(
                    f.instrs[k],
                    IrInstr::Label(_)
                        | IrInstr::Jump { .. }
                        | IrInstr::JumpIf { .. }
                        | IrInstr::JumpIfNot { .. }
                )
            {
                ok = false;
                break;
            }
            buf.clear();
            uses(&f.instrs[k], &mut buf);
            if buf.contains(&v) {
                ok = false;
                break;
            }
            buf.clear();
            defs(&f.instrs[k], &mut buf);
            if buf.contains(&v) || buf.contains(&t) || buf.contains(&(t + 1)) {
                ok = false;
                break;
            }
        }
        if !ok {
            i += 1;
            continue;
        }
        let renameable = match &f.instrs[d] {
            IrInstr::Const { dest, .. }
            | IrInstr::FloatConst { dest, .. }
            | IrInstr::Copy { dest, .. }
            | IrInstr::Bin { dest, .. }
            | IrInstr::Un { dest, .. }
            | IrInstr::Load { dest, .. }
            | IrInstr::LoadOff { dest, .. }
            | IrInstr::IntToFloat { dest, .. }
            | IrInstr::FloatToInt { dest, .. }
            | IrInstr::FloatToFloat { dest, .. }
            | IrInstr::VecLen { dest, .. }
            | IrInstr::VecData { dest, .. }
            | IrInstr::SliceLen { dest, .. }
            | IrInstr::SliceData { dest, .. }
            | IrInstr::StrLen { dest, .. }
            | IrInstr::IndexAddr { dest, .. }
            | IrInstr::VecIndexAddr { dest, .. }
            | IrInstr::SliceIndexAddr { dest, .. }
            | IrInstr::EnumTag { dest, .. }
            | IrInstr::EnumPayload { dest, .. }
            | IrInstr::StrIndex { dest, .. } => *dest == t && !two_slot,
            IrInstr::Simd {
                dest, op, a, b, c, ..
            } => {
                // Packed ops load every operand into xmm
                // registers before storing dest, and the
                // scalarized i64 ops go lane by lane, so dest
                // may equal an operand base exactly (the
                // accumulator pattern) but must never
                // partially overlap an operand. Insert reads
                // its index/value after storing dest, so
                // those must be fully disjoint.
                *dest == t
                    && !matches!(
                        op,
                        SimdOp::Store
                            | SimdOp::Extract
                            | SimdOp::ReduceAdd
                            | SimdOp::Any
                            | SimdOp::All
                    )
                    && two_slot
                    && [*a, *b, *c].iter().all(|x| {
                        v == *x
                            || (v != *x + 1 && v + 1 != *x)
                    })
                    && (*op != SimdOp::Insert
                        || ![*b, *b + 1, *c, *c + 1].contains(&v)
                            && ![*b, *b + 1, *c, *c + 1]
                                .contains(&(v + 1)))
            }
            IrInstr::Call { dest, .. } | IrInstr::DynCall { dest, .. } => {
                *dest == Some(t) && !two_slot
            }
            _ => false,
        };
        if !renameable {
            i += 1;
            continue;
        }
        set_dest(&mut f.instrs[d], v);
        remove[i] = true;
        if two_slot {
            remove[i + 1] = true;
            i += 1;
        }
        any = true;
        i += 1;
    }
    if any {
        let mut idx = 0;
        f.instrs.retain(|_| {
            let keep = !remove[idx];
            idx += 1;
            keep
        });
    }
}

fn set_dest(ins: &mut IrInstr, v: Temp) {
    match ins {
        IrInstr::Const { dest, .. }
        | IrInstr::FloatConst { dest, .. }
        | IrInstr::Copy { dest, .. }
        | IrInstr::Bin { dest, .. }
        | IrInstr::Un { dest, .. }
        | IrInstr::Load { dest, .. }
        | IrInstr::LoadOff { dest, .. }
        | IrInstr::IntToFloat { dest, .. }
        | IrInstr::FloatToInt { dest, .. }
        | IrInstr::FloatToFloat { dest, .. }
        | IrInstr::VecLen { dest, .. }
        | IrInstr::VecData { dest, .. }
        | IrInstr::SliceLen { dest, .. }
        | IrInstr::SliceData { dest, .. }
        | IrInstr::StrLen { dest, .. }
        | IrInstr::IndexAddr { dest, .. }
        | IrInstr::VecIndexAddr { dest, .. }
        | IrInstr::SliceIndexAddr { dest, .. }
        | IrInstr::EnumTag { dest, .. }
        | IrInstr::EnumPayload { dest, .. }
        | IrInstr::StrIndex { dest, .. }
        | IrInstr::Simd { dest, .. } => *dest = v,
        IrInstr::Call { dest, .. } | IrInstr::DynCall { dest, .. } => {
            *dest = Some(v)
        }
        _ => {}
    }
}

fn licm(f: &mut IrFn) {
    // Find loops: header label, back-edge jumps to it. The
    // loop region runs from the header to the loop-exit
    // label (the cond JumpIfNot target near the header) or
    // just past the last back edge — a `continue` back edge
    // in the middle does not end the body, and temps
    // defined in the tail are still loop-defined.
    let labels = label_positions(&f.instrs);
    let mut loops: Vec<(usize, usize, LabelId)> = Vec::new();
    for (i, ins) in f.instrs.iter().enumerate() {
        if let IrInstr::Jump { label } = ins {
            if let Some(&h) = labels.get(label) {
                if h < i {
                    if let Some(existing) =
                        loops.iter_mut().find(|(lh, _, _)| *lh == h)
                    {
                        if i > existing.1 {
                            existing.1 = i;
                        }
                    } else {
                        loops.push((h, i, *label));
                    }
                }
            }
        }
    }
    if loops.is_empty() {
        return;
    }
    for lp in loops.iter_mut() {
        let (header, back, _) = *lp;
        let mut end = back + 1;
        for ins in &f.instrs[header..(header + 8).min(f.instrs.len())] {
            if let IrInstr::JumpIfNot { label, .. } = ins {
                if let Some(&sp) = labels.get(label) {
                    if sp > back {
                        end = sp;
                    }
                }
            }
        }
        lp.1 = end;
    }
    // Def counts and use positions once (Vec-indexed by
    // temp). Loops are processed in decreasing header order:
    // hoisting a loop only moves instructions at or after
    // its header and keeps the total count, so positions
    // before it and region ends after it stay valid, and
    // use-inside classification for outer/earlier loops is
    // preserved.
    let ntemps = f.ntemps as usize;
    // Temps whose address is taken: a barrier in the loop
    // (call/store) can write their slots, so reading them
    // is not loop-invariant then. A multi-slot value's
    // fields live in the temps after its base, and AddrOf
    // names only the base, so mark a window after it.
    let mut addr_taken = vec![false; ntemps];
    for ins in &f.instrs {
        if let IrInstr::AddrOf { src, .. } = ins {
            for k in 0..32usize {
                if (*src as usize) + k < ntemps {
                    addr_taken[(*src as usize) + k] = true;
                }
            }
        }
    }
    let mut def_count = vec![0u32; ntemps];
    let mut use_positions: Vec<Vec<usize>> = vec![Vec::new(); ntemps];
    let mut buf = Vec::new();
    for (i, ins) in f.instrs.iter().enumerate() {
        buf.clear();
        defs(ins, &mut buf);
        for t in &buf {
            if (*t as usize) < ntemps {
                def_count[*t as usize] += 1;
            }
        }
        buf.clear();
        uses(ins, &mut buf);
        for t in &buf {
            if (*t as usize) < ntemps {
                use_positions[*t as usize].push(i);
            }
        }
    }
    loops.sort_by_key(|(h, _, _)| std::cmp::Reverse(*h));
    for (header, back, hlabel) in loops {
        if header == 0 {
            continue;
        }
        let entered_from_before = f.instrs[..header].iter().any(|ins| {
            matches!(ins,
                IrInstr::Jump { label }
                | IrInstr::JumpIf { label, .. }
                | IrInstr::JumpIfNot { label, .. }
                if *label == hlabel)
        });
        if entered_from_before {
            continue;
        }
        // No jump from outside the region into a label
        // inside it (that would bypass the preheader and
        // the hoisted definitions).
        let region_labels: Vec<LabelId> = f.instrs[header..back]
            .iter()
            .filter_map(|ins| match ins {
                IrInstr::Label(l) => Some(*l),
                _ => None,
            })
            .collect();
        let jump_in = f.instrs.iter().enumerate().any(|(p, ins)| {
            if (header..back).contains(&p) {
                return false;
            }
            match ins {
                IrInstr::Jump { label }
                | IrInstr::JumpIf { label, .. }
                | IrInstr::JumpIfNot { label, .. } => {
                    region_labels.contains(label)
                }
                _ => false,
            }
        });
        if jump_in {
            continue;
        }
        // Temps defined in the loop (bool vec + touched list).
        let mut defined_in_loop = vec![false; ntemps];
        let mut touched: Vec<Temp> = Vec::new();
        for ins in &f.instrs[header..back] {
            buf.clear();
            defs(ins, &mut buf);
            for t in &buf {
                if (*t as usize) < ntemps && !defined_in_loop[*t as usize] {
                    defined_in_loop[*t as usize] = true;
                    touched.push(*t);
                }
            }
        }
        let loop_has_barrier =
            f.instrs[header..back].iter().any(|i| is_barrier(i));
        let mut hoist: Vec<usize> = Vec::new();
        let mut hoisted_dests: Vec<Temp> = Vec::new();
        loop {
            let mut grew = false;
            for i in header + 1..back {
                if hoist.contains(&i) {
                    continue;
                }
                let ins = &f.instrs[i];
                buf.clear();
                defs(ins, &mut buf);
                if buf.len() != 1 {
                    continue;
                }
                let dest = buf[0];
                if (dest as usize) >= ntemps
                    || def_count[dest as usize] != 1
                {
                    continue;
                }
                let uses_inside = use_positions[dest as usize]
                    .iter()
                    .all(|p| *p > i && *p < back);
                if !uses_inside {
                    continue;
                }
                // v4.10 fix (struct-literal scalars going stale
                // in a loop): a definition whose destination is
                // address-taken is not loop-invariant when the
                // loop contains a barrier — the barrier (a call
                // taking `&mut` of the struct, a store through a
                // field pointer) writes the slot between
                // iterations, so hoisting the initialisation to
                // the preheader keeps the previous iteration's
                // value. Same guard as for operands below.
                if loop_has_barrier && addr_taken[dest as usize] {
                    continue;
                }
                // The definition must dominate the uses: it
                // sits in the straight-line prefix of the
                // loop body (only the header cond JumpIfNot
                // may precede it), so it executes on every
                // iteration before any use. A conditional
                // definition hoisted to the preheader would
                // change the value seen on paths that skip it.
                let mut jump_if_nots = 0;
                let mut dominates = true;
                for k in header + 1..i {
                    match &f.instrs[k] {
                        IrInstr::JumpIfNot { .. } => {
                            jump_if_nots += 1;
                            if jump_if_nots > 1 {
                                dominates = false;
                            }
                        }
                        IrInstr::Label(_)
                        | IrInstr::Jump { .. }
                        | IrInstr::JumpIf { .. } => dominates = false,
                        _ => {}
                    }
                }
                if !dominates {
                    continue;
                }
                buf.clear();
                uses(ins, &mut buf);
                let operands_invariant = buf.iter().all(|t| {
                    ((*t as usize) >= ntemps
                        || !defined_in_loop[*t as usize]
                        || hoisted_dests.contains(t))
                        && (!loop_has_barrier
                            || (*t as usize) >= ntemps
                            || !addr_taken[*t as usize]
                            || hoisted_dests.contains(t))
                });
                if !operands_invariant {
                    continue;
                }
                let kind_ok = match ins {
                    IrInstr::Const { .. }
                    | IrInstr::FloatConst { .. } => true,
                    // Copy/AddrOf/Un are excluded: hoisting
                    // any of them miscompiled the Ferra-written
                    // parser (stage1 could not parse `a + b`),
                    // likely dest/operand slots overlapping
                    // multi-slot values or writes through
                    // field pointers; the gain is negligible.
                    IrInstr::Copy { .. }
                    | IrInstr::AddrOf { .. }
                    | IrInstr::Un { .. } => false,
                    IrInstr::Bin { op, .. } => !matches!(
                        op,
                        IrBinOp::Div
                            | IrBinOp::Mod
                            | IrBinOp::FDiv
                            | IrBinOp::StrEq
                            | IrBinOp::StrNe
                            | IrBinOp::StrCmp
                    ),
                    IrInstr::VecLen { .. }
                    | IrInstr::VecData { .. }
                    | IrInstr::SliceLen { .. }
                    | IrInstr::SliceData { .. }
                    | IrInstr::StrLen { .. } => !loop_has_barrier,
                    _ => false,
                };
                if !kind_ok {
                    continue;
                }
                hoist.push(i);
                hoisted_dests.push(dest);
                grew = true;
            }
            if !grew {
                break;
            }
        }
        if hoist.is_empty() {
            continue;
        }
        hoist.sort_unstable();
        let hoisted: Vec<IrInstr> =
            hoist.iter().map(|&i| f.instrs[i].clone()).collect();
        for &i in hoist.iter().rev() {
            f.instrs.remove(i);
        }
        for (k, ins) in hoisted.into_iter().enumerate() {
            f.instrs.insert(header + k, ins);
        }
    }
}


// ---------- stage 5: loop rotation + panic layout ----------
//
// Branch layout at IR level (V4.9.md §8), mirrored by
// opt_panic_layout / opt_rotate_loops in ir_opt.fer:
//
//   * Panic layout: the check shape
//       jump Lpanic if !cond; jump Lok; Lpanic: ...; exit;
//       Lok:
//     loses the unconditional jump: the panic block (which
//     ends in Exit and is only reached by the conditional
//     jump) moves to the end of the function, so the hot
//     path falls through. Only when the function already
//     ends in Return/Exit/Jump, so nothing falls into the
//     moved block.
//   * Loop rotation: the while shape
//       Lhead: cond; jump Lend if !cond; body; jump Lhead;
//       Lend:
//     becomes a guarded do-while
//       Lhead: cond; jump Lend if !cond; Lbody: body;
//       Lcond: cond; jump Lbody if cond; Lend:
//     saving one unconditional jump per iteration.
//     `continue` jumps to Lhead inside the body are
//     remapped to Lcond, so the condition still runs
//     before the next iteration; the sequence of cond/body
//     executions is unchanged. The cond block must be small
//     (1..=6 panic-free pure instructions).

fn panic_layout(f: &mut IrFn) {
    loop {
        let n = f.instrs.len();
        if n < 5 {
            return;
        }
        if !matches!(
            f.instrs[n - 1],
            IrInstr::Return { .. } | IrInstr::Exit { .. } | IrInstr::Jump { .. }
        ) {
            return;
        }
        let mut moved = false;
        let mut i = 0;
        while i + 4 < n {
            let lpanic = match &f.instrs[i] {
                IrInstr::JumpIf { label, .. }
                | IrInstr::JumpIfNot { label, .. } => *label,
                _ => {
                    i += 1;
                    continue;
                }
            };
            let lok = match &f.instrs[i + 1] {
                IrInstr::Jump { label } => *label,
                _ => {
                    i += 1;
                    continue;
                }
            };
            if !matches!(&f.instrs[i + 2], IrInstr::Label(l) if *l == lpanic) {
                i += 1;
                continue;
            }
            // Panic block: straight-line, no labels/jumps,
            // ends in Exit, immediately followed by Lok.
            let mut k = i + 3;
            let mut ok = true;
            while k < n && k <= i + 10 {
                match &f.instrs[k] {
                    IrInstr::Exit { .. } => break,
                    IrInstr::Label(_)
                    | IrInstr::Jump { .. }
                    | IrInstr::JumpIf { .. }
                    | IrInstr::JumpIfNot { .. }
                    | IrInstr::Return { .. } => {
                        ok = false;
                        break;
                    }
                    _ => k += 1,
                }
            }
            if !ok
                || k >= n
                || !matches!(&f.instrs[k], IrInstr::Exit { .. })
                || k + 1 >= n
                || !matches!(&f.instrs[k + 1], IrInstr::Label(l) if *l == lok)
            {
                i += 1;
                continue;
            }
            let segment: Vec<IrInstr> = f.instrs.drain(i + 1..=k).collect();
            // segment[0] is the unconditional Jump Lok, now
            // dead; the rest is the panic block.
            f.instrs.extend(segment.into_iter().skip(1));
            moved = true;
            break;
        }
        if !moved {
            return;
        }
    }
}

fn cond_pure(ins: &IrInstr) -> bool {
    match ins {
        IrInstr::Const { .. }
        | IrInstr::FloatConst { .. }
        | IrInstr::Copy { .. }
        | IrInstr::Un { .. }
        | IrInstr::Load { .. }
        | IrInstr::LoadOff { .. }
        | IrInstr::AddrOf { .. }
        | IrInstr::VecLen { .. }
        | IrInstr::VecData { .. }
        | IrInstr::SliceLen { .. }
        | IrInstr::SliceData { .. }
        | IrInstr::StrLen { .. }
        | IrInstr::EnumTag { .. }
        | IrInstr::EnumPayload { .. }
        | IrInstr::IntToFloat { .. }
        | IrInstr::FloatToInt { .. }
        | IrInstr::FloatToFloat { .. } => true,
        IrInstr::Bin { op, .. } => !matches!(
            op,
            IrBinOp::Div
                | IrBinOp::Mod
                | IrBinOp::StrEq
                | IrBinOp::StrNe
                | IrBinOp::StrCmp
        ),
        _ => false,
    }
}

fn rotate_loops(f: &mut IrFn, next_label: &mut LabelId) {
    loop {
        let labels = label_positions(&f.instrs);
        let n = f.instrs.len();
        let mut rotated = false;
        let mut i = 0;
        while i < n {
            let lhead = match &f.instrs[i] {
                IrInstr::Label(l) => *l,
                _ => {
                    i += 1;
                    continue;
                }
            };
            // Cond block: 1..=6 pure instructions, then
            // JumpIfNot to Lend.
            let mut j = i + 1;
            while j < n && j <= i + 6 && cond_pure(&f.instrs[j]) {
                j += 1;
            }
            if j == i + 1 || j >= n {
                i += 1;
                continue;
            }
            let (cond, lend) = match &f.instrs[j] {
                IrInstr::JumpIfNot { cond, label } => (*cond, *label),
                _ => {
                    i += 1;
                    continue;
                }
            };
            let Some(&e) = labels.get(&lend) else {
                i += 1;
                continue;
            };
            // Body is j+1..e-1, back edge Jump Lhead at e-1.
            if e <= j + 2
                || !matches!(&f.instrs[e - 1], IrInstr::Jump { label } if *label == lhead)
            {
                i += 1;
                continue;
            }
            let lbody = *next_label;
            *next_label += 1;
            let lcond = *next_label;
            *next_label += 1;
            let cond_instrs: Vec<IrInstr> = f.instrs[i + 1..j].to_vec();
            let mut out: Vec<IrInstr> = Vec::with_capacity(n + cond_instrs.len() + 3);
            out.extend_from_slice(&f.instrs[..=j]);
            out.push(IrInstr::Label(lbody));
            for ins in &f.instrs[j + 1..e - 1] {
                match ins {
                    IrInstr::Jump { label } if *label == lhead => {
                        out.push(IrInstr::Jump { label: lcond });
                    }
                    _ => out.push(ins.clone()),
                }
            }
            out.push(IrInstr::Label(lcond));
            out.extend(cond_instrs);
            out.push(IrInstr::JumpIf {
                cond,
                label: lbody,
            });
            out.extend_from_slice(&f.instrs[e..]);
            f.instrs = out;
            rotated = true;
            break;
        }
        if !rotated {
            return;
        }
    }
}
