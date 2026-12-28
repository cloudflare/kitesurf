// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What visit 1 saw: operand types, object maps and call targets per instruction, as text that
//! another visit can use.
use std::fmt::Write as _;

use rustc_hash::FxHashMap;

use super::{code::Arith, engine, key_hash, script_key};
use crate::vm::string_key::string_to_atom;
use crate::compiler::bytecode::*;
use crate::heap::ObjectKind;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::Vm;

pub const T_UNDEF: u16 = 1;
pub const T_NULL: u16 = 2;
pub const T_BOOL: u16 = 4;
pub const T_INT: u16 = 8;
pub const T_F64: u16 = 16;
pub const T_STR: u16 = 32;
pub const T_SYM: u16 = 64;
pub const T_BIG: u16 = 128;
pub const T_OBJ: u16 = 256;
pub const T_EMPTY: u16 = 512;
pub const T_ANY: u16 = 1023;
pub const T_NUM: u16 = T_INT | T_F64;
/// Values the collector must be able to see.
pub const T_GC: u16 = T_STR | T_SYM | T_BIG | T_OBJ;

pub fn type_of(v: Value) -> u16 {
    if v.is_i32() {
        T_INT
    } else if v.is_f64() {
        T_F64
    } else if v.is_undetectable() {
        T_EMPTY // An object that scripts take for `undefined` gets no code of its own.
    } else if v.is_object() {
        T_OBJ
    } else if v.is_string() {
        T_STR
    } else if v.is_undefined() {
        T_UNDEF
    } else if v.is_null() {
        T_NULL
    } else if v.is_bool() {
        T_BOOL
    } else if v.is_symbol() {
        T_SYM
    } else if v.is_bigint() {
        T_BIG
    } else {
        T_EMPTY
    }
}

/// Call target: a bytecode function, a native, or something else.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Target {
    Fn(u32),
    Native(u32),
    Other,
}
impl Target {
    pub fn function(self) -> Option<u32> {
        match self {
            Self::Fn(f) => Some(f),
            _ => None,
        }
    }
}

/// One arithmetic result did not fit an `i32`.
pub const R_OVERFLOW: u8 = 1;
/// The keyed access left the array, or met a hole.
pub const R_OUT: u8 = 2;
/// The property was an accessor, read-only for a write, or on an exotic object.
pub const R_ENGINE: u8 = 4;
/// More than one object was the receiver.
pub const R_OBJECTS: u8 = 8;
/// The accessor came from a prototype.
pub const R_INHERITED: u8 = 16;
/// Compiled code guessed wrong here, and the record now has what it met.
pub const R_FAILED: u8 = 32;
/// It guessed wrong in a way that types cannot express, or again after `R_FAILED`. The engine does
/// this instruction from now on. Records only ever add to each other, so this never goes back.
pub const R_GENERAL: u8 = 64;

#[derive(Clone, Debug, Default)]
pub struct Site {
    pub n: u32,
    pub a: u16,
    pub b: u16,
    pub r: u8,
    /// Shape and header flags of receivers. More than four kinds sets `many`.
    pub maps: Vec<(u32, u32)>,
    pub many: bool,
    pub targets: Vec<Target>,
    /// For `f.call(...)`: what `f` was.
    pub inner: Vec<Target>,
    /// The first receiver, while learning.
    pub first: u32,
}

