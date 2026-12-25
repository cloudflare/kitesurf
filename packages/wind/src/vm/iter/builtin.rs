// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Built-in iterators, advanced without a call of `next` and without a result object. A loop
//! over an array has no iterator at all: it keeps a position where others keep an object.

use core::num::NonZeroI32;

use super::resume::Step;
use super::*;
use crate::builtins::object::own_entry;
use crate::builtins::{array, collections};
use crate::compiler::bytecode::{ExtOp, YIELD_RETURN_PATH, decode_bx};
use crate::heap::data::{GEN_FLAG_INITIAL, GEN_FLAG_YIELDSTAR};
use crate::realm::IteratorIds;
use crate::value::ElementsId;
use crate::vm::dispatch_cold::Pin;
use crate::vm::ic;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod unpack_tests;
#[cfg(test)]
mod set_tests;

/// Registers of an iterator instruction. `iter` holds the iterator or a position, the next one
/// its `next` method or the array, and the one after that whether it is done.
#[derive(Clone, Copy)]
pub(crate) struct BuiltinIter {
    pub value: usize,
    pub iter: usize,
}

/// What became of an iterator instruction. The code after it does the same work with calls,
/// and `Skip` jumps over that because everything is done.
pub(crate) enum Advanced {
    Skip,
    Call,
    /// A generator runs in the top frame. It completes the instruction when it yields, so the
    /// loop must not touch the registers any more.
    Pushed,
    Unhandled,
}

impl BuiltinIter {
    /// Stores the result of one step. A loop without an item has ended, and it must not close
    /// the iterator then.
    pub(super) fn store(self, vm: &mut Vm, item: Option<Value>) {
        write(vm, self.value, item.unwrap_or(Value::UNDEFINED));
        if item.is_none() {
            write(vm, self.iter + 2, Value::TRUE);
        }
    }
}

fn read(vm: &Vm, slot: usize) -> Value {
    vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED)
}

fn write(vm: &mut Vm, slot: usize, value: Value) {
    if let Some(register) = vm.regs.get_mut(slot) {
        *register = value;
    }
}

/// Runs one of the iterator instructions. They take two words, and a generator that runs in
/// between continues after both.
pub(crate) fn run_builtin(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    regs: BuiltinIter,
    instr_pc: u32,
) -> Result<Advanced, JsError> {
    let done = match op {
        ExtOp::IterOpen => open(vm, regs),
        ExtOp::IterStepPair => step_pair(vm, regs),
        ExtOp::IterStep => return step(vm, host, regs, instr_pc + 2),
        _ => skip_close(vm, host, regs)?,
    };
    Ok(if done { Advanced::Skip } else { Advanced::Call })
}

fn open(vm: &mut Vm, regs: BuiltinIter) -> bool {
    let source = read(vm, regs.value);
    if let Some(id) = source.as_object() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Array {
            if open_array(vm, id, header) {
                write(vm, regs.iter, Value::from_i32(0));
                write(vm, regs.iter + 1, source);
                return true;
            }
            return false;
        }
        if header.kind == ObjectKind::Map {
            let intact = map_is_intact(vm);
            return open_collection(vm, id, header, regs, vm.intrinsics.map_proto, intact);
        }
        if header.kind == ObjectKind::Set {
            let intact = set_is_intact(vm);
            return open_collection(vm, id, header, regs, vm.intrinsics.set_proto, intact);
        }
    }
    let Some(next) = resume::iterates_itself(vm, source) else {
        return false;
    };
    write(vm, regs.iter, source);
    write(vm, regs.iter + 1, next);
    true
}

fn open_array(vm: &mut Vm, id: ObjectId, header: ObjHeader) -> bool {
    header.proto == vm.intrinsics.array_proto
        && (header.shape == ShapeId::DENSE_ARRAY || own_entry(vm, id, iterator_atom()).is_none())
        && (is_intact(vm)
            || (creates_iterators(vm)
                && inherits_no_return(vm, vm.intrinsics.array_iterator.proto)))
}

#[inline(never)]
fn open_collection(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    regs: BuiltinIter,
    proto: Option<ObjectId>,
    intact: bool,
) -> bool {
    let plain = header.proto == proto && own_entry(vm, id, iterator_atom()).is_none() && intact;
    if plain {
        write(vm, regs.iter, encode_collection_cursor(0));
        write(vm, regs.iter + 1, Value::from_object(id));
    }
    plain
}

