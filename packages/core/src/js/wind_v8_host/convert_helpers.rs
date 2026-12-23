// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use js_sys::{Array, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wind::host::HostHandle;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use super::super::handles::{SharedRef, V8_ERROR_NAMES, VmSwap};

pub(super) fn js_has_surrogates(value: &JsValue) -> bool {
    let regexp = js_sys::RegExp::new(r"[\uD800-\uDFFF]", "");
    let Ok(test) = Reflect::get(&regexp, &JsValue::from_str("test")) else {
        return true;
    };
    let Ok(test) = test.dyn_into::<js_sys::Function>() else {
        return true;
    };
    Reflect::apply(&test, &regexp, &Array::of1(value)).map_or(true, |found| found.is_truthy())
}

pub(super) fn attach_host_proto(vm: &mut Vm, shared: &SharedRef, value: &JsValue, id: ObjectId) {
    let proto = {
        let _swap = VmSwap::enter_unchecked(vm, shared.clone());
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
    let mut header = vm.heap.header(id);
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

/// The constructor of V8 for one of Wind's, while the page has not replaced the global of that
/// name. `Function` stays Wind's own, because it compiles code.
pub(super) fn shared_constructor(vm: &Vm, shared: &SharedRef, value: Value) -> Option<JsValue> {
    let header = vm.heap.header(value.as_object()?);
    let name = vm.natives.get(header.aux_u32 as usize)?.name;
    let binding = vm.global_binding(name)?;
    if binding.value.to_bits() != value.to_bits() {
        return None;
    }
    let state = shared.borrow();
    match vm.atoms.resolve(name)? {
        "Array" => Some(state.v8_array_ctor.clone()),
        "Object" => Some(state.v8_object_ctor.clone()),
        "Error" => Some(state.v8_error_ctor.clone()),
        name => {
            let index = V8_ERROR_NAMES.iter().position(|known| *known == name)?;
            state.v8_error_ctors.get(index).cloned()
        }
    }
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
    let copy = Array::new_with_length(items.len() as u32);
    for (index, item) in (0u32..).zip(items) {
        let item = if item.is_object() {
            copy_plain_list(vm, shared, item, depth.checked_sub(1)?)?
        } else if item.is_symbol() {
            return None;
        } else {
            super::wind_to_v8(vm, shared, item)
        };
        copy.set(index, item);
    }
    Some(copy.into())
}
