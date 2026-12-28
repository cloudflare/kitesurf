// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::error::JsError;
use crate::vm::call::{enter_get_element, enter_set_element};
use crate::vm::dispatch_cold::bool_value;
use crate::vm::prop_policy::{computes_properties, is_global};

/// Reads `object[key]` when that calls nothing, or an ASCII character of a string.
/// Returns `Value::EMPTY` for `get_elem_slow`; non-object and non-text fallbacks stay outlined.
#[inline(never)]
pub(crate) fn get_elem_by_name(vm: &mut Vm, object: Value, key: Value) -> Value {
    if let Some(id) = object.as_object() {
        if let Some(text) = key.as_string() {
            return crate::vm::keyed::read_text(vm, id, key, text);
        }
        return get_elem_non_text(vm, id, key);
    }
    if let Some(str_id) = object.as_string()
        && let Some(idx) = key.as_i32()
        && idx >= 0
        && let Some(ch) = vm.heap.strings.ascii_fast_char(str_id, idx as u32)
    {
        return Value::from_string(ch);
    }
    get_elem_non_object(vm, object, key)
}

/// Handles element reads on non-objects (string indexing and string symbols) out of line.
/// Keeps `get_elem_by_name` frameless with zero stack loads on the hot object-text path.
#[inline(never)]
fn get_elem_non_object(vm: &mut Vm, object: Value, key: Value) -> Value {
    if object.is_string()
        && let Some(symbol) = key.as_symbol()
    {
        return crate::vm::keyed::read_string_symbol(vm, symbol);
    }
    crate::vm::fast_ops::string_char(vm, object, key).unwrap_or(Value::EMPTY)
}

/// Handles non-string keys (symbols, array-index numbers, and fallback keys) out of line.
/// Keeps the common text-key path in `get_elem_by_name` free of symbol and number checks.
#[inline(never)]
fn get_elem_non_text(vm: &mut Vm, id: ObjectId, key: Value) -> Value {
    if let Some(symbol) = key.as_symbol() {
        return crate::vm::keyed::read_symbol(vm, id, symbol);
    }
    if key.is_number()
        && let Some(index) = crate::vm::ic::element_value_to_index(vm, key)
    {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY {
            return if crate::vm::ic::inherits_no_index_at(vm, header.proto, index) {
                Value::UNDEFINED
            } else {
                Value::EMPTY
            };
        }
    }
    crate::vm::keyed::read_slow(vm, id, key)
}

/// Assigns `object[key] = value` when that calls nothing and is allowed. Otherwise it returns
/// false and has changed nothing. A write to the global object also has to reach its binding.
#[inline(never)]
pub(crate) fn set_elem_by_name(vm: &mut Vm, object: Value, key: Value, value: Value) -> bool {
    let Some(id) = object.as_object().filter(|&id| !is_global(vm, id)) else {
        return false;
    };
    if let Some(symbol) = key.as_symbol() {
        return crate::vm::keyed::write_symbol(vm, id, symbol, value);
    }
    crate::vm::keyed::write(vm, id, key, value)
}

#[inline]
pub(crate) fn get_elem_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    mut key: Value,
    key_slot: Option<usize>,
    instr_pc: u32,
) -> OpResult {
    crate::vm::call::store_pc(vm, instr_pc + 1);
    if let Some(slot) = key_slot
        && key.is_object()
        && !obj.is_nullish()
    {
        key = match crate::vm::ops::to_property_key(vm, host, key) {
            Ok(value) => value,
            Err(error) => return exception::raise_error(vm, instr_pc, error),
        };
        vm.regs[slot] = key;
    }
    read_element(vm, host, obj, key, instr_pc)
}