pub(super) const ARRAY_INTACT: u8 = 1;
pub(super) const MAP_INTACT: u8 = 2;
pub(crate) const ARRAY_SPECIES_INTACT: u8 = 4;
pub(crate) const ARRAY_CONCAT_INTACT: u8 = 8;
pub(super) const GENERATOR_INTACT: u8 = 16;
pub(super) const ASYNC_GENERATOR_INTACT: u8 = 32;
pub(super) const GENERATOR_RETURN_INTACT: u8 = 64;
pub(super) const SET_INTACT: u8 = 128;

/// Cached epoch and bitmask for unchanged built-in array, map, and set iteration prototypes.
/// Any write to a watched prototype bumps the epoch and invalidates this entry.
pub(crate) type KnownIteration = Option<(u64, ObjectId, u8)>;

/// Encodes a `Map` or `Set` sequence cursor as a negative number so `Array` positions (`>= 0`)
/// stay distinguishable without loading the iterable's heap header on every step.
#[inline(always)]
fn encode_collection_cursor(cursor: u64) -> Value {
    if let Ok(int) = i32::try_from(cursor) {
        Value::from_i32(!int)
    } else {
        Value::from_f64(-((cursor + 1) as f64))
    }
}

#[inline(always)]
fn decode_collection_cursor(value: Value) -> Option<u64> {
    if let Some(int) = value.as_i32() {
        (int < 0).then_some((!int) as u64)
    } else if value.is_f64() {
        let num = value.as_f64_unchecked();
        (num < 0.0).then_some((-num) as u64 - 1)
    } else {
        None
    }
}

pub(super) fn plain_generator_next(vm: &mut Vm, id: ObjectId) -> Option<Value> {
    let header = vm.heap.header(id);
    plain_generator_next_header(vm, header)
}

fn plain_generator_next_header(vm: &mut Vm, header: ObjHeader) -> Option<Value> {
    if header.kind != ObjectKind::Generator
        || header.shape != ShapeId::EMPTY
        || iteration_flags(vm) & GENERATOR_INTACT == 0
    {
        return None;
    }
    let gen_proto = vm.intrinsics.generator.proto?;
    let plain = match header.proto {
        Some(proto) if proto == gen_proto => true,
        Some(proto) => {
            let proto_header = vm.heap.header(proto);
            proto_header.kind == ObjectKind::Ordinary
                && proto_header.shape == ShapeId::EMPTY
                && proto_header.proto == Some(gen_proto)
        }
        None => false,
    };
    if !plain {
        return None;
    }
    Some(Value::from_object(vm.intrinsics.generator.next?))
}

/// Whether nothing has changed how `id` iterates: a page may replace the method that creates
/// the iterator, on the array or its prototype, or the `next` method of all array iterators.
pub(super) fn is_plain_array(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Array
        && header.proto == vm.intrinsics.array_proto
        && (header.shape == ShapeId::DENSE_ARRAY || own_entry(vm, id, iterator_atom()).is_none())
        && (is_intact(vm) || creates_iterators(vm))
}

/// Whether leaving a loop over an array early calls nothing. Array iterators inherit no
/// `return` method unless a page adds one.
fn has_no_return(vm: &mut Vm) -> bool {
    let start = vm.intrinsics.array_iterator.proto;
    is_intact(vm) || inherits_no_return(vm, start)
}

/// Whether built-in array and map iteration prototypes are unchanged since the last check.
/// Returns a `u8` bitmask so the cold check stays in one Wasm register without a stack slot.
#[inline]
fn iteration_flags(vm: &mut Vm) -> u8 {
    let epoch = vm.heap.shapes.global_proto_epoch();
    match vm.array_iteration {
        Some((seen, proto, flags)) if seen == epoch && Some(proto) == vm.intrinsics.array_proto => {
            flags
        }
        _ => check(vm),
    }
}

#[inline]
pub(crate) fn is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & ARRAY_INTACT != 0
}

#[inline]
fn map_is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & MAP_INTACT != 0
}

#[inline]
pub(crate) fn set_is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & SET_INTACT != 0
}

#[inline]
pub(crate) fn array_species_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & ARRAY_SPECIES_INTACT != 0
}

#[inline]
pub(crate) fn array_concat_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & ARRAY_CONCAT_INTACT != 0
}

