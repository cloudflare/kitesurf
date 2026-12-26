// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls that stay in the interpreter loop. Each looks the callee up once and hands the loop
//! what it found, because a short function costs less than finding its parts again.

use crate::builtins::function::{FLAG_BOUND, FLAG_BOUND_ARGS};
use crate::compiler::bytecode::Entry;
use crate::heap::{ElementsKind, FLAG_CTOR, FLAG_INLINE_UPVALS, ObjectKind};
use crate::value::{ChunkId, ElementsId, ObjectId, ShapeId, Value};

use super::super::Vm;
use super::super::dispatch_cold::Resume;
use super::super::frame::{CallFrame, FRAME_IS_ASYNC};
use super::super::slot::slot_dispatch;
use super::leave::PackedResume;
use super::start::{Place, Target, closure_parts, find, push, push_bound_args, target_cached};
use super::CallSite;

pub(crate) enum FastCall {
    Pushed(Resume),
    Other(u32),
}

#[inline(always)]
fn try_forward_method(
    vm: &mut Vm,
    callee: ObjectId,
    receiver: Value,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> Option<Resume> {
    let is_call = Some(callee) == vm.intrinsics.function_call;
    if !is_call && Some(callee) != vm.intrinsics.function_apply {
        return None;
    }
    let recv_id = receiver.as_object()?;
    let &[payload, word] = vm.heap.cells.get(recv_id.raw() as usize + 1)?;
    if (word >> 16) & 0xFF != ObjectKind::Closure as u64
        || (word as u16) & (FLAG_CTOR | FLAG_BOUND) != 0
    {
        return None;
    }
    let marks = u64::from((word as u16) & FLAG_INLINE_UPVALS) << 16;
    let site = u64::from(a) | (u64::from(argc) << 8) | marks | (u64::from(resume_pc) << 32);
    if is_call {
        push_fn_call_fast(vm, recv_id.raw(), payload, site).into_option()
    } else {
        push_apply_fast(vm, recv_id.raw(), payload, site).into_option()
    }
}

/// Pushes a plain JS closure frame when the callee needs no cold state, and tells the loop where
/// to continue. `FastCall::Other` leaves everything as it was.
#[inline(always)]
pub(crate) fn push_closure_fast<const METHOD: bool>(
    vm: &mut Vm,
    callee: Value,
    receiver: Value,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> FastCall {
    let Some(callee) = callee.as_object() else {
        return FastCall::Other(0);
    };
    let Some(&[payload, word]) = vm.heap.cells.get(callee.raw() as usize + 1) else {
        return FastCall::Other(0);
    };
    let kind = (word >> 16) & 0xFF;
    if kind != ObjectKind::Closure as u64 {
        if kind != ObjectKind::NativeFn as u64 {
            return FastCall::Other(0);
        }
        let shortcut = (payload >> 32) as u32;
        if METHOD
            && shortcut == super::native::Shortcut::FORWARD.0
            && let Some(resume) = try_forward_method(vm, callee, receiver, a, argc, resume_pc)
        {
            return FastCall::Pushed(resume);
        }
        return FastCall::Other(shortcut);
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return FastCall::Other(0);
    };
    if depth >= caller.call_depth(limit) {
        return FastCall::Other(0);
    }
    let caller_base = caller.reg_base() as usize;
    let index = payload as u32;
    let Some(chunk) = core::num::NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new) else {
        return FastCall::Other(0);
    };
    let marks = word as u16;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        if marks & FLAG_CTOR != 0 {
            return FastCall::Other(0);
        }
        let resumed = if marks & FLAG_BOUND_ARGS != 0 {
            push_bound_args(vm, index, caller_base, a, argc, resume_pc)
        } else {
            push_bound_fast(vm, index, caller_base, a, argc, resume_pc)
        };
        return match resumed.into_option() {
            Some(resume) => FastCall::Pushed(resume),
            None => FastCall::Other(0),
        };
    }
    let Some(target) = target_cached(vm, callee, index, chunk, marks) else {
        return FastCall::Other(0);
    };
    let site = CallSite {
        caller_base,
        a,
        argc,
        instr_pc: 0,
        resume_pc,
    };
    let Some(frame) = push_target::<true>(vm, &target, site) else {
        return FastCall::Other(0);
    };
    FastCall::Pushed(Resume::at_code(vm, &frame, target.code))
}

slot_dispatch! {
    fn push_fn_call_fast -> (
        push_fn_call_fast_slot,
        push_fn_call_fast_slow,
        push_fn_call_fast_body
    )(vm: &mut Vm, target_raw: u32, payload: u64, site: u64) -> PackedResume
}

#[inline(never)]
fn shift_call_args(vm: &mut Vm, base: usize, argc: u8, this: Value) {
    let count = usize::from(argc - 1);
    if count == 2 {
        vm.regs[base + 1] = vm.regs[base + 2];
        vm.regs[base + 2] = vm.regs[base + 3];
    } else if count == 3 {
        vm.regs[base + 1] = vm.regs[base + 2];
        vm.regs[base + 2] = vm.regs[base + 3];
        vm.regs[base + 3] = vm.regs[base + 4];
    } else {
        vm.regs
            .copy_within(base + 2..base + 1 + usize::from(argc), base + 1);
    }
    vm.regs[base] = this;
}