impl Site {
    /// The site of the same comparison with its operands the other way round.
    pub fn swapped(&self) -> Self {
        Self {
            a: self.b,
            b: self.a,
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FnFeedback {
    pub entries: u32,
    pub weight: u64,
    pub closure: u32,
    pub multi: bool,
    /// Inline slots that Wind gave the last instance this constructed, or zero.
    pub room: u8,
    pub sites: Vec<Site>,
    /// Backedge ranges `(target, instr_pc, extra_iters)` observed via `backward_slow`.
    pub loops: Vec<(u32, u32, u32)>,
    /// Periodic `backward_slow` ticks used to trigger rare re-sampling bursts.
    pub ticks: u32,
}

#[derive(Default)]
pub struct Learned {
    pub fns: Vec<Option<Box<FnFeedback>>>,
}
static mut LEARNED: Option<Learned> = None;
#[allow(static_mut_refs)]
pub fn learned() -> &'static mut Learned {
    unsafe { LEARNED.get_or_insert_with(Learned::default) }
}

/// Remembers up to four shapes. The same shape in cells of several sizes counts once, because Wind
/// gives the first instances of a class more room than later ones. False when there is no room.
fn note_map(maps: &mut Vec<(u32, u32)>, m: (u32, u32)) -> bool {
    if maps.contains(&m) {
        return true;
    }
    let mut shapes: Vec<(u32, u32)> = maps.iter().map(|&m| without_size(m)).collect();
    shapes.dedup();
    shapes.sort_unstable();
    shapes.dedup();
    let known = shapes.contains(&without_size(m)) || shapes.len() < 4;
    if known {
        maps.push(m);
    }
    known
}
/// Records the receiver's `(shape, meta)` map and multi-object flag into `site`.
fn note_receiver_map(vm: &Vm, site: &mut Site, v: Value) {
    let Some(id) = v.as_object() else {
        return;
    };
    if site.first != id.raw() {
        if site.first != 0 {
            site.r |= R_OBJECTS;
        }
        site.first = id.raw();
    }
    if site.many {
        return;
    }
    let h = vm.heap.header(id);
    let flags = match h.kind {
        ObjectKind::Closure | ObjectKind::NativeFn => {
            h.flags & !(crate::heap::FLAG_IS_PROTO | crate::heap::FLAG_INLINE_UPVALS)
        }
        ObjectKind::Array => h.flags & !crate::heap::FLAG_SHARED_ELEMENTS,
        _ => h.flags,
    };
    let m = (
        h.shape.0,
        u32::from(flags) | u32::from(h.kind.as_u8()) << 16 | u32::from(h.inline_cap) << 24,
    );
    site.many |= !note_map(&mut site.maps, m);
}
/// A recorded map without the number of properties that fit in the cell.
pub fn without_size((shape, meta): (u32, u32)) -> (u32, u32) {
    (shape, meta & 0x00FF_FFFF)
}
fn note_target(list: &mut Vec<Target>, t: Target) {
    if !list.contains(&t) && list.len() < 5 {
        list.push(t);
    }
}
pub fn target_of(vm: &Vm, v: Value) -> Target {
    let Some(id) = v.as_object() else {
        return Target::Other;
    };
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::NativeFn => Target::Native(header.aux_u32),
        ObjectKind::Closure => crate::vm::upvalue::closure_chunk(header)
            .map_or(Target::Other, |c| Target::Fn(c.0.get())),
        _ => Target::Other,
    }
}
/// The chunk and encoded bound argument count of a single-layer bound closure.
fn bound_target(vm: &Vm, id: ObjectId) -> Option<(u32, u32)> {
    use crate::builtins::function::{BOUND_CELLS, FLAG_BOUND};
    let header = vm.heap.header(id);
    let data = vm.heap.closures.get_raw(header.payload as u32)?;
    let len = vm.heap.upval_lists.slice(data.upvalues).len();
    if !(BOUND_CELLS..=BOUND_CELLS + 4).contains(&len) {
        return None;
    }
    let target_id = data.env?;
    let target_header = vm.heap.header(target_id);
    if target_header.kind != ObjectKind::Closure || target_header.flags & FLAG_BOUND != 0 {
        return None;
    }
    let chunk = crate::vm::upvalue::closure_chunk(target_header)?;
    Some((chunk.0.get(), (len - BOUND_CELLS) as u32 + 1))
}

impl Vm {
    /// Sees an instruction that the interpreter loop has no code for. Returns null when that is
    /// not because of a mark. Else the loop can run the instruction now, and it is at this address.
    #[cold]
    #[inline(never)]
    pub(crate) fn gale_sees(&mut self, pc: u32, word: u32) -> *const u32 {
        let Some(frame) = self.frames.last().copied() else {
            return core::ptr::null();
        };
        let (chunk, reg_base) = (frame.chunk(), frame.reg_base());
        if word & SHOW_GALE == 0 {
            return core::ptr::null();
        }
        let rearm = if self.gale.counts {
            self.gale_count(chunk, pc);
            true
        } else if self.gale.runs() && !super::rt::keeps_watching() {
            self.gale_looks_away();
            false
        } else if self.gale.runs() {
            let _ = self.gale_record(chunk, pc, word, reg_base as usize);
            true
        } else {
            self.gale_record(chunk, pc, word, reg_base as usize)
        };
        self.gale_lets_run(chunk, pc, rearm)
    }
    /// Re-arms warmed functions for a 1-shot burst once per GC cycle to catch late phases.
    pub(crate) fn gale_sample_gc(&mut self) {
        self.gale.burst_budget = 16;
        let full_burst = self.heap.gc_count().is_multiple_of(2);
        self.gale_rearm_warmed(full_burst, 256);
    }
    /// Re-arms warmed functions for one burst after a constructor settles or overflows its slab.
    pub(crate) fn gale_sample_phase_change(&mut self) {
        self.gale.burst_budget = 16;
        self.gale_rearm_warmed(true, 32);
    }
    fn gale_rearm_warmed(&mut self, full_burst: bool, min_entries: u32) {
        let to_check: Vec<u32> = learned()
            .fns
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                f.as_deref()
                    .filter(|f| f.entries >= min_entries || !f.loops.is_empty())
                    .map(|_| i as u32)
            })
            .collect();
        for cid in to_check {
            let Some(id) = ChunkId::new_checked(cid) else {
                continue;
            };
            let Some(body) = self.chunks.get_mut(id).and_then(|c| c.as_resident_mut()) else {
                continue;
            };
            if full_burst {
                super::mark_chunk_feedback(body, true);
            } else if let Some(word) = body.code.first_mut()
                && decode_op(*word) != Opcode::CompileLazy
            {
                *word |= SHOW_GALE;
            }
        }
    }
    /// Records receiver maps and exotic flags on cold property IC misses after unpatching.
    pub(crate) fn gale_note_ic_miss(
        &mut self,
        chunk: ChunkId,
        pc: u32,
        recv: Value,
        atom: crate::atom::Atom,
        val: Option<Value>,
    ) {
        let Some(f) = learned()
            .fns
            .get_mut(chunk.0.get() as usize)
            .and_then(|f| f.as_deref_mut())
        else {
            return;
        };
        let Some(site) = f.sites.get_mut(pc as usize) else {
            return;
        };
        let op = self
            .chunks
            .get(chunk)
            .and_then(|c| c.as_resident())
            .and_then(|b| b.code.get(pc as usize))
            .map(|&w| decode_op(w));
        site.a |= type_of(recv);
        note_receiver_map(self, site, recv);
        if let Some(v) = val {
            site.b |= type_of(v);
            if op == Some(Opcode::SetPropIc) && engine::needs_engine(self, recv, atom, true) {
                self.note_accessor_miss(site, recv, atom, true);
            }
            return;
        }
        match op {
            Some(Opcode::GetPropIc)
                if recv.is_object() && engine::needs_engine(self, recv, atom, false) =>
            {
                self.note_accessor_miss(site, recv, atom, false);
            }
            Some(Opcode::CallMethodIc) => {
                if let Some(callee) = engine::peek_property(self, recv, atom) {
                    note_target(&mut site.targets, target_of(self, callee));
                } else {
                    if engine::needs_engine(self, recv, atom, false) {
                        self.note_accessor_miss(site, recv, atom, false);
                    }
                    note_target(&mut site.targets, Target::Other);
                }
            }
            _ => {}
        }
    }
    fn note_accessor_miss(
        &self,
        site: &mut Site,
        recv: Value,
        atom: crate::atom::Atom,
        write: bool,
    ) {
        let Some(id) = recv.as_object() else {
            site.r |= R_ENGINE;
            return;
        };
        site.r |= if engine::has_own_plain(self, id, atom) {
            R_ENGINE
        } else {
            R_ENGINE | R_INHERITED
        };
        let acc = if write {
            engine::setter_of(self, id, atom)
        } else {
            engine::getter_of(self, id, atom)
        };
        note_target(
            &mut site.targets,
            acc.map_or(Target::Other, |g| target_of(self, g)),
        );
    }
    /// Attributes unprofiled loop iterations from `backward_slow` and periodically re-samples.
    pub(crate) fn gale_sample_loop(
        &mut self,
        chunk: ChunkId,
        target: u32,
        instr_pc: u32,
        elapsed: u32,
    ) {
        let index = chunk.0.get() as usize;
        let Some(f) = learned().fns.get_mut(index).and_then(|f| f.as_deref_mut()) else {
            return;
        };
        if let Some(entry) = f
            .loops
            .iter_mut()
            .find(|(s, e, _)| *s == target && *e == instr_pc)
        {
            entry.2 = entry.2.saturating_add(elapsed);
        } else if f.loops.len() < 16 {
            f.loops.push((target, instr_pc, elapsed));
        }
        f.ticks = f.ticks.wrapping_add(1);
        self.gale.global_ticks = self.gale.global_ticks.wrapping_add(1);
        if self.gale.global_ticks.is_multiple_of(8) {
            self.gale.burst_budget = 16;
            self.gale_rearm_warmed(true, 64);
        } else if (f.ticks <= 5 || f.ticks.is_multiple_of(4))
            && let Some(body) = self.chunks.get_mut(chunk).and_then(|c| c.as_resident_mut())
        {
            self.gale.burst_budget = 16;
            super::mark_range_feedback(body, target, instr_pc);
        }
    }
    /// Records what a method call receiver resolved to, and its callback when it takes one.
    fn gale_record_method(
        &self,
        chunk: ChunkId,
        c: usize,
        b: usize,
        recv: Value,
        cb: Value,
        site: &mut Site,
    ) {
        let atom = self
            .chunks
            .get(chunk)
            .and_then(|k| k.as_resident())
            .and_then(|body| body.ic_atom(c));
        let callee = atom.and_then(|atom| engine::peek_property(self, recv, atom));
        if let Some(callee) = callee {
            let t = target_of(self, callee);
            note_target(&mut site.targets, t);
            if matches!(t, Target::Native(_)) {
                // Higher-order Array loops take the callback as `args[0]`; record it,
                // because the receiver itself always has no target.
                let callback = b >= 1
                    && recv.as_object().is_some_and(|id| {
                        let h = self.heap.header(id);
                        h.kind == ObjectKind::Array && h.shape == ShapeId::DENSE_ARRAY
                    })
                    && atom.is_some_and(|atom| {
                        matches!(
                            self.atoms.resolve(atom),
                            Some(
                                "map"
                                    | "filter"
                                    | "forEach"
                                    | "some"
                                    | "every"
                                    | "find"
                                    | "findIndex"
                                    | "reduce"
                            )
                        )
                    });
                let inner = if callback { cb } else { recv };
                note_target(&mut site.inner, target_of(self, inner));
            }
        } else {
            if let Some(atom) = atom
                && engine::needs_engine(self, recv, atom, false)
            {
                site.r |= R_ENGINE;
                let at = if recv.is_string() {
                    self.intrinsics.string_proto
                } else {
                    recv.as_object()
                };
                if let Some(id) = at
                    && let Some(g) = engine::getter_of(self, id, atom)
                {
                    if recv.is_string() || !engine::has_own_plain(self, id, atom) {
                        site.r |= R_INHERITED;
                    }
                    note_target(&mut site.inner, target_of(self, g));
                }
            }
            note_target(&mut site.targets, Target::Other);
        }
    }
    pub(super) fn gale_record(&mut self, chunk: ChunkId, pc: u32, word: u32, base: usize) -> bool {
        let hot = !self.gale.runs(); // What runs after a fallback says nothing about that.
        let index = chunk.0.get() as usize;
        let all = &mut learned().fns;
        if all.len() <= index {
            all.resize_with(index + 64, || None);
        }
        if all[index].is_none() {
            let len = self
                .chunks
                .get(chunk)
                .and_then(|c| c.as_resident())
                .map_or(0, |b| b.code.len());
            all[index] = Some(Box::new(FnFeedback {
                sites: vec![Site::default(); len],
                ..FnFeedback::default()
            }));
        }
        let Some(f) = all[index].as_deref_mut() else {
            return true;
        };
        if hot && f.weight == 0 {
            self.chunks.hold(chunk);
        }
        f.weight += u64::from(hot);
        let mut became_multi = false;
        if pc == 0 {
            f.entries += 1;
            if let Some(frame) = self.frames.last() {
                let id = frame.closure().raw();
                let was_multi = f.multi;
                f.multi |= f.closure != 0 && f.closure != id;
                became_multi = !was_multi && f.multi;
                f.closure = id;
                if frame.has_flag(crate::vm::FRAME_IS_CONSTRUCT)
                    && let Some(instance) = self.regs.get(base).and_then(|this| this.as_object())
                {
                    f.room = self.heap.header(instance).inline_cap;
                }
            }
        }
        let keep_entry = pc == 0 && f.entries < 256;
        let Some(site) = f.sites.get_mut(pc as usize) else {
            return true;
        };
        site.n = site.n.saturating_add(1);
        let op = decode_op(word);
        let backward_jmp = op == Opcode::Jmp && (word as i32 >> 8) < 0;
        let zero_feedback = !backward_jmp
            && matches!(
                op,
                Opcode::Mov
                    | Opcode::LoadConst
                    | Opcode::LoadSmi
                    | Opcode::LoadPrim
                    | Opcode::LoadPrims
                    | Opcode::Jmp
                    | Opcode::SetGlobalSlot
                    | Opcode::KeepArguments
                    | Opcode::GetUpval
                    | Opcode::SetUpval
                    | Opcode::NewObject
                    | Opcode::Invalid
                    | Opcode::CompileLazy
            );
        if zero_feedback {
            return keep_entry;
        }
        let snap = (
            site.a,
            site.b,
            site.r,
            site.maps.len(),
            site.many,
            site.targets.len(),
            site.inner.len(),
        );
        let reg = |r: usize| self.regs.get(base + r).copied().unwrap_or(Value::UNDEFINED);
        let (a, b, c) = (
            usize::from(decode_a(word)),
            usize::from(decode_b(word)),
            usize::from(decode_c(word)),
        );
        let map = |site: &mut Site, v: Value| note_receiver_map(self, site, v);
        let pair = |site: &mut Site, l: Value, r: Value| {
            site.a |= type_of(l);
            site.b |= type_of(r);
        };
        let arith = |site: &mut Site, op: Arith, l: Value, r: Value| {
            site.a |= type_of(l);
            site.b |= type_of(r);
            if let (Some(x), Some(y)) = (l.as_i32(), r.as_i32()) {
                let (x, y) = (i64::from(x), i64::from(y));
                let full = match op {
                    Arith::Add => x + y,
                    Arith::Sub => x - y,
                    Arith::Mul => x * y,
                    Arith::Div | Arith::Mod => 0,
                };
                if i32::try_from(full).is_err()
                    || (op == Arith::Mul && full == 0 && (x < 0 || y < 0))
                {
                    site.r |= R_OVERFLOW;
                }
            }
        };
        let imm = |v: i32| Value::from_i32(v);
        // Above the integers, the result of `>>>` is a double.
        let unsigned = |site: &mut Site, l: Value, by: Value| {
            let bits = |v: Value| v.as_f64().map_or(0, crate::builtins::number_ops::to_int32);
            if (bits(l) as u32) >> (bits(by) & 31) > i32::MAX as u32 {
                site.r |= R_OVERFLOW;
            }
        };
        let known = site.targets.len() + site.inner.len();
        let mut burst_callee: Option<u32> = None;
        match op {
            Opcode::GetPropIc => {
                site.a |= type_of(reg(b));
                map(site, reg(b));
                let atom = self
                    .chunks
                    .get(chunk)
                    .and_then(|k| k.as_resident())
                    .and_then(|body| body.ic_atom(c));
                if let (Some(id), Some(atom)) = (reg(b).as_object(), atom)
                    && engine::needs_engine(self, reg(b), atom, false)
                {
                    site.r |= if engine::has_own_plain(self, id, atom) {
                        R_ENGINE
                    } else {
                        R_ENGINE | R_INHERITED
                    };
                    let getter = engine::getter_of(self, id, atom);
                    note_target(
                        &mut site.targets,
                        getter.map_or(Target::Other, |g| target_of(self, g)),
                    );
                }
            }
            Opcode::SetPropIc | Opcode::DefinePropIc => {
                map(site, reg(a));
                let atom = self
                    .chunks
                    .get(chunk)
                    .and_then(|k| k.as_resident())
                    .and_then(|body| body.ic_atom(c));
                if op == Opcode::SetPropIc
                    && let Some(atom) = atom
                    && engine::needs_engine(self, reg(a), atom, true)
                {
                    let recv = reg(a);
                    if let Some(id) = recv.as_object() {
                        site.r |= if engine::has_own_plain(self, id, atom) {
                            R_ENGINE
                        } else {
                            R_ENGINE | R_INHERITED
                        };
                        let setter = engine::setter_of(self, id, atom);
                        note_target(
                            &mut site.targets,
                            setter.map_or(Target::Other, |s| target_of(self, s)),
                        );
                    } else {
                        site.r |= R_ENGINE;
                    }
                }
                site.a |= type_of(reg(a));
                site.b |= type_of(reg(b));
            }
            Opcode::GetElem
            | Opcode::GetElemRef
            | Opcode::SetElem
            | Opcode::GetElemAt
            | Opcode::SetElemAt => {
                let (obj, mut key) = if matches!(op, Opcode::SetElem | Opcode::SetElemAt) {
                    (reg(a), reg(b))
                } else {
                    (reg(b), reg(c))
                };
                if matches!(op, Opcode::GetElemAt | Opcode::SetElemAt)
                    && let Some(at) = key.as_i32().filter(|at| at.unsigned_abs() < 1 << 30)
                    && let Some(index) =
                        ElemIndex::from_word(self.gale_payload(chunk, pc)).index_u32(at)
                {
                    key = Value::from_u32(index);
                }
                pair(site, obj, key);
                map(site, obj);
                if let Some(s) = obj.as_string()
                    && let Some(i) = key.as_i32()
                    && (i < 0 || i as u32 >= self.heap.strings.len(s))
                {
                    site.r |= R_OUT;
                }
                if let Some(id) = obj.as_object() {
                    let h = self.heap.header(id);
                    if h.kind == ObjectKind::TypedArray {
                        if let Some(view) = self.heap.typed_arrays.get_raw(h.payload as u32)
                            && view.kind <= crate::realm::TYPED_FLOAT64
                        {
                            note_target(
                                &mut site.targets,
                                Target::Native(10 + u32::from(view.kind)),
                            );
                            if let Some(i) = key.as_i32()
                                && (i < 0 || i as u32 >= view.length)
                            {
                                site.r |= R_OUT;
                            }
                        } else {
                            note_target(&mut site.targets, Target::Native(9));
                            site.r |= R_OUT;
                        }
                    } else {
                        let kind = h.elements.and_then(|e| self.heap.elements.get(e));
                        use crate::heap::ElementsKind as E;
                        let tag = match kind {
                            Some(E::PackedValues(_) | E::InlineValue(_)) => 2,
                            Some(E::PackedI32(_) | E::InlineI32 { .. }) => 0,
                            Some(E::PackedF64(_)) => 1,
                            _ => 9,
                        };
                        note_target(&mut site.targets, Target::Native(tag));
                        if let Some(i) = key.as_i32()
                            && kind
                                .and_then(|k| u32::try_from(i).ok().and_then(|i| k.get(i)))
                                .is_none_or(Value::is_empty)
                        {
                            site.r |= R_OUT;
                        }
                    }
                }
                if let Some(k) = key.as_string()
                    && obj.is_object()
                {
                    let atom = string_to_atom(self, k);
                    if engine::needs_engine(
                        self,
                        obj,
                        atom,
                        matches!(op, Opcode::SetElem | Opcode::SetElemAt),
                    ) {
                        site.r |= R_ENGINE;
                    }
                }
            }
            Opcode::Call | Opcode::Construct => {
                let callee = reg(a);
                let id = callee.as_object();
                let bound = op == Opcode::Call
                    && id.is_some_and(|id| {
                        let header = self.heap.header(id);
                        header.kind == ObjectKind::Closure
                            && header.flags & crate::builtins::function::FLAG_BOUND != 0
                    });
                let target = if bound {
                    Target::Other
                } else {
                    target_of(self, callee)
                };
                if site.n >= 32
                    && let Target::Fn(cid) = target
                {
                    burst_callee = Some(cid);
                }
                note_target(&mut site.targets, target);
                // The function behind `f.call(...)`.
                if op == Opcode::Call
                    && matches!(target, Target::Native(_))
                    && c != usize::from(NO_RECEIVER)
                {
                    note_target(&mut site.inner, target_of(self, reg(a + 1)));
                }
                if bound && let Some(id) = id {
                    match bound_target(self, id) {
                        Some((chunk, enc)) => {
                            note_target(&mut site.inner, Target::Fn(chunk));
                            if site.first == 0 {
                                site.first = enc;
                            } else if site.first != enc {
                                site.first = u32::MAX;
                            }
                        }
                        None => site.first = u32::MAX,
                    }
                }
            }
            Opcode::ApplyArguments => {
                note_target(&mut site.targets, target_of(self, reg(a)));
                note_target(&mut site.inner, target_of(self, reg(a + 1)));
            }
            Opcode::CallMethodIc => {
                let recv = reg(a + 1);
                site.a |= type_of(recv);
                map(site, recv);
                self.gale_record_method(chunk, c, b, recv, reg(a + 2), site);
                if site.n >= 32 {
                    burst_callee = site
                        .targets
                        .iter()
                        .chain(&site.inner)
                        .find_map(|t| t.function());
                }
            }
            Opcode::Add => arith(site, Arith::Add, reg(b), reg(c)),
            Opcode::Sub => arith(site, Arith::Sub, reg(b), reg(c)),
            Opcode::Mul => arith(site, Arith::Mul, reg(b), reg(c)),
            Opcode::Div
            | Opcode::Mod
            | Opcode::Lt
            | Opcode::Le
            | Opcode::StrictEq
            | Opcode::BitAnd
            | Opcode::BitOr
            | Opcode::BitXor
            | Opcode::Shl
            | Opcode::Shr
            | Opcode::AddWrap => pair(site, reg(b), reg(c)),
            Opcode::Ushr => {
                pair(site, reg(b), reg(c));
                unsigned(site, reg(b), reg(c));
            }
            Opcode::UshrImm => {
                site.a |= type_of(reg(b));
                unsigned(site, reg(b), imm(c as i32));
            }
            Opcode::AddIntImm
            | Opcode::UpdateNumeric
            | Opcode::AddIntImmJmp
            | Opcode::UpdateNumericJmp => {
                arith(site, Arith::Add, reg(b), imm(i32::from(decode_imm8(word))))
            }
            Opcode::MulImm => arith(site, Arith::Mul, reg(b), imm(c as i32)),
            Opcode::BitAndImm
            | Opcode::BitOrImm
            | Opcode::BitXorImm
            | Opcode::ShlImm
            | Opcode::ShrImm => site.a |= type_of(reg(b)),
            Opcode::Neg => {
                let v = reg(usize::from(decode_bx(word)));
                site.a |= type_of(v);
                if v.as_i32().is_some_and(|n| n == 0 || n == i32::MIN) {
                    site.a |= T_F64;
                }
            }
            Opcode::Not => site.a |= type_of(reg(usize::from(decode_bx(word)))),
            Opcode::Return => {
                let v = reg(a);
                site.a |= type_of(v);
                if v.is_object() {
                    note_target(&mut site.targets, target_of(self, v));
                }
            }
            Opcode::JmpIfFalse
            | Opcode::JmpIfTrue
            | Opcode::LtJmpFalseImm
            | Opcode::LeJmpFalseImm
            | Opcode::EqJmpFalseImm
            | Opcode::CmpImmJmp
            | Opcode::CmpConstJmp
            | Opcode::Switch
            | Opcode::CmpPrimJmp => site.a |= type_of(reg(a)),
            Opcode::LtJmpFalse
            | Opcode::LeJmpFalse
            | Opcode::EqJmpFalse
            | Opcode::CmpJmp
            | Opcode::StepLtJmp => pair(site, reg(a), reg(b)),
            Opcode::BinaryConst => {
                let body = self.chunks.get(chunk).and_then(|k| k.as_resident());
                let k = body
                    .and_then(|body| {
                        body.consts
                            .get(usize::from(body.code[pc as usize + 1] as u16))
                            .copied()
                    })
                    .unwrap_or(Value::UNDEFINED);
                let (l, r) = if c as u8 & BINARY_CONST_LEFT != 0 {
                    (k, reg(b))
                } else {
                    (reg(b), k)
                };
                let op = BinaryConstOp::from_u8(c as u8 & !BINARY_CONST_LEFT);
                if op == Some(BinaryConstOp::Ushr) {
                    unsigned(site, l, r);
                }
                let op = match op {
                    Some(BinaryConstOp::Add) => Arith::Add,
                    Some(BinaryConstOp::Sub | BinaryConstOp::NumericSub) => Arith::Sub,
                    Some(BinaryConstOp::Mul) => Arith::Mul,
                    Some(
                        BinaryConstOp::Div
                        | BinaryConstOp::Mod
                        | BinaryConstOp::BitAnd
                        | BinaryConstOp::BitOr
                        | BinaryConstOp::BitXor
                        | BinaryConstOp::Shl
                        | BinaryConstOp::Shr
                        | BinaryConstOp::Ushr
                        | BinaryConstOp::StrictEq
                        | BinaryConstOp::Lt
                        | BinaryConstOp::Le
                        | BinaryConstOp::Eq
                        | BinaryConstOp::NotEq
                        | BinaryConstOp::StrictNotEq
                        | BinaryConstOp::Gt
                        | BinaryConstOp::Ge,
                    )
                    | None => Arith::Div, // Any operation that cannot overflow.
                };
                arith(site, op, l, r);
            }
            Opcode::Ext => {
                let body = self.chunks.get(chunk).and_then(|k| k.as_resident());
                let payload = body
                    .and_then(|b| b.code.get(pc as usize + 1).copied())
                    .unwrap_or(0);
                if a == usize::from(ExtOp::GetArgument as u16 as u8) {
                    let at = if payload & engine::ARGUMENT_CONSTANT != 0 {
                        imm((payload & 0xFFFF) as i32)
                    } else {
                        reg((payload & 255) as usize)
                    };
                    site.b |= type_of(at);
                    let given = self
                        .frames
                        .last()
                        .map_or(0, |frame| i32::from(frame.argc()));
                    if at.as_i32().is_some_and(|at| !(0..given).contains(&at)) {
                        site.r |= R_OUT;
                    }
                } else {
                    pair(
                        site,
                        reg((payload & 255) as usize),
                        reg((payload >> 8 & 255) as usize),
                    );
                    if a == usize::from(ExtOp::ForInStart as u16 as u8) {
                        map(site, reg((payload & 255) as usize));
                    }
                    if a == usize::from(ExtOp::In as u16 as u8) {
                        map(site, reg((payload >> 8 & 255) as usize));
                    }
                    if a == usize::from(ExtOp::NewClosure as u16 as u8)
                        && let Some(child) = body
                            .and_then(|b| b.child_chunks().get(payload as usize))
                            .copied()
                    {
                        burst_callee = Some(child.0.get());
                    }
                }
            }
            Opcode::GetGlobalIc => {
                // The value read, before the instruction writes its register.
                let atom = self
                    .chunks
                    .get(chunk)
                    .and_then(|k| k.as_resident())
                    .and_then(|body| body.atoms().get(usize::from(decode_bx(word))).copied());
                let binding = atom.and_then(|atom| self.global_binding(atom));
                if let Some(binding) = binding.filter(|b| b.defined && !b.value.is_empty()) {
                    site.a |= type_of(binding.value);
                } else {
                    site.r |= R_GENERAL;
                }
            }
            Opcode::GetGlobalSlot => {
                let value = self.global_at(decode_bx(word));
                if !value.is_empty() {
                    site.a |= type_of(value);
                } else {
                    site.r |= R_GENERAL;
                }
            }
            Opcode::Mov
            | Opcode::LoadConst
            | Opcode::LoadSmi
            | Opcode::LoadPrim
            | Opcode::LoadPrims
            | Opcode::Jmp
            | Opcode::SetGlobalSlot
            | Opcode::KeepArguments
            | Opcode::GetUpval
            | Opcode::SetUpval
            | Opcode::NewObject
            | Opcode::Invalid
            | Opcode::CompileLazy => {}
        }
        if hot
            && became_multi
            && let Some(body) = self.chunks.get_mut(chunk).and_then(|c| c.as_resident_mut())
        {
            super::mark_chunk_feedback(body, false);
        }
        if hot
            && (self.gale.burst_budget > 0
                || (op == Opcode::Ext && a == usize::from(ExtOp::NewClosure as u16 as u8)))
            && let Some(cid) = burst_callee
            && let Some(id) = ChunkId::new_checked(cid)
            && let Some(body) = self.chunks.get_mut(id).and_then(|c| c.as_resident_mut())
        {
            if op == Opcode::Ext && a == usize::from(ExtOp::NewClosure as u16 as u8) {
                if let Some(word) = body.code.first_mut()
                    && decode_op(*word) != Opcode::CompileLazy
                {
                    *word |= SHOW_GALE;
                }
            } else {
                self.gale.burst_budget -= 1;
                super::mark_chunk_feedback(body, true);
            }
        }
        if site.targets.len() + site.inner.len() > known {
            let new = site.targets.iter().chain(&site.inner);
            for id in new.filter_map(|t| t.function()) {
                self.chunks
                    .hold(ChunkId::new_checked(id).expect("the number of a chunk"));
            }
        }
        let changed = snap
            != (
                site.a,
                site.b,
                site.r,
                site.maps.len(),
                site.many,
                site.targets.len(),
                site.inner.len(),
            );
        if changed {
            return true;
        }
        let limit = match op {
            Opcode::Lt
            | Opcode::Le
            | Opcode::StrictEq
            | Opcode::BitAnd
            | Opcode::BitOr
            | Opcode::BitXor
            | Opcode::Shl
            | Opcode::Shr
            | Opcode::AddWrap
            | Opcode::BitAndImm
            | Opcode::BitOrImm
            | Opcode::BitXorImm
            | Opcode::ShlImm
            | Opcode::ShrImm
            | Opcode::Not
            | Opcode::JmpIfFalse
            | Opcode::JmpIfTrue
            | Opcode::LtJmpFalseImm
            | Opcode::LeJmpFalseImm
            | Opcode::EqJmpFalseImm
            | Opcode::CmpImmJmp
            | Opcode::CmpConstJmp
            | Opcode::Switch
            | Opcode::CmpPrimJmp
            | Opcode::LtJmpFalse
            | Opcode::LeJmpFalse
            | Opcode::EqJmpFalse
            | Opcode::CmpJmp
            | Opcode::StepLtJmp
            | Opcode::GetGlobalIc
            | Opcode::GetGlobalSlot => 16,
            Opcode::GetPropIc | Opcode::SetPropIc | Opcode::DefinePropIc => {
                if site.many {
                    32
                } else {
                    64
                }
            }
            Opcode::GetElem
            | Opcode::GetElemRef
            | Opcode::SetElem
            | Opcode::GetElemAt
            | Opcode::SetElemAt
            | Opcode::Call
            | Opcode::CallMethodIc
            | Opcode::Construct
            | Opcode::ApplyArguments
            | Opcode::Ext => {
                if site.many {
                    32
                } else {
                    128
                }
            }
            _ => 32,
        };
        site.n < limit || keep_entry
    }

    fn gale_payload(&self, chunk: ChunkId, pc: u32) -> u32 {
        let body = self.chunks.get(chunk).and_then(|k| k.as_resident());
        body.and_then(|b| b.code.get(pc as usize + 1).copied())
            .unwrap_or(0)
    }

    /// The profile as text. Shapes are listed by property names, functions by source position and
    /// code hash.
    pub fn gale_profile(&mut self) -> String {
        let mut out = String::from("wind-profile 1\n");
        if self.gale.runs() {
            self.gale_note_failures();
        }
        let mut fns = std::mem::take(&mut learned().fns);
        // A call target that this visit recorded nothing about still needs a name.
        let targets: Vec<u32> = fns
            .iter()
            .flatten()
            .flat_map(|f| &f.sites)
            .flat_map(|s| s.targets.iter().chain(&s.inner))
            .filter_map(|t| t.function())
            .collect();
        for t in targets {
            if let Some(slot) = fns.get_mut(t as usize) {
                slot.get_or_insert_default();
            } else {
                fns.resize_with(t as usize + 1, || None);
                fns[t as usize] = Some(Box::default());
            }
        }
        scale_unpatched_profiles(&mut fns);
        let mut shapes: FxHashMap<u32, usize> = FxHashMap::default();
        let mut lines = Vec::new();
        let mut emit_ids = Vec::new();
        let mut numbers: FxHashMap<u32, usize> = FxHashMap::default();
        for (i, f) in fns.iter().enumerate() {
            if f.is_none() {
                continue;
            }
            let Some(id) = ChunkId::new_checked(i as u32) else {
                continue;
            };
            let Some(entry) = self.chunks.get(id) else {
                continue;
            };
            if entry.is_freed() || engine::place_of(self, id).is_none() {
                continue;
            }
            let n = numbers.len();
            numbers.insert(i as u32, n);
            emit_ids.push(i);
        }
        let mut body_text = String::new();
        let mut scripts: FxHashMap<*const u8, u64> = FxHashMap::default();
        for i in emit_ids {
            let Some(f) = fns[i].as_mut() else { continue };
            let Some(id) = ChunkId::new_checked(i as u32) else {
                continue;
            };
            let (Some(entry), Some((start, end))) =
                (self.chunks.get(id), engine::place_of(self, id))
            else {
                continue;
            };
            // The place has to do for a function that has no bytecode yet.
            let hash = if engine::is_stub(self, id) {
                0
            } else if let Some(body) = entry.as_resident() {
                key_hash(body, &self.atoms, &self.heap.strings)
            } else {
                0
            };
            let script = self.chunk_script_source(id).map_or(0, |text| {
                let ptr = std::sync::Arc::as_ptr(&text) as *const u8;
                *scripts.entry(ptr).or_insert_with(|| script_key(&text))
            });
            let name_atom = match &entry.storage {
                crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) => self
                    .lazy_store
                    .entry(*lazy_id)
                    .map_or(crate::Atom::INVALID, |e| e.name()),
                _ => entry.name(),
            };
            let name = self
                .atoms
                .resolve(name_atom)
                .unwrap_or("")
                .replace(char::is_whitespace, "_");
            let _ = writeln!(
                body_text,
                "F {} {} {hash:x} {script:x} {} {} {} {} {}",
                start,
                end,
                f.entries,
                f.weight,
                u8::from(f.multi),
                f.room,
                if name.is_empty() { "-" } else { &name }
            );
            for (pc, s) in f.sites.iter().enumerate() {
                if s.n == 0 && s.r == 0 {
                    continue;
                }
                let _ = write!(body_text, "{pc} {} {} {} {}", s.n, s.a, s.b, s.r);
                if s.many {
                    body_text.push_str(" m*");
                }
                for &(shape, meta) in &s.maps {
                    let next = shapes.len();
                    let named = match ShapeId(shape) {
                        id if id.is_dynamic() => {
                            *shapes.entry(shape).or_insert_with(|| {
                                lines.push(self.shape_line(id));
                                next
                            }) + 6
                        }
                        _ => shape as usize,
                    };
                    let _ = write!(body_text, " m{named}:{meta:x}");
                }
                let tagged =
                    |tag, list: &[Target]| list.iter().map(|&t| (tag, t)).collect::<Vec<_>>();
                for (tag, t) in [tagged('t', &s.targets), tagged('i', &s.inner)].concat() {
                    let _ = match (t, t.function().and_then(|c| numbers.get(&c))) {
                        (Target::Native(n), _) => write!(body_text, " {tag}n{n}"),
                        (_, Some(n)) => write!(body_text, " {tag}f{n}"),
                        _ => write!(body_text, " {tag}x"),
                    };
                }
                if s.first != 0 && s.targets.contains(&Target::Other) {
                    let _ = write!(body_text, " b{}", s.first);
                }
                body_text.push('\n');
            }
        }
        for line in lines {
            let _ = writeln!(out, "S {line}");
        }
        out.push_str(&body_text);
        out
    }

    /// Root shape and properties in order, or `?` when a key has no name that another visit could
    /// look up.
    pub(super) fn shape_line(&self, shape: ShapeId) -> String {
        let mut props = Vec::new();
        let mut at = shape;
        while at.is_dynamic() {
            let Some(s) = self.heap.shapes.shape(at) else {
                return "?".into();
            };
            let atom = s.last_atom();
            let Some(name) = engine::shared_name(self, atom) else {
                return "?".into();
            };
            props.push(format!("{}={}", escape(&name), s.last_slot().flags.0));
            at = s.parent().unwrap_or(ShapeId::EMPTY);
        }
        props.reverse();
        format!("{} {}", at.0, props.join(" "))
    }
}

