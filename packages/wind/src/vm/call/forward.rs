// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls that go through `call`, `apply` or a bound function. Rearranging the registers into
//! those of a direct call lets the target run in the current loop instead of a nested one.

use core::num::NonZeroU32;
use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::function::{BOUND_CELLS, FLAG_BOUND, FLAG_BOUND_ARGS};
use crate::builtins::proxy::stored_length;
use crate::compiler::bytecode::{ChunkStorage, Entry};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_CTOR, ObjHeader, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ChunkId, ElementsId, ObjectId, Value};

use super::super::frame::CallFrame;
use super::super::iter::array_from_registers;
use super::super::property::is_callable;
use super::super::indexed_ops::Ran;
use super::super::{Vm, arguments, plain_object};
use super::enter::{push_call, push_known};
use super::native::Native;
use super::start::closure_parts;
use super::{CallSite, call_known, current_site, fail_call, pack_call_site, settle};

pub(crate) type Args = SmallVec<[Value; 8]>;

#[derive(Clone, Copy)]
pub(super) enum Target {
    Closure {
        id: ObjectId,
        index: u32,
        chunk: ChunkId,
        marks: u16,
    },
    Native(Native),
    Other(ObjectId),
}

impl Target {
    #[inline(always)]
    fn id(self) -> ObjectId {
        match self {
            Self::Closure { id, .. } | Self::Other(id) => id,
            Self::Native(native) => native.callee(),
        }
    }
}

fn argument(vm: &Vm, site: CallSite, index: u8) -> Value {
    let register = site.window() + 2 + usize::from(index);
    let value = vm.regs.get(register).filter(|_| index < site.argc);
    value.copied().unwrap_or_default()
}

/// Resolves a direct `nativeFn.call(this, ...args)` shortcut without mutating registers.
/// Excludes shortcuts that write frame state at `window` so callers pass `window + 1`.
#[inline(always)]
pub(super) fn try_unwrap_shortcut(
    vm: &Vm,
    callee: Value,
    window: usize,
    site_bits: u64,
) -> Option<(super::native::Shortcut, u64)> {
    let argc = (site_bits >> 8) as u8;
    if argc == 0
        || argc > 3
        || (!callee.is_empty() && callee.as_object() != vm.intrinsics.function_call)
    {
        return None;
    }
    let target_id = vm.regs.get(window + 1)?.as_object()?;
    let &[payload, word] = vm.heap.cells.get(target_id.raw() as usize + 1)?;
    if (word >> 16) & 0xFF != ObjectKind::NativeFn as u64 {
        return None;
    }
    let sc = super::native::Shortcut((payload >> 32) as u32);
    if sc.0 < 2
        || sc == super::native::Shortcut::FN_CALL
        || sc == super::native::Shortcut::NEXT
        || sc == super::native::Shortcut::REFLECT_GET
        || sc == super::native::Shortcut::REFLECT_CONSTRUCT
        || super::rounds::Method::of(sc.0).is_some()
    {
        return None;
    }
    let shifted = (site_bits & !0xFF00) | (u64::from(argc - 1) << 8);
    Some((sc, shifted))
}

/// Returns a direct native target or unwraps `nativeFn.call(this, ...args)` in place.
/// Leaves chains, non-natives, and >3 args to `call_other`.
#[inline(always)]
pub(super) fn direct_native(
    vm: &mut Vm,
    callee_id: ObjectId,
    slot: usize,
    argc: u8,
) -> Option<(Native, u8)> {
    let native = Native::find(vm, callee_id)?;
    if !native.forwards() {
        return Some((native, argc));
    }
    unwrap_native_call(vm, callee_id, slot, argc)
}

/// Unwraps `nativeFn.call(this, ...args)` in place so `call_known` enters `native::call`
/// without `call_other`. Leaves chains, non-natives, and >3 args to `call_other`.
#[inline(always)]
fn unwrap_native_call(
    vm: &mut Vm,
    callee_id: ObjectId,
    slot: usize,
    argc: u8,
) -> Option<(Native, u8)> {
    if Some(callee_id) != vm.intrinsics.function_call || argc > 3 {
        return None;
    }
    let target_id = vm.regs.get(slot + 1)?.as_object()?;
    let target = Native::find(vm, target_id)?;
    if target.forwards() {
        return None;
    }
    let end = slot + 2 + usize::from(argc);
    let win = vm.regs.get_mut(slot..end)?;
    win[0] = Value::from_object(target_id);
    match argc {
        0 => win[1] = Value::UNDEFINED,
        1 => win[1] = win[2],
        2 => {
            win[1] = win[2];
            win[2] = win[3];
        }
        _ => {
            win[1] = win[2];
            win[2] = win[3];
            win[3] = win[4];
        }
    }
    Some((target, argc.saturating_sub(1)))
}

