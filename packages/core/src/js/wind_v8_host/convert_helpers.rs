// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host prototype mirroring and declared function length for converted values.

use core::num::NonZeroU32;

use js_sys::{Array, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wind::compiler::bytecode::{ChunkBody, ExtOp, Opcode, decode_a, decode_op};
use wind::host::{HostHandle, HostHooks};
use wind::value::{ChunkId, ObjectId, Value};
use wind::vm::{Vm, get_property};

use super::super::handles::{SharedRef, VmSwap};

pub(super) fn wind_string_lossy(vm: &Vm, value: Value) -> Option<String> {
    let id = value.as_string()?;
    Some(String::from_utf16_lossy(&vm.heap.string_code_units(id)))
}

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
        let _swap = VmSwap::enter(vm, shared.clone());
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

fn rest_params_leading(body: &ChunkBody) -> Option<u16> {
    let mut index = 0;
    while index < body.code.len() {
        let word = body.code[index];
        if decode_op(word) == Opcode::Ext {
            if index + 1 >= body.code.len() {
                break;
            }
            if decode_a(word) == ExtOp::RestParams as u8 {
                let leading = u16::try_from(body.code[index + 1]).ok()?;
                return (leading < body.param_count).then_some(leading);
            }
            index += 2;
        } else {
            index += 1;
        }
    }
    None
}

/// Wind's `param_count` includes a trailing rest parameter; report the declared `length` instead.
pub(crate) fn closure_declared_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    observed: f64,
) -> Option<f64> {
    if !observed.is_finite() || observed < 1.0 || observed.fract() != 0.0 {
        return None;
    }
    let id = value.as_object()?;
    if vm.heap.kind_of(id) != wind::heap::ObjectKind::Closure {
        return None;
    }
    let name_atom = vm.atoms.intern("name");
    let name_value = get_property(vm, host, value, name_atom).ok()?;
    let name = wind_string_lossy(vm, name_value)?;
    let total = vm.chunks.len();
    let mut found: Option<u16> = None;
    for raw in 1..=total {
        let Some(raw_id) = NonZeroU32::new(raw as u32) else {
            continue;
        };
        let Some(entry) = vm.chunks.get(ChunkId::new(raw_id)) else {
            continue;
        };
        let Some(body) = entry.as_resident() else {
            continue;
        };
        if f64::from(body.param_count) != observed {
            continue;
        }
        let Some(leading) = rest_params_leading(body) else {
            continue;
        };
        let chunk_name = vm.atoms.resolve(body.name).unwrap_or("");
        let matches = if name.is_empty() {
            chunk_name.is_empty()
        } else {
            chunk_name == name
        };
        if !matches {
            continue;
        }
        if found.is_some_and(|previous| previous != leading) {
            return None;
        }
        found = Some(leading);
    }
    found.map(f64::from)
}