/// Attributes loop iterations and propagates counts along the learned call graph.
fn scale_unpatched_profiles(fns: &mut [Option<Box<FnFeedback>>]) {
    for slot in fns.iter_mut() {
        let Some(f) = slot.as_deref_mut() else {
            continue;
        };
        attribute_loops(f);
        scale_entries(f);
    }
    let mut scaled = vec![false; fns.len()];
    for _ in 0..4 {
        propagate_callers(fns, &mut scaled);
    }
}

fn attribute_loops(f: &mut FnFeedback) {
    for &(start, end, extra) in &f.loops {
        let hi = (end as usize).min(f.sites.len().saturating_sub(1));
        let lo = (start as usize).min(hi);
        let Some(range) = f.sites.get_mut(lo..=hi) else {
            continue;
        };
        let mut added_sites = 0u64;
        for s in range.iter_mut().filter(|s| s.n > 0) {
            // Cold feedback sites (< 16 hits) never unpatched, so their `n` is already exact.
            let unpatched_zero = s.n == 1
                && s.a == 0
                && s.b == 0
                && s.r == 0
                && s.maps.is_empty()
                && s.targets.is_empty()
                && s.inner.is_empty();
            if unpatched_zero || s.n >= 16 {
                s.n = s.n.saturating_add(extra);
                added_sites += 1;
            }
        }
        f.weight = f
            .weight
            .saturating_add(u64::from(extra).saturating_mul(added_sites));
    }
}

