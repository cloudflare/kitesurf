// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The main pass. It copies the graph from the entry on and keeps what branches proved and what
//! memory holds, so checks and loads that repeat fall away. At a loop it assumes that the loop
//! changes nothing, does the body, and starts again without what turned out wrong.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use rustc_hash::FxHashMap;

use super::ir::*;
use super::memory::*;
use super::state::*;
use crate::emit::{I32, I64};

const EQZ: u8 = 0x45;
const EQ: u8 = 0x46;
const NE: u8 = 0x47;
const EQ64: u8 = 0x51;
const NE64: u8 = 0x52;
const LT_U: u8 = 0x49;
const GT_U: u8 = 0x4B;
const LE_U: u8 = 0x4D;
const GE_U: u8 = 0x4F;
const LT_U64: u8 = 0x54;
const GT_U64: u8 = 0x56;
const LE_U64: u8 = 0x58;
const GE_U64: u8 = 0x5A;
const EQZ64: u8 = 0x50;
const ADD: u8 = 0x6A;
const SUB: u8 = 0x6B;
const MUL: u8 = 0x6C;
const AND: u8 = 0x71;
const OR: u8 = 0x72;
const XOR: u8 = 0x73;
const SHL: u8 = 0x74;
const SHR_S: u8 = 0x75;
const SHR_U: u8 = 0x76;
const ROTL: u8 = 0x77;
const ROTR: u8 = 0x78;
const ADD64: u8 = 0x7C;
const SUB64: u8 = 0x7D;
const AND64: u8 = 0x83;
const OR64: u8 = 0x84;
const XOR64: u8 = 0x85;
const SHL64: u8 = 0x86;
const SHR_S64: u8 = 0x87;
const SHR_U64: u8 = 0x88;
const ROTL64: u8 = 0x89;
const ROTR64: u8 = 0x8A;

/// Whether an opcode is a rotate, of either width.
fn is_rotate(code: u8) -> bool {
    matches!(code, ROTL | ROTR | ROTL64 | ROTR64)
}
/// Modular constant arithmetic for a fold, at the given width.
fn wrap_add(a: u64, b: u64, wide: bool) -> u64 {
    if wide {
        a.wrapping_add(b)
    } else {
        u64::from((a as u32).wrapping_add(b as u32))
    }
}
fn wrap_sub(a: u64, b: u64, wide: bool) -> u64 {
    if wide {
        a.wrapping_sub(b)
    } else {
        u64::from((a as u32).wrapping_sub(b as u32))
    }
}
fn wrap_xor(a: u64, b: u64, wide: bool) -> u64 {
    if wide {
        a ^ b
    } else {
        u64::from((a as u32) ^ (b as u32))
    }
}

/// A way into a block of the old graph, from one of the new.
struct Way {
    from: At,
    /// Whether it is the first target of a branch, the second, or the only one.
    side: u8,
    old: At,
    state: State,
}
/// What does not hold through a loop, by its header.
#[derive(Default)]
struct Weak {
    /// Old values that do change from round to round.
    real: BTreeSet<Id>,
    /// Of those, the ones that can be negative.
    signed: BTreeSet<Id>,
    memory: BTreeSet<Place>,
    flags: BTreeMap<(Id, Id), Option<u32>>,
    rounds: u32,
}
type Key = (Op, u8, u64, [Id; 3]);

pub struct Walk<'a> {
    pub(super) world: &'a World,
    old: &'a Graph,
    pub(super) g: Graph,
    map: Vec<Id>,
    pub(super) cse: FxHashMap<Key, Id>,
    made: Vec<Key>,
    pub(super) pointers: Vec<Option<Pointer>>,
    /// Values at the start of loops that are being copied, whose other ways are not known yet.
    pub(super) open: BTreeSet<Id>,
    /// For a load of flags: earlier loads of the same, and the bits that they can differ in.
    pub(super) similar: BTreeMap<Id, Vec<(Id, u32)>>,
    ways: Vec<Vec<Way>>,
    /// The blocks that got a way, in that order.
    log: Vec<At>,
    weak: HashMap<At, Weak>,
    pub(super) st: State,
    cur: At,
}
const LATER: At = usize::MAX;

pub fn walk(old: &Graph, shape: &Shape, world: &World) -> Graph {
    let (order, ends) = shape.nested();
    let mut w = Walk {
        world,
        old,
        g: Graph::default(),
        map: vec![NONE; old.nodes.len()],
        cse: FxHashMap::default(),
        made: Vec::new(),
        pointers: Vec::new(),
        open: BTreeSet::new(),
        similar: BTreeMap::new(),
        ways: std::iter::repeat_with(Vec::new)
            .take(old.blocks.len())
            .collect(),
        log: Vec::new(),
        weak: HashMap::new(),
        st: State::default(),
        cur: 0,
    };
    w.g.block();
    // Constants and parameters are in no block.
    for (v, n) in old.nodes.iter().enumerate() {
        if matches!(n.op, Op::Const | Op::Param) {
            w.map[v] = w.float(n.op, n.ty, n.imm, &[]);
        }
    }
    w.body(order[0]);
    w.region(&order, &ends, 1, order.len());
    w.g
}