#[inline(never)]
fn check(vm: &mut Vm) -> u8 {
    let (Some(arrays), Some(array_iter)) = (
        vm.intrinsics.array_proto,
        vm.intrinsics.array_iterator.proto,
    ) else {
        return 0;
    };
    let mut flags = 0u8;
    if creates_iterators(vm) && inherits_no_return(vm, Some(array_iter)) {
        flags |= ARRAY_INTACT;
    }
    let map_iter = vm.intrinsics.map_iterator.proto;
    if creates_map_iterators(vm) && inherits_no_return(vm, map_iter) {
        flags |= MAP_INTACT;
    }
    let set_iter = vm.intrinsics.set_iterator.proto;
    if creates_set_iterators(vm) && inherits_no_return(vm, set_iter) {
        flags |= SET_INTACT;
    }
    let (species_flags, array_ctor) = array::check_array_protocol_flags(vm, arrays);
    flags |= species_flags;
    if species_flags & ARRAY_CONCAT_INTACT != 0 {
        ic::watch(vm, arrays, None);
    } else {
        ic::watch(vm, arrays, Some(arrays));
    }
    if let Some(ctor) = array_ctor {
        ic::watch(vm, ctor, Some(ctor));
    }
    ic::watch(vm, array_iter, None);
    if let Some(map_proto) = vm.intrinsics.map_proto {
        ic::watch(vm, map_proto, Some(map_proto));
    }
    if let Some(iter) = map_iter {
        ic::watch(vm, iter, None);
    }
    if let Some(set_proto) = vm.intrinsics.set_proto {
        ic::watch(vm, set_proto, Some(set_proto));
    }
    if let Some(iter) = set_iter {
        ic::watch(vm, iter, None);
    }
    if let Some(gen_proto) = vm.intrinsics.generator.proto {
        if generators_intact(vm, gen_proto) {
            flags |= GENERATOR_INTACT;
            if holds_method(vm, gen_proto, Atom::RETURN, vm.intrinsics.generator_return) {
                flags |= GENERATOR_RETURN_INTACT;
            }
        }
        ic::watch(vm, gen_proto, None);
    }
    if let Some(async_gen_proto) = vm.intrinsics.async_generator.proto {
        if async_generators_intact(vm, async_gen_proto) {
            flags |= ASYNC_GENERATOR_INTACT;
        }
        ic::watch(vm, async_gen_proto, None);
    }
    let epoch = vm.heap.shapes.global_proto_epoch();
    vm.array_iteration = Some((epoch, arrays, flags));
    flags
}

fn holds_method(vm: &Vm, owner: ObjectId, name: Atom, expected: Option<ObjectId>) -> bool {
    own_entry(vm, owner, name).is_some_and(|entry| {
        !entry.flags.is_accessor() && entry.value.is_object() && entry.value.as_object() == expected
    })
}

fn generators_intact(vm: &Vm, gen_proto: ObjectId) -> bool {
    let header = vm.heap.header(gen_proto);
    let Some(iter_proto) = header.proto else {
        return false;
    };
    header.kind == ObjectKind::Ordinary
        && holds_method(vm, gen_proto, Atom::NEXT, vm.intrinsics.generator.next)
        && own_entry(vm, gen_proto, iterator_atom()).is_none()
        && vm.heap.header(iter_proto).kind == ObjectKind::Ordinary
        && holds_method(vm, iter_proto, iterator_atom(), vm.intrinsics.iterator_self)
}

fn async_generators_intact(vm: &Vm, async_gen_proto: ObjectId) -> bool {
    let header = vm.heap.header(async_gen_proto);
    let Some(async_iter_proto) = header.proto else {
        return false;
    };
    let async_iter = Atom::from_symbol(SYMBOL_ASYNC_ITERATOR);
    header.kind == ObjectKind::Ordinary
        && holds_method(
            vm,
            async_gen_proto,
            Atom::NEXT,
            vm.intrinsics.async_generator.next,
        )
        && own_entry(vm, async_gen_proto, async_iter).is_none()
        && vm.heap.header(async_iter_proto).kind == ObjectKind::Ordinary
        && holds_method(
            vm,
            async_iter_proto,
            async_iter,
            vm.intrinsics.async_iterator_self,
        )
}

fn creates_iterators(vm: &Vm) -> bool {
    let Some(array_proto) = vm.intrinsics.array_proto else {
        return false;
    };
    let IteratorIds { proto, next } = vm.intrinsics.array_iterator;
    holds_method(vm, array_proto, iterator_atom(), vm.intrinsics.array_values)
        && proto.is_some_and(|proto| holds_method(vm, proto, Atom::NEXT, next))
}

fn creates_map_iterators(vm: &Vm) -> bool {
    let Some(map_proto) = vm.intrinsics.map_proto else {
        return false;
    };
    holds_method(vm, map_proto, iterator_atom(), vm.intrinsics.map_entries)
        && vm.intrinsics.map_iterator.proto.is_some_and(|proto| {
            holds_method(vm, proto, Atom::NEXT, vm.intrinsics.map_iterator.next)
        })
}

