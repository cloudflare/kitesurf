// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[inline(never)]
#[optimize(size)]
#[rustfmt::skip]
pub(crate) fn template_object(vm: &mut Vm, chunk: ChunkId, first: usize,
    count: usize) -> Result<crate::value::ObjectId, JsError> {
    use crate::builtins::object::define_data;
    let raw_values = template_consts(vm, chunk, first + 2, count)?;
    let raw_value = crate::builtins::make_array_owned(vm, raw_values)?;
    vm.root_temp(raw_value);
    let cooked = template_consts(vm, chunk, first + 1, count)?;
    let template = crate::builtins::make_array_owned(vm, cooked)?;
    let template_id = template.as_object().expect("array");
    vm.root_temp(template);
    let raw_atom = vm.atoms.intern("raw");
    if !define_data(vm, template_id, raw_atom, raw_value, PropertyFlags::NONE)? {
        return Err(JsError::new(ErrorKind::InternalError, "cannot define raw"));
    }
    // Freeze both arrays: close the template's dictionary entries and set the frozen flags.
    freeze_template_array(vm, template_id);
    let raw_id = raw_value.as_object().expect("array");
    freeze_template_array(vm, raw_id);
    Ok(template_id)
}

#[optimize(size)]
#[rustfmt::skip]
fn template_consts(vm: &mut Vm, chunk: ChunkId, start: usize,
    count: usize) -> Result<Vec<Value>, JsError> {
    let body = vm.chunk_body(chunk)?;
    (0..count)
        .map(|i| {
            body.consts.get(start + 2 * i).copied().ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "template const out of range")
            })
        })
        .collect()
}

#[optimize(size)]
fn freeze_template_array(vm: &mut Vm, id: crate::value::ObjectId) {
    let header = vm.heap.header(id);
    if header.shape == crate::value::ShapeId::DICT
        && let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux)
    {
        for entry in dict
            .iter_mut()
            .filter(|e| !crate::vm::is_private_atom(e.atom))
        {
            let flags =
                entry.flags.0 & !(PropertyFlags::CONFIGURABLE.0 | PropertyFlags::WRITABLE.0);
            entry.flags = PropertyFlags(flags);
        }
    }
    let mut next = vm.heap.header(id);
    next.flags &= !crate::heap::FLAG_EXTENSIBLE;
    next.flags |= crate::heap::FLAG_SEALED | crate::heap::FLAG_FROZEN;
    vm.heap.set_header(id, &next);
}

#[rustfmt::skip]
#[optimize(size)]
pub(crate) fn holder_array_values(vm: &Vm, holder: Value) -> Vec<Value> {
    let Some(id) = holder.as_object() else { return Vec::new(); };
    let len = crate::builtins::array_len(vm, id);
    (0..len)
        .map(|index| crate::builtins::array_get(vm, id, index))
        .collect()
}

/// An `await` outside async functions has no frame to suspend, so it runs the queue until
/// the promise settles. Without anything left to run, the value stays unknown.
#[inline(never)]
#[optimize(size)]
#[rustfmt::skip]
pub(crate) fn await_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>,
    value: Value) -> Result<Value, JsError> {
    if !value.is_object() {
        return Ok(value);
    }
    crate::builtins::with_roots(vm, |vm| {
        vm.root_temp(value);
        let promise = crate::builtins::promise::resolve_intrinsic(vm, host, value)?;
        for _ in 0..=1024 {
            match vm.promise_state(promise) {
                Some((PromiseState::Fulfilled, value)) => return Ok(value),
                Some((PromiseState::Rejected, reason)) => {
                    return Err(exception::thrown_to_error(vm, host, reason));
                }
                _ => {}
            }
            if crate::builtins::promise::drain_microtasks(vm, host, 1024)? == 0 {
                break;
            }
        }
        Ok(Value::UNDEFINED)
    })
}

/// Executes one extended opcode from its pre-decoded header and payload words. Returns the
/// distance to the next instruction, or one of the two numbers above.
#[cold]
#[inline(never)]
#[optimize(size)]
#[rustfmt::skip]
pub(crate) fn exec_ext(vm: &mut Vm, host: &mut dyn HostHooks<Vm>,
    instr_pc: u32, header: u32, payload: u32) -> i32 {
    let mut pc = instr_pc + 2;
    match step_ext(vm, host, instr_pc, &mut pc, header, payload) {
        ExtOutcome::Continue => pc.wrapping_sub(instr_pc) as i32,
        ExtOutcome::Pushed | ExtOutcome::Caught => MOVED,
        ExtOutcome::Unhandled => UNHANDLED,
    }
}

#[optimize(size)]
#[rustfmt::skip]
pub(crate) fn set_proto(vm: &mut Vm, target: Value, proto: Value,
    _instr_pc: u32) -> Result<bool, JsError> {
    let id = object_or_type_error(target)?;
    if !proto.is_object() && !proto.is_null() {
        return Ok(false);
    }
    let mut header = vm.heap.header(id);
    header.proto = proto.as_object();
    vm.heap.set_header(id, &header);
    if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    Ok(true)
}

#[optimize(size)]
#[rustfmt::skip]
pub(crate) fn object_or_type_error(value: Value) -> Result<crate::value::ObjectId, JsError> {
    value.as_object().ok_or_else(|| property::type_error("not an object"))
}

#[optimize(size)]
pub(crate) fn not_defined_error(name: &str) -> JsError {
    JsError::new(ErrorKind::ReferenceError, format!("{name} is not defined"))
}
