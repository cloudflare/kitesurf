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
use crate::compiler::bytecode::{ExtOp, decode_bx};
use crate::realm::IteratorIds;
use crate::vm::dispatch_cold::Pin;
use crate::vm::ic;

mod fast;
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
pub(super) use fast::step_cursor_iter;
pub(in crate::vm) use unpack::unpack_array_builtin;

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

pub(super) const ARRAY_INTACT: u32 = 1;
pub(super) const MAP_INTACT: u32 = 2;
pub(crate) const ARRAY_SPECIES_INTACT: u32 = 4;
pub(crate) const ARRAY_CONCAT_INTACT: u32 = 8;
pub(super) const GENERATOR_INTACT: u32 = 16;
pub(super) const ASYNC_GENERATOR_INTACT: u32 = 32;
pub(super) const GENERATOR_RETURN_INTACT: u32 = 64;
pub(super) const SET_INTACT: u32 = 128;
pub(super) const STRING_INTACT: u32 = 256;
pub(super) const ARRAY_ITER_SELF_INTACT: u32 = 512;
pub(super) const MAP_ITER_SELF_INTACT: u32 = 1024;
pub(super) const SET_ITER_SELF_INTACT: u32 = 2048;
pub(super) const TYPED_ARRAY_INTACT: u32 = 4096;
pub(super) const ARRAY_METHODS_INTACT: u32 = 8192;
pub(super) const MAP_METHODS_INTACT: u32 = 16384;
pub(super) const SET_METHODS_INTACT: u32 = 32768;
pub(super) const REGEXP_ITER_SELF_INTACT: u32 = 65536;

/// Cached epoch and bitmask for unchanged built-in iteration prototypes. Any write to a
/// watched prototype bumps the epoch and invalidates this entry.
pub(crate) type KnownIteration = Option<(u64, ObjectId, u32)>;

pub(super) const CURSOR_MASK: u32 = 0x0FFF_FFFF;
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

/// Whether built-in iteration prototypes are unchanged since the last check. Returns a
/// `u32` bitmask so the cold check stays in one Wasm register without a stack slot.
#[inline]
fn iteration_flags(vm: &mut Vm) -> u32 {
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
pub(crate) fn map_is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & MAP_INTACT != 0
}

#[inline]
pub(crate) fn set_is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & SET_INTACT != 0
}

#[inline]
pub(super) fn array_iter_self_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & ARRAY_ITER_SELF_INTACT != 0
}

#[inline]
pub(super) fn map_iter_self_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & MAP_ITER_SELF_INTACT != 0
}

#[inline]
pub(super) fn set_iter_self_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & SET_ITER_SELF_INTACT != 0
}

#[inline]
pub(crate) fn regexp_iter_self_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & REGEXP_ITER_SELF_INTACT != 0
}

/// Whether strings still iterate the built-in way, with no `return` to call on an early end.
#[inline]
pub(crate) fn string_is_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & STRING_INTACT != 0
}

#[inline]
pub(crate) fn array_species_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & ARRAY_SPECIES_INTACT != 0
}

#[inline]
pub(crate) fn array_concat_intact(vm: &mut Vm) -> bool {
    iteration_flags(vm) & ARRAY_CONCAT_INTACT != 0
}

/// Whether `String.prototype[Symbol.iterator]` and the `next` of string iterators are still
/// the ones the realm installed, found through the globals that installation recorded.
fn creates_string_iterators(vm: &mut Vm, iter_proto: Option<ObjectId>) -> bool {
    let (Some(string_proto), Some(iter_proto)) = (vm.intrinsics.string_proto, iter_proto) else {
        return false;
    };
    let iter_fn = super::gen_impl::hidden_global(vm, "__ks_string_iter_fn");
    let iter_next = super::gen_impl::hidden_global(vm, "__ks_string_iter_next");
    holds_method(
        vm,
        string_proto,
        iterator_atom(),
        iter_fn.and_then(Value::as_object),
    ) && holds_method(
        vm,
        iter_proto,
        Atom::NEXT,
        iter_next.and_then(Value::as_object),
    )
}

