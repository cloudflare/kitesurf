// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Built-in iterators, advanced without a call of `next` and without a result object. A loop
//! over an array has no iterator at all: it keeps a position where others keep an object.

use core::num::NonZeroI32;
#[cfg(feature = "gc_zeal")]
use alloc::vec;

use super::resume::Step;
use super::*;
use crate::builtins::object::own_entry;
use crate::builtins::{array, collections};
use crate::compiler::bytecode::{ExtOp, decode_bx};
use crate::realm::IteratorIds;
use crate::vm::dispatch_cold::Pin;
use crate::vm::ic;

mod fast;
mod intact;
mod unpack;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod fast_tests;
#[cfg(test)]
mod method_cursor_tests;
#[cfg(test)]
mod unpack_tests;
#[cfg(test)]
mod set_tests;

pub(in crate::vm) use fast::{
    open_array_fast, open_async_iter_fast, skip_close_array_fast, step_array_iter,
    unpack_array_fast,
};
pub(in crate::vm) use unpack::unpack_array_builtin;

pub(crate) use intact::{
    ARRAY_CONCAT_INTACT, ARRAY_SPECIES_INTACT, KnownIteration, array_concat_intact,
    array_species_intact, is_intact, iterator_ids, map_is_intact, plain_array_like_len,
    plain_typed_array, regexp_iter_self_intact, set_is_intact, string_is_intact,
    typed_array_species_intact,
};
pub(super) use intact::{
    ARRAY_ITER_SELF_INTACT, ARRAY_METHODS_INTACT, ASYNC_GENERATOR_INTACT, GENERATOR_RETURN_INTACT,
    MAP_ITER_SELF_INTACT, MAP_METHODS_INTACT, REGEXP_ITER_SELF_INTACT, SET_ITER_SELF_INTACT,
    SET_METHODS_INTACT, TYPED_ARRAY_INTACT, array_iter_self_intact, is_plain_array,
    is_plain_array_header, map_iter_self_intact, plain_generator_next,
};
pub(crate) use intact::set_iter_self_intact;
#[cfg(test)]
pub(super) use intact::{ARRAY_INTACT, GENERATOR_INTACT, MAP_INTACT, SET_INTACT, STRING_INTACT};
pub(in crate::vm::iter) use intact::typed_array_is_intact;
pub(in crate::vm::iter) use intact::generator_is_intact;
use intact::{
    creates_iterators, has_no_return, inherits_no_return, iteration_flags,
    plain_generator_next_header,
};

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

/// A `String` iterator at `position`, for closing a loop that a page gave a `return` method.
#[inline(never)]
fn string_iterator_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    position: i32,
) -> Result<Value, JsError> {
    let iterator = if collections::string_fast_path_ok(vm)
        && let Some(method) = super::gen_impl::hidden_global(vm, "__ks_string_iter_fn")
    {
        vm.call_value(method, source, &[], host)?
    } else {
        super::protocol::get_iterator(vm, host, source)?.0
    };
    let index = Atom::STRING_ITER_INDEX;
    crate::vm::set_property(vm, host, iterator, index, Value::from_i32(position), false)?;
    Ok(iterator)
}