fn creates_set_iterators(vm: &Vm) -> bool {
    let Some(set_proto) = vm.intrinsics.set_proto else {
        return false;
    };
    holds_method(vm, set_proto, iterator_atom(), vm.intrinsics.set_values)
        && vm.intrinsics.set_iterator.proto.is_some_and(|proto| {
            holds_method(vm, proto, Atom::NEXT, vm.intrinsics.set_iterator.next)
        })
}

fn inherits_no_return(vm: &Vm, start: Option<ObjectId>) -> bool {
    let mut current = start;
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Ordinary || own_entry(vm, id, Atom::RETURN).is_some() {
            return false;
        }
        current = header.proto;
    }
    true
}

/// Steps a register-backed `Map` or `Map.prototype.entries()` iterator into `(k, v)`.
/// Returns `true` when a pair was written; `false` falls back or marks exhaustion.
#[inline]
pub(in crate::vm) fn step_pair_fast(vm: &mut Vm, pin: Pin, word: u32, payload: u32) -> NonZeroI32 {
    let fallthrough = NonZeroI32::new(2).unwrap();
    let arg0 = decode_bx(word);
    let val_reg = usize::from(arg0 as u8);
    let iter_reg = usize::from(arg0 >> 8);
    let iterator = pin.reg(iter_reg);
    let source = pin.reg(iter_reg + 1);
    let pair = if let Some(mut cursor) = decode_collection_cursor(iterator) {
        if !is_intact(vm) {
            return fallthrough;
        }
        let Some(id) = source.as_object() else {
            return fallthrough;
        };
        let (kind, map_payload) = vm.heap.kind_payload_of(id);
        if kind != ObjectKind::Map {
            return fallthrough;
        }
        let entry = collections::keyed::next_entry(vm, map_payload, &mut cursor);
        pin.set_reg(iter_reg, encode_collection_cursor(cursor));
        entry
    } else if source.as_object() == vm.intrinsics.map_iterator.next && is_intact(vm) {
        match collections::keyed::map_entries_pair_step(vm, iterator) {
            Some(entry) => entry,
            None => return fallthrough,
        }
    } else {
        return fallthrough;
    };
    let Some((key, value)) = pair else {
        pin.set_reg(iter_reg + 2, Value::TRUE);
        return fallthrough;
    };
    pin.set_reg(val_reg, key);
    pin.set_reg(val_reg + 1, value);
    NonZeroI32::new(2 + super::super::sign_extend_24(payload) as i32).unwrap_or(fallthrough)
}

#[inline(never)]
pub(crate) fn step_pair(vm: &mut Vm, regs: BuiltinIter) -> bool {
    let (iterator, source) = (read(vm, regs.iter), read(vm, regs.iter + 1));
    let pair = if let Some(mut cursor) = decode_collection_cursor(iterator) {
        if !is_intact(vm) {
            return false;
        }
        let Some(id) = source.as_object() else {
            return false;
        };
        let (kind, payload) = vm.heap.kind_payload_of(id);
        if kind != ObjectKind::Map {
            return false;
        }
        let entry = collections::keyed::next_entry(vm, payload, &mut cursor);
        write(vm, regs.iter, encode_collection_cursor(cursor));
        entry
    } else if source.as_object() == vm.intrinsics.map_iterator.next && is_intact(vm) {
        let Some(entry) = collections::keyed::map_entries_pair_step(vm, iterator) else {
            return false;
        };
        entry
    } else {
        return false;
    };
    let Some((key, value)) = pair else {
        write(vm, regs.iter + 2, Value::TRUE);
        return false;
    };
    write(vm, regs.value, key);
    write(vm, regs.value + 1, value);
    true
}

#[inline(never)]
fn step_collection_cursor(
    vm: &mut Vm,
    iter_slot: usize,
    source: Value,
    mut cursor: u64,
) -> Option<Value> {
    let id = source.as_object()?;
    let (kind, payload) = vm.heap.kind_payload_of(id);
    match kind {
        ObjectKind::Map => {
            let entry = collections::keyed::next_entry(vm, payload, &mut cursor);
            write(vm, iter_slot, encode_collection_cursor(cursor));
            entry.map(|(k, v)| array_from_values(vm, &[k, v]))
        }
        ObjectKind::Set => {
            let item = collections::keyed::next_entry::<Value>(vm, payload, &mut cursor);
            write(vm, iter_slot, encode_collection_cursor(cursor));
            item
        }
        _ => None,
    }
}

