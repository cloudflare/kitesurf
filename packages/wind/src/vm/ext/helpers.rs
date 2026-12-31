// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec::Vec;

use super::*;

pub(crate) fn template_object(
    vm: &mut Vm,
    chunk: ChunkId,
    first: usize,
    count: usize,
) -> Result<crate::value::ObjectId, JsError> {
    use crate::builtins::object::define_data;
    let (cooked, raw_values): (Vec<Value>, Vec<Value>) = {
        let body = vm.chunk_body(chunk)?;
        let mut cooked = Vec::with_capacity(count);
        let mut raw = Vec::with_capacity(count);
        for i in 0..count {
            cooked.push(*body.consts.get(first + 1 + 2 * i).ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "template const out of range")
            })?);
            raw.push(*body.consts.get(first + 2 + 2 * i).ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "template const out of range")
            })?);
        }
        (cooked, raw)
    };
    let raw_value = crate::builtins::make_array_owned(vm, raw_values)?;
    vm.root_temp(raw_value);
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
pub(crate) fn holder_array_values(vm: &Vm, holder: Value) -> Vec<Value> {
    let Some(id) = holder.as_object() else { return Vec::new(); };
    let len = crate::builtins::array_len(vm, id);
    (0..len)
        .map(|index| crate::builtins::array_get(vm, id, index))
        .collect()
}

/// Concatenates materialized argument holder arrays in `first..first + count` without
/// re-invoking user iterators after spread expressions have already been evaluated.
pub(crate) fn holder_window_values(
    vm: &mut Vm,
    base: usize,
    first: u8,
    count: u8,
) -> Result<Vec<Value>, JsError> {
    let start = base + usize::from(first);
    let mut total = 0usize;
    for index in 0..usize::from(count) {
        let Some(&holder) = vm.regs.get(start + index) else {
            break;
        };
        if let Some(id) = holder.as_object() {
            let len = crate::builtins::array_len(vm, id) as usize;
            total = total
                .checked_add(len)
                .filter(|&sum| sum <= u32::MAX as usize)
                .ok_or_else(|| JsError::new(ErrorKind::RangeError, "Invalid array length"))?;
        }
    }
    iter::charge_dense_spread(vm, total)?;
    let mut out = Vec::new();
    out.try_reserve(total)
        .map_err(|_| JsError::new(ErrorKind::RangeError, "Invalid array length"))?;
    for index in 0..usize::from(count) {
        let Some(&holder) = vm.regs.get(start + index) else {
            break;
        };
        let Some(id) = holder.as_object() else {
            continue;
        };
        append_holder_array(vm, id, &mut out);
    }
    Ok(out)
}

fn append_holder_array(vm: &Vm, id: crate::value::ObjectId, out: &mut Vec<Value>) {
    if let Some(elements) = vm.heap.elements_of(id)
        && let Some(kind) = vm.heap.elements.get(elements)
        && !matches!(kind, crate::heap::ElementsKind::Sparse(_))
    {
        let before = out.len();
        kind.append_to(out);
        for slot in &mut out[before..] {
            if slot.is_empty() {
                *slot = Value::UNDEFINED;
            }
        }
        return;
    }
    let len = crate::builtins::array_len(vm, id);
    for index in 0..len {
        out.push(crate::builtins::array_get(vm, id, index));
    }
}

/// An `await` outside async functions has no frame to suspend, so it runs the queue until
/// the promise settles. Without anything left to run, the value stays unknown.
pub(crate) fn await_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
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

pub(crate) fn set_proto(vm: &mut Vm, target: Value, proto: Value) -> Result<bool, JsError> {
    let Some(id) = target.as_object() else {
        return Err(JsError::new(ErrorKind::TypeError, "not an object"));
    };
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