fn open(vm: &mut Vm, regs: BuiltinIter) -> bool {
    let source = read(vm, regs.value);
    if let Some(id) = source.as_string() {
        if !string_is_intact(vm) {
            return false;
        }
        vm.heap.strings.flatten(id);
        write(vm, regs.iter, Value::from_i32(0));
        write(vm, regs.iter + 1, source);
        return true;
    }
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

pub(super) const CURSOR_MASK: u32 = 0x0FFF_FFFF;
pub(super) const KEPT_ARGS_TAG: u8 = 4;
const WIDE_TAG_SHIFT: u32 = 40;

/// Encodes a `Map` or `Set` sequence cursor as a negative number so `Array` positions (`>= 0`)
/// stay distinguishable without loading the iterable's heap header on every step.
#[inline(always)]
fn encode_collection_cursor(cursor: u64) -> Value {
    encode_tagged_cursor(0, cursor)
}

/// A cursor above the 28 bits left beside the tag must not run into the tag: it becomes a negative
/// double with the tag above bit 40, which only the slow path reads.
#[inline(always)]
fn encode_tagged_cursor(tag: u8, cursor: u64) -> Value {
    if cursor <= u64::from(CURSOR_MASK) {
        Value::from_i32(!(((u32::from(tag) << 28) | (cursor as u32)) as i32))
    } else {
        Value::from_f64(-(((u64::from(tag) << WIDE_TAG_SHIFT | cursor) + 1) as f64))
    }
}

#[inline(always)]
fn decode_tagged_cursor(value: Value) -> Option<(u8, u64)> {
    if let Some(int) = value.as_i32() {
        let raw = (!int) as u32;
        return (int < 0).then_some(((raw >> 28) as u8, u64::from(raw & CURSOR_MASK)));
    }
    let num = value.is_f64().then(|| value.as_f64_unchecked())?;
    let wide = (num < 0.0).then(|| (-num) as u64 - 1)?;
    Some((
        (wide >> WIDE_TAG_SHIFT) as u8,
        wide & ((1 << WIDE_TAG_SHIFT) - 1),
    ))
}

#[inline(always)]
fn decode_collection_cursor(value: Value) -> Option<u64> {
    decode_tagged_cursor(value).and_then(|(tag, cursor)| (tag == 0).then_some(cursor))
}

/// Steps a register-backed `Map` or `Map.prototype.entries()` iterator into `(k, v)`.
/// Returns the word offset past the fallback when a pair is yielded, or `2` otherwise.
#[inline]
pub(in crate::vm) fn step_pair_fast(vm: &mut Vm, pin: Pin, word: u32, payload: u32) -> NonZeroI32 {
    let fallthrough = NonZeroI32::new(2).unwrap();
    let arg0 = decode_bx(word);
    let val_reg = usize::from(arg0 as u8);
    let iter_reg = usize::from(arg0 >> 8);
    let iterator = pin.reg(iter_reg);
    let source = pin.reg(iter_reg + 1);
    let Some(int) = iterator.as_i32() else {
        return step_pair_other(vm, pin, word, payload, iterator, source);
    };
    let raw = (!int) as u32;
    if int >= 0 || raw > CURSOR_MASK || !is_intact(vm) {
        return fallthrough;
    }
    let Some(id) = source.as_object() else {
        return fallthrough;
    };
    let (kind, map_payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Map {
        return fallthrough;
    }
    let mut cursor = u64::from(raw);
    let Some((key, value)) = collections::keyed::next_entry(vm, map_payload, &mut cursor) else {
        pin.set_reg(iter_reg + 2, Value::TRUE);
        return fallthrough;
    };
    pin.set_reg(iter_reg, encode_collection_cursor(cursor));
    pin.set_reg(val_reg, key);
    pin.set_reg(val_reg + 1, value);
    NonZeroI32::new(2 + super::super::sign_extend_24(payload) as i32).unwrap_or(fallthrough)
}

/// Out-of-line pair step for wide `f64` cursors and explicit `Map.prototype.entries()`
/// iterators so `step_pair_fast` stays compact in `vm::ext::exec` on 32-bit cursors.
#[inline(never)]
fn step_pair_other(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
    iterator: Value,
    source: Value,
) -> NonZeroI32 {
    let fallthrough = NonZeroI32::new(2).unwrap();
    let arg0 = decode_bx(word);
    let val_reg = usize::from(arg0 as u8);
    let iter_reg = usize::from(arg0 >> 8);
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
#[rustfmt::skip]
fn step_collection_cursor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iter_slot: usize,
    source: Value, tag: u8, mut cursor: u64) -> Result<Option<Value>, JsError> {
    if tag == KEPT_ARGS_TAG {
        // The frame's count is fixed at the call and always fits the registers of this frame.
        // Wide cursors take this path too, so it reads the same frame count as the fast path.
        let argc = vm.frames.last().map_or(0, |frame| u64::from(frame.argc()));
        if cursor >= argc {
            return Ok(None);
        }
        write(vm, iter_slot, encode_tagged_cursor(KEPT_ARGS_TAG, cursor + 1));
        return Ok(Some(read(vm, vm.top_reg_base() + 1 + cursor as usize)));
    }
    let Some(id) = source.as_object() else { return Ok(None); };
    let (kind, payload) = vm.heap.kind_payload_of(id);
    match kind {
        ObjectKind::Map => Ok(fast::step_map_cursor(vm, iter_slot, payload, tag, &mut cursor)),
        ObjectKind::Set => {
            let item = collections::keyed::next_entry::<Value>(vm, payload, &mut cursor);
            write(vm, iter_slot, encode_tagged_cursor(tag, cursor));
            Ok(item.map(|v| if tag == 3 { pair_array(vm, v, v) } else { v }))
        }
        ObjectKind::Array | ObjectKind::Ordinary => {
            let length = property::get_property(vm, host, source, Atom::LENGTH)?;
            let len = crate::builtins::string::to_length(vm, host, length)?;
            if (cursor as f64) >= len { return Ok(None); }
            if kind == ObjectKind::Ordinary {
                write(vm, iter_slot, encode_collection_cursor(cursor + 1));
                let key = Value::from_number(cursor as f64);
                return property::get_element(vm, host, source, key).map(Some);
            }
            write(vm, iter_slot, encode_tagged_cursor(tag, cursor + 1));
            let index = Value::from_number(cursor as f64);
            if tag == 1 { return Ok(Some(index)); }
            let elem = property::get_element(vm, host, source, index)?;
            Ok(Some(pair_array(vm, index, elem)))
        }
        _ => Ok(None),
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
        if let Some(id) = next.as_string() {
            let found = vm.heap.strings.next_code_point(id, position as u32);
            if let Some((_, end)) = found {
                write(vm, regs.iter, Value::from_i32(end as i32));
            }
            found.map(|(piece, _)| Value::from_string(piece))
        } else if next
            .as_object()
            .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::TypedArray)
        {
            let item = typed_array_item(vm, next, position)?;
            write(vm, regs.iter, Value::from_i32(position.saturating_add(1)));
            item
        } else {
            write(vm, regs.iter, Value::from_i32(position.saturating_add(1)));
            array_item(vm, host, next, position)?
        }
    } else if let Some((tag, cursor)) = decode_tagged_cursor(iterator) {
        step_collection_cursor(vm, host, regs.iter, next, tag, cursor)?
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
        id if id == intrinsics.regexp_iterator.next => {
            crate::builtins::regexp::match_all_iter_step(vm, host, iterator)?
        }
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

/// Returns the next value of a typed array cursor at `position`, or `None` at its end.
/// A detached buffer throws before the caller advances the cursor.
pub(super) fn typed_array_item(
    vm: &mut Vm,
    source: Value,
    position: i32,
) -> Result<Option<Value>, JsError> {
    let Some(id) = source.as_object() else {
        return Ok(None);
    };
    let Some(len) = crate::builtins::typed_array::view::iteration_length(vm, source)? else {
        return Ok(None);
    };
    if position as u64 >= len {
        return Ok(None);
    }
    Ok(property::typed_array_get(vm, id, position as u32))
}

#[inline]
pub(in crate::vm::iter) fn pair_array(vm: &mut Vm, a: Value, b: Value) -> Value {
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap.alloc_pair_array(a, b, vm.intrinsics.array_proto)
    }
    #[cfg(feature = "gc_zeal")]
    {
        let base = vm.enter_roots();
        if a.is_gc_managed() {
            vm.root_temp(a);
        }
        if b.is_gc_managed() {
            vm.root_temp(b);
        }
        let kind = if a.is_i32() && b.is_i32() {
            ElementsKind::InlineI32 {
                len: 2,
                data: [a.as_i32_unchecked(), b.as_i32_unchecked(), 0],
            }
        } else {
            let items = vec![a, b];
            ElementsKind::PackedValues(items)
        };
        let array = new_array(vm, kind);
        vm.exit_roots(base);
        array
    }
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
        let source = read(vm, regs.iter + 1);
        let iterator = if source.as_string().is_some() {
            if string_is_intact(vm) {
                return Ok(true);
            }
            string_iterator_at(vm, host, source, position)?
        } else {
            if has_no_return(vm) {
                return Ok(true);
            }
            array::iterator_at(vm, host, source, position)?
        };
        write(vm, regs.iter, iterator);
        return Ok(false);
    }
    skip_close_collection(vm, host, raw, regs)
}

#[inline(never)]
#[rustfmt::skip]
fn skip_close_collection(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, raw: Value,
    regs: BuiltinIter) -> Result<bool, JsError> {
    let Some((tag, cursor)) = decode_tagged_cursor(raw) else { return Ok(false); };
    if tag == KEPT_ARGS_TAG {
        if is_intact(vm) || inherits_no_return(vm, vm.intrinsics.array_iterator.proto) {
            return Ok(true);
        }
        let Some(frame) = vm.frames.last().copied() else { return Ok(false); };
        let base = vm.enter_roots();
        let outcome = crate::vm::arguments::create(vm, host, frame.reg_base() as usize, frame, 0)
            .and_then(|args_obj| {
                vm.root_temp(args_obj);
                array::iterator_at(vm, host, args_obj, cursor as i32)
            });
        vm.exit_roots(base);
        let iterator = outcome?;
        write(vm, regs.iter, iterator);
        return Ok(false);
    }
    let source = read(vm, regs.iter + 1);
    let Some(id) = source.as_object() else { return Ok(false); };
    let kind = vm.heap.kind_of(id);
    let (intact, proto) = match kind {
        ObjectKind::Map => (map_is_intact(vm), vm.intrinsics.map_iterator.proto),
        ObjectKind::Set => (set_is_intact(vm), vm.intrinsics.set_iterator.proto),
        ObjectKind::Array | ObjectKind::Ordinary => {
            (is_intact(vm), vm.intrinsics.array_iterator.proto)
        }
        _ => return Ok(false),
    };
    if intact || inherits_no_return(vm, proto) { return Ok(true); }
    let iterator = match kind {
        ObjectKind::Map => collections::keyed::map_iterator_at_kind(vm, source, cursor,
            match tag {
                1 => collections::weak::MAP_KEYS, 2 => collections::weak::MAP_VALUES,
                _ => collections::weak::MAP_ENTRIES,
            }),
        ObjectKind::Set => collections::keyed::set_iterator_at_kind(vm, source, cursor,
            if tag == 3 { collections::weak::SET_ENTRIES } else { collections::weak::SET_VALUES }),
        ObjectKind::Array => {
            let iter_kind = if tag == 1 { 0 } else { 2 };
            array::iterator_at_kind(vm, host, source, cursor as i32, iter_kind)?
        }
        ObjectKind::Ordinary => array::iterator_at(vm, host, source, cursor as i32)?,
        _ => return Ok(false),
    };
    write(vm, regs.iter, iterator);
    Ok(false)
}