impl Walk<'_> {
    fn region(&mut self, order: &[At], ends: &HashMap<At, usize>, from: usize, to: usize) {
        let mut i = from;
        while i < to {
            let b = order[i];
            if let Some(&end) = ends.get(&b) {
                self.repeat(order, ends, i, end);
                i = end;
                continue;
            }
            i += 1;
            let ways = std::mem::take(&mut self.ways[b]);
            if ways.is_empty() {
                continue;
            }
            let phis = self.old.blocks[b].phis.clone();
            let values = self.enter(b, ways, &phis);
            for (phi, v) in phis.into_iter().zip(values) {
                self.map[phi as usize] = v;
            }
            self.body(b);
        }
    }
    /// Starts the block that all these ways lead to, and returns what the old `phis` are there.
    fn enter(&mut self, b: At, mut ways: Vec<Way>, phis: &[Id]) -> Vec<Id> {
        let exit = self.old.blocks[b].exit;
        let old = self.old;
        let side = |way: &Way| {
            let k = old.blocks[b].preds.iter().position(|&p| p == way.old);
            k.expect("a way that the old graph has")
        };
        if ways.len() == 1 {
            let way = ways.remove(0);
            let k = side(&way);
            self.st = way.state;
            if way.side == 2 && self.g.blocks[way.from].exit == exit {
                self.cur = way.from;
            } else {
                self.cur = self.start(exit, &[(way.from, way.side)]);
            }
            let of = |&phi: &Id| self.st.facts.find(self.map[old.args(phi)[k] as usize]);
            return phis.iter().map(of).collect();
        }
        let from: Vec<(At, u8)> = ways.iter().map(|w| (w.from, w.side)).collect();
        self.cur = self.start(exit, &from);
        let mut out = Vec::new();
        for &phi in phis {
            let of = |w: &Way| self.map[old.args(phi)[side(w)] as usize];
            let plain: Vec<Id> = ways.iter().map(of).collect();
            let found = ways.iter().zip(&plain).map(|(w, &v)| w.state.facts.find(v));
            let found: Vec<Id> = found.collect();
            out.push(self.meet(old.node(phi).ty, &plain, &found));
        }
        self.st = self.join(&ways);
        out
    }
    /// A new block with these ways in.
    fn start(&mut self, exit: bool, from: &[(At, u8)]) -> At {
        let b = self.g.block();
        self.g.blocks[b].exit = exit;
        for &(p, side) in from {
            self.point(p, side, b);
            self.g.blocks[b].preds.push(p);
        }
        b
    }
    fn point(&mut self, from: At, side: u8, to: At) {
        self.g.blocks[from].term = match (self.g.blocks[from].term, side) {
            (Term::If(c, _, n), 0) => Term::If(c, to, n),
            (Term::If(c, y, _), 1) => Term::If(c, y, to),
            _ => Term::Jump(to),
        };
    }
    /// One value for what comes from each way into the current block. `plain` has the names that
    /// hold everywhere, `found` the best ones on each way.
    fn meet(&mut self, ty: u8, plain: &[Id], found: &[Id]) -> Id {
        for v in [plain, found] {
            if v.iter().all(|x| *x == v[0]) {
                return v[0];
            }
        }
        let same = |phi: &&Id| self.g.args(**phi) == found;
        if let Some(&phi) = self.g.blocks[self.cur].phis.iter().find(same) {
            return phi;
        }
        let phi = self.g.add(Op::Phi, ty, 0, found);
        self.g.blocks[self.cur].phis.push(phi);
        phi
    }
    fn join(&mut self, ways: &[Way]) -> State {
        let states: Vec<&State> = ways.iter().map(|w| &w.state).collect();
        let facts: Vec<&Facts> = states.iter().map(|s| &s.facts).collect();
        let mut out = State {
            facts: Facts::join(&facts),
            ..State::default()
        };
        let (first, others) = states.split_first().expect("a way");
        for (k, &(v, w)) in &first.memory {
            let mut plain = vec![v];
            let mut found = vec![first.facts.find(v)];
            let there = others.iter().all(|s| {
                s.memory.get(k).filter(|x| x.1 == w).is_some_and(|x| {
                    plain.push(x.0);
                    found.push(s.facts.find(x.0));
                    self.g.node(x.0).ty == self.g.node(v).ty
                })
            });
            if there {
                let v = self.meet(self.g.node(v).ty, &plain, &found);
                out.memory.insert(*k, (v, w));
            }
        }
        for (o, list) in &first.flags {
            let mut both = Vec::new();
            for &(v, mut bits) in list {
                let known = others.iter().all(|s| {
                    let list = s.flags.get(o).into_iter().flatten();
                    list.filter(|x| x.0 == v).take(1).any(|x| {
                        bits |= x.1;
                        true
                    })
                });
                if known {
                    both.push((v, bits));
                }
            }
            if !both.is_empty() {
                out.flags.insert(*o, both);
            }
        }
        out
    }

    /// A loop, from its header at `at` in the order up to `end`.
    fn repeat(&mut self, order: &[At], ends: &HashMap<At, usize>, at: usize, end: usize) {
        let h = order[at];
        let ways = std::mem::take(&mut self.ways[h]);
        if ways.is_empty() {
            return;
        }
        let old = self.old;
        let phis = old.blocks[h].phis.clone();
        // A block before the loop, where its values begin.
        let exit = old.blocks[h].exit;
        let begin = self.enter(h, ways, &phis);
        let before = self.cur;
        let start = std::mem::take(&mut self.st);
        loop {
            let (mark, made, logged) = (self.g.mark(), self.made.len(), self.log.len());
            let head = self.start(exit, &[(before, 2)]);
            self.cur = head;
            let mut weak = self.weak.remove(&h).unwrap_or_default();
            weak.rounds += 1;
            self.st = weak.apply(&start);
            for (&phi, &v) in phis.iter().zip(&begin) {
                self.map[phi as usize] = v;
                if weak.real.contains(&phi) {
                    let ty = old.node(phi).ty;
                    let new = self.g.add(Op::Phi, ty, 0, &[v]);
                    self.g.blocks[head].phis.push(new);
                    self.open.insert(new);
                    self.map[phi as usize] = new;
                    let unsigned = ty == I32 && !weak.signed.contains(&phi);
                    if unsigned && self.limits(v).0 >= 0 {
                        self.st.facts.limit(new, 0, i64::from(i32::MAX));
                    } else if unsigned {
                        weak.signed.insert(phi);
                    }
                }
            }
            let assumed = self.st.clone();
            self.weak.insert(h, weak);
            self.body(h);
            self.region(order, ends, at + 1, end);
            let back = std::mem::take(&mut self.ways[h]);
            if self.holds(h, &phis, &begin, &assumed, &back) {
                for way in &back {
                    self.point(way.from, way.side, head);
                    self.g.blocks[head].preds.push(way.from);
                }
                for &phi in &phis {
                    let new = self.map[phi as usize];
                    if !self.weak[&h].real.contains(&phi) {
                        continue;
                    }
                    let mut args = self.g.args(new).to_vec();
                    for way in &back {
                        let v = self.back_value(h, phi, way);
                        args.push(v);
                    }
                    self.g.set_args(new, &args);
                    self.open.remove(&new);
                }
                return;
            }
            self.undo(mark, made, logged);
        }
    }
    /// What the old `phi` gets on a way back to its header.
    fn back_value(&self, h: At, phi: Id, way: &Way) -> Id {
        let k = self.old.blocks[h].preds.iter().position(|&p| p == way.old);
        let k = k.expect("a way that the old graph has");
        let v = self.map[self.old.args(phi)[k] as usize];
        way.state.facts.find(v)
    }
    /// Whether everything that was assumed at the header holds at each way back. Notes what does
    /// not.
    fn holds(&mut self, h: At, phis: &[Id], begin: &[Id], assumed: &State, back: &[Way]) -> bool {
        let mut weak = self.weak.remove(&h).unwrap_or_default();
        let mut fine = true;
        for way in back {
            let find = |v: Id| way.state.facts.find(v);
            for (&phi, &v) in phis.iter().zip(begin) {
                let new = self.back_value(h, phi, way);
                if !weak.real.contains(&phi) {
                    if new != find(v) {
                        weak.real.insert(phi);
                        fine = false;
                    }
                } else if self.old.node(phi).ty == I32 && !weak.signed.contains(&phi) {
                    let state = std::mem::replace(&mut self.st, way.state.clone());
                    if self.limits(new).0 < 0 {
                        weak.signed.insert(phi);
                        fine = false;
                    }
                    self.st = state;
                }
            }
            for (k, &(v, w)) in &assumed.memory {
                let now = way.state.memory.get(k);
                if now.is_none_or(|x| x.1 != w || find(x.0) != find(v)) {
                    weak.memory.insert(*k);
                    fine = false;
                }
            }
            for (&o, list) in &assumed.flags {
                for &(v, bits) in list {
                    let mut now = way.state.flags.get(&o).into_iter().flatten();
                    let now = now.find(|x| x.0 == v).map(|x| x.1);
                    if now.is_none_or(|b| b & !bits != 0) {
                        weak.flags.insert((o, v), now.map(|b| b | bits));
                        fine = false;
                    }
                }
            }
        }
        self.weak.insert(h, weak);
        fine
    }
    fn undo(&mut self, mark: (usize, usize, usize), made: usize, logged: usize) {
        for key in self.made.drain(made..) {
            self.cse.remove(&key);
        }
        for b in self.log.drain(logged..) {
            self.ways[b].retain(|w| w.from < mark.2);
        }
        self.g.forget(mark);
        self.pointers.truncate(mark.0);
        self.similar.split_off(&(mark.0 as Id));
        self.open.split_off(&(mark.0 as Id));
    }

    /// The values and the end of an old block, in the current one.
    fn body(&mut self, b: At) {
        let old = self.old;
        for &v in &old.blocks[b].body {
            let n = *old.node(v);
            let mut args = old.args(v).to_vec();
            for a in &mut args {
                *a = self.st.facts.find(self.map[*a as usize]);
            }
            let new = match n.op {
                op if op.floats() => self.fold(op, n.ty, n.imm, &args),
                Op::Load(_) => self.load(n.op, n.ty, args[0], n.imm),
                Op::Store(_) | Op::Fill => {
                    self.store(n.op, args[0], args[1], n.imm);
                    continue;
                }
                Op::Call(f) => self.call(f, n.ty, &args),
                Op::Two(0x6D..=0x70 | 0x7F..=0x82) => self.divides(n.op, n.ty, &args),
                Op::Assume => {
                    self.learn(args[0], true);
                    continue;
                }
                Op::Spoiled => {
                    self.place(n.op, 0, 0, &[]);
                    continue;
                }
                Op::Known | Op::Recall => self.noted(n.op, n.ty, n.imm, args[0]),
                Op::Note => {
                    let about = Self::question(n.imm, args[0]);
                    let width = if self.g.node(args[1]).ty == I32 { 4 } else { 8 };
                    self.st.memory.insert(about, (args[1], width));
                    continue;
                }
                op => self.place(op, n.ty, n.imm, &args),
            };
            self.map[v as usize] = new;
        }
        self.finish(b);
    }
    /// Puts something into the current block.
    pub(super) fn place(&mut self, op: Op, ty: u8, imm: u64, args: &[Id]) -> Id {
        let v = self.g.add(op, ty, imm, args);
        self.g.blocks[self.cur].body.push(v);
        v
    }
    /// Folds or strength-reduces a division or remainder when its divisor cannot trap and the
    /// facts rule out signed rounding differences.
    fn divides(&mut self, op: Op, ty: u8, args: &[Id]) -> Id {
        if let (Op::Two(code), &[a, b]) = (op, args)
            && matches!(code, 0x7F..=0x82)
        {
            return self.divides64(code, ty, a, b);
        }
        if let (Op::Two(code), &[a, b]) = (op, args)
            && let (Some(x), Some(y)) = (self.g.constant(a), self.g.constant(b))
        {
            let (xs, ys, y32) = (x as u32 as i32, y as u32 as i32, y as u32);
            let folded = match (code, y32) {
                (0x6D, y32) if y32 != 0 && !(xs == i32::MIN && ys == -1) => {
                    Some(xs.wrapping_div(ys))
                }
                (0x6E, y32) if y32 != 0 => Some(((x as u32) / y32) as i32),
                (0x6F, y32) if y32 != 0 => Some(xs.wrapping_rem(ys)),
                (0x70, y32) if y32 != 0 => Some(((x as u32) % y32) as i32),
                _ => None,
            };
            if let Some(v) = folded {
                return self.number(I32, u64::from(v as u32));
            }
        }
        if let (Op::Two(code), &[a, b]) = (op, args)
            && let Some(y) = self.g.constant(b)
        {
            let y32 = y as u32;
            if code == 0x6D && y32 == 1 {
                return a;
            }
            if code == 0x6F && (y32 == 1 || y32 == u32::MAX) {
                return self.number(I32, 0);
            }
            if code == 0x6D && y32 == u32::MAX {
                let (lo, hi) = self.limits(a);
                let min = i64::from(i32::MIN);
                if lo > min || hi < min {
                    let zero = self.number(I32, 0);
                    return self.two(SUB, zero, a);
                }
            }
            let c = y32;
            if c > 0 && c.is_power_of_two() {
                let signed = matches!(code, 0x6D | 0x6F);
                let safe = !signed || (c < 0x8000_0000 && self.limits(a).0 >= 0);
                if safe {
                    return match code {
                        0x6D | 0x6E => {
                            let by = self.number(I32, u64::from(c.trailing_zeros()));
                            self.two(SHR_U, a, by)
                        }
                        _ => {
                            let mask = self.number(I32, u64::from(c - 1));
                            self.two(AND, a, mask)
                        }
                    };
                }
            }
        }
        self.place(op, ty, 0, args)
    }
    /// Folds or strength-reduces a 64-bit division or remainder; signed ones keep their traps.
    fn divides64(&mut self, code: u8, ty: u8, a: Id, b: Id) -> Id {
        if let (Some(x), Some(y)) = (self.g.constant(a), self.g.constant(b)) {
            let folded = match code {
                0x7F if y != 0 && !(x as i64 == i64::MIN && y as i64 == -1) => {
                    Some((x as i64).wrapping_div(y as i64) as u64)
                }
                0x80 if y != 0 => Some(x / y),
                0x81 if y != 0 => Some((x as i64).wrapping_rem(y as i64) as u64),
                0x82 if y != 0 => Some(x % y),
                _ => None,
            };
            if let Some(v) = folded {
                return self.number(I64, v);
            }
        }
        if let Some(y) = self.g.constant(b) {
            match code {
                0x7F if y == 1 => return a,
                0x80 if y.is_power_of_two() => {
                    let by = self.number(I64, u64::from(y.trailing_zeros()));
                    return self.two(SHR_U64, a, by);
                }
                0x81 if y == 1 || y == u64::MAX => return self.number(I64, 0),
                0x82 if y.is_power_of_two() => {
                    let mask = self.number(I64, y - 1);
                    return self.two(AND64, a, mask);
                }
                _ => {}
            }
        }
        self.place(Op::Two(code), ty, 0, &[a, b])
    }
    /// Simplifies an integer value beyond what the value pass does, then falls back to it.
    fn fold(&mut self, op: Op, ty: u8, imm: u64, args: &[Id]) -> Id {
        let short = match (op, args) {
            (Op::Two(code), &[a, b]) => self.short_two(code, ty, a, b),
            (Op::One(EQZ), &[a]) => self.short_eqz(a),
            (Op::One(EQZ64), &[a]) => self.short_eqz64(a),
            (Op::Select, &[a, b, c]) => self.short_select(ty, a, b, c),
            _ => None,
        };
        short.unwrap_or_else(|| self.pure(op, ty, imm, args))
    }
    fn const_bits(&self, v: Id, ty: u8) -> Option<u64> {
        let n = self.g.node(self.st.facts.find(v));
        (n.op == Op::Const && n.ty == ty).then_some(n.imm)
    }
    /// Whether a value is 0 or 1, including a select whose two values are.
    fn is_bool(&self, v: Id) -> bool {
        let v = self.st.facts.find(v);
        let n = *self.g.node(v);
        match n.op {
            Op::Const => n.ty == I32 && n.imm < 2,
            Op::One(code) => code == EQZ || code == EQZ64,
            Op::Two(AND | OR) => self.g.args(v).iter().all(|&a| self.is_bool(a)),
            Op::Two(code) => matches!(code, 0x46..=0x4F | 0x51..=0x5A | 0x61..=0x66),
            Op::Select => {
                let args = self.g.args(v);
                args.len() == 3 && self.is_bool(args[0]) && self.is_bool(args[1])
            }
            _ => false,
        }
    }
    fn short_two(&mut self, code: u8, ty: u8, a: Id, b: Id) -> Option<Id> {
        if a == b {
            match code {
                AND | OR | AND64 | OR64 => return Some(a),
                SUB | XOR => return Some(self.number(I32, 0)),
                SUB64 | XOR64 => return Some(self.number(I64, 0)),
                _ => {}
            }
        }
        if let Some(v) = self.short_bool_op(code, ty, a, b) {
            return Some(v);
        }
        if let Some(v) = self.short_compare(code, a, b) {
            return Some(v);
        }
        if let Some(v) = self.short_mul(code, ty, a, b) {
            return Some(v);
        }
        let shifts =
            is_rotate(code) || matches!(code, SHL | SHR_S | SHR_U | SHL64 | SHR_S64 | SHR_U64);
        if shifts && self.const_bits(a, ty) == Some(0) {
            return Some(self.number(ty, 0));
        }
        if is_rotate(code) {
            return self.short_rotate(code, ty, a, b);
        }
        if code == SHR_S64 {
            return self.nested_shr_s64(ty, a, b);
        }
        if matches!(code, EQ64 | NE64) {
            return self.short_eq64(code, a, b);
        }
        if matches!(
            code,
            LT_U | GT_U | LE_U | GE_U | LT_U64 | GT_U64 | LE_U64 | GE_U64
        ) {
            return self.short_unsigned(code, a, b);
        }
        None
    }
    /// Boolean comparisons and bit operations, including a select that is already 0 or 1.
    fn short_bool_op(&mut self, code: u8, ty: u8, a: Id, b: Id) -> Option<Id> {
        if ty != I32 {
            return None;
        }
        if code == EQ || code == NE {
            return self.short_bool_cmp(code, a, b);
        }
        if code == AND || code == OR {
            return self.short_bool_bit(code, a, b);
        }
        None
    }
    fn short_bool_cmp(&mut self, code: u8, a: Id, b: Id) -> Option<Id> {
        for (x, y) in [(a, b), (b, a)] {
            if !self.is_bool(x) {
                continue;
            }
            let bit = match self.const_bits(y, I32) {
                Some(1) => 1,
                Some(0) => 0,
                _ => continue,
            };
            let same = (code == EQ) == (bit == 1);
            return Some(if same {
                x
            } else {
                self.fold(Op::One(EQZ), I32, 0, &[x])
            });
        }
        None
    }
    fn short_bool_bit(&mut self, code: u8, a: Id, b: Id) -> Option<Id> {
        for (x, y) in [(a, b), (b, a)] {
            if self.const_bits(y, I32) == Some(1) && self.is_bool(x) {
                return Some(if code == AND { x } else { self.number(I32, 1) });
            }
        }
        if code == OR {
            return self.short_or_eqz(a, b);
        }
        if code != AND {
            return None;
        }
        let x = self.eqz_arg(a)?;
        let y = self.eqz_arg(b)?;
        let or = self.fold(Op::Two(OR), I32, 0, &[x, y]);
        Some(self.fold(Op::One(EQZ), I32, 0, &[or]))
    }
    /// De Morgan for `OR(EQZ(a), EQZ(b))`, only when both a and b are 0 or 1.
    fn short_or_eqz(&mut self, a: Id, b: Id) -> Option<Id> {
        let (x, y) = (self.eqz_arg(a)?, self.eqz_arg(b)?);
        if !self.is_bool(x) || !self.is_bool(y) {
            return None;
        }
        let and = self.fold(Op::Two(AND), I32, 0, &[x, y]);
        Some(self.fold(Op::One(EQZ), I32, 0, &[and]))
    }
    fn eqz_arg(&self, v: Id) -> Option<Id> {
        (self.g.node(v).op == Op::One(EQZ)).then(|| self.st.facts.find(self.g.args(v)[0]))
    }
    /// Multiplies by two constants as one, also when the first folds into a shift or identity.
    fn short_mul(&mut self, code: u8, ty: u8, a: Id, b: Id) -> Option<Id> {
        if code != MUL || ty != I32 {
            return None;
        }
        let c = self.const_bits(b, I32)?;
        if self.const_bits(a, I32).is_some() || self.g.node(a).op != Op::Two(MUL) {
            return None;
        }
        let &[u, v] = self.g.args(a) else { return None };
        let (x, k) = match (self.const_bits(u, I32), self.const_bits(v, I32)) {
            (None, Some(k)) => (u, k),
            (Some(k), None) => (v, k),
            _ => return None,
        };
        let product = self.number(I32, u64::from((k as u32).wrapping_mul(c as u32)));
        Some(self.fold(Op::Two(MUL), I32, 0, &[x, product]))
    }
    fn short_rotate(&mut self, code: u8, ty: u8, a: Id, b: Id) -> Option<Id> {
        let mask = if matches!(code, ROTL64 | ROTR64) {
            63
        } else {
            31
        };
        let k2 = self.const_bits(b, ty)? & mask;
        if k2 == 0 {
            return Some(a);
        }
        if let Some(c1) = self.const_bits(a, ty) {
            let wide = matches!(code, ROTL64 | ROTR64);
            let left = matches!(code, ROTL | ROTL64);
            let out = match (wide, left) {
                (true, true) => c1.rotate_left(k2 as u32),
                (true, false) => c1.rotate_right(k2 as u32),
                (false, true) => u64::from((c1 as u32).rotate_left(k2 as u32)),
                (false, false) => u64::from((c1 as u32).rotate_right(k2 as u32)),
            };
            return Some(self.number(ty, out));
        }
        let Op::Two(inner) = self.g.node(a).op else {
            return None;
        };
        let narrow = matches!(code, ROTL | ROTR);
        if !is_rotate(inner) || narrow != matches!(inner, ROTL | ROTR) {
            return None;
        }
        let &[x, k1] = self.g.args(a) else {
            return None;
        };
        let k1 = self.const_bits(k1, ty)? & mask;
        let shift = if inner == code {
            (k1 + k2) & mask
        } else {
            (k2 + mask + 1 - k1) & mask
        };
        let by = self.number(ty, shift);
        let x = self.st.facts.find(x);
        Some(self.two(code, x, by))
    }
    fn nested_shr_s64(&mut self, ty: u8, a: Id, b: Id) -> Option<Id> {
        let k2 = self.const_bits(b, ty)? & 63;
        if k2 == 0 {
            return Some(a);
        }
        let Op::Two(SHR_S64) = self.g.node(a).op else {
            return None;
        };
        let &[x, k1] = self.g.args(a) else {
            return None;
        };
        let k1 = self.const_bits(k1, ty)? & 63;
        let by = self.number(ty, (k1 + k2).min(63));
        let x = self.st.facts.find(x);
        Some(self.two(SHR_S64, x, by))
    }
    fn short_eq64(&mut self, code: u8, a: Id, b: Id) -> Option<Id> {
        let x = if self.const_bits(a, I64) == Some(0) {
            b
        } else if self.const_bits(b, I64) == Some(0) {
            a
        } else {
            return None;
        };
        let eqz = self.pure(Op::One(EQZ64), I32, 0, &[x]);
        if code == EQ64 {
            return Some(eqz);
        }
        Some(self.pure(Op::One(EQZ), I32, 0, &[eqz]))
    }
    /// Rewrites an equality test whose other side is a constant offset or xor.
    fn short_compare(&mut self, code: u8, a: Id, b: Id) -> Option<Id> {
        let wide = match code {
            EQ | NE => false,
            EQ64 | NE64 => true,
            _ => return None,
        };
        let ty = if wide { I64 } else { I32 };
        for (x, c) in [(a, b), (b, a)] {
            let Some(c2) = self.const_bits(c, ty) else {
                continue;
            };
            if let Some(v) = self.short_compare_const(code, ty, wide, x, c2) {
                return Some(v);
            }
        }
        None
    }
    /// Catches `x` being `u + c`, `u - c`, `c - u` or `u ^ c`.
    fn short_compare_const(&mut self, code: u8, ty: u8, wide: bool, x: Id, c2: u64) -> Option<Id> {
        let x = self.st.facts.find(x);
        let Op::Two(inner) = self.g.node(x).op else {
            return None;
        };
        let &[u, v] = self.g.args(x) else {
            return None;
        };
        let (u, v) = (self.st.facts.find(u), self.st.facts.find(v));
        let (add, sub, xor) = if wide {
            (ADD64, SUB64, XOR64)
        } else {
            (ADD, SUB, XOR)
        };
        if c2 == 0 && (inner == sub || inner == xor) {
            return Some(self.fold(Op::Two(code), I32, 0, &[u, v]));
        }
        if inner == sub {
            if let Some(k1) = self.const_bits(v, ty) {
                return Some(self.compare_with(code, ty, u, wrap_add(c2, k1, wide)));
            }
            let k1 = self.const_bits(u, ty)?;
            return Some(self.compare_with(code, ty, v, wrap_sub(k1, c2, wide)));
        }
        if inner != add && inner != xor {
            return None;
        }
        let (y, k1) = match (self.const_bits(u, ty), self.const_bits(v, ty)) {
            (None, Some(k1)) => (u, k1),
            (Some(k1), None) => (v, k1),
            _ => return None,
        };
        let k = if inner == xor {
            wrap_xor(k1, c2, wide)
        } else {
            wrap_sub(c2, k1, wide)
        };
        Some(self.compare_with(code, ty, y, k))
    }
    fn compare_with(&mut self, code: u8, ty: u8, y: Id, k: u64) -> Id {
        let c = self.number(ty, k);
        self.fold(Op::Two(code), I32, 0, &[y, c])
    }
    fn eq0(&mut self, x: Id, wide: bool) -> Id {
        let op = if wide { EQZ64 } else { EQZ };
        self.pure(Op::One(op), I32, 0, &[x])
    }
    fn ne0(&mut self, x: Id, wide: bool) -> Id {
        let z = self.eq0(x, wide);
        self.pure(Op::One(EQZ), I32, 0, &[z])
    }
    fn short_unsigned(&mut self, code: u8, a: Id, b: Id) -> Option<Id> {
        let wide = matches!(code, LT_U64 | GT_U64 | LE_U64 | GE_U64);
        let ty = if wide { I64 } else { I32 };
        let az = self.const_bits(a, ty) == Some(0);
        let bz = self.const_bits(b, ty) == Some(0);
        if !az && !bz {
            return None;
        }
        let x = if az { b } else { a };
        if matches!(code, LT_U | LT_U64) {
            if az {
                return Some(self.ne0(x, wide));
            }
            return Some(self.number(I32, 0));
        }
        if matches!(code, GT_U | GT_U64) {
            if bz {
                return Some(self.ne0(x, wide));
            }
            return Some(self.number(I32, 0));
        }
        if matches!(code, LE_U | LE_U64) {
            if bz {
                return Some(self.eq0(x, wide));
            }
            return Some(self.number(I32, 1));
        }
        if az {
            return Some(self.eq0(x, wide));
        }
        Some(self.number(I32, 1))
    }
    fn short_select(&mut self, ty: u8, a: Id, b: Id, c: Id) -> Option<Id> {
        if ty != I32 {
            return None;
        }
        let (ac, bc) = (self.const_bits(a, I32), self.const_bits(b, I32));
        let c = self.st.facts.find(c);
        if ac == Some(1) && bc == Some(0) {
            let z = self.pure(Op::One(EQZ), I32, 0, &[c]);
            return Some(self.pure(Op::One(EQZ), I32, 0, &[z]));
        }
        if ac == Some(0) && bc == Some(1) {
            return Some(self.pure(Op::One(EQZ), I32, 0, &[c]));
        }
        None
    }
    fn short_eqz(&mut self, a: Id) -> Option<Id> {
        match self.g.node(a).op {
            Op::One(EQZ) => {
                let &[x] = self.g.args(a) else {
                    return None;
                };
                let x = self.st.facts.find(x);
                self.is_bool(x).then_some(x)
            }
            Op::Two(SUB | XOR) => {
                let &[x, y] = self.g.args(a) else {
                    return None;
                };
                let (x, y) = (self.st.facts.find(x), self.st.facts.find(y));
                Some(self.fold(Op::Two(EQ), I32, 0, &[x, y]))
            }
            _ => None,
        }
    }
    fn short_eqz64(&mut self, a: Id) -> Option<Id> {
        let Op::Two(code) = self.g.node(a).op else {
            return None;
        };
        if !matches!(code, SUB64 | XOR64) {
            return None;
        }
        let &[x, y] = self.g.args(a) else {
            return None;
        };
        let (x, y) = (self.st.facts.find(x), self.st.facts.find(y));
        Some(self.fold(Op::Two(EQ64), I32, 0, &[x, y]))
    }
    fn go(&mut self, to: At, side: u8, old: At, state: State) {
        self.log.push(to);
        self.ways[to].push(Way {
            from: self.cur,
            side,
            old,
            state,
        });
    }
    fn finish(&mut self, b: At) {
        let old = self.old;
        match old.blocks[b].term {
            Term::None | Term::Stop => self.g.blocks[self.cur].term = Term::Stop,
            Term::Return(v) => {
                let v = self.st.facts.find(self.map[v as usize]);
                self.g.blocks[self.cur].term = Term::Return(v);
            }
            Term::Jump(to) => {
                let state = std::mem::take(&mut self.st);
                self.go(to, 2, b, state);
            }
            Term::If(c, yes, no) => {
                let c = self.st.facts.find(self.map[c as usize]);
                let (mut c, mut yes, mut no) = (c, yes, no);
                while self.g.node(c).op == Op::One(0x45) {
                    c = self.st.facts.find(self.g.args(c)[0]);
                    (yes, no) = (no, yes);
                }
                if let Some(k) = self.g.constant(c) {
                    let state = std::mem::take(&mut self.st);
                    return self.go(if k as u32 != 0 { yes } else { no }, 2, b, state);
                }
                self.g.blocks[self.cur].term = Term::If(c, LATER, LATER);
                for (side, to, truth) in [(0, yes, true), (1, no, false)] {
                    // What an exit does needs no knowledge.
                    let before = if old.blocks[to].exit {
                        State::default()
                    } else {
                        self.st.clone()
                    };
                    let kept = std::mem::replace(&mut self.st, before);
                    if !old.blocks[to].exit {
                        self.learn(c, truth);
                    }
                    let state = std::mem::replace(&mut self.st, kept);
                    self.go(to, side, b, state);
                }
                self.st = State::default();
            }
        }
    }
    /// The floating value with these arguments, a new one if need be.
    pub(super) fn float(&mut self, op: Op, ty: u8, imm: u64, args: &[Id]) -> Id {
        let mut key = (op, ty, imm, [NONE; 3]);
        key.3[..args.len()].copy_from_slice(args);
        let v = match self.cse.get(&key) {
            Some(&v) => v,
            None => {
                let v = self.g.add(op, ty, imm, args);
                self.cse.insert(key, v);
                self.made.push(key);
                v
            }
        };
        self.st.facts.find(v)
    }
}
impl Weak {
    /// What still can be assumed of the state before the loop.
    fn apply(&self, start: &State) -> State {
        let mut s = start.clone();
        if self.rounds > 24 {
            s.memory.clear();
            s.flags.clear();
            return s;
        }
        s.memory.retain(|k, _| !self.memory.contains(k));
        for (o, list) in &mut s.flags {
            list.retain_mut(|(v, bits)| match self.flags.get(&(*o, *v)) {
                Some(None) => false,
                Some(Some(more)) => {
                    *bits |= more;
                    true
                }
                None => true,
            });
        }
        s.flags.retain(|_, list| !list.is_empty());
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::F64;

    fn step(g: &mut Graph, op: Op, ty: u8, imm: u64, args: &[Id]) -> Id {
        let v = g.add(op, ty, imm, args);
        g.blocks[0].body.push(v);
        v
    }
    /// Runs the pass over a one-block graph that returns what `body` builds.
    fn run(body: impl FnOnce(&mut Graph) -> Id) -> Graph {
        let mut old = Graph::default();
        old.block();
        let result = body(&mut old);
        old.blocks[0].term = Term::Return(result);
        let order = old.link();
        let shape = Shape::new(&old, order);
        let world = World {
            abs: Default::default(),
            data: 0,
            length: 0,
            area: 0..0,
            globals: Vec::new(),
            call_any: 0,
        };
        walk(&old, &shape, &world)
    }
    fn returned(g: &Graph) -> Id {
        match g.blocks[0].term {
            Term::Return(v) => v,
            other => panic!("expected a return, got {other:?}"),
        }
    }

    #[test]
    fn folds_integer_same_operand_but_not_floats() {
        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            step(g, Op::Two(0x46), I32, 0, &[p, p])
        });
        assert_eq!(g.constant(returned(&g)), Some(1));