fn step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    regs: BuiltinIter,
    resume_pc: u32,
) -> Result<Advanced, JsError> {
    let (iterator, next) = (read(vm, regs.iter), read(vm, regs.iter + 1));
    // An iterator from a page is always an object, so only a loop over an array has a number.
    let item = if let Some(position) = iterator.as_i32().filter(|&pos| pos >= 0) {
        write(vm, regs.iter, Value::from_i32(position.saturating_add(1)));
        array_item(vm, host, next, position)?
    } else if let Some(cursor) = decode_collection_cursor(iterator) {
        step_collection_cursor(vm, regs.iter, next, cursor)
    } else if let Some(generator) = resume::original(vm, iterator, next) {
        match resume::step_loop(vm, host, generator, resume_pc)? {
            Step::Item(item) => item,
            Step::Running => return Ok(Advanced::Pushed),
            Step::Call => return Ok(Advanced::Call),
            Step::Unhandled => return Ok(Advanced::Unhandled),
        }
    } else {
        let Some(item) = advance_builtin(vm, host, iterator, next)? else {
            return Ok(Advanced::Call);
        };
        item
    };
    regs.store(vm, item);
    Ok(Advanced::Skip)
}

/// Returns the next item of a built-in iterator, which is `None` at its end. The outer `None`
/// stands for a `next` method of the page, which has to be called.
#[inline]
pub(crate) fn advance_builtin(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
) -> Result<Option<Option<Value>>, JsError> {
    let intrinsics = &vm.intrinsics;
    let item = match next.as_object() {
        None => return Ok(None),
        id if id == intrinsics.array_iterator.next => array::iterator_step(vm, host, iterator)?,
        id if id == intrinsics.map_iterator.next => collections::map_iterator_step(vm, iterator)?,
        id if id == intrinsics.set_iterator.next => collections::set_iterator_step(vm, iterator)?,
        Some(_) => {
            let Some(generator) = resume::original(vm, iterator, next) else {
                return Ok(None);
            };
            return resume::advance(vm, host, generator);
        }
    };
    Ok(Some(item))
}

pub(super) fn array_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array: Value,
    position: i32,
) -> Result<Option<Value>, JsError> {
    let stored = array
        .as_object()
        .and_then(|id| vm.heap.elements_of(id))
        .and_then(|elements| vm.heap.elements.get_elem(elements, position as u32))
        .filter(|value| !value.is_empty());
    if stored.is_some() {
        return Ok(stored);
    }
    let length = property::get_property(vm, host, array, Atom::LENGTH)?;
    if f64::from(position) >= length.as_f64().unwrap_or(0.0) {
        return Ok(None);
    }
    property::get_element(vm, host, array, Value::from_i32(position)).map(Some)
}

/// A `return` method that appeared during the loop has to run on a real iterator, which then
/// continues where the loop stopped.
fn skip_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    regs: BuiltinIter,
) -> Result<bool, JsError> {
    let raw = read(vm, regs.iter);
    if let Some(position) = raw.as_i32().filter(|&pos| pos >= 0) {
        if has_no_return(vm) {
            return Ok(true);
        }
        let array = read(vm, regs.iter + 1);
        let iterator = array::iterator_at(vm, host, array, position)?;
        write(vm, regs.iter, iterator);
        return Ok(false);
    }
    Ok(skip_close_collection(vm, raw, regs))
}

#[inline(never)]
fn skip_close_collection(vm: &mut Vm, raw: Value, regs: BuiltinIter) -> bool {
    let Some(cursor) = decode_collection_cursor(raw) else {
        return false;
    };
    let source = read(vm, regs.iter + 1);
    let Some(id) = source.as_object() else {
        return false;
    };
    let (intact, proto) = match vm.heap.kind_of(id) {
        ObjectKind::Map => (map_is_intact(vm), vm.intrinsics.map_iterator.proto),
        ObjectKind::Set => (set_is_intact(vm), vm.intrinsics.set_iterator.proto),
        _ => return false,
    };
    if intact || inherits_no_return(vm, proto) {
        return true;
    }
    let iterator = match vm.heap.kind_of(id) {
        ObjectKind::Map => collections::keyed::map_iterator_at(vm, source, cursor),
        ObjectKind::Set => collections::keyed::set_iterator_at(vm, source, cursor),
        _ => return false,
    };
    write(vm, regs.iter, iterator);
    false
}