fn scale_entries(f: &mut FnFeedback) {
    if f.entries <= 16 {
        return;
    }
    // Restore sites that unpatched early (zero-feedback at 1, simple ops at 16, arith/many at 32)
    // onto the same `f.entries` scale as `pc == 0` and 256-limit map/call sites.
    let len = f.sites.len();
    for (pc, s) in f.sites.iter_mut().enumerate().skip(1) {
        if s.n == 0 || loop_covers(&f.loops, len, pc) {
            continue;
        }
        let unpatched_zero = s.n == 1
            && s.a == 0
            && s.b == 0
            && s.r == 0
            && s.maps.is_empty()
            && s.targets.is_empty()
            && s.inner.is_empty();
        if unpatched_zero || s.n >= 16 {
            s.n = s.n.max(f.entries);
        }
    }
    let sum: u64 = f.sites.iter().map(|s| u64::from(s.n)).sum();
    f.weight = f.weight.max(sum);
}

fn propagate_callers(fns: &mut [Option<Box<FnFeedback>>], scaled: &mut [bool]) {
    let mut incoming = vec![0u64; fns.len()];
    for (caller, slot) in fns.iter().enumerate() {
        let Some(f) = slot.as_deref() else {
            continue;
        };
        for s in &f.sites {
            add_site_incoming(s, caller, &mut incoming);
        }
    }
    for (fid, slot) in fns.iter_mut().enumerate() {
        if scaled[fid] {
            continue;
        }
        let Some(f) = slot.as_deref_mut() else {
            continue;
        };
        // Functions with `entries < 256` kept `pc == 0` armed, so their entry count is exact.
        let inc = incoming[fid].min(u64::from(u32::MAX)) as u32;
        if f.entries < 256 || inc <= f.entries {
            continue;
        }
        scale_to_incoming(f, inc);
        scaled[fid] = true;
    }
}