        let g = run(|g| {
            let p = g.add(Op::Param, F64, 0, &[]);
            step(g, Op::Two(0x61), I32, 0, &[p, p])
        });
        assert_eq!(g.node(returned(&g)).op, Op::Two(0x61));

        let g = run(|g| {
            let p = g.add(Op::Param, F64, 0, &[]);
            let lt = step(g, Op::Two(0x63), I32, 0, &[p, p]);
            step(g, Op::One(EQZ), I32, 0, &[lt])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::One(EQZ));
        assert_eq!(g.node(g.args(v)[0]).op, Op::Two(0x63));
    }

    #[test]
    fn lowers_zero_tests_and_bool_selects() {
        let g = run(|g| {
            let p = g.add(Op::Param, I64, 0, &[]);
            let z = g.add(Op::Const, I64, 0, &[]);
            step(g, Op::Two(EQ64), I32, 0, &[p, z])
        });
        assert_eq!(g.node(returned(&g)).op, Op::One(EQZ64));

        let g = run(|g| {
            let p = g.add(Op::Param, I64, 0, &[]);
            let z = g.add(Op::Const, I64, 0, &[]);
            step(g, Op::Two(NE64), I32, 0, &[z, p])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::One(EQZ));
        assert_eq!(g.node(g.args(v)[0]).op, Op::One(EQZ64));

        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let z = g.add(Op::Const, I32, 0, &[]);
            step(g, Op::Two(LT_U), I32, 0, &[z, p])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::One(EQZ));
        let inner = g.args(v)[0];
        assert_eq!(g.node(inner).op, Op::One(EQZ));
        assert_eq!(g.node(g.args(inner)[0]).op, Op::Param);

        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let z = g.add(Op::Const, I32, 0, &[]);
            step(g, Op::Two(LE_U), I32, 0, &[p, z])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::One(EQZ));
        assert_eq!(g.node(g.args(v)[0]).op, Op::Param);

        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let q = g.add(Op::Param, I32, 1, &[]);
            let eq = step(g, Op::Two(0x46), I32, 0, &[p, q]);
            let lt = step(g, Op::Two(0x48), I32, 0, &[p, q]);
            let sel = step(g, Op::Select, I32, 0, &[eq, lt, p]);
            let inner = step(g, Op::One(EQZ), I32, 0, &[sel]);
            step(g, Op::One(EQZ), I32, 0, &[inner])
        });
        assert_eq!(g.node(returned(&g)).op, Op::Select);
    }

    #[test]
    fn folds_shifts_rotates_and_select_arms() {
        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let z = g.add(Op::Const, I32, 0, &[]);
            step(g, Op::Two(SHL), I32, 0, &[z, p])
        });
        assert_eq!(g.constant(returned(&g)), Some(0));

        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let k5 = g.add(Op::Const, I32, 5, &[]);
            let k7 = g.add(Op::Const, I32, 7, &[]);
            let inner = step(g, Op::Two(ROTL), I32, 0, &[p, k5]);
            step(g, Op::Two(ROTL), I32, 0, &[inner, k7])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::Two(ROTL));
        assert_eq!(g.constant(g.args(v)[1]), Some(12));

        let g = run(|g| {
            let p = g.add(Op::Param, I64, 0, &[]);
            let z = g.add(Op::Const, I64, 0, &[]);
            step(g, Op::Two(ROTL64), I64, 0, &[p, z])
        });
        assert_eq!(g.node(returned(&g)).op, Op::Param);

        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let one = g.add(Op::Const, I32, 1, &[]);
            let zero = g.add(Op::Const, I32, 0, &[]);
            step(g, Op::Select, I32, 0, &[one, zero, p])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::One(EQZ));
        assert_eq!(g.node(g.args(v)[0]).op, Op::One(EQZ));
    }

    #[test]
    fn folds_boolean_selects_and_products() {
        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let q = g.add(Op::Param, I32, 1, &[]);
            let a = step(g, Op::One(EQZ), I32, 0, &[p]);
            let b = step(g, Op::One(EQZ), I32, 0, &[q]);
            step(g, Op::Two(AND), I32, 0, &[a, b])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::One(EQZ));
        let inner = g.args(v)[0];
        assert_eq!(g.node(inner).op, Op::Two(OR));

        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let q = g.add(Op::Param, I32, 1, &[]);
            let eq = step(g, Op::Two(EQ), I32, 0, &[p, q]);
            let lt = step(g, Op::Two(0x48), I32, 0, &[p, q]);
            let sel = step(g, Op::Select, I32, 0, &[eq, lt, p]);
            let one = g.add(Op::Const, I32, 1, &[]);
            step(g, Op::Two(EQ), I32, 0, &[sel, one])
        });
        assert_eq!(g.node(returned(&g)).op, Op::Select);

        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let k3 = g.add(Op::Const, I32, 3, &[]);
            let k5 = g.add(Op::Const, I32, 5, &[]);
            let m = step(g, Op::Two(MUL), I32, 0, &[p, k3]);
            step(g, Op::Two(MUL), I32, 0, &[m, k5])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::Two(MUL));
        assert_eq!(g.constant(g.args(v)[1]), Some(15));
    }

    #[test]
    fn folds_divisor_one_and_keeps_traps() {
        let g = run(|g| {
            let p = g.add(Op::Param, I64, 0, &[]);
            let k8 = g.add(Op::Const, I64, 8, &[]);
            step(g, Op::Two(0x80), I64, 0, &[p, k8])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::Two(SHR_U64));
        assert_eq!(g.constant(g.args(v)[1]), Some(3));

        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let one = g.add(Op::Const, I32, 1, &[]);
            step(g, Op::Two(0x6D), I32, 0, &[p, one])
        });
        assert_eq!(g.node(returned(&g)).op, Op::Param);

        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let one = g.add(Op::Const, I32, 1, &[]);
            step(g, Op::Two(0x6F), I32, 0, &[p, one])
        });
        assert_eq!(g.constant(returned(&g)), Some(0));

        for (code, divisor) in [(0x6Du8, 0i32), (0x6D, -1), (0x6F, 0)] {
            let g = run(|g| {
                let p = g.add(Op::Param, I32, 0, &[]);
                let d = g.add(Op::Const, I32, u64::from(divisor as u32), &[]);
                step(g, Op::Two(code), I32, 0, &[p, d])
            });
            assert_eq!(g.node(returned(&g)).op, Op::Two(code));
        }
    }

    #[test]
    fn folds_zero_comparisons_of_sub_and_xor() {
        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let q = g.add(Op::Param, I32, 1, &[]);
            let sub = step(g, Op::Two(SUB), I32, 0, &[p, q]);
            step(g, Op::One(EQZ), I32, 0, &[sub])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::Two(EQ));
        let args = g.args(v);
        assert_eq!(g.node(args[0]).op, Op::Param);
        assert_eq!(g.node(args[1]).op, Op::Param);

        let g = run(|g| {
            let p = g.add(Op::Param, I64, 0, &[]);
            let q = g.add(Op::Param, I64, 1, &[]);
            let xor = step(g, Op::Two(XOR64), I64, 0, &[p, q]);
            step(g, Op::One(EQZ64), I32, 0, &[xor])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::Two(EQ64));
        let args = g.args(v);
        assert_eq!(g.node(args[0]).op, Op::Param);
        assert_eq!(g.node(args[1]).op, Op::Param);
    }

    #[test]
    fn folds_constant_offsets_in_equality() {
        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let k5 = g.add(Op::Const, I32, 5, &[]);
            let k12 = g.add(Op::Const, I32, 12, &[]);
            let add = step(g, Op::Two(ADD), I32, 0, &[p, k5]);
            step(g, Op::Two(EQ), I32, 0, &[add, k12])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::Two(EQ));
        let args = g.args(v);
        assert_eq!(g.node(args[0]).op, Op::Param);
        assert_eq!(g.constant(args[1]), Some(7));

        let g = run(|g| {
            let p = g.add(Op::Param, I64, 0, &[]);
            let kff = g.add(Op::Const, I64, 0xFF, &[]);
            let k0f = g.add(Op::Const, I64, 0x0F, &[]);
            let xor = step(g, Op::Two(XOR64), I64, 0, &[p, kff]);
            step(g, Op::Two(NE64), I32, 0, &[xor, k0f])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::Two(NE64));
        let args = g.args(v);
        assert_eq!(g.node(args[0]).op, Op::Param);
        assert_eq!(g.constant(args[1]), Some(0xF0));
    }

    #[test]
    fn folds_boolean_or_de_morgan_only_for_bools() {
        let g = run(|g| {
            let p = g.add(Op::Param, F64, 0, &[]);
            let q = g.add(Op::Param, F64, 1, &[]);
            let lt = step(g, Op::Two(0x63), I32, 0, &[p, q]);
            let gt = step(g, Op::Two(0x64), I32, 0, &[p, q]);
            let a = step(g, Op::One(EQZ), I32, 0, &[lt]);
            let b = step(g, Op::One(EQZ), I32, 0, &[gt]);
            step(g, Op::Two(OR), I32, 0, &[a, b])
        });
        let v = returned(&g);
        assert_eq!(g.node(v).op, Op::One(EQZ));
        let inner = g.args(v)[0];
        assert_eq!(g.node(inner).op, Op::Two(AND));
        let (x, y) = (g.args(inner)[0], g.args(inner)[1]);
        assert_eq!(g.node(x).op, Op::Two(0x63));
        assert_eq!(g.node(y).op, Op::Two(0x64));

        let g = run(|g| {
            let p = g.add(Op::Param, I32, 0, &[]);
            let q = g.add(Op::Param, I32, 1, &[]);
            let a = step(g, Op::One(EQZ), I32, 0, &[p]);
            let b = step(g, Op::One(EQZ), I32, 0, &[q]);
            step(g, Op::Two(OR), I32, 0, &[a, b])
        });
        assert_eq!(g.node(returned(&g)).op, Op::Two(OR));
    }
}
