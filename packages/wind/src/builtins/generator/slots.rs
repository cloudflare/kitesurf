// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Hidden own slots that attach generator and iterator helper state to their objects.

use crate::atom::Atom;
use crate::builtins::object::own_entry;
use crate::error::{ErrorKind, JsError};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, SymbolId, Value};
use crate::vm::Vm;

const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;
/// Hidden slot kind marking an iterator result produced by async `yield*`.
pub(crate) const DELEGATE_YIELD_KIND: i32 = 4;
const KIND_NAMES: [&str; 6] = [
    "\0ksIterHelperSlot",
    "\0ksIterWrapSlot",
    "\0ksAsyncGenSlot",
    "\0ksAsyncFromSyncSlot",
    "\0ksDelegateYieldSlot",
    "\0ksGeneratorIntrinsics",
];

/// Returns a private hidden-slot atom for `name`, invisible to property reflection.
pub(crate) fn hidden_slot_atom(vm: &mut Vm, name: &str) -> Atom {
    let raw = vm.atoms.intern(name);
    Atom::from_symbol(SymbolId(raw.0 | PRIVATE_SYMBOL_BIT))
}

/// Returns the hidden own-slot atom for `kind`, or `None` when the kind is unknown.
pub(crate) fn slot_atom(vm: &mut Vm, kind: i32) -> Option<Atom> {
    let name = *KIND_NAMES.get(usize::try_from(kind).ok()?)?;
    Some(hidden_slot_atom(vm, name))
}

fn receiver_object(vm: &Vm, value: Value) -> Option<ObjectId> {
    let id = value.as_object()?;
    (vm.heap.kind_of(id) != ObjectKind::Proxy).then_some(id)
}

pub(crate) fn native_slot_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(kind) = args.get(1).and_then(|value| value.as_i32()) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(atom) = slot_atom(vm, kind) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(id) = args.first().and_then(|value| receiver_object(vm, *value)) else {
        return Ok(Value::UNDEFINED);
    };
    Ok(own_entry(vm, id, atom).map_or(Value::UNDEFINED, |entry| entry.value))
}

pub(crate) fn native_slot_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(kind) = args.get(1).and_then(|value| value.as_i32()) else {
        return Err(JsError::new(ErrorKind::TypeError, "invalid slot kind"));
    };
    let Some(id) = args.first().and_then(|value| receiver_object(vm, *value)) else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "slot receiver is not an object",
        ));
    };
    let value = args.get(2).copied().unwrap_or(Value::UNDEFINED);
    write_slot(vm, id, kind, value)?;
    Ok(Value::UNDEFINED)
}

/// Writes a hidden slot on an engine-owned object.
pub(crate) fn write_slot(
    vm: &mut Vm,
    id: ObjectId,
    kind: i32,
    value: Value,
) -> Result<(), JsError> {
    let Some(atom) = slot_atom(vm, kind) else {
        return Err(JsError::new(ErrorKind::TypeError, "invalid slot kind"));
    };
    crate::vm::property_cold::define_hidden_slot(vm, id, atom, value)
}

#[cfg(test)]
#[path = "slots_tests.rs"]
mod tests;