/// Undoes one step of a call that goes through another function. `None` means that `callee` has to
/// be called as it is. `call` is by far the most frequent, so the others stay out of its way.
#[inline(always)]
pub(super) fn forwarded(
    vm: &mut Vm,
    callee: ObjectId,
    site: CallSite,
) -> Option<(Target, CallSite)> {
    if Some(callee) == vm.intrinsics.function_call {
        return forward_call(vm, site);
    }
    if Some(callee) == vm.intrinsics.function_apply {
        return forward_apply(vm, site);
    }
    let &[payload, word] = vm.heap.cells.get(callee.raw() as usize + 1)?;
    let kind = ((word >> 16) & 0xFF) as u8;
    if kind == ObjectKind::Closure as u8 && (word as u16) & FLAG_BOUND != 0 {
        return forward_bound(vm, callee, payload as u32, word as u16, site);
    }
    if kind == ObjectKind::Proxy as u8 {
        return through_proxy(vm, callee, site);
    }
    None
}

#[inline(always)]
fn forward_call(vm: &mut Vm, site: CallSite) -> Option<(Target, CallSite)> {
    let this = argument(vm, site, 0);
    let receiver = site.window() + 1;
    let target = target_of(vm, *vm.regs.get(receiver)?)?;
    vm.regs[receiver] = this;
    let given = receiver + 1;
    let argc = usize::from(site.argc);
    // Most calls pass one argument, and a bulk copy in Wasm leaves the compiled code even for a
    // single value.
    match argc {
        0 | 1 => {}
        2 => vm.regs[given] = vm.regs[given + 1],
        _ => vm.regs.copy_within(given + 1..given + argc, given),
    }
    Some(enter(vm, target, site, argc.saturating_sub(1)))
}

#[inline(always)]
fn forward_apply(vm: &mut Vm, site: CallSite) -> Option<(Target, CallSite)> {
    let window = site.window();
    let (this, list) = (argument(vm, site, 0), argument(vm, site, 1));
    let target = target_of(vm, *vm.regs.get(window + 1)?)?;
    let count = if list.is_nullish() {
        0
    } else {
        spread_list(vm, list, site)?
    };
    vm.regs[window + 1] = this;
    Some(enter(vm, target, site, count))
}

/// Copies the elements of `list` into the registers of the arguments and returns their number.
/// `None` leaves the registers as they are, because an index could be missing and inherited.
#[inline(always)]
fn spread_list(vm: &mut Vm, list: Value, site: CallSite) -> Option<usize> {
    let id = list.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array {
        return spread_array_like(vm, id, header, list, site);
    }
    if header.kind == ObjectKind::Array && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let len = header.aux_u32 as usize;
        let first = site.window() + 2;
        if len > usize::from(site.argc) {
            make_room(vm, site, len)?;
        }
        let mut buf = [Value::EMPTY; 4];
        let values = vm.heap.copy_inline_elements(id, header.aux_u32, &mut buf);
        if values.is_empty() {
            return Some(0);
        }
        let slots = vm.regs.get_mut(first..first + len)?;
        let given = [slots[0], list];
        for (at, &item) in values.iter().enumerate() {
            if item.is_empty() {
                slots
                    .iter_mut()
                    .zip(given)
                    .for_each(|(slot, value)| *slot = value);
                return None;
            }
            slots[at] = item;
        }
        return Some(len);
    }
    let Some(elements) = header.elements else {
        return Some(0);
    };
    let first = site.window() + 2;
    let room = usize::from(site.argc);
    let length = match vm.heap.elements.get(elements)? {
        ElementsKind::Empty => return Some(0),
        ElementsKind::PackedI32(items) if items.len() <= room => {
            let slots = vm.regs.get_mut(first..first + items.len())?;
            for (slot, &item) in slots.iter_mut().zip(items.iter()) {
                *slot = Value::from_i32(item);
            }
            return Some(items.len());
        }
        ElementsKind::PackedValues(items) if items.len() <= room => {
            return copy_packed_values(vm.regs.get_mut(first..first + items.len())?, items, list);
        }
        ElementsKind::PackedF64(items) if items.len() <= room => {
            let slots = vm.regs.get_mut(first..first + items.len())?;
            for (slot, &item) in slots.iter_mut().zip(items.iter()) {
                *slot = Value::from_f64(item);
            }
            return Some(items.len());
        }
        ElementsKind::InlineI32 { len, data } => {
            let items = ElementsKind::inline_i32_slice(*len, data);
            if items.len() <= room {
                let slots = vm.regs.get_mut(first..first + items.len())?;
                for (slot, &item) in slots.iter_mut().zip(items) {
                    *slot = Value::from_i32(item);
                }
                return Some(items.len());
            }
            items.len()
        }
        ElementsKind::InlineValue(value) => {
            if room >= 1 {
                let slots = vm.regs.get_mut(first..first + 1)?;
                slots[0] = *value;
                return Some(1);
            }
            1
        }
        ElementsKind::PackedI32(items) => items.len(),
        ElementsKind::PackedValues(items) => items.len(),
        ElementsKind::PackedF64(items) => items.len(),
        ElementsKind::Sparse(_) => return None,
    };
    spread_long(vm, elements, length, list, site)
}