fn add_site_incoming(s: &Site, caller: usize, incoming: &mut [u64]) {
    if s.n == 0 {
        return;
    }
    let callees = site_callees(s, caller);
    if callees.is_empty() {
        return;
    }
    let share = u64::from(s.n) / callees.len() as u64;
    for cid in callees {
        if let Some(total) = incoming.get_mut(cid as usize) {
            *total = total.saturating_add(share);
        }
    }
}

/// Distinct function targets of a site, from `targets`, else `inner`; ignores recursion.
fn site_callees(s: &Site, caller: usize) -> Vec<u32> {
    let list: &[Target] = if s.targets.iter().any(|t| t.function().is_some()) {
        &s.targets
    } else {
        &s.inner
    };
    let mut callees = Vec::new();
    for cid in list.iter().filter_map(|t| t.function()) {
        if cid as usize != caller && !callees.contains(&cid) {
            callees.push(cid);
        }
    }
    callees
}

fn scale_to_incoming(f: &mut FnFeedback, inc: u32) {
    let scale = f64::from(inc) / f64::from(f.entries);
    f.entries = inc;
    let len = f.sites.len();
    for (pc, s) in f.sites.iter_mut().enumerate() {
        if s.n > 0 && !loop_covers(&f.loops, len, pc) {
            s.n = scaled_count(s.n, scale);
        }
    }
    f.weight = f.weight.max(f.sites.iter().map(|s| u64::from(s.n)).sum());
}

