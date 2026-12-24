// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Legacy `caller` and `arguments` views of a sloppy plain function.

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkBody, ChunkFlags};
use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, Value};
use crate::vm::{BOUND_CHUNK_FLAG, CallFrame, FRAME_IS_INVOKE, FRAME_IS_STRICT, Vm};

const THROWER_KEY: &str = "__ks_arguments_thrower";
const RESTRICTED: u16 = ChunkFlags::STRICT
    | ChunkFlags::ARROW
    | ChunkFlags::METHOD
    | ChunkFlags::GENERATOR
    | ChunkFlags::ASYNC
    | ChunkFlags::CONSTRUCTOR
    | ChunkFlags::DERIVED_CTOR
    | BOUND_CHUNK_FLAG;

enum LegacyProperty {
    Caller,
    Arguments,
}

fn legacy_property(vm: &Vm, atom: Atom) -> Option<LegacyProperty> {
    match vm.atoms.resolve(atom)? {
        "caller" => Some(LegacyProperty::Caller),
        "arguments" => Some(LegacyProperty::Arguments),
        _ => None,
    }
}

fn is_realm_thrower(vm: &mut Vm, value: Value) -> bool {
    let key = vm.atoms.intern(THROWER_KEY);
    vm.global_binding(key)
        .is_some_and(|binding| binding.value.to_bits() == value.to_bits())
}

fn resident(vm: &Vm, chunk: ChunkId) -> Option<&ChunkBody> {
    vm.chunks.get(chunk)?.as_resident()
}

/// Returns whether `value` is a sloppy plain function with legacy properties.
pub(crate) fn is_legacy_sloppy_function(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let Some(chunk) = crate::builtins::function::closure_chunk_of(vm, id) else {
        return false;
    };
    let Some(body) = resident(vm, chunk) else {
        return false;
    };
    body.flags.0 & RESTRICTED == 0
}

fn chunk_named(vm: &Vm, chunk: ChunkId, name: &str) -> bool {
    vm.chunks
        .get(chunk)
        .is_some_and(|entry| vm.atoms.resolve(entry.name()) == Some(name))
}

fn is_bound_frame(vm: &Vm, frame: CallFrame) -> bool {
    vm.chunks
        .get(frame.chunk())
        .and_then(|entry| entry.flags())
        .is_some_and(|flags| flags.0 & BOUND_CHUNK_FLAG != 0)
}

fn is_eval_frame(vm: &Vm, frame: CallFrame) -> bool {
    if chunk_named(vm, frame.chunk(), "eval") {
        return true;
    }
    if !frame.has_flag(FRAME_IS_INVOKE) || !chunk_named(vm, frame.chunk(), "script") {
        return false;
    }
    vm.global_object.is_none_or(|global| {
        vm.regs
            .get(frame.reg_base() as usize)
            .copied()
            .and_then(Value::as_object)
            == Some(global)
    })
}

fn is_strict_frame(vm: &Vm, frame: CallFrame) -> bool {
    if frame.has_flag(FRAME_IS_STRICT) {
        return true;
    }
    vm.chunks
        .get(frame.chunk())
        .and_then(|entry| entry.flags())
        .is_some_and(|flags| flags.has(ChunkFlags::STRICT))
}

fn activation_of(vm: &Vm, id: ObjectId) -> Option<usize> {
    vm.frames.iter().rposition(|frame| frame.closure() == id)
}

fn caller_of(vm: &Vm, activation: usize) -> Value {
    let mut cursor = activation;
    while cursor > 0 {
        cursor -= 1;
        let frame = vm.frames[cursor];
        if is_eval_frame(vm, frame) || is_bound_frame(vm, frame) {
            continue;
        }
        let strict = is_strict_frame(vm, frame);
        if frame.is_entry() || strict {
            return Value::NULL;
        }
        return Value::from_object(frame.closure());
    }
    Value::NULL
}

fn restricted_property(
    vm: &mut Vm,
    recv: Value,
    atom: Atom,
    thrower: Value,
) -> Option<(LegacyProperty, ObjectId)> {
    let property = legacy_property(vm, atom)?;
    if !is_realm_thrower(vm, thrower) || !is_legacy_sloppy_function(vm, recv) {
        return None;
    }
    Some((property, recv.as_object()?))
}

/// Computes `recv.caller` or `recv.arguments` when an inherited restricted accessor applies.
pub(crate) fn restricted_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    atom: Atom,
    getter: Value,
    setter: Value,
) -> Result<Option<Value>, JsError> {
    // Nearly every getter that a page calls fails this first check.
    if getter.to_bits() != setter.to_bits() {
        return Ok(None);
    }
    let Some((property, id)) = restricted_property(vm, recv, atom, getter) else {
        return Ok(None);
    };
    let Some(activation) = activation_of(vm, id) else {
        return Ok(Some(Value::NULL));
    };
    let value = match property {
        LegacyProperty::Caller => caller_of(vm, activation),
        LegacyProperty::Arguments => {
            let frame = vm.frames[activation];
            crate::vm::arguments::for_legacy_frame(vm, host, frame)?
        }
    };
    Ok(Some(value))
}

/// Returns whether a write through an inherited restricted setter is ignored.
pub(crate) fn restricted_set_ignored(vm: &mut Vm, recv: Value, atom: Atom, setter: Value) -> bool {
    restricted_property(vm, recv, atom, setter).is_some()
}
