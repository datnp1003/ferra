//! Linear-scan register allocation for scalar temps, used by the
//! direct ELF/PE emitter only (`elf.rs`). Rust-only by design: the
//! other emitters (`--emit-asm`, arm64, the Ferra-in-Ferra one) keep
//! one stack slot per temp. `FERRA_NO_REGALLOC=1` turns it off.
//!
//! A temp is *pinned* (stays in its stack slot) when some
//! instruction reaches it through memory: an `AddrOf` source, an
//! `IndexAddr` base, anything in a `fresh_temps` run (`IrFn::multi`:
//! arrays/structs/tuples addressed through pointers), SIMD/float ops
//! (read the slot directly), and every temp of a function with `Asm`.
//! Everything else may live in RBX/R12-R15 for its whole live
//! interval. Ferra functions save the registers they use and restore
//! them before `leave`, so calls to Ferra functions preserve them;
//! runtime helpers do not (they use RBX/R12-R15 freely), so around
//! every other call the live-through temps are stored to their home
//! slot before and reloaded after (`Plan::around`).

use crate::ir::{IrBinOp, IrFn, IrInstr, IrUnOp, LabelId, Temp};
use crate::opt::{defs, uses};
use std::collections::HashMap;

pub const NONE: u8 = 255;
/// RBX, R12..R15: callee-saved on SysV and Win64.
pub const REGS: [u8; 5] = [3, 12, 13, 14, 15];
/// Minimum summed gain (weighted accesses, 8 per access inside a
/// loop) for a register to be worth its prologue/epilogue save.
const MIN_REG_GAIN: i64 = 64;

pub struct Plan {
    /// Per temp: register number, or `NONE` for the stack slot.
    pub ra: Vec<u8>,
    /// Instruction index -> (temp, reg) pairs live across that
    /// clobbering instruction: store before, reload after.
    pub around: HashMap<usize, Vec<(Temp, u8)>>,
    /// Registers used by this function (to save/restore).
    pub used: Vec<u8>,
}

/// `Bin` (integer compare) immediately followed by the conditional
/// jump that is its only reader: emitted as `cmp; jcc`.
pub fn fused_pairs(f: &IrFn) -> Vec<bool> {
    let mut nuses = vec![0u32; f.ntemps as usize + 1];
    let mut buf = Vec::new();
    for ins in &f.instrs {
        buf.clear();
        uses(ins, &mut buf);
        for t in &buf {
            if let Some(n) = nuses.get_mut(*t as usize) {
                *n += 1;
            }
        }
    }
    let mut fused = vec![false; f.instrs.len()];
    for i in 0..f.instrs.len().saturating_sub(1) {
        if let (
            IrInstr::Bin { dest, op, .. },
            IrInstr::JumpIf { cond, .. } | IrInstr::JumpIfNot { cond, .. },
        ) = (&f.instrs[i], &f.instrs[i + 1])
        {
            if cond == dest
                && nuses[*dest as usize] == 1
                && matches!(
                    op,
                    IrBinOp::Eq
                        | IrBinOp::Ne
                        | IrBinOp::Lt
                        | IrBinOp::Le
                        | IrBinOp::Gt
                        | IrBinOp::Ge
                )
            {
                fused[i] = true;
            }
        }
    }
    fused
}