fn loop_covers(loops: &[(u32, u32, u32)], sites_len: usize, pc: usize) -> bool {
    loops.iter().any(|&(start, end, _)| {
        let hi = (end as usize).min(sites_len.saturating_sub(1));
        let lo = (start as usize).min(hi);
        (lo..=hi).contains(&pc)
    })
}

fn scaled_count(n: u32, scale: f64) -> u32 {
    ((f64::from(n) * scale).round() as u64).min(u64::from(u32::MAX)) as u32
}

/// How much of the bytecode belongs to functions that a learning visit entered.
pub fn coverage(vm: &Vm) -> String {
    let [mut all, mut entered] = [(0usize, 0usize); 2];
    for raw in 1..=vm.chunks.len() as u32 {
        let Some(body) = ChunkId::new_checked(raw)
            .and_then(|id| vm.chunks.get(id))
            .and_then(|c| c.as_resident())
        else {
            continue;
        };
        all = (all.0 + 1, all.1 + body.code.len());
        let fns = &learned().fns;
        if fns.get(raw as usize).is_some_and(|f| f.is_some()) {
            entered = (entered.0 + 1, entered.1 + body.code.len());
        }
    }
    format!(
        "entered {} of {} functions, {} of {} words of bytecode",
        entered.0, all.0, entered.1, all.1
    )
}

