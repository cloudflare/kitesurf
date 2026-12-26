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
#[path = "enter_tests.rs"]
mod tests;