#[inline(always)]
fn push_fn_call_fast_body(vm: &mut Vm, target_raw: u32, payload: u64, site: u64) -> PackedResume {
    let a = site as u8;
    let argc = (site >> 8) as u8;
    let resume_pc = (site >> 32) as u32;
    let Some(id) = ObjectId::from_raw(target_raw) else {
        return PackedResume::NONE;
    };
    let Some(chunk) = core::num::NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new) else {
        return PackedResume::NONE;
    };
    let (limit, depth) = (vm.heap.call_limit(), vm.frames.len());
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let caller_base = caller.reg_base() as usize;
    let base = caller_base + usize::from(a) + 1;
    let (this, arg0) = match argc {
        0 => (Value::UNDEFINED, Value::UNDEFINED),
        1 => {
            let Some(&this) = vm.regs.get(base + 1) else {
                return PackedResume::NONE;
            };
            (this, Value::UNDEFINED)
        }
        2 => {
            let Some(&[this, arg0]) = vm.regs.get(base + 1..base + 3) else {
                return PackedResume::NONE;
            };
            (this, arg0)
        }
        3..=8 => {
            if base + 1 + usize::from(argc) > vm.regs.len() {
                return PackedResume::NONE;
            }
            (vm.regs[base + 1], Value::UNDEFINED)
        }
        _ => return PackedResume::NONE,
    };
    let Some(target) = target_cached(vm, id, payload as u32, chunk, (site >> 16) as u16) else {
        return PackedResume::NONE;
    };
    let Some(this) = bound_this(vm, target.entry, this) else {
        return PackedResume::NONE;
    };
    match argc {
        0 | 1 => {
            if let Some(slot) = vm.regs.get_mut(base) {
                *slot = this;
            }
        }
        2 => {
            if let Some(dst) = vm.regs.get_mut(base..base + 2) {
                dst[0] = this;
                dst[1] = arg0;
            }
        }
        _ => shift_call_args(vm, base, argc, this),
    }
    if let Some(caller) = vm.frames.get_mut(depth - 1) {
        let len = super::super::slot::active_upvals_len();
        caller.set_pc_with_upvals_len(resume_pc, len);
    }
    const ASYNC_SHIFT: u32 = Entry::ASYNC_SYNC.trailing_zeros() - FRAME_IS_ASYNC.trailing_zeros();
    let flags = ((target.entry.raw() >> ASYNC_SHIFT) as u16) & FRAME_IS_ASYNC;
    let place = Place {
        ret_dst: u16::from(a),
        flags,
        ..Place::new(base, usize::from(argc.saturating_sub(1)))
    };
    let frame = push(vm, &target, place);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[inline(always)]
pub(super) fn resolve_bound_callee(
    vm: &mut Vm,
    target_id: ObjectId,
    this: Value,
) -> Option<(Target, Value)> {
    let (target_index, chunk, marks) = closure_parts(vm, target_id)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = target_cached(vm, target_id, target_index, chunk, marks)?;
    if target.entry.has(Entry::ASYNC_SYNC) {
        return None;
    }
    let this = bound_this(vm, target.entry, this)?;
    Some((target, this))
}