fn escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            if c.is_whitespace() || c == '%' || c == '=' {
                format!("%{:x};", c as u32).chars().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find(';') else { break };
        out.extend(
            u32::from_str_radix(&rest[i + 1..i + j], 16)
                .ok()
                .and_then(char::from_u32),
        );
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out
}

// ---- reading it back ----
#[derive(Clone, Debug)]
pub struct ShapePath {
    pub root: u32,
    pub props: Vec<(String, PropertyFlags)>,
}
#[derive(Clone, Debug, Default)]
pub struct FnProfile {
    pub start: u32,
    pub end: u32,
    pub hash: u64,
    /// The scripts it was seen in, see `script_key`.
    pub scripts: Vec<u64>,
    pub entries: u32,
    pub weight: u64,
    pub multi: bool,
    pub room: u8,
    pub name: String,
    pub sites: FxHashMap<u32, Site>,
}
impl FnProfile {
    /// Whether it made instances, but not enough to find out their size.
    pub fn made_few(&self) -> bool {
        self.room > 0 && self.entries < engine::LARGE_INSTANCES
    }
}
#[derive(Default)]
pub struct Profile {
    /// `None` for shapes that cannot be named.
    pub shapes: Vec<Option<ShapePath>>,
    pub fns: Vec<FnProfile>,
    /// How many recordings this comes from.
    pub visits: u32,
}
impl Profile {
    /// Reads one profile, or several one after the other, which it combines.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split("wind-profile 1\n").filter(|p| !p.is_empty());
        let mut out = Self::parse_one(parts.next()?)?;
        out.visits = 1;
        for part in parts {
            out.visits += 1;
            out.absorb(Self::parse_one(part)?);
        }
        Some(out)
    }
    fn absorb(&mut self, other: Self) {
        let shapes = self.shapes.len() as u32;
        self.shapes.extend(other.shapes);
        let at: Vec<u32> = other
            .fns
            .iter()
            .map(|f| {
                let known = self.fns.iter().position(|g| {
                    let same = g.scripts.iter().any(|s| *s != 0 && f.scripts.contains(s));
                    (g.start, g.end) == (f.start, f.end)
                        && (g.hash == f.hash || (same && (g.hash == 0 || f.hash == 0)))
                });
                known.unwrap_or_else(|| {
                    self.fns.push(FnProfile {
                        sites: FxHashMap::default(),
                        entries: 0,
                        weight: 0,
                        ..f.clone()
                    });
                    self.fns.len() - 1
                }) as u32
            })
            .collect();
        // The same shape has a number in each part, so receivers are compared by what the numbers
        // mean.
        let meaning = |s: &Self, m: (u32, u32)| {
            (
                if m.0 < 6 {
                    None
                } else {
                    s.shapes[m.0 as usize - 6]
                        .as_ref()
                        .map(|p| format!("{p:?}"))
                },
                if m.0 < 6 { m.0 } else { 0 },
                m.1,
            )
        };
        for (f, &n) in other.fns.into_iter().zip(&at) {
            for (pc, mut s) in f.sites {
                for m in s.maps.iter_mut().filter(|m| m.0 >= 6) {
                    m.0 += shapes;
                }
                for t in s.targets.iter_mut().chain(&mut s.inner) {
                    if let Target::Fn(k) = t {
                        *k = at[*k as usize];
                    }
                }
                let have = self.fns[n as usize]
                    .sites
                    .get(&pc)
                    .cloned()
                    .unwrap_or_default();
                let mut sum = Site {
                    n: have.n.saturating_add(s.n),
                    a: have.a | s.a,
                    b: have.b | s.b,
                    r: have.r | s.r,
                    many: have.many | s.many,
                    ..have
                };
                for m in s.maps {
                    if sum
                        .maps
                        .iter()
                        .any(|&k| meaning(self, k) == meaning(self, m))
                    {
                        continue;
                    }
                    sum.many |= !note_map(&mut sum.maps, m);
                }
                for (list, more) in [(&mut sum.targets, s.targets), (&mut sum.inner, s.inner)] {
                    more.into_iter().for_each(|t| note_target(list, t));
                }
                if s.first != 0 {
                    sum.first = if sum.first == 0 || sum.first == s.first {
                        s.first
                    } else {
                        u32::MAX
                    };
                }
                self.fns[n as usize].sites.insert(pc, sum);
            }
            let g = &mut self.fns[n as usize];
            g.hash = g.hash.max(f.hash * u64::from(g.hash == 0));
            for script in f.scripts {
                if !g.scripts.contains(&script) {
                    g.scripts.push(script);
                }
            }
            g.entries += f.entries;
            g.weight += f.weight;
            g.multi |= f.multi;
            g.room = f.room.max(g.room);
        }
    }
    fn parse_one(text: &str) -> Option<Self> {
        let mut out = Self::default();
        for line in text.lines() {
            let mut w = line.split(' ').filter(|s| !s.is_empty());
            match w.next()? {
                "S" => {
                    let root = w.next()?;
                    out.shapes.push((root != "?").then(|| {
                        ShapePath {
                            root: root.parse().unwrap_or(0),
                            props: w
                                .filter_map(|p| p.rsplit_once('='))
                                .map(|(n, f)| (unescape(n), PropertyFlags(f.parse().unwrap_or(0))))
                                .collect(),
                        }
                    }));
                }
                "F" => {
                    let v: Vec<&str> = w.collect();
                    out.fns.push(FnProfile {
                        start: v[0].parse().ok()?,
                        end: v[1].parse().ok()?,
                        hash: u64::from_str_radix(v[2], 16).ok()?,
                        scripts: vec![u64::from_str_radix(v[3], 16).ok()?],
                        entries: v[4].parse().ok()?,
                        weight: v[5].parse().ok()?,
                        multi: v[6] == "1",
                        room: v[7].parse().ok()?,
                        name: v[8].to_owned(),
                        sites: FxHashMap::default(),
                    });
                }
                pc => {
                    let mut s = Site {
                        n: w.next()?.parse().ok()?,
                        a: w.next()?.parse().ok()?,
                        b: w.next()?.parse().ok()?,
                        r: w.next()?.parse().ok()?,
                        ..Site::default()
                    };
                    for item in w {
                        let (tag, rest) = item.split_at(1);
                        let target = |rest: &str| match rest.split_at(1) {
                            ("f", n) => Target::Fn(n.parse().unwrap_or(0)),
                            ("n", n) => Target::Native(n.parse().unwrap_or(0)),
                            _ => Target::Other,
                        };
                        match tag {
                            "m" if rest == "*" => s.many = true,
                            "m" => {
                                let (shape, meta) = rest.split_once(':')?;
                                s.maps.push((
                                    shape.parse().ok()?,
                                    u32::from_str_radix(meta, 16).ok()?,
                                ));
                            }
                            "t" => s.targets.push(target(rest)),
                            "b" => s.first = rest.parse().unwrap_or(u32::MAX),
                            _ => s.inner.push(target(rest)),
                        }
                    }
                    out.fns.last_mut()?.sites.insert(pc.parse().ok()?, s);
                }
            }
        }
        Some(out)
    }
}

impl ChunkId {
    pub fn new_checked(raw: u32) -> Option<Self> {
        core::num::NonZeroU32::new(raw).map(ChunkId)
    }
}
#[allow(dead_code)]
fn _id(_: ObjectId) {}