fn copy_packed_values(slots: &mut [Value], items: &[Value], list: Value) -> Option<usize> {
    if items.is_empty() {
        return Some(0);
    }
    // Looking for holes while copying also keeps the compiler from making this a bulk
    // copy, which costs a call out of the compiled code even for a single value.
    let given = [slots[0], list];
    for (at, &item) in items.iter().enumerate() {
        if item.is_empty() {
            slots
                .iter_mut()
                .zip(given)
                .for_each(|(slot, value)| *slot = value);
            return None;
        }
        slots[at] = item;
    }
    Some(items.len())
}

#[inline(never)]
fn spread_long(
    vm: &mut Vm,
    elements: ElementsId,
    length: usize,
    list: Value,
    site: CallSite,
) -> Option<usize> {
    make_room(vm, site, length)?;
    let first = site.window() + 2;
    let slots = vm.regs.get_mut(first..first + length)?;
    match vm.heap.elements.get(elements)? {
        ElementsKind::PackedValues(items) => copy_packed_values(slots, items.get(..length)?, list),
        ElementsKind::PackedI32(items) => {
            let items = items.get(..length)?;
            slots
                .iter_mut()
                .zip(items)
                .for_each(|(slot, &item)| *slot = Value::from_i32(item));
            Some(length)
        }
        ElementsKind::PackedF64(items) => {
            let items = items.get(..length)?;
            slots
                .iter_mut()
                .zip(items)
                .for_each(|(slot, &item)| *slot = Value::from_f64(item));
            Some(length)
        }
        ElementsKind::InlineI32 { len, data } => {
            let items = ElementsKind::inline_i32_slice(*len, data).get(..length)?;
            slots
                .iter_mut()
                .zip(items)
                .for_each(|(slot, &item)| *slot = Value::from_i32(item));
            Some(length)
        }
        ElementsKind::InlineValue(value) => {
            if length != 1 {
                return None;
            }
            *slots.first_mut()? = *value;
            Some(1)
        }
        ElementsKind::Empty | ElementsKind::Sparse(_) => None,
    }
}

#[inline(never)]
fn spread_array_like(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    list: Value,
    site: CallSite,
) -> Option<usize> {
    let length = stored_length(vm, id, header)?;
    if length == 0 {
        return Some(0);
    }
    spread_long(vm, header.elements?, length, list, site)
}

/// Most bound functions have a receiver and no arguments, so only two registers change.
#[inline(always)]
fn forward_bound(
    vm: &mut Vm,
    callee: ObjectId,
    index: u32,
    marks: u16,
    site: CallSite,
) -> Option<(Target, CallSite)> {
    if marks & crate::heap::FLAG_INLINE_UPVALS != 0 {
        let target_id = ObjectId::from_raw(index)?;
        let &[this_bits, arg0_bits] = vm.heap.cells.get(callee.raw() as usize + 2)?;
        let own = usize::from(marks & FLAG_BOUND_ARGS != 0);
        let target = target_of_id(vm, target_id)?;
        if own == 1 {
            let given = site.window() + 2;
            let argc = usize::from(site.argc);
            make_room(vm, site, 1 + argc)?;
            match argc {
                0 => {}
                1 => vm.regs[given + 1] = vm.regs[given],
                _ => vm.regs.copy_within(given..given + argc, given + 1),
            }
            vm.regs[given] = Value(arg0_bits);
        }
        vm.regs[site.window() + 1] = Value(this_bits);
        return Some(enter(vm, target, site, own + usize::from(site.argc)));
    }
    let data = vm.heap.closures.get_raw(index)?;
    let target_id = data.env?;
    let upvals = vm.heap.upval_lists.slice(data.upvalues);
    let own = upvals.len().checked_sub(BOUND_CELLS)?;
    let this = match data.home {
        Some(object) => Value::from_object(object),
        None => vm.heap.upvalues.get_raw(upvals.get(1)?.raw())?.value(),
    };
    let target = target_of_id(vm, target_id)?;
    if own > 0 {
        insert_arguments(vm, index, site, own)?;
    }
    vm.regs[site.window() + 1] = this;
    Some(enter(vm, target, site, own + usize::from(site.argc)))
}