/// Remembers an iterator prototype while its `next` method is still the original.
pub(crate) fn iterator_ids(vm: &Vm, proto: ObjectId) -> IteratorIds {
    let next = own_entry(vm, proto, Atom::NEXT).and_then(|entry| entry.value.as_object());
    IteratorIds {
        proto: Some(proto),
        next,
    }
}

#[inline(never)]
fn open_other_fast(vm: &mut Vm, source: Value, header: ObjHeader) -> Option<(Value, Value)> {
    match header.kind {
        ObjectKind::Generator => Some((source, plain_generator_next_header(vm, header)?)),
        ObjectKind::Map
            if header.shape == ShapeId::EMPTY
                && header.proto == vm.intrinsics.map_proto
                && map_is_intact(vm) =>
        {
            Some((encode_collection_cursor(0), source))
        }
        ObjectKind::Set
            if header.shape == ShapeId::EMPTY
                && header.proto == vm.intrinsics.set_proto
                && set_is_intact(vm) =>
        {
            Some((encode_collection_cursor(0), source))
        }
        _ => None,
    }
}

/// Opens an untouched array, generator, map, or set cursor without `exec_ext` or `own_entry`.
/// Returns the jump distance past the fallback, or `None` for any other iterable.
#[inline]
pub(in crate::vm) fn open_array_fast(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
) -> Option<NonZeroI32> {
    let arg0 = decode_bx(word);
    let source = pin.reg(usize::from(arg0 as u8));
    let id = source.as_object()?;
    let header = vm.heap.header(id);
    let (iter, next) = if header.kind == ObjectKind::Array {
        if header.shape != ShapeId::DENSE_ARRAY
            || header.proto != vm.intrinsics.array_proto
            || !is_intact(vm)
        {
            return None;
        }
        (Value::from_i32(0), source)
    } else {
        open_other_fast(vm, source, header)?
    };
    let iter_slot = usize::from(arg0 >> 8);
    let step = NonZeroI32::new(2 + super::super::sign_extend_24(payload) as i32)?;
    pin.set_reg(iter_slot, iter);
    pin.set_reg(iter_slot + 1, next);
    Some(step)
}