/// Reads what `keyed::read` leaves alone: getters, exotic objects, primitives and keys that had to
/// be converted. Plain objects never get here, so they do not pay for the check for a proxy.
fn read_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    key: Value,
    instr_pc: u32,
) -> OpResult {
    if is_proxy(vm, object) {
        // Traps can use each other's proxies without a call, just like getters.
        vm.safe_point(host);
        if let Some(result) = enter_get_element(vm, object, key, instr_pc) {
            return result;
        }
    }
    match property::get_element(vm, host, object, key) {
        Ok(value) => OpResult::Value(value),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

fn is_proxy(vm: &Vm, object: Value) -> bool {
    object
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Proxy)
}

/// The same for an assignment that `keyed::write` leaves alone. Those to arrays are among them,
/// which grow or have holes.
fn write_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    value: Value,
    strict: bool,
    instr_pc: u32,
) -> OpResult {
    if is_proxy(vm, target) {
        vm.safe_point(host);
        if let Some(result) = enter_set_element(vm, target, key, value, instr_pc) {
            return result;
        }
    }
    match property::set_element(vm, host, target, key, value, strict) {
        Ok(_) => OpResult::Value(Value::TRUE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

#[inline]
pub(crate) fn set_elem_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    crate::vm::call::store_pc(vm, instr_pc + 1);
    let strict = is_strict_frame(vm);
    if crate::vm::ext::is_global_object(vm, target) {
        let atom = match crate::vm::ops::value_to_atom(vm, host, key) {
            Ok(atom) => atom,
            Err(error) => return exception::raise_error(vm, instr_pc, error),
        };
        return match property::set_property(vm, host, target, atom, value, strict) {
            Ok(written) => {
                if written {
                    crate::vm::ext::sync_global_write(vm, atom, value);
                }
                OpResult::Value(Value::TRUE)
            }
            Err(error) => exception::raise_error(vm, instr_pc, error),
        };
    }
    write_element(vm, host, target, key, value, strict, instr_pc)
}

/// Assigns to an object of the embedder or to a proxy. The assignments to all other objects need
/// none of this, and should not have to make room for it on the stack.
#[inline(never)]
pub(super) fn set_elsewhere(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    (chunk, ic_index): (ChunkId, usize),
    cache: InlineCache,
    target: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    let strict = is_strict_frame(vm);
    let header = target.as_object().map(|id| vm.heap.header(id));
    let before_by_name = vm.globals_by_name();
    let written = if let Some(header) = header.filter(|header| header.kind == ObjectKind::Host) {
        if cache.kind() == IcKind::Uninitialized {
            let mut next = cache;
            next.shape = header.shape;
            next.set_slot_aux(0, pack_kind(IcKind::HostDirect));
            store_ic(vm, chunk, ic_index, next);
        }
        let written = host.host_set_prop(vm, header.host_handle(), target, cache.atom, value);
        match written {
            Ok(false) if strict => Err(JsError::new(
                ErrorKind::TypeError,
                "cannot set property on host object",
            )),
            other => other,
        }
    } else {
        property::set_property(vm, host, target, cache.atom, value, strict)
    };
    match written {
        Ok(written) => {
            if !before_by_name && vm.globals_by_name() {
                crate::vm::call::store_pc(vm, instr_pc + 1);
                return OpResult::Caught;
            }
            OpResult::Value(bool_value(written))
        }
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

/// An object literal always defines on a new object. A class field can meet anything that a
/// constructor returned, and then the definition has to follow the rules of that object.
pub(super) fn defines_in_place(vm: &Vm, target: Value, atom: crate::atom::Atom) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    let special = match header.kind {
        ObjectKind::Host | ObjectKind::Proxy | ObjectKind::TypedArray => true,
        ObjectKind::RegExp | ObjectKind::Arguments => true,
        ObjectKind::Array => atom == Atom::LENGTH,
        _ => computes_properties(header) || is_global(vm, id),
    };
    if special || !header.is_extensible() || creates_on_first_use(vm, header, atom) {
        return false;
    }
    let existing = property::own_private(vm, id, atom);
    existing.is_none_or(|(flags, _, _)| flags == PropertyFlags::DEFAULT)
}