/// Puts the arguments that `bind` was given in front of those of the call.
#[inline(never)]
fn insert_arguments(vm: &mut Vm, index: u32, site: CallSite, own: usize) -> Option<()> {
    let given = site.window() + 2;
    let argc = usize::from(site.argc);
    make_room(vm, site, own + argc)?;
    match argc {
        0 => {}
        1 => vm.regs[given + own] = vm.regs[given],
        _ => vm.regs.copy_within(given..given + argc, given + own),
    }
    let cells = vm
        .heap
        .upval_lists
        .slice(vm.heap.closures.get_raw(index)?.upvalues);
    for (at, cell) in cells.iter().skip(BOUND_CELLS).enumerate() {
        vm.regs[given + at] = vm.heap.upvalues.get_raw(cell.raw())?.value();
    }
    Some(())
}

/// Undoes a call of a proxy. An `apply` trap gets the arguments in an array, and its result needs
/// no check. Without the trap the call goes to the target as it is.
#[inline(never)]
fn through_proxy(vm: &mut Vm, callee: ObjectId, site: CallSite) -> Option<(Target, CallSite)> {
    let raw = vm.heap.header(callee).payload as u32;
    let data = *vm.heap.proxies.get_raw(raw).filter(|data| !data.revoked)?;
    let target = target_of(vm, data.target)?;
    let trap = plain_object::read_cached(vm, data.handler.as_object()?, Atom::APPLY)?;
    let argc = usize::from(site.argc);
    if trap.is_nullish() {
        return Some(enter(vm, target, site, argc));
    }
    let trap = target_of(vm, trap)?;
    make_room(vm, site, 3)?;
    let this = site.caller_base + usize::from(site.a) + 1;
    let given = this + 1;
    let list = array_from_registers(vm, given..given + argc);
    let args = [data.target, vm.regs[this], list];
    vm.regs[this] = data.handler;
    vm.regs[given..given + args.len()].copy_from_slice(&args);
    Some(enter(vm, trap, site, args.len()))
}

