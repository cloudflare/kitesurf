// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use js_sys::{Array, Reflect};
use wasm_bindgen::JsValue;
use wind::host::HostHandle;
use wind::value::Value;
use wind::vm::Vm;

use super::super::classes::IntrinsicSlot;
use super::super::handles::{SharedRef, V8_ERROR_NAMES, VmSwap};
use super::super::roots::RootedObject;

pub(super) fn attach_host_proto(
    vm: &mut Vm,
    shared: &SharedRef,
    value: &JsValue,
    target: RootedObject,
    raw: u32,
) {
    let proto = {
        let Some(_swap) = VmSwap::enter(vm, shared.clone()) else {
            return;
        };
        Reflect::get_prototype_of(value)
    };
    let Ok(proto) = proto else {
        return;
    };
    let proto_js = JsValue::from(proto);
    if proto_js.is_null() || proto_js.is_undefined() {
        return;
    }
    let wind = shared.borrow().proxy_wind_value(&proto_js);
    let proto_id = match wind.and_then(|value| value.as_object()) {
        Some(proto_id) => Some(proto_id),
        None => super::v8_intrinsic_proto(vm, shared, &proto_js)
            .and_then(|value| value.as_object())
            .or(vm.intrinsics.object_proto),
    };
    let Some(proto_id) = proto_id else {
        return;
    };
    let id = target.id();
    if !vm.heap.is_live(id) {
        return;
    }
    let mut header = vm.heap.header(id);
    if header.kind != wind::heap::ObjectKind::Host || header.host_handle().raw() != raw {
        return;
    }
    header.proto = Some(proto_id);
    vm.heap.set_header(id, &header);
}

/// Returns the cached Wind host object mirroring one V8 handle slot.
pub(crate) fn host_object_for_slot(
    vm: &mut Vm,
    shared: &SharedRef,
    slot: u32,
    callable: bool,
) -> Value {
    let cached = shared.borrow().wind_objs.get(&slot).copied();
    if let Some(id) = cached {
        if vm.heap.is_live(id)
            && vm.heap.kind_of(id) == wind::heap::ObjectKind::Host
            && vm.heap.header(id).host_handle().raw() == slot
        {
            return Value::from_object(id);
        }
    }
    let wrapper = vm.alloc_host_object(HostHandle::new(slot), callable);
    if let Some(id) = wrapper.as_object() {
        shared.borrow_mut().wind_objs.insert(slot, id);
    }
    wrapper
}

/// The V8 constructor corresponding to a Wind intrinsic, strictly allowlisted to non-code-gen
/// constructors (`Object`, `Array`, `Error`, and the 6 error subclasses). `Function`,
/// `AsyncFunction`, `GeneratorFunction`, `AsyncGeneratorFunction`, `eval`, `Reflect`, and `Proxy`
/// always stay Wind's own.
pub(super) fn shared_constructor(vm: &Vm, shared: &SharedRef, value: Value) -> Option<JsValue> {
    let id = value.as_object()?;
    if !vm.heap.is_live(id) || vm.heap.kind_of(id) != wind::heap::ObjectKind::NativeFn {
        return None;
    }
    let header = vm.heap.header(id);
    let name = vm.natives.get(header.aux_u32 as usize)?.name;
    let binding = vm.global_value_of(name)?;
    if binding.to_bits() != value.to_bits() {
        return None;
    }
    let name = vm.atoms.resolve(name)?;
    let slot = match name {
        "Object" => IntrinsicSlot::ObjectCtor,
        "Array" => IntrinsicSlot::ArrayCtor,
        "Error" => IntrinsicSlot::ErrorCtor,
        name => {
            let offset = V8_ERROR_NAMES.iter().position(|known| *known == name)?;
            IntrinsicSlot::from_index(IntrinsicSlot::TypeErrorCtor as usize + offset)?
        }
    };
    shared.borrow().v8_classes.intrinsic_value(slot).cloned()
}

/// Copies an array of plain values, or of `depth` levels of such arrays, for a constructor that
/// only reads it. V8 reads the same list through a Proxy with hundreds of calls into Wind.
pub(crate) fn copy_plain_list(
    vm: &mut Vm,
    shared: &SharedRef,
    value: Value,
    depth: u32,
) -> Option<JsValue> {
    let items = wind::vm::plain_array_items(vm, value)?;
    let count = u32::try_from(items.len()).ok()?;
    let copy = Array::new_with_length(count);
    for (index, item) in (0u32..).zip(items) {
        let item = if item.is_object() {
            copy_plain_list(vm, shared, item, depth.checked_sub(1)?)?
        } else if item.is_symbol() {
            return None;
        } else {
            super::wind_to_v8(vm, shared, item)
        };
        if vm.pending_error.is_some() || vm.is_terminated() {
            return None;
        }
        copy.set(index, item);
    }
    Some(copy.into())
}