#[inline(never)]
#[rustfmt::skip]
fn check(vm: &mut Vm) -> u32 {
    let (Some(arrays), Some(array_iter)) = (
        vm.intrinsics.array_proto,
        vm.intrinsics.array_iterator.proto,
    ) else {
        return 0;
    };
    let mut flags = 0u32;
    if creates_iterators(vm) && inherits_no_return(vm, Some(array_iter)) {
        flags |= ARRAY_INTACT;
    }
    if flags & ARRAY_INTACT != 0 {
        if inherits_iterator_self(vm, array_iter) {
            flags |= ARRAY_ITER_SELF_INTACT;
        }
        if typed_arrays_intact(vm) {
            flags |= TYPED_ARRAY_INTACT;
        }
    }
    if flags & ARRAY_ITER_SELF_INTACT != 0 && holds_native(vm, arrays, Atom::KEYS, array::keys)
        && holds_method(vm, arrays, Atom::VALUES, vm.intrinsics.array_values)
        && holds_native(vm, arrays, Atom::ENTRIES, array::entries) {
        flags |= ARRAY_METHODS_INTACT;
    }
    let map_iter = vm.intrinsics.map_iterator.proto;
    if creates_map_iterators(vm) && inherits_no_return(vm, map_iter) {
        flags |= MAP_INTACT;
    }
    if flags & MAP_INTACT != 0 && map_iter.is_some_and(|it| inherits_iterator_self(vm, it)) {
        flags |= MAP_ITER_SELF_INTACT;
    }
    if flags & MAP_ITER_SELF_INTACT != 0 && let Some(mp) = vm.intrinsics.map_proto
        && holds_native(vm, mp, Atom::KEYS, collections::map_keys)
        && holds_native(vm, mp, Atom::VALUES, collections::map_values)
        && holds_method(vm, mp, Atom::ENTRIES, vm.intrinsics.map_entries) {
        flags |= MAP_METHODS_INTACT;
    }
    let set_iter = vm.intrinsics.set_iterator.proto;
    if creates_set_iterators(vm) && inherits_no_return(vm, set_iter) {
        flags |= SET_INTACT;
    }
    if flags & SET_INTACT != 0 && set_iter.is_some_and(|it| inherits_iterator_self(vm, it)) {
        flags |= SET_ITER_SELF_INTACT;
    }
    if flags & SET_ITER_SELF_INTACT != 0 && let Some(sp) = vm.intrinsics.set_proto
        && holds_method(vm, sp, Atom::KEYS, vm.intrinsics.set_values)
        && holds_method(vm, sp, Atom::VALUES, vm.intrinsics.set_values)
        && holds_native(vm, sp, Atom::ENTRIES, collections::set_entries) {
        flags |= SET_METHODS_INTACT;
    }
    let string_iter =
        super::gen_impl::hidden_global(vm, "__ks_string_iter_proto").and_then(Value::as_object);
    if creates_string_iterators(vm, string_iter) && inherits_no_return(vm, string_iter) {
        flags |= STRING_INTACT;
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
    if let Some(string_proto) = vm.intrinsics.string_proto {
        ic::watch(vm, string_proto, None);
    }
    if let Some(iter) = string_iter {
        ic::watch(vm, iter, None);
    }
    if let Some(ta_proto) = vm.intrinsics.typed_array_proto {
        ic::watch(vm, ta_proto, None);
    }
    for sub in vm.intrinsics.typed_array_protos.into_iter().flatten() {
        ic::watch(vm, sub, Some(sub));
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
    if let Some(regexp_iter) = vm.intrinsics.regexp_iterator.proto {
        if holds_method(
            vm,
            regexp_iter,
            Atom::NEXT,
            vm.intrinsics.regexp_iterator.next,
        ) && inherits_iterator_self(vm, regexp_iter)
            && inherits_no_return(vm, Some(regexp_iter))
        {
            flags |= REGEXP_ITER_SELF_INTACT;
        }
        ic::watch(vm, regexp_iter, None);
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

#[rustfmt::skip]
fn holds_native(vm: &Vm, owner: ObjectId, name: Atom, func: crate::vm::NativeFnPtr) -> bool {
    own_entry(vm, owner, name).is_some_and(|entry| {
        !entry.flags.is_accessor() && entry.value.as_object().is_some_and(|id| {
            let header = vm.heap.header(id);
            header.kind == ObjectKind::NativeFn
                && vm.natives.get(header.aux_u32 as usize)
                    .is_some_and(|native| core::ptr::fn_addr_eq(native.func, func))
        })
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

fn inherits_iterator_self(vm: &Vm, iter_proto: ObjectId) -> bool {
    let header = vm.heap.header(iter_proto);
    if header.kind != ObjectKind::Ordinary {
        return false;
    }
    if let Some(entry) = own_entry(vm, iter_proto, iterator_atom()) {
        return !entry.flags.is_accessor()
            && entry.value.is_object()
            && entry.value.as_object() == vm.intrinsics.iterator_self;
    }
    let Some(base) = header.proto else {
        return false;
    };
    vm.heap.header(base).kind == ObjectKind::Ordinary
        && holds_method(vm, base, iterator_atom(), vm.intrinsics.iterator_self)
}

fn typed_arrays_intact(vm: &Vm) -> bool {
    let Some(ta_proto) = vm.intrinsics.typed_array_proto else {
        return false;
    };
    if !holds_method(
        vm,
        ta_proto,
        iterator_atom(),
        vm.intrinsics.typed_array_values,
    ) {
        return false;
    }
    vm.intrinsics
        .typed_array_protos
        .iter()
        .flatten()
        .all(|&sub| {
            let header = vm.heap.header(sub);
            header.kind == ObjectKind::Ordinary
                && header.proto == Some(ta_proto)
                && own_entry(vm, sub, iterator_atom()).is_none()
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
#[rustfmt::skip]
fn step_collection_cursor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iter_slot: usize,
    source: Value, tag: u8, mut cursor: u64) -> Result<Option<Value>, JsError> {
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

/// Remembers an iterator prototype while its `next` method is still the original.
pub(crate) fn iterator_ids(vm: &Vm, proto: ObjectId) -> IteratorIds {
    let next = own_entry(vm, proto, Atom::NEXT).and_then(|entry| entry.value.as_object());
    IteratorIds {
        proto: Some(proto),
        next,
    }
}

/// Whether a typed array with no own `Symbol.iterator` still iterates the way arrays do.
pub(crate) fn plain_typed_array(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::TypedArray
        || (header.shape != ShapeId::EMPTY && own_entry(vm, id, iterator_atom()).is_some())
        || !is_intact(vm)
    {
        return false;
    }
    let (Some(proto), Some(shared)) = (header.proto, vm.intrinsics.typed_array_proto) else {
        return false;
    };
    vm.intrinsics.typed_array_protos.contains(&Some(proto))
        && holds_method(
            vm,
            shared,
            iterator_atom(),
            vm.intrinsics.typed_array_values,
        )
}

/// The length of a plain object that iterates its dense elements as `arguments` does: it has
/// the built-in array iterator as an own property and a `length` that matches its elements.
pub(crate) fn plain_array_like_len(vm: &mut Vm, id: ObjectId) -> Option<u32> {
    let header = vm.heap.header(id);
    // A mapped arguments object keeps its live values in upvalue cells, so its elements are
    // stale; nothing that reads the elements directly may take it.
    let mapped = header.kind != ObjectKind::Ordinary || crate::vm::arguments::has_mapping(vm, id);
    if mapped || header.proto != vm.intrinsics.object_proto {
        return None;
    }
    let (iter, length) = (
        own_entry(vm, id, iterator_atom())?,
        own_entry(vm, id, Atom::LENGTH)?,
    );
    let plain = !iter.flags.is_accessor() && !length.flags.is_accessor();
    if !plain || iter.value.as_object() != vm.intrinsics.array_values || !is_intact(vm) {
        return None;
    }
    let len = u32::try_from(length.value.as_i32()?).ok()?;
    let elements = vm.heap.elements_of(id)?;
    // Every index must hold an own element, or a hole could read one from a prototype.
    let present = (0..len).all(|i| {
        vm.heap
            .elements
            .get_elem(elements, i)
            .is_some_and(|value| !value.is_empty())
    });
    (present && vm.heap.elements.len(elements) == len).then_some(len)
}