/// Opens an untouched async generator without `exec_ext` or a `[Symbol.asyncIterator]` call.
/// Returns the jump distance past the fallback, or 2 to run the fallback JS bytecode.
#[inline(never)]
pub(in crate::vm) fn open_async_iter_fast(
    vm: &mut Vm,
    base: usize,
    word: u32,
    payload: u32,
) -> NonZeroI32 {
    let fallthrough = NonZeroI32::new(2).unwrap();
    let arg0 = decode_bx(word);
    let Some(source) = vm.regs.get(base + usize::from(arg0 as u8)).copied() else {
        return fallthrough;
    };
    let Some(id) = source.as_object() else {
        return fallthrough;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Generator || header.shape != ShapeId::EMPTY {
        return fallthrough;
    }
    if iteration_flags(vm) & ASYNC_GENERATOR_INTACT == 0 {
        return fallthrough;
    }
    let Some(async_gen_proto) = vm.intrinsics.async_generator.proto else {
        return fallthrough;
    };
    let plain = match header.proto {
        Some(proto) if proto == async_gen_proto => true,
        Some(proto) => {
            let proto_header = vm.heap.header(proto);
            proto_header.kind == ObjectKind::Ordinary
                && proto_header.shape == ShapeId::EMPTY
                && proto_header.proto == Some(async_gen_proto)
        }
        None => false,
    };
    let Some(next) = vm.intrinsics.async_generator.next else {
        return fallthrough;
    };
    let iter_slot = base + usize::from(arg0 >> 8);
    if !plain || iter_slot + 1 >= vm.regs.len() {
        return fallthrough;
    }
    vm.regs[iter_slot] = source;
    vm.regs[iter_slot + 1] = Value::from_object(next);
    NonZeroI32::new(2 + super::super::sign_extend_24(payload) as i32).unwrap_or(fallthrough)
}

#[inline(never)]
fn close_plain_generator_fast(vm: &mut Vm, id: ObjectId) -> bool {
    if iteration_flags(vm) & GENERATOR_RETURN_INTACT == 0 {
        return false;
    }
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Generator || header.shape != ShapeId::EMPTY {
        return false;
    }
    let Some(gen_proto) = vm.intrinsics.generator.proto else {
        return false;
    };
    let plain = match header.proto {
        Some(proto) if proto == gen_proto => true,
        Some(proto) => {
            let proto_header = vm.heap.header(proto);
            proto_header.kind == ObjectKind::Ordinary
                && proto_header.shape == ShapeId::EMPTY
                && proto_header.proto == Some(gen_proto)
        }
        None => false,
    };
    if !plain {
        return false;
    }
    let payload = header.payload as u32;
    match super::resume::try_discard_parked(vm, id) {
        Some(true) => {
            super::gen_impl::complete_generator(vm, payload);
            true
        }
        Some(false) => false,
        None => {
            let Some(data) = vm.heap.generators.get_raw(payload) else {
                return false;
            };
            let closable = !data.is_async_queue()
                && match data.state {
                    GeneratorState::Completed | GeneratorState::SuspendedStart => true,
                    GeneratorState::SuspendedYield => {
                        data.flags & (GEN_FLAG_YIELDSTAR | GEN_FLAG_INITIAL) == 0
                            && data.reg & YIELD_RETURN_PATH == 0
                    }
                    GeneratorState::Executing => false,
                };
            if closable {
                super::gen_impl::complete_generator(vm, payload);
            }
            closable
        }
    }
}

/// Skips `IteratorClose` for an active array cursor when no `return` method exists.
/// Falls back to `exec_ext` when prototypes changed or the iterator is not an array.
#[inline]
pub(in crate::vm) fn skip_close_array_fast(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
) -> Option<NonZeroI32> {
    let iter_slot = usize::from(decode_bx(word) >> 8);
    let raw = pin.reg(iter_slot);
    if let Some(id) = raw.as_object() {
        if !close_plain_generator_fast(vm, id) {
            return None;
        }
        return NonZeroI32::new(2 + super::super::sign_extend_24(payload) as i32);
    }
    let intact = if raw.as_i32().is_some_and(|pos| pos >= 0) {
        is_intact(vm)
    } else if decode_collection_cursor(raw).is_some() {
        let source = pin.reg(iter_slot + 1).as_object();
        match source.map(|id| vm.heap.kind_of(id)) {
            Some(ObjectKind::Map) => map_is_intact(vm),
            Some(ObjectKind::Set) => set_is_intact(vm),
            _ => false,
        }
    } else {
        false
    };
    if !intact {
        return None;
    }
    NonZeroI32::new(2 + super::super::sign_extend_24(payload) as i32)
}

/// Steps a register-backed `Set` cursor from `step_object_iter` without entering `exec_ext`.
/// Leaves `Map` cursors to `exec_ext` because pair array creation can allocate and trigger GC.
#[inline(never)]
pub(super) fn step_set_iter(
    vm: &mut Vm,
    base: usize,
    iter: usize,
    arg0: u16,
    payload: u32,
    source: Value,
    mut cursor: u64,
) -> i32 {
    let Some(id) = source.as_object() else {
        return -1;
    };
    let (kind, set_payload) = vm.heap.kind_payload_of(id);
    let val_slot = base + usize::from(arg0 as u8);
    if kind != ObjectKind::Set || iter + 2 >= vm.regs.len() || val_slot >= vm.regs.len() {
        return -1;
    }
    let item = collections::keyed::next_entry::<Value>(vm, set_payload, &mut cursor);
    let base_delta = 2 + super::super::sign_extend_24(payload) as i32;
    let skip = ((payload >> 24) & 1) as i32 * i32::from(item.is_some());
    let step = base_delta + skip;
    if step <= 0 {
        return -1;
    }
    vm.regs[iter] = encode_collection_cursor(cursor);
    vm.regs[val_slot] = item.unwrap_or(Value::UNDEFINED);
    if item.is_none() {
        vm.regs[iter + 2] = Value::TRUE;
    }
    step
}

/// Steps a packed array cursor straight from dispatch without `exec_ext` or `Result`.
/// Holes, sparse arrays, dict-shaped lengths, and other iterators fall back to `exec_ext`.
#[inline(never)]
pub(in crate::vm) fn step_array_iter(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
    iter_val: Value,
) -> Option<NonZeroI32> {
    let pos = iter_val.as_i32()?;
    if pos < 0 {
        return None;
    }
    let arg0 = decode_bx(word);
    let iter_reg = usize::from(arg0 >> 8);
    let id = pin.reg(iter_reg + 1).as_object()?;
    let index = pos as usize;
    let item = match vm
        .heap
        .elements_of(id)
        .and_then(|eid| vm.heap.elements.get(eid))
    {
        Some(ElementsKind::PackedI32(data)) => data.get(index).map(|&v| Value::from_i32(v)),
        Some(ElementsKind::PackedF64(data)) => data.get(index).map(|&v| Value::from_f64(v)),
        Some(ElementsKind::PackedValues(data)) => match data.get(index) {
            Some(&v) if !v.is_empty() => Some(v),
            Some(_) => return None,
            None => None,
        },
        Some(ElementsKind::InlineI32 { len, data }) => ElementsKind::inline_i32_slice(*len, data)
            .get(index)
            .map(|&v| Value::from_i32(v)),
        Some(ElementsKind::InlineValue(value)) => (index == 0).then_some(*value),
        Some(ElementsKind::Empty) | None => None,
        Some(ElementsKind::Sparse(_)) => return None,
    };
    let val_reg = usize::from(arg0 as u8);
    let base_delta = 2 + super::super::sign_extend_24(payload) as i32;
    if let Some(value) = item {
        let skip = ((payload >> 24) & 1) as i32;
        let step = NonZeroI32::new(base_delta + skip)?;
        pin.set_reg(iter_reg, Value::from_i32(pos.saturating_add(1)));
        pin.set_reg(val_reg, value);
        return Some(step);
    }
    if vm.heap.kind_of(id) != ObjectKind::Array || vm.heap.shape_of(id) == ShapeId::DICT {
        return None;
    }
    let step = NonZeroI32::new(base_delta)?;
    pin.set_reg(iter_reg, Value::from_i32(pos.saturating_add(1)));
    pin.set_reg(val_reg, Value::UNDEFINED);
    pin.set_reg(iter_reg + 2, Value::TRUE);
    Some(step)
}

#[inline]
pub(in crate::vm) fn unpack_array_fast(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
) -> Option<NonZeroI32> {
    let delta = super::super::sign_extend_24(payload) as i32;
    let miss = (delta != 0).then(|| NonZeroI32::new(2).unwrap());
    let arg0 = decode_bx(word);
    let source = pin.reg(usize::from(arg0 as u8));
    let Some(id) = source.as_object() else {
        return miss;
    };
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return miss;
    };
    if ((word3 >> 16) & 0xFF) as u8 != ObjectKind::Array as u8
        || ShapeId(word0 as u32) != ShapeId::DENSE_ARRAY
        || ObjectId::from_raw((word0 >> 32) as u32) != vm.intrinsics.array_proto
        || !is_intact(vm)
    {
        return miss;
    }
    let count = (payload >> 24) as usize;
    let dst = usize::from(arg0 >> 8);
    let elements = ElementsId::from_raw(word1 as u32);
    // For `ShapeId::DENSE_ARRAY`, `None`/`Empty` elements always imply length 0 because
    // `new Array(n)` and `length = n` allocate `PackedValues` or `Sparse` storage.
    let kind = elements.and_then(|eid| vm.heap.elements.get(eid));
    match kind {
        Some(ElementsKind::InlineI32 { len, data }) => {
            let items = ElementsKind::inline_i32_slice(*len, data);
            for i in 0..count {
                let value = items
                    .get(i)
                    .map_or(Value::UNDEFINED, |&v| Value::from_i32(v));
                pin.set_reg(dst + i, value);
            }
        }
        Some(ElementsKind::InlineValue(value)) => {
            if value.is_empty() {
                return miss;
            }
            for i in 0..count {
                let value = if i == 0 { *value } else { Value::UNDEFINED };
                pin.set_reg(dst + i, value);
            }
        }
        Some(ElementsKind::PackedI32(data)) => {
            for i in 0..count {
                let value = data
                    .get(i)
                    .map_or(Value::UNDEFINED, |&v| Value::from_i32(v));
                pin.set_reg(dst + i, value);
            }
        }
        Some(ElementsKind::PackedF64(data)) => {
            for i in 0..count {
                let value = data
                    .get(i)
                    .map_or(Value::UNDEFINED, |&v| Value::from_f64(v));
                pin.set_reg(dst + i, value);
            }
        }
        Some(ElementsKind::PackedValues(data)) => {
            let end = count.min(data.len());
            if data[..end].iter().any(|v| v.is_empty()) {
                return miss;
            }
            for i in 0..count {
                let value = data.get(i).copied().unwrap_or(Value::UNDEFINED);
                pin.set_reg(dst + i, value);
            }
        }
        Some(ElementsKind::Empty) | None => {
            for i in 0..count {
                pin.set_reg(dst + i, Value::UNDEFINED);
            }
        }
        Some(ElementsKind::Sparse(_)) => return miss,
    }
    Some(NonZeroI32::new(2 + delta).unwrap_or_else(|| NonZeroI32::new(2).unwrap()))
}