fn is_float_bin(op: IrBinOp) -> bool {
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

/// Does the instruction call code that may clobber RBX/R12-R15?
/// Inline instructions and calls to Ferra functions do not.
fn clobbers(ins: &IrInstr, preserving: &dyn Fn(&str) -> bool) -> bool {
    match ins {
        IrInstr::Const { .. }
        | IrInstr::FloatConst { .. }
        | IrInstr::IntToFloat { .. }
        | IrInstr::FloatToInt { .. }
        | IrInstr::FloatToFloat { .. }
        | IrInstr::StrConst { .. }
        | IrInstr::Copy { .. }
        | IrInstr::Un { .. }
        | IrInstr::Load { .. }
        | IrInstr::Store { .. }
        | IrInstr::LoadOff { .. }
        | IrInstr::StoreOff { .. }
        | IrInstr::AddrOf { .. }
        | IrInstr::FnAddr { .. }
        | IrInstr::VTableAddr { .. }
        | IrInstr::IndexAddr { .. }
        | IrInstr::StrLen { .. }
        | IrInstr::VecLen { .. }
        | IrInstr::VecData { .. }
        | IrInstr::VecIndexAddr { .. }
        | IrInstr::SliceLen { .. }
        | IrInstr::SliceData { .. }
        | IrInstr::SliceIndexAddr { .. }
        | IrInstr::EnumTag { .. }
        | IrInstr::EnumPayload { .. }
        | IrInstr::StrIndex { .. }
        | IrInstr::LoadSized { .. }
        | IrInstr::StoreSized { .. }
        | IrInstr::VolatileLoad { .. }
        | IrInstr::VolatileStore { .. }
        | IrInstr::Simd { .. }
        | IrInstr::Jump { .. }
        | IrInstr::JumpIf { .. }
        | IrInstr::JumpIfNot { .. }
        | IrInstr::Label(_)
        | IrInstr::Return { .. }
        | IrInstr::Exit { .. } => false,
        IrInstr::Bin { op, .. } => matches!(
            op,
            IrBinOp::StrEq | IrBinOp::StrNe | IrBinOp::StrCmp
        ),
        IrInstr::Call { name, .. } => !preserving(name),
        // Asm functions are never allocated; everything else
        // (helpers: StrFrom, VecPush, Drop, Print, ...) calls the runtime.
        _ => true,
    }
}

/// Build the allocation for `f`, or `None` when it is not worth it
/// (or not safe: inline asm, huge function).
pub fn plan(f: &IrFn, fused: &[bool], preserving: &dyn Fn(&str) -> bool) -> Option<Plan> {
    let n = f.ntemps as usize;
    let ni = f.instrs.len();
    if n == 0 || ni == 0 {
        return None;
    }
    let mut pinned = vec![false; n];
    let mut pin = |pinned: &mut Vec<bool>, t: Temp| {
        if let Some(p) = pinned.get_mut(t as usize) {
            *p = true;
        }
    };
    for (b, len) in &f.multi {
        for t in *b..*b + *len {
            pin(&mut pinned, t);
        }
    }
    let mut buf = Vec::new();
    for ins in &f.instrs {
        match ins {
            IrInstr::Asm { .. } => return None,
            IrInstr::AddrOf { src, .. } => pin(&mut pinned, *src),
            IrInstr::IndexAddr { base, .. } => pin(&mut pinned, *base),
            IrInstr::Simd { .. }
            | IrInstr::IntToFloat { .. }
            | IrInstr::FloatToInt { .. }
            | IrInstr::FloatToFloat { .. }
            | IrInstr::Un {
                op: IrUnOp::NegFloat,
                ..
            } => {
                buf.clear();
                defs(ins, &mut buf);
                uses(ins, &mut buf);
                for t in &buf {
                    pin(&mut pinned, *t);
                }
            }
            IrInstr::Bin { op, .. } if is_float_bin(*op) => {
                buf.clear();
                defs(ins, &mut buf);
                uses(ins, &mut buf);
                for t in &buf {
                    pin(&mut pinned, *t);
                }
            }
            _ => {}
        }
    }

    // Labels, basic blocks.
    let mut label_pos: HashMap<LabelId, usize> = HashMap::new();
    for (i, ins) in f.instrs.iter().enumerate() {
        if let IrInstr::Label(l) = ins {
            label_pos.insert(*l, i);
        }
    }
    let mut block_of = vec![0usize; ni];
    let mut block_start: Vec<usize> = vec![0];
    for i in 0..ni {
        let new_block = i > 0
            && (matches!(f.instrs[i], IrInstr::Label(_))
                || matches!(
                    f.instrs[i - 1],
                    IrInstr::Jump { .. }
                        | IrInstr::JumpIf { .. }
                        | IrInstr::JumpIfNot { .. }
                        | IrInstr::Return { .. }
                        | IrInstr::Exit { .. }
                ));
        if new_block {
            block_start.push(i);
        }
        block_of[i] = block_start.len() - 1;
    }
    let nb = block_start.len();
    let block_end = |b: usize| -> usize {
        if b + 1 < nb {
            block_start[b + 1] - 1
        } else {
            ni - 1
        }
    };

    // Loop depth from back-edges (jump to an earlier label).
    let mut diff = vec![0i32; ni + 1];
    for (j, ins) in f.instrs.iter().enumerate() {
        let target = match ins {
            IrInstr::Jump { label }
            | IrInstr::JumpIf { label, .. }
            | IrInstr::JumpIfNot { label, .. } => label_pos.get(label),
            _ => None,
        };
        if let Some(&l) = target {
            if l < j {
                diff[l] += 1;
                diff[j + 1] -= 1;
            }
        }
    }
    let mut depth = vec![0u32; ni];
    let mut cur = 0i32;
    for i in 0..ni {
        cur += diff[i];
        depth[i] = cur.clamp(0, 4) as u32;
    }
    let wt = |i: usize| -> u64 { 8u64.pow(depth[i]) };

    // Per-instruction effective defs/uses (fused compare: reads
    // lhs/rhs, defines nothing; the jump then reads nothing).
    let eff = |i: usize, d: &mut Vec<Temp>, u: &mut Vec<Temp>| {
        d.clear();
        u.clear();
        let ins = &f.instrs[i];
        if fused[i] {
            if let IrInstr::Bin { lhs, rhs, .. } = ins {
                u.push(*lhs);
                u.push(*rhs);
            }
        } else if i > 0 && fused[i - 1] {
            // the jump of a fused pair
        } else {
            defs(ins, d);
            uses(ins, u);
        }
    };

    // Access counts and weights.
    let mut cnt = vec![0u32; n];
    let mut weight = vec![0u64; n];
    let (mut d, mut u) = (Vec::new(), Vec::new());
    for i in 0..ni {
        eff(i, &mut d, &mut u);
        let w = wt(i);
        for t in d.iter().chain(u.iter()) {
            if let Some(c) = cnt.get_mut(*t as usize) {
                *c += 1;
                weight[*t as usize] += w;
            }
        }
    }
    // Candidates: unpinned, accessed at least twice.
    let mut cid = vec![u32::MAX; n];
    let mut cands: Vec<Temp> = Vec::new();
    for t in 0..n {
        if !pinned[t] && cnt[t] >= 2 {
            cid[t] = cands.len() as u32;
            cands.push(t as Temp);
        }
    }
    let nc = cands.len();
    if nc == 0 {
        return None;
    }
    let words = nc.div_ceil(64);
    if nb.saturating_mul(words) > 1_000_000 {
        return None;
    }

    // Per-block use/def over candidates.
    let mut ub = vec![0u64; nb * words];
    let mut db = vec![0u64; nb * words];
    for i in 0..ni {
        let b = block_of[i];
        eff(i, &mut d, &mut u);
        for t in &u {
            let c = cid.get(*t as usize).copied().unwrap_or(u32::MAX);
            if c != u32::MAX {
                let (w, bit) = (c as usize / 64, 1u64 << (c % 64));
                if db[b * words + w] & bit == 0 {
                    ub[b * words + w] |= bit;
                }
            }
        }
        for t in &d {
            let c = cid.get(*t as usize).copied().unwrap_or(u32::MAX);
            if c != u32::MAX {
                db[b * words + c as usize / 64] |= 1u64 << (c % 64);
            }
        }
    }
    // Successors.
    let mut succ: Vec<[usize; 2]> = vec![[usize::MAX; 2]; nb];
    for b in 0..nb {
        let last = block_end(b);
        let next = if b + 1 < nb { b + 1 } else { usize::MAX };
        match &f.instrs[last] {
            IrInstr::Jump { label } => {
                succ[b][0] = label_pos.get(label).map_or(usize::MAX, |&p| block_of[p]);
            }
            IrInstr::JumpIf { label, .. } | IrInstr::JumpIfNot { label, .. } => {
                succ[b][0] = label_pos.get(label).map_or(usize::MAX, |&p| block_of[p]);
                succ[b][1] = next;
            }
            IrInstr::Return { .. } | IrInstr::Exit { .. } => {}
            _ => succ[b][0] = next,
        }
    }
    let mut live_in = vec![0u64; nb * words];
    let mut live_out = vec![0u64; nb * words];
    loop {
        let mut changed = false;
        for b in (0..nb).rev() {
            for w in 0..words {
                let mut out = 0u64;
                for s in succ[b] {
                    if s != usize::MAX {
                        out |= live_in[s * words + w];
                    }
                }
                let inn = ub[b * words + w] | (out & !db[b * words + w]);
                if out != live_out[b * words + w] || inn != live_in[b * words + w] {
                    live_out[b * words + w] = out;
                    live_in[b * words + w] = inn;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    // Intervals (hull of every position where the temp is touched or
    // live at a block edge). Position of instruction i is i + 1;
    // incoming parameters start at 0.
    let mut start = vec![usize::MAX; nc];
    let mut end = vec![0usize; nc];
    let mut reject = vec![false; nc];
    let mut touch = |c: usize, p: usize, start: &mut Vec<usize>, end: &mut Vec<usize>| {
        if p < start[c] {
            start[c] = p;
        }
        if p > end[c] {
            end[c] = p;
        }
    };
    for i in 0..ni {
        eff(i, &mut d, &mut u);
        for t in d.iter().chain(u.iter()) {
            let c = cid.get(*t as usize).copied().unwrap_or(u32::MAX);
            if c != u32::MAX {
                touch(c as usize, i + 1, &mut start, &mut end);
            }
        }
    }
    for b in 0..nb {
        let (bs, be) = (block_start[b] + 1, block_end(b) + 1);
        for c in 0..nc {
            let (w, bit) = (c / 64, 1u64 << (c % 64));
            if live_in[b * words + w] & bit != 0 {
                touch(c, bs, &mut start, &mut end);
                if b == 0 {
                    reject[c] = true;
                }
            }
            if live_out[b * words + w] & bit != 0 {
                touch(c, be, &mut start, &mut end);
            }
        }
    }
    for t in f.param_temps.iter().chain(f.ret_ptr_temp.iter()) {
        let c = cid.get(*t as usize).copied().unwrap_or(u32::MAX);
        if c != u32::MAX {
            touch(c as usize, 0, &mut start, &mut end);
            reject[c as usize] = false;
        }
    }

    // Clobber positions and prefix weights.
    let mut clob_pos: Vec<usize> = Vec::new();
    let mut cw = vec![0u64; ni + 2]; // cw[p] = sum of weights of clobbers at positions < p
    for i in 0..ni {
        let c = clobbers(&f.instrs[i], preserving);
        if c {
            clob_pos.push(i + 1);
        }
        cw[i + 2] = cw[i + 1] + if c { wt(i) } else { 0 };
    }

    // Net benefit: accesses saved minus store+reload around calls.
    struct Iv {
        c: usize,
        start: usize,
        end: usize,
        gain: i64,
    }
    let mut ivs: Vec<Iv> = Vec::new();
    for c in 0..nc {
        if reject[c] || start[c] == usize::MAX {
            continue;
        }
        let (s, e) = (start[c], end[c]);
        let crossed = if e > s + 1 { cw[e] - cw[s + 1] } else { 0 };
        let gain = weight[cands[c] as usize] as i64 - 4 * crossed as i64;
        if gain > 0 {
            ivs.push(Iv {
                c,
                start: s,
                end: e,
                gain,
            });
        }
    }
    if ivs.is_empty() {
        return None;
    }
    ivs.sort_by_key(|v| (v.start, v.end));

    // Linear scan; the lowest-gain interval is spilled when out of regs.
    let mut assigned: Vec<u8> = vec![NONE; nc];
    let mut active: Vec<usize> = Vec::new(); // indices into ivs
    let mut free: Vec<u8> = REGS.iter().rev().copied().collect();
    for (k, iv) in ivs.iter().enumerate() {
        active.retain(|&a| {
            if ivs[a].end < iv.start {
                free.push(assigned[ivs[a].c]);
                false
            } else {
                true
            }
        });
        if let Some(r) = free.pop() {
            assigned[iv.c] = r;
            active.push(k);
        } else if let Some((pos, &victim)) = active
            .iter()
            .enumerate()
            .min_by_key(|(_, a)| ivs[**a].gain)
        {
            if ivs[victim].gain < iv.gain {
                assigned[iv.c] = assigned[ivs[victim].c];
                assigned[ivs[victim].c] = NONE;
                active.swap_remove(pos);
                active.push(k);
            }
        }
    }

    // A register costs a save/restore pair per call of the function
    // (and the extra moves only pay off in hot code): drop registers
    // whose intervals together gain too little.
    for r in REGS {
        let total: i64 = ivs
            .iter()
            .filter(|v| assigned[v.c] == r)
            .map(|v| v.gain)
            .sum();
        if total < MIN_REG_GAIN {
            for v in &ivs {
                if assigned[v.c] == r {
                    assigned[v.c] = NONE;
                }
            }
        }
    }
    let mut ra = vec![NONE; n];
    let mut used: Vec<u8> = Vec::new();
    let mut allocated: Vec<(usize, usize, Temp, u8)> = Vec::new();
    for iv in &ivs {
        let r = assigned[iv.c];
        if r != NONE {
            ra[cands[iv.c] as usize] = r;
            if !used.contains(&r) {
                used.push(r);
            }
            allocated.push((iv.start, iv.end, cands[iv.c], r));
        }
    }
    if allocated.is_empty() {
        return None;
    }
    let mut around: HashMap<usize, Vec<(Temp, u8)>> = HashMap::new();
    for &(s, e, t, r) in &allocated {
        let lo = clob_pos.partition_point(|&p| p <= s);
        for &p in &clob_pos[lo..] {
            if p >= e {
                break;
            }
            let i = p - 1;
            d.clear();
            defs(&f.instrs[i], &mut d);
            if d.contains(&t) {
                continue;
            }
            around.entry(i).or_default().push((t, r));
        }
    }
    Some(Plan { ra, around, used })
}