/// Runs `target.apply(this, arguments)` for a function that keeps its arguments in registers.
/// `list` is the register for the `arguments` object, and stays undefined until a call needs it.
#[inline(never)]
pub(crate) fn apply_arguments(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: u8,
    list: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> Ran {
    let Some((site, frame)) = current_site(vm, a, 2, instr_pc, resume_pc) else {
        return Ran::Unhandled;
    };
    let base = site.caller_base;
    let list = base + usize::from(list);
    let mut argc = site.argc;
    if let Some((target, site)) = forwarded_registers(vm, frame, site, list) {
        argc = site.argc;
        let limit = vm.heap.call_limit();
        let pushed = match target {
            Target::Closure {
                id,
                index,
                chunk,
                marks,
            } => push_known(vm, limit, id, index, chunk, marks, site).is_some(),
            other => push_call(vm, limit, other.id(), site).is_some(),
        };
        if pushed {
            return Ran::Caught;
        }
    } else {
        if vm.regs[list].is_undefined() {
            vm.regs[list] = match arguments::create(vm, host, base, frame, 0) {
                Ok(object) => object,
                Err(error) => {
                    let outcome = fail_call(vm, instr_pc, error);
                    return settle(vm, base + usize::from(a), outcome);
                }
            };
        }
        vm.regs[base + usize::from(a) + 3] = vm.regs[list];
    }
    let callee = vm.regs[base + usize::from(a)];
    call_known(
        vm,
        host,
        callee,
        pack_call_site(a, argc, instr_pc, resume_pc),
    )
}

/// Undoes the `apply` like `forwarded`, but without a list to copy from. `None` leaves the
/// registers as they are, so that the call can still be made with an object.
fn forwarded_registers(
    vm: &mut Vm,
    frame: CallFrame,
    site: CallSite,
    list: usize,
) -> Option<(Target, CallSite)> {
    let window = site.caller_base + usize::from(site.a);
    let callee = vm.regs[window].as_object()?;
    if Some(callee) != vm.intrinsics.function_apply || !vm.regs[list].is_undefined() {
        return None;
    }
    let target = target_of(vm, vm.regs[window + 1])?;
    let argc = usize::from(frame.argc());
    if argc > usize::from(site.argc) {
        make_room(vm, site, argc)?;
    }
    let first = site.caller_base + 1;
    vm.regs[window + 1] = vm.regs[window + 2];
    match argc {
        0 => {}
        1 => vm.regs[window + 2] = vm.regs[first],
        2 => {
            let a0 = vm.regs[first];
            let a1 = vm.regs[first + 1];
            vm.regs[window + 2] = a0;
            vm.regs[window + 3] = a1;
        }
        _ => vm.regs.copy_within(first..first + argc, window + 2),
    }
    Some(enter(vm, target, site, argc))
}

#[inline(always)]
fn enter(vm: &mut Vm, target: Target, site: CallSite, argc: usize) -> (Target, CallSite) {
    let argc = argc as u8;
    vm.regs[site.caller_base + usize::from(site.a)] = Value::from_object(target.id());
    (target, CallSite { argc, ..site })
}

/// More arguments than this would not fit a call instruction, or would overwrite variables
/// of a caller that keeps some above the registers an instruction can name.
fn make_room(vm: &mut Vm, site: CallSite, argc: usize) -> Option<()> {
    let end = usize::from(site.a) + 2 + argc;
    if end > usize::from(u8::MAX) {
        return None;
    }
    vm.claim_registers(site.caller_base + end);
    Some(())
}

#[inline(always)]
fn target_of(vm: &Vm, value: Value) -> Option<Target> {
    target_of_id(vm, value.as_object()?)
}

#[inline(always)]
fn target_of_id(vm: &Vm, id: ObjectId) -> Option<Target> {
    let &[payload, word] = vm.heap.cells.get(id.raw() as usize + 1)?;
    let kind = ((word >> 16) & 0xFF) as u8;
    if kind == ObjectKind::Closure as u8 {
        let flags = word as u16;
        if flags & FLAG_CTOR != 0 {
            return None;
        }
        if flags & FLAG_BOUND != 0 {
            return Some(Target::Other(id));
        }
        let Some(raw) = NonZeroU32::new((payload >> 32) as u32) else {
            return Some(Target::Other(id));
        };
        return Some(Target::Closure {
            id,
            index: payload as u32,
            chunk: ChunkId::new(raw),
            marks: flags,
        });
    }
    if kind == ObjectKind::NativeFn as u8 {
        return Native::from_words(id, payload, word).map(Target::Native);
    }
    is_callable(vm, Value::from_object(id)).then_some(Target::Other(id))
}

pub(crate) struct BoundFunction {
    pub(crate) target: Value,
    pub(crate) this: Value,
    pub(crate) args: Args,
    parent: Option<ObjectId>,
}

fn bound_parent(vm: &Vm, id: ObjectId) -> Option<ObjectId> {
    let header = vm.heap.header(id);
    if header.flags & crate::heap::FLAG_INLINE_UPVALS != 0 {
        return None;
    }
    let data = vm.heap.closures.get_raw(header.payload as u32)?;
    let cell = vm
        .heap
        .upval_lists
        .slice(data.upvalues)
        .get(BOUND_CELLS - 1)?;
    vm.heap.upvalues.get_raw(cell.raw())?.value().as_object()
}

/// Resolves `new.target` through the bound functions a flattened chain was built from.
pub(crate) fn resolve_bound_new_target(
    vm: &mut Vm,
    first_closure: ObjectId,
    first: &BoundFunction,
    new_target: Value,
) -> Result<Value, JsError> {
    let Some(candidate_id) = new_target.as_object() else {
        return Ok(new_target);
    };
    if candidate_id == first_closure {
        return Ok(first.target);
    }
    if !is_bound_value(vm, new_target) {
        return Ok(new_target);
    }
    let mut result = new_target;
    let mut link = Some(first_closure);
    let mut parent = first.parent;
    while let Some(current) = link {
        if result.as_object() == Some(current) {
            result = parent.map_or(first.target, Value::from_object);
        }
        link = parent;
        parent = link.and_then(|id| bound_parent(vm, id));
    }
    Ok(result)
}

/// Calls a bound function from native code. Kept apart from its caller, whose stack frame is
/// repeated for every nested callback and would otherwise have to hold the arguments.
#[inline(never)]
pub(super) fn invoke_bound(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(bound) = bound_function(vm, callee) else {
        return Err(crate::error::error(
            ErrorKind::InternalError,
            super::ERR_NO_CHUNK,
        ));
    };
    let mut all = bound.args;
    all.extend_from_slice(args);
    vm.call_value(bound.target, bound.this, &all, host)
}

pub(crate) fn is_bound_value(vm: &Vm, value: Value) -> bool {
    value.as_object().is_some_and(|id| {
        let header = vm.heap.header(id);
        header.kind == ObjectKind::Closure && header.flags & FLAG_BOUND != 0
    })
}

pub(crate) struct UnwoundBound {
    pub(crate) target: Value,
    pub(crate) new_target: Value,
    pub(crate) args: Args,
}

fn too_many_args() -> JsError {
    JsError::new(ErrorKind::RangeError, super::ERR_MAX_STACK)
}

fn add_bound_args(args: Args, levels: &mut Vec<Args>, total: &mut usize) -> Result<(), JsError> {
    if args.is_empty() {
        return Ok(());
    }
    *total = total.checked_add(args.len()).ok_or_else(too_many_args)?;
    if levels.len() == levels.capacity() && levels.try_reserve(1).is_err() {
        return Err(too_many_args());
    }
    levels.push(args);
    Ok(())
}

/// Walks the bound levels after `first`, combining their arguments in call order and
/// charging one unit of fuel per level.
pub(crate) fn unwind_bound_chain(
    vm: &mut Vm,
    first: BoundFunction,
    first_closure: ObjectId,
    mut new_target: Value,
    tail_count: usize,
    mut push_tail: impl FnMut(&mut Vm, &mut Args) -> Result<(), JsError>,
) -> Result<UnwoundBound, JsError> {
    vm.charge_work(1)?;
    new_target = resolve_bound_new_target(vm, first_closure, &first, new_target)?;
    let BoundFunction {
        mut target, args, ..
    } = first;
    if !is_bound_value(vm, target) {
        let total = args
            .len()
            .checked_add(tail_count)
            .ok_or_else(too_many_args)?;
        let mut combined = Args::new();
        combined.try_reserve(total).map_err(|_| too_many_args())?;
        combined.extend(args);
        push_tail(vm, &mut combined)?;
        return Ok(UnwoundBound {
            target,
            new_target,
            args: combined,
        });
    }
    let mut levels: Vec<Args> = Vec::new();
    let mut total = 0usize;
    add_bound_args(args, &mut levels, &mut total)?;
    while is_bound_value(vm, target) {
        let Some(id) = target.as_object() else {
            break;
        };
        let Some(next) = bound_function(vm, id) else {
            break;
        };
        vm.charge_work(1)?;
        if new_target.as_object() == Some(id) {
            new_target = next.target;
        }
        add_bound_args(next.args, &mut levels, &mut total)?;
        target = next.target;
    }
    let total = total.checked_add(tail_count).ok_or_else(too_many_args)?;
    let mut args = Args::new();
    args.try_reserve(total).map_err(|_| too_many_args())?;
    for level in levels.into_iter().rev() {
        args.extend(level);
    }
    push_tail(vm, &mut args)?;
    Ok(UnwoundBound {
        target,
        new_target,
        args,
    })
}

/// Reads what `bind` stored in `callee`, or `None` when it is not a bound function.
pub(crate) fn bound_function(vm: &mut Vm, callee: ObjectId) -> Option<BoundFunction> {
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if vm.chunks.get_mut(chunk)?.enter(Entry::BINDS).is_none() {
        let swapped = vm
            .chunks
            .get(chunk)
            .is_some_and(|entry| matches!(entry.storage, ChunkStorage::Swapped(_)));
        if !swapped {
            return None;
        }
        let _ = vm.load_chunk(chunk);
        vm.chunks.get_mut(chunk)?.enter(Entry::BINDS)?;
    }
    if marks & crate::heap::FLAG_INLINE_UPVALS != 0 {
        let target = Value::from_object(ObjectId::from_raw(index)?);
        let &[this_bits, arg0_bits] = vm.heap.cells.get(callee.raw() as usize + 2)?;
        let mut args = Args::new();
        if marks & FLAG_BOUND_ARGS != 0 {
            args.push(Value(arg0_bits));
        }
        return Some(BoundFunction {
            target,
            this: Value(this_bits),
            args,
            parent: None,
        });
    }
    let data = vm.heap.closures.get_raw(index)?;
    let target = Value::from_object(data.env?);
    let read = |cell: &crate::heap::upval_slab::UpvalSlot| {
        Some(vm.heap.upvalues.get_raw(cell.raw())?.value())
    };
    let upvals = vm.heap.upval_lists.slice(data.upvalues);
    let this = match data.home {
        Some(object) => Value::from_object(object),
        None => read(upvals.get(1)?)?,
    };
    let parent = upvals.get(BOUND_CELLS - 1).and_then(&read);
    let parent = parent.and_then(Value::as_object);
    Some(BoundFunction {
        target,
        this,
        args: upvals
            .iter()
            .skip(BOUND_CELLS)
            .map(read)
            .collect::<Option<_>>()?,
        parent,
    })
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use crate::counters::{Event, total};
    use crate::eval_fresh;

    fn check(cases: &[(&str, &str)]) {
        for (source, expected) in cases {
            let actual = eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
            assert_eq!(actual, *expected, "{source}");
        }
    }

    const SHOW: &str = "
        function sloppy(a, b) {
            const self = this === globalThis ? 'global' : typeof this + ':' + String(this);
            return [self, a, b, ...arguments].join();
        }
        const strict = function (a, b) {
            'use strict'; return [String(this), a, b, arguments.length].join();
        };
    ";

    #[test]
    fn call_and_apply_pass_the_receiver_and_the_arguments() {
        for (call, expected) in [
            ("sloppy.call()", "global,,"),
            ("sloppy.call(null, 1)", "global,1,,1"),
            ("sloppy.call('s', 1, 2, 3)", "object:s,1,2,1,2,3"),
            ("strict.call(5, 1, 2, 3)", "5,1,2,3"),
            ("strict.call()", "undefined,,,0"),
            ("strict.apply()", "undefined,,,0"),
            ("strict.apply(5, null)", "5,,,0"),
            ("strict.apply(5, undefined)", "5,,,0"),
            ("strict.apply(5, [1, 2, 3])", "5,1,2,3"),
            ("strict.apply(5, [1.5, 2.5])", "5,1.5,2.5,2"),
            ("strict.apply(5, [, 2])", "5,,2,2"),
            ("strict.apply(5, ['x', , 2])", "5,x,,3"),
            ("strict.apply(5, ['x', {}, 'z'])", "5,x,[object Object],3"),
            ("strict.apply(5, { length: 2, 0: 'x' })", "5,x,,2"),
            (
                "(function () { return strict.apply(this, arguments) }).call(5, 1, 2)",
                "5,1,2,2",
            ),
            ("strict.call.call(strict, 5, 1)", "5,1,,1"),
            ("strict.call.call.call(strict.call, strict, 5, 1)", "5,1,,1"),
            (
                "strict.call.call(...Array(12).fill(strict.call), strict, 5, 1)",
                "5,1,,1",
            ),
            ("strict.call.apply(strict, [5, 1, 2])", "5,1,2,2"),
            ("strict.apply.call(strict, 5, [1, 2])", "5,1,2,2"),
            ("Function.prototype.call.bind(strict)(5, 1)", "5,1,,1"),
            ("Math.max.apply(null, [3, 9, 4])", "9"),
            ("[].slice.call('abc', 1).join('')", "bc"),
            ("strict.apply(5, Array(300).fill(7))", "5,7,7,300"),
        ] {
            check(&[(&format!("{SHOW}{call}"), expected)]);
        }
    }

    #[test]
    fn bound_functions_put_their_arguments_first() {
        for (call, expected) in [
            ("strict.bind(5)()", "5,,,0"),
            ("strict.bind(5, 1)(2, 3)", "5,1,2,3"),
            ("strict.bind(5, 1).bind(6, 2)(3)", "5,1,2,3"),
            ("strict.bind(5, 1).call(6, 2)", "5,1,2,2"),
            ("strict.bind(5, 1).apply(6, [2, 3])", "5,1,2,3"),
            ("sloppy.bind(undefined, 1)()", "global,1,,1"),
            ("[4, 5].map(strict.bind(9)).join('|')", "9,4,0,3|9,5,1,3"),
            ("Math.max.bind(null, 3)(9, 4)", "9"),
            (
                "strict.bind(5, ...Array(200).fill(7))(...Array(100).fill(8))",
                "5,7,7,300",
            ),
            (
                "typeof new (function F() { this.f = new.target === F }.bind({}))().f",
                "boolean",
            ),
        ] {
            check(&[(&format!("{SHOW}{call}"), expected)]);
        }
    }

    #[test]
    fn errors_and_unusual_targets_behave_as_before() {
        check(&[
            (
                "class A {}
                 const messages = [];
                 for (const f of [() => A.call({}), () => A.apply({}, []), () => A.bind()(),
                     () => Function.prototype.call.call(1), () => Function.prototype.apply.call({})]) {
                     try { f() } catch (error) { messages.push(error.name) }
                 }
                 messages.join()",
                "TypeError,TypeError,TypeError,TypeError,TypeError",
            ),
            (
                "function deep(n) { return deep.call(this, n + 1) }
                 let name; try { deep(0) } catch (error) { name = error.name }
                 const bound = function (n) { return bound(n + 1) }.bind(1);
                 try { bound(0) } catch (error) { name += error.name }
                 name",
                "RangeErrorRangeError",
            ),
            (
                "const seen = [];
                 function* numbers(n) { yield this.base + n }
                 const proxied = new Proxy(function (a) { return a }, {});
                 seen.push([...numbers.call({ base: 1 }, 2)].join(), proxied.call(null, 'p'));
                 seen.push([...numbers.bind({ base: 5 }, 2)()].join());
                 try { (function () { throw 'thrown' }).call() } catch (error) { seen.push(error) }
                 seen.join()",
                "3,p,7,thrown",
            ),
            (
                "Function.prototype.call = function () { return 'page' };
                 const own = () => 0; own.apply = () => 'own';
                 [own.call(), own.apply()].join()",
                "page,own",
            ),
        ]);
    }

    /// Run natively, each of these would also start another loop for the function it calls,
    /// and `bind` used to register a native function that was never released.
    #[test]
    fn forwarding_starts_no_nested_loop_and_leaves_nothing_behind() {
        let mut engine = crate::Engine::new().expect("engine");
        let natives = engine.realm().vm.natives.len();
        let before = total(Event::NestedRun);
        engine
            .eval_script(
                "function add(a, b) { return a + b }
                 let sum = 0;
                 for (let i = 0; i < 100; i++) {
                     sum += add.call(null, i, 1) + add.apply(null, [i, 1]) + add.bind(null, i)(1);
                 }",
            )
            .expect("script");
        assert_eq!(total(Event::NestedRun) - before, 1);
        assert_eq!(engine.realm().vm.natives.len(), natives);
    }

    #[test]
    fn bound_object_receiver_and_home_guard() {
        check(&[
            (
                "const box = { v: 7 };
                 function read(a, b) {
                     const self = this === box ? 'box' : typeof this + ':' + String(this);
                     return [self, a, b].join();
                 }
                 function strictRead(a) {
                     'use strict';
                     return [this === box ? 'box' : String(this), a].join();
                 }
                 [
                     read.bind(box)(1, 2),
                     read.bind(box, 1)(2),
                     read.bind('s')(3),
                     strictRead.bind(box)(4),
                     strictRead.bind(null)(5),
                 ].join('|')",
                "box,1,2|box,1,2|object:s,3,|box,4|null,5",
            ),
            (
                "class Base { constructor(x) { this.x = x } }
                 class Sub extends Base {
                     constructor(x) {
                         const init = () => super(x);
                         init();
                         this.y = 2;
                     }
                 }
                 const BoundSub = Sub.bind(Sub.prototype, 9);
                 const inst = new BoundSub();
                 [inst instanceof Sub, inst instanceof Base, inst.x, inst.y].join()",
                "true,true,9,2",
            ),
        ]);
    }

    #[test]
    fn apply_short_long_and_hole_lists_preserve_arguments() {
        for (call, expected) in [
            ("strict.apply(5, [])", "5,,,0"),
            ("strict.apply(5, [1])", "5,1,,1"),
            ("strict.apply(5, [1, 2])", "5,1,2,2"),
            ("strict.apply(5, [1.5])", "5,1.5,,1"),
            ("strict.apply(5, ['a', 'b'])", "5,a,b,2"),
            ("strict.apply(5, [,])", "5,,,1"),
            ("strict.apply(5, [1, ,])", "5,1,,2"),
            ("strict.apply(5, [1, 2, 3, 4])", "5,1,2,4"),
            ("strict.apply(5, { length: 0 })", "5,,,0"),
            ("strict.apply(5, { length: 2 })", "5,,,2"),
            (
                "(function () { return strict.apply(this, arguments) }).call(5)",
                "5,,,0",
            ),
            (
                "(function () { return strict.apply(this, arguments) }).call(5, 1)",
                "5,1,,1",
            ),
            (
                "(function () { return strict.apply(this, arguments) }).call(5, 1, 2, 3, 4)",
                "5,1,2,4",
            ),
            (
                "(function () { return Math.max.apply(null, arguments) })(3, 9, 4)",
                "9",
            ),
        ] {
            check(&[(&format!("{SHOW}{call}"), expected)]);
        }
    }

    #[test]
    fn forwarded_proxies_reflect_and_shortcuts() {
        check(&[
            (
                "const trap = new Proxy(function (a, b) { return a + b }, {
                     apply(t, self, args) { return self.tag + ':' + t(...args) }
                 });
                 const recv = new Proxy({ tag: 'p', n: 10 }, {
                     get(t, k) { return k === 'n' ? t.n * 2 : t[k] }
                 });
                 function read(a) { return this.n + a }
                 [
                     trap.call(recv, 1, 2),
                     trap.apply(recv, [3, 4]),
                     trap.bind(recv, 5)(6),
                     read.call(recv, 1),
                     read.apply(recv, [2]),
                     read.bind(recv)(3),
                 ].join('|')",
                "p:3|p:7|p:11|21|22|23",
            ),
            (
                "const box = { base: 4 };
                 function sum(a, b) { return this.base + a + b }
                 const dv = new DataView(new ArrayBuffer(16));
                 const set = DataView.prototype.setFloat64;
                 const get = DataView.prototype.getFloat64;
                 const fix = Number.prototype.toFixed;
                 set.call(dv, 0, 1.5, true);
                 const a = get.apply(dv, [0, true]);
                 set.apply(dv, [8, 2.25, false]);
                 const b = get.call(dv, 8, false);
                 [
                     Reflect.apply(sum.bind(box, 1), { base: 99 }, [2]),
                     Reflect.apply.call(null, sum, box, [3, 4]),
                     fix.call(1.234, 2),
                     fix.apply(5.6, [2]),
                     a,
                     b,
                 ].join('|')",
                "7|11|1.23|5.60|1.5|2.25",
            ),
        ]);
    }
}