/// Enters a bound plain closure with no bound arguments without leaving `run_u32`.
/// Callers dispatch `FLAG_BOUND_ARGS` straight to `push_bound_args`, keeping this frame tiny.
#[inline(never)]
fn push_bound_fast(
    vm: &mut Vm,
    index: u32,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> PackedResume {
    let Some(data) = vm.heap.closures.get_raw(index).copied() else {
        return PackedResume::NONE;
    };
    let Some(target_id) = data.env else {
        return PackedResume::NONE;
    };
    let this = match data.home {
        Some(object) => Value::from_object(object),
        None => {
            let upvals = vm.heap.upval_lists.slice_small(data.upvalues);
            let Some(&cell) = upvals.get(1) else {
                return PackedResume::NONE;
            };
            let Some(upval) = vm.heap.upvalues.get_raw(cell.raw()) else {
                return PackedResume::NONE;
            };
            upval.value()
        }
    };
    let Some((target, this)) = resolve_bound_callee(vm, target_id, this) else {
        return PackedResume::NONE;
    };
    let base = caller_base + usize::from(a) + 1;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    let place = Place {
        ret_dst: u16::from(a),
        ..Place::new(base, usize::from(argc))
    };
    let frame = push(vm, &target, place);
    vm.regs[base] = this;
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[inline(always)]
fn bound_this(vm: &Vm, entry: Entry, this: Value) -> Option<Value> {
    if !entry.has(Entry::CONVERTS_THIS) || this.is_object() {
        return Some(this);
    }
    if this.is_nullish() {
        vm.global_object.map(Value::from_object)
    } else {
        None
    }
}

const MAX_APPLY_ARGS: usize = 8;

#[derive(Clone, Copy)]
pub(super) enum ApplyArgs {
    Zero,
    One(Value),
    Two(Value, Value),
    Three(Value, Value, Value),
    More(ElementsId, usize),
}

impl ApplyArgs {
    #[inline(always)]
    pub(super) const fn len(self) -> usize {
        match self {
            Self::Zero => 0,
            Self::One(_) => 1,
            Self::Two(_, _) => 2,
            Self::Three(..) => 3,
            Self::More(_, count) => count,
        }
    }
}

/// Enters a plain closure through `Function.prototype.call` for 3..=8 arguments in place.
/// Returns `bool` without building `Resume` because `call_known` re-enters `run_u32` via `Caught`.
#[inline(never)]
pub(super) fn push_call_more(
    vm: &mut Vm,
    limit: usize,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> bool {
    if argc < 3
        || usize::from(argc) > MAX_APPLY_ARGS
        || vm.frames.len() >= vm.top_frame().map_or(0, |f| f.call_depth(limit))
    {
        return false;
    }
    let window = caller_base + usize::from(a);
    let end = window + 2 + usize::from(argc);
    if end > vm.regs.len() {
        return false;
    }
    let Some(target_id) = vm.regs[window + 1].as_object() else {
        return false;
    };
    let Some((target_index, chunk, marks)) = closure_parts(vm, target_id) else {
        return false;
    };
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return false;
    }
    let Some(target) = target_cached(vm, target_id, target_index, chunk, marks) else {
        return false;
    };
    if target.entry.has(Entry::ASYNC_SYNC) {
        return false;
    }
    let Some(this) = bound_this(vm, target.entry, vm.regs[window + 2]) else {
        return false;
    };
    let count = usize::from(argc - 1);
    if count == 2 {
        vm.regs[window + 2] = vm.regs[window + 3];
        vm.regs[window + 3] = vm.regs[window + 4];
    } else if count == 3 {
        vm.regs[window + 2] = vm.regs[window + 3];
        vm.regs[window + 3] = vm.regs[window + 4];
        vm.regs[window + 4] = vm.regs[window + 5];
    } else {
        vm.regs.copy_within(window + 3..end, window + 2);
    }
    vm.regs[window + 1] = this;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    let place = Place {
        ret_dst: u16::from(a),
        ..Place::new(window + 1, count)
    };
    push(vm, &target, place);
    true
}

slot_dispatch! {
    fn push_apply_fast -> (
        push_apply_fast_slot,
        push_apply_fast_slow,
        push_apply_fast_body
    )(vm: &mut Vm, target_raw: u32, payload: u64, site: u64) -> PackedResume
}

#[inline(always)]
fn push_apply_fast_body(vm: &mut Vm, target_raw: u32, payload: u64, site: u64) -> PackedResume {
    let a = site as u8;
    let argc = (site >> 8) as u8;
    let resume_pc = (site >> 32) as u32;
    let Some(id) = ObjectId::from_raw(target_raw) else {
        return PackedResume::NONE;
    };
    let Some(chunk) = core::num::NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new) else {
        return PackedResume::NONE;
    };
    let (limit, depth) = (vm.heap.call_limit(), vm.frames.len());
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let caller_base = caller.reg_base() as usize;
    let base = caller_base + usize::from(a) + 1;
    let (this, list) = match argc {
        0 => (Value::UNDEFINED, Value::UNDEFINED),
        1 => {
            let Some(&this) = vm.regs.get(base + 1) else {
                return PackedResume::NONE;
            };
            (this, Value::UNDEFINED)
        }
        _ => {
            let Some(&[this, list]) = vm.regs.get(base + 1..base + 3) else {
                return PackedResume::NONE;
            };
            (this, list)
        }
    };
    let Some(target) = target_cached(vm, id, payload as u32, chunk, (site >> 16) as u16) else {
        return PackedResume::NONE;
    };
    if target.entry.has(Entry::ASYNC_SYNC) {
        return PackedResume::NONE;
    }
    let Some(this) = bound_this(vm, target.entry, this) else {
        return PackedResume::NONE;
    };
    let args = if list.is_nullish() {
        ApplyArgs::Zero
    } else {
        let Some(args) = read_apply_args(vm, list) else {
            return PackedResume::NONE;
        };
        args
    };
    let count = args.len();
    if let Some(caller) = vm.frames.get_mut(depth - 1) {
        let len = super::super::slot::active_upvals_len();
        caller.set_pc_with_upvals_len(resume_pc, len);
    }
    let place = Place {
        ret_dst: u16::from(a),
        ..Place::new(base, count)
    };
    let frame = push(vm, &target, place);
    vm.regs[base] = this;
    write_apply_args(vm, base + 1, args);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[inline(always)]
pub(super) fn read_apply_args(vm: &Vm, list: Value) -> Option<ApplyArgs> {
    let id = list.as_object()?;
    let (word0, word1, word3) = vm.heap.array_header_words(id)?;
    if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 || word0 as u32 != ShapeId::DENSE_ARRAY.0
    {
        return None;
    }
    let Some(elements) = ElementsId::from_raw(word1 as u32) else {
        return Some(ApplyArgs::Zero);
    };
    match vm.heap.elements.get(elements)? {
        ElementsKind::Empty => Some(ApplyArgs::Zero),
        ElementsKind::PackedI32(items) => match items.as_slice() {
            [] => Some(ApplyArgs::Zero),
            &[a] => Some(ApplyArgs::One(Value::from_i32(a))),
            &[a, b] => Some(ApplyArgs::Two(Value::from_i32(a), Value::from_i32(b))),
            &[a, b, c] => Some(ApplyArgs::Three(
                Value::from_i32(a),
                Value::from_i32(b),
                Value::from_i32(c),
            )),
            _ if items.len() <= MAX_APPLY_ARGS => Some(ApplyArgs::More(elements, items.len())),
            _ => None,
        },
        ElementsKind::PackedF64(items) => match items.as_slice() {
            [] => Some(ApplyArgs::Zero),
            &[a] => Some(ApplyArgs::One(Value::from_f64(a))),
            &[a, b] => Some(ApplyArgs::Two(Value::from_f64(a), Value::from_f64(b))),
            &[a, b, c] => Some(ApplyArgs::Three(
                Value::from_f64(a),
                Value::from_f64(b),
                Value::from_f64(c),
            )),
            _ if items.len() <= MAX_APPLY_ARGS => Some(ApplyArgs::More(elements, items.len())),
            _ => None,
        },
        ElementsKind::PackedValues(items) => match items.as_slice() {
            [] => Some(ApplyArgs::Zero),
            &[a] if !a.is_empty() => Some(ApplyArgs::One(a)),
            &[a, b] if !a.is_empty() && !b.is_empty() => Some(ApplyArgs::Two(a, b)),
            &[a, b, c] if !a.is_empty() && !b.is_empty() && !c.is_empty() => {
                Some(ApplyArgs::Three(a, b, c))
            }
            _ if items.len() <= MAX_APPLY_ARGS && !items.iter().any(|v| v.is_empty()) => {
                Some(ApplyArgs::More(elements, items.len()))
            }
            _ => None,
        },
        ElementsKind::InlineI32 { len, data } => {
            let items = ElementsKind::inline_i32_slice(*len, data);
            match items {
                [] => Some(ApplyArgs::Zero),
                &[a] => Some(ApplyArgs::One(Value::from_i32(a))),
                &[a, b] => Some(ApplyArgs::Two(Value::from_i32(a), Value::from_i32(b))),
                &[a, b, c] => Some(ApplyArgs::Three(
                    Value::from_i32(a),
                    Value::from_i32(b),
                    Value::from_i32(c),
                )),
                _ => Some(ApplyArgs::More(elements, items.len())),
            }
        }
        ElementsKind::InlineValue(value) => Some(ApplyArgs::One(*value)),
        ElementsKind::Sparse(_) => None,
    }
}

#[inline(always)]
pub(super) fn write_apply_args(vm: &mut Vm, first: usize, args: ApplyArgs) {
    match args {
        ApplyArgs::Zero => {}
        ApplyArgs::One(v0) => vm.regs[first] = v0,
        ApplyArgs::Two(v0, v1) => {
            vm.regs[first] = v0;
            vm.regs[first + 1] = v1;
        }
        ApplyArgs::Three(v0, v1, v2) => {
            if let Some(dst) = vm.regs.get_mut(first..first + 3) {
                dst[0] = v0;
                dst[1] = v1;
                dst[2] = v2;
            }
        }
        ApplyArgs::More(elements, count) => copy_apply_more(vm, elements, first, count),
    }
}

/// Copies 3..=8 validated dense elements after `push` has sized the callee frame.
/// Kept out of line so 0..=2 argument `apply` calls stay branch-light.
#[inline(never)]
fn copy_apply_more(vm: &mut Vm, elements: ElementsId, first: usize, count: usize) {
    let Some(kind) = vm.heap.elements.get(elements) else {
        return;
    };
    let Some(slots) = vm.regs.get_mut(first..first + count) else {
        return;
    };
    match kind {
        ElementsKind::PackedI32(items) => {
            for (slot, &item) in slots.iter_mut().zip(items.iter()) {
                *slot = Value::from_i32(item);
            }
        }
        ElementsKind::PackedF64(items) => {
            for (slot, &item) in slots.iter_mut().zip(items.iter()) {
                *slot = Value::from_f64(item);
            }
        }
        ElementsKind::PackedValues(items) => {
            for (slot, &item) in slots.iter_mut().zip(items.iter()) {
                *slot = item;
            }
        }
        ElementsKind::InlineI32 { len, data } => {
            for (slot, &item) in slots
                .iter_mut()
                .zip(ElementsKind::inline_i32_slice(*len, data))
            {
                *slot = Value::from_i32(item);
            }
        }
        ElementsKind::InlineValue(item) => {
            if let Some(slot) = slots.first_mut() {
                *slot = *item;
            }
        }
        ElementsKind::Empty | ElementsKind::Sparse(_) => {}
    }
}

/// The same for callers outside the loop. `limit` is `Heap::call_limit` in the loop, and the real
/// maximum after a safe point, which the loop may have left the call to.
#[inline(always)]
pub(crate) fn push_call(
    vm: &mut Vm,
    limit: usize,
    callee: ObjectId,
    site: CallSite,
) -> Option<CallFrame> {
    if vm.frames.len() >= vm.top_frame()?.call_depth(limit) {
        return None;
    }
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = target_cached(vm, callee, index, chunk, marks)
        .or_else(|| find(vm, callee, index, chunk, marks, super::start::CALL_WAYS))?;
    push_target::<false>(vm, &target, site)
}

#[inline(always)]
fn push_target<const ACTIVE: bool>(
    vm: &mut Vm,
    target: &Target,
    site: CallSite,
) -> Option<CallFrame> {
    let base = site.caller_base + usize::from(site.a) + 1;
    if target.entry.has(Entry::CONVERTS_THIS) {
        let this = vm.regs.get_mut(base)?;
        if this.is_nullish() {
            *this = Value::from_object(vm.global_object?);
        } else if !this.is_object() {
            return None;
        }
    }
    if let Some(caller) = vm.frames.last_mut() {
        if ACTIVE {
            let len = super::super::slot::active_upvals_len();
            caller.set_pc_with_upvals_len(site.resume_pc, len);
        } else {
            caller.set_pc(site.resume_pc);
        }
    }
    const ASYNC_SHIFT: u32 = Entry::ASYNC_SYNC.trailing_zeros() - FRAME_IS_ASYNC.trailing_zeros();
    let flags = ((target.entry.raw() >> ASYNC_SHIFT) as u16) & FRAME_IS_ASYNC;
    let place = Place {
        ret_dst: u16::from(site.a),
        flags,
        ..Place::new(base, usize::from(site.argc))
    };
    Some(push(vm, target, place))
}

#[inline(always)]
pub(super) fn push_known(
    vm: &mut Vm,
    limit: usize,
    callee: ObjectId,
    index: u32,
    chunk: ChunkId,
    marks: u16,
    site: CallSite,
) -> Option<CallFrame> {
    if vm.frames.len() >= vm.top_frame()?.call_depth(limit) {
        return None;
    }
    let target = target_cached(vm, callee, index, chunk, marks)
        .or_else(|| find(vm, callee, index, chunk, marks, super::start::CALL_WAYS))?;
    push_target::<false>(vm, &target, site)
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    fn check(cases: &[(&str, &str)]) {
        for (source, expected) in cases {
            let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
            assert_eq!(actual, *expected, "{source}");
        }
    }

    #[test]
    fn a_call_without_a_receiver_passes_undefined() {
        check(&[(
            "const strict = function () { 'use strict'; return String(this) };
             function sloppy() { return this === globalThis }
             function* gen() { 'use strict'; yield String(this) }
             const bound = strict.bind('b');
             const proxy = new Proxy(strict, { apply: (f, self) => 'proxy' + self });
             const names = [];
             for (const f of [class {}, 5, undefined]) try { f() } catch (e) { names.push(e.name) }
             const seen = [];
             for (let i = 0; i < 3; i++) seen.push([strict(), strict(strict(1, 2), 3), sloppy(), gen().next().value, bound(), proxy()].join());
             seen[2] + names.join('+')",
            "undefined,undefined,true,undefined,b,proxyundefinedTypeError+TypeError+TypeError",
        )]);
    }

    #[test]
    fn a_primitive_receiver_is_wrapped_for_sloppy_functions_only() {
        check(&[(
            "Object.defineProperty(String.prototype, 'sloppy', { value() { return typeof this } });
             Object.defineProperty(String.prototype, 'strict', { value() { 'use strict'; return typeof this } });
             let r; for (let i = 0; i < 3; i++) r = ['a'.sloppy(), 'a'.strict()].join(); r",
            "object,string",
        )]);
    }

    /// What `new` reads from a function is remembered for all functions with the same
    /// properties, which says nothing about the value of `prototype`.
    #[test]
    fn instances_follow_the_current_prototype() {
        check(&[(
            "function A() {} function B() {} const make = (F) => new F;
             for (let i = 0; i < 3; i++) { make(A); make(B) }
             const own = [make(A) instanceof A, make(B) instanceof B, make(A) instanceof B];
             const old = make(A); A.prototype = { tag: 1 }; B.prototype = 5;
             const plain = Object.getPrototypeOf(make(B)) === Object.prototype;
             class C { constructor() { this.c = 1 } } const arrow = () => 0; let error;
             for (const f of [arrow, arrow, Math.max, { m() {} }.m]) try { make(f); error = 'none' } catch (e) { error = e.name }
             [...own, make(A).tag, old.tag, plain, make(C).c, make(C) instanceof C, error].map(String).join()",
            "true,true,false,1,undefined,true,1,true,TypeError",
        )]);
    }

    /// Wrapping a receiver and creating an instance both allocate. The arguments must be
    /// somewhere the collector looks at that time, although they are about to move.
    #[test]
    fn functions_with_many_locals_keep_their_arguments_alive() {
        let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
        let source = format!(
            "String.prototype.both = function (a, b) {{ return typeof this + this + a.v + b.v }};
             function P(a, b) {{ this.sum = a.v + b.v }}
             function wide() {{ let {}; const text = 'x'.both({{ v: 1 }}, {{ v: 2 }});
                 return text + new P({{ v: 3 }}, {{ v: 4 }}).sum + new P(...[{{ v: v298 }}, {{ v: 1 }}]).sum + v299 }}
             let r; for (let i = 0; i < 3; i++) r = wide(); r",
            list.join(", ")
        );
        check(&[(&source, "objectx127299299")]);
    }

    #[test]
    fn functions_with_many_locals_can_call_and_be_called() {
        let names: Vec<String> = (0..300).map(|n| format!("v{n}")).collect();
        let list = names.join(",");
        let source = format!(
            "function id(a, b) {{ let c; return [a, b, c].map(String).join('') }}
             function wide(x) {{ let {list}; {} = x; const r = id(x); return r + id(1, v299) + v299 + String(v7) }}
             let r; for (let i = 0; i < 3; i++) r = wide(i); r",
            names[299]
        );
        check(&[(&source, "2undefinedundefined12undefined2undefined")]);
    }

    #[test]
    fn bound_fast_path_and_bailouts() {
        check(&[(
            "(() => {
                const box = { v: 10 };
                function sloppy(a, b) {
                    const self = this === globalThis ? 'g' : this === box ? 'box'
                        : typeof this + ':' + this;
                    return [self, a, b].map(String).join();
                }
                const strict = function (a, b) {
                    'use strict';
                    return [this === box ? 'box' : String(this), a, b].map(String).join();
                };
                const arrow = (function () { return (a) => this.v + a }).call(box);
                let cap = 7;
                const withCap = (function (a) { return this.v + cap + a }).bind(box);
                const fObj = sloppy.bind(box);
                const fNull = sloppy.bind(null);
                const fUndef = sloppy.bind(undefined);
                const fPrim = sloppy.bind('s');
                const fWrap = (function () { return this }).bind('x');
                const sObj = strict.bind(box);
                const sNull = strict.bind(null);
                const sPrim = strict.bind(5);
                const aBound = arrow.bind({ v: 99 });
                const withArg = sloppy.bind(box, 1);
                const chained = strict.bind('first').bind('second');
                const holder = { v: 99, m: fObj };
                const detachedCall = Function.prototype.call;
                function Ctor(x) { this.x = x }
                const BoundCtor = Ctor.bind({ x: 99 });
                class K {}
                const boundK = K.bind({});
                const boundGen = (function* (a) { yield this.v + a }).bind(box);
                const boundAsync = (async function (a) { return a }).bind(box);
                const boundMax = Math.max.bind(null);
                const boundProxy = new Proxy(strict, {}).bind('p');
                const rec = function (n) { return rec(n + 1) }.bind({});
                let out;
                for (let i = 0; i < 3; i++) {
                    let kErr = 'none';
                    try { boundK() } catch (e) { kErr = e.name }
                    let dErr = 'none';
                    try { detachedCall(strict, 'd', 7) } catch (e) { dErr = e.name }
                    const inst = new BoundCtor(8);
                    out = [
                        fObj(),
                        fObj(2, 3),
                        fNull(1),
                        fUndef(1),
                        fPrim(1),
                        String(fWrap() !== fWrap()),
                        sObj(4),
                        sNull(4),
                        sPrim(4),
                        String(aBound(5)),
                        String(withCap(3)),
                        withArg(2),
                        chained(4),
                        fObj.call({ v: 99 }, 5),
                        holder.m(6),
                        dErr,
                        String(inst instanceof Ctor) + ':' + inst.x,
                        kErr,
                        String(boundGen(2).next().value),
                        typeof boundAsync(1).then,
                        String(boundMax(3, 9, 4)),
                        boundProxy(1),
                    ].join('|');
                }
                let rErr = 'none';
                try { rec(0) } catch (e) { rErr = e.name }
                return out + '|' + rErr;
            })()",
            "box,undefined,undefined|box,2,3|g,1,undefined|g,1,undefined|object:s,1,undefined\
            |true|box,4,undefined|null,4,undefined|5,4,undefined|15|20|box,1,2\
            |first,4,undefined|box,5,undefined|box,6,undefined|TypeError|true:8\
            |TypeError|12|function|9|p,1,undefined|RangeError",
        )]);
    }

    #[test]
    fn bound_fast_path_wide_caller_lazy_and_eviction() {
        let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
        let wide = format!(
            "(() => {{
                const f = (function (a) {{ return this.base + a }}).bind({{ base: 10 }});
                function wide() {{
                    let {};
                    let r = 0;
                    for (let i = 0; i < 3; i++) r = f(v299);
                    return [r, v298, v299].join();
                }}
                return wide();
            }})()",
            list.join(", ")
        );
        check(&[(&wide, "309,298,299")]);

        let mut lazy = crate::Engine::new().expect("lazy");
        lazy.realm_mut().vm.enable_lazy_compilation_forced();
        assert_eq!(
            lazy.eval_script(
                "function add(a) { return this.base + a }
                 const f = add.bind({ base: 4 });
                 f(1) + f(2)",
            )
            .expect("lazy bound"),
            "11"
        );

        let mut engine = crate::Engine::new().expect("engine");
        let before_runs = crate::counters::total(crate::counters::Event::NestedRun);
        let before_slow = crate::counters::total(crate::counters::Event::SlowCall);
        let sum = engine
            .eval_script(
                "function inc(a) { return this.base + a }
                 var f = inc.bind({ base: 1 });
                 let s = 0;
                 for (let i = 0; i < 40; i++) s += f(i);
                 s",
            )
            .expect("bound loop");
        assert_eq!(sum, "820");
        assert_eq!(
            crate::counters::total(crate::counters::Event::NestedRun) - before_runs,
            1
        );
        assert_eq!(
            crate::counters::total(crate::counters::Event::SlowCall) - before_slow,
            0
        );
        engine.realm_mut().vm.chunks.note_eviction();
        assert_eq!(engine.eval_script("f(5)").expect("after eviction"), "6");
    }

    #[test]
    fn bound_fast_path_with_bound_args() {
        check(&[(
            "(() => {
                const box = { v: 100 };
                function sloppy(a, b, c) {
                    const self = this === globalThis ? 'g' : this === box ? 'box'
                        : typeof this + ':' + this;
                    return [self, a, b, c, arguments.length].map(String).join();
                }
                const strict = function (a, b, c) {
                    'use strict';
                    return [this === box ? 'box' : String(this), a, b, c, arguments.length]
                        .map(String).join();
                };
                const b1Obj = sloppy.bind(box, 1);
                const b1Null = sloppy.bind(null, 1);
                const b1Prim = sloppy.bind('p', 1);
                const s1Null = strict.bind(null, 1);
                const s1Prim = strict.bind(5, 1);
                const b2Obj = sloppy.bind(box, 1, 2);
                const s2Undef = strict.bind(undefined, 1, 2);
                const b3Obj = sloppy.bind(box, 1, 2, 3);
                let out;
                for (let i = 0; i < 4; i++) {
                    out = [
                        b1Obj(), b1Obj(2), b1Obj(2, 3), b1Obj(2, 3, 4),
                        b1Null(2), b1Prim(2), s1Null(2), s1Prim(2),
                        b2Obj(), b2Obj(3), b2Obj(3, 4), s2Undef(3), b3Obj(4),
                    ].join('|');
                }
                function sum(a, b, c) { return this.v + a + b + c }
                const s1 = sum.bind(box, 10);
                const s2 = sum.bind(box, 10, 20);
                function* gen() { for (let k = 1; k <= 4; k++) yield k; }
                let parked = 0;
                for (const x of gen()) parked += s1(x, 1) + s2(x);
                return out + '|' + parked;
            })()",
            "box,1,undefined,undefined,1|box,1,2,undefined,2|box,1,2,3,3\
            |box,1,2,3,4|g,1,2,undefined,2|object:p,1,2,undefined,2\
            |null,1,2,undefined,2|5,1,2,undefined,2|box,1,2,undefined,2\
            |box,1,2,3,3|box,1,2,3,4|undefined,1,2,3,3|box,1,2,3,4|984",
        )]);

        let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
        let wide = format!(
            "(() => {{ const b1 = (function (a, b) {{ return a + b }}).bind(null, 15); \
             const b2 = (function (a, b, c) {{ return a + b + c }}).bind(null, 1, 20); \
             function wide() {{ let {}; let r = ''; \
             for (let i = 0; i < 3; i++) r = [b1(v299), b2(v299)].join(); \
             return [r, v298, v299].join(); }} return wide(); }})()",
            list.join(", ")
        );
        check(&[(&wide, "314,320,298,299")]);

        let mut engine = crate::Engine::new().expect("engine");
        let before_runs = crate::counters::total(crate::counters::Event::NestedRun);
        let before_slow = crate::counters::total(crate::counters::Event::SlowCall);
        let sum = engine
            .eval_script(
                "function add(a, b, c) { return this.base + a + b + c } \
                 var f1 = add.bind({ base: 1 }, 2); \
                 var f2 = add.bind({ base: 1 }, 2, 3); \
                 let s = 0; for (let i = 0; i < 40; i++) s += f1(i, 1) + f2(i); s",
            )
            .expect("bound args loop");
        assert_eq!(sum, "1960");
        let runs = crate::counters::total(crate::counters::Event::NestedRun) - before_runs;
        let slow = crate::counters::total(crate::counters::Event::SlowCall) - before_slow;
        assert_eq!(runs, 1);
        assert_eq!(slow, 0);
        engine.realm_mut().vm.chunks.note_eviction();
        assert_eq!(
            engine
                .eval_script("f1(5, 1) + f2(5)")
                .expect("after eviction"),
            "20"
        );
    }

    #[test]
    fn apply_fast_path_and_bailouts() {
        check(&[(
            "(() => {
                const box = { v: 10 };
                function sloppy(a, b) {
                    const self = this === globalThis ? 'g' : this === box ? 'box'
                        : typeof this + ':' + this;
                    return [self, a, b, arguments.length].map(String).join();
                }
                const strict = function (a, b) {
                    'use strict';
                    return [this === box ? 'box' : String(this), a, b, arguments.length]
                        .map(String).join();
                };
                function sumAll() {
                    let total = this.v;
                    for (let j = 0; j < arguments.length; j++) total += arguments[j];
                    return total + ':' + arguments.length;
                }
                function joinAll() {
                    return Array.prototype.join.call(arguments, '-') + ':' + arguments.length;
                }
                const arrow = (function () { return (a) => this.v + a }).call(box);
                let cap = 7;
                const withCap = function (a) { return this.v + cap + a };
                const empty = [];
                const i1 = [7];
                const i2 = [2, 3];
                const f1 = [1.5];
                const f2 = [1.5, 2.5];
                const v1 = ['a'];
                const v2 = ['a', 'b'];
                const i3 = [1, 2, 3];
                const f3 = [1.5, 2.5, 3.5];
                const v3 = ['x', 'y', 'z'];
                const i8 = [1, 2, 3, 4, 5, 6, 7, 8];
                const i9 = [1, 2, 3, 4, 5, 6, 7, 8, 9];
                const hole1 = Array(1);
                const hole2 = [1, ,];
                const hole3 = [1, , 3];
                const getterArr = [1];
                Object.defineProperty(getterArr, '0', { get() { return 42 } });
                const arrayLike = { length: 2, 0: 4, 1: 5 };
                const typed = new Int32Array([8, 9]);
                const proxyArr = new Proxy([6, 7], {});
                function argsForward() { return strict.apply(box, arguments) }
                const bound = strict.bind('b');
                class K {}
                function* gen(a) { yield this.v + a }
                async function asyncFn(a) { return a }
                const proxyFn = new Proxy(strict, {});
                const recArg = [1];
                const rec = function (n) { return rec.apply(null, recArg) };
                let out;
                Array.prototype[0] = 10;
                Array.prototype[1] = 20;
                try {
                    for (let i = 0; i < 3; i++) {
                        let numErr = 'none';
                        try { strict.apply(box, 5) } catch (e) { numErr = e.name }
                        let kErr = 'none';
                        try { K.apply(box, i1) } catch (e) { kErr = e.name }
                        out = [
                            sloppy.apply(),
                            sloppy.apply(box),
                            sloppy.apply(null, null),
                            sloppy.apply(undefined, undefined),
                            strict.apply(null, null),
                            strict.apply(5, undefined),
                            strict.apply(box, empty),
                            sloppy.apply(box, i1),
                            sloppy.apply(box, i2),
                            strict.apply(box, f1),
                            strict.apply(box, f2),
                            strict.apply(box, v1),
                            strict.apply(box, v2),
                            sumAll.apply(box, i3),
                            sumAll.apply(box, f3),
                            joinAll.apply(box, v3),
                            sumAll.apply(box, i8),
                            sumAll.apply(box, i9),
                            strict.apply(box, i2, 99),
                            sloppy.apply('s', i1),
                            String(arrow.apply({ v: 99 }, i1)),
                            String(withCap.apply(box, i1)),
                            strict.apply(box, hole1),
                            strict.apply(box, hole2),
                            strict.apply(box, hole3),
                            strict.apply(box, getterArr),
                            strict.apply(box, arrayLike),
                            strict.apply(box, typed),
                            strict.apply(box, proxyArr),
                            argsForward(3, 4),
                            numErr,
                            bound.apply(box, i1),
                            kErr,
                            String(gen.apply(box, i1).next().value),
                            typeof asyncFn.apply(box, i1).then,
                            String(Math.max.apply(null, i3)),
                            proxyFn.apply(box, i1),
                            Function.prototype.apply.call(strict, box, i1),
                            Function.prototype.apply.call(strict),
                            sloppy.call(),
                            sloppy.call(box, 1),
                            sloppy.call('s', 1),
                            strict.call(box, 1, 2),
                        ].join('|');
                    }
                } finally {
                    delete Array.prototype[0];
                    delete Array.prototype[1];
                }
                let rErr = 'none';
                try { rec(0) } catch (e) { rErr = e.name }
                return out + '|' + rErr;
            })()",
            "g,undefined,undefined,0|box,undefined,undefined,0|g,undefined,undefined,0\
            |g,undefined,undefined,0|null,undefined,undefined,0|5,undefined,undefined,0\
            |box,undefined,undefined,0|box,7,undefined,1|box,2,3,2|box,1.5,undefined,1\
            |box,1.5,2.5,2|box,a,undefined,1|box,a,b,2|16:3|17.5:3|x-y-z:3|46:8|55:9\
            |box,2,3,2|object:s,7,undefined,1|17|24|box,10,undefined,1|box,1,20,2\
            |box,1,20,3|box,42,undefined,1|box,4,5,2|box,8,9,2|box,6,7,2|box,3,4,2\
            |TypeError|b,7,undefined,1|TypeError|17|function|3|box,7,undefined,1\
            |box,7,undefined,1|undefined,undefined,undefined,0|g,undefined,undefined,0\
            |box,1,undefined,1|object:s,1,undefined,1|box,1,2,2|RangeError",
        )]);
    }

    #[test]
    fn apply_fast_path_wide_caller_parked_gen_lazy_and_eviction() {
        let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
        let wide = format!(
            "(() => {{
                const box = {{ base: 10 }};
                function sum(a, b, c, d) {{ return this.base + a + b + c + d }}
                function wide() {{
                    let {};
                    const args = [1, 2, 3, v299];
                    let r = 0;
                    for (let i = 0; i < 3; i++) r = sum.apply(box, args);
                    return [r, v298, v299].join();
                }}
                function* gen() {{
                    let k = 1;
                    while (k <= 4) {{ yield k; k += 1; }}
                }}
                let parked = 0;
                const more = [1, 2, 3, 4];
                for (const x of gen()) {{
                    const list = [x, more[0], more[1], more[2]];
                    parked += sum.apply(box, list);
                }}
                return wide() + '|' + parked;
            }})()",
            list.join(", ")
        );
        check(&[(&wide, "315,298,299|74")]);

        let mut lazy = crate::Engine::new().expect("lazy");
        lazy.realm_mut().vm.enable_lazy_compilation_forced();
        assert_eq!(
            lazy.eval_script(
                "const box = { base: 4 };
                 function add(a, b) { return this.base + a + (b || 0) }
                 const p1 = [1, 2], p2 = [3, 4];
                 add.apply(box, p1) + add.apply(box, p2) + add.call(box, 5)",
            )
            .expect("lazy apply"),
            "27"
        );

        let mut engine = crate::Engine::new().expect("engine");
        let before_runs = crate::counters::total(crate::counters::Event::NestedRun);
        let before_slow = crate::counters::total(crate::counters::Event::SlowCall);
        let sum = engine
            .eval_script(
                "var box = { base: 1 };
                 function inc(a, b) { return this.base + a + (b || 0) }
                 var pair = [2, 3];
                 let s = 0;
                 for (let i = 0; i < 40; i++) s += inc.apply(box, pair) + inc.call(box, i);
                 s",
            )
            .expect("apply loop");
        assert_eq!(sum, "1060");
        assert_eq!(
            crate::counters::total(crate::counters::Event::NestedRun) - before_runs,
            1
        );
        assert_eq!(
            crate::counters::total(crate::counters::Event::SlowCall) - before_slow,
            0
        );
        engine.realm_mut().vm.chunks.note_eviction();
        assert_eq!(
            engine
                .eval_script("inc.apply(box, pair) + inc.call(box, 5)")
                .expect("after eviction"),
            "12"
        );
    }

    #[test]
    fn bound_calls_with_args_and_three_arg_apply_fast_paths() {
        check(&[
            (
                "function sloppy(a, b, c, d) { return [this === globalThis, a, b, c, d].join(','); }
                 function strict(a, b, c, d) { 'use strict'; return [String(this), a, b, c, d].join(','); }
                 const obj = { tag: 'o' };
                 function tagFn(a, b, c) { 'use strict'; return [this && this.tag, a, b, c].join(','); }
                 const h = [1, , 3];
                 class Box { constructor(a, b, c) { this.s = a + b + c; } }
                 [
                   sloppy.bind(null)(1, 2, 3, 4),
                   strict.bind(null)(1, 2, 3, 4),
                   strict.bind(42, 1)(2, 3, 4),
                   strict.bind(null, 1, 2)(),
                   strict.bind(null, 1, 2)(3),
                   strict.bind(null, 1, 2)(3, 4),
                   strict.bind(null, 1, 2)(3, 4, 5),
                   strict.bind(null, 1, 2, 3)(4),
                   tagFn.bind(obj, 'x', 'y')('z'),
                   strict.apply(null, [1, 2, 3]),
                   tagFn.apply(obj, [1.5, 2.5, 3.5]),
                   strict.apply(null, ['a', 'b', 'c']),
                   strict.apply(null, h),
                   Reflect.construct(Box, [10, 20, 30]).s,
                 ].join('|')",
                "true,1,2,3,4|null,1,2,3,4|42,1,2,3,4|null,1,2,,|null,1,2,3,|null,1,2,3,4|null,1,2,3,4|null,1,2,3,4|o,x,y,z|null,1,2,3,|o,1.5,2.5,3.5|null,a,b,c,|null,1,,3,|60",
            ),
            (
                "function f(a, b, c) { 'use strict'; return [a, b, c].join(','); }
                 const h = [1, , 3];
                 Array.prototype[1] = 99;
                 let out;
                 try { out = f.apply(null, h); } finally { delete Array.prototype[1]; }
                 out",
                "1,99,3",
            ),
        ]);
    }
}
