// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! V8 Proxy traps and target-shell invariant sync for Wind objects exposed to V8.

use js_sys::{Array, Function, Object, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{
    Vm, define_own_property, delete_element, get_own_property_desc, has_element, is_extensible,
    own_property_keys, prevent_extensions,
};

use super::backend::v8_error_to_wind;
use super::construct_result::result_to_v8;
use super::convert::{
    check_crossing, key_to_wind, proxy_value_for_target, trap_crossing, v8_to_wind_in,
    wind_to_v8_in, with_active_host,
};
use super::glue;
use super::handles::{SharedRef, VmSwap, crossing_error};
use super::roots::VmRootScope;
use crate::js::wind_bridge::strings;

pub(super) fn sync_function_shell_meta(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    shell: &JsValue,
    fn_value: Value,
) {
    let Some(shell_obj) = shell_object(shell) else {
        return;
    };
    for key_name in ["length", "name"] {
        let key_js = JsValue::from_str(key_name);
        let key_wind = key_to_wind(vm, &mut *host, shared, &key_js);
        let Ok(Some(desc)) = get_own_property_desc(vm, &mut *host, fn_value, key_wind) else {
            continue;
        };
        let mirror = descriptor_to_v8(desc, vm, &mut *host, shared);
        if vm.is_terminated() || vm.pending_error.is_some() {
            return;
        }
        if let Some(mirror) = mirror {
            let _ = Reflect::define_property(shell_obj, &key_js, &mirror);
        }
    }
}

pub(super) fn function_proxy_target() -> JsValue {
    super::glue::fn_target()
}

pub(super) fn function_prototype_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    id: ObjectId,
) -> Option<JsValue> {
    if vm.intrinsics.function_call == Some(id) {
        return Some(shared.borrow().v8_function_call.clone());
    }
    if vm.intrinsics.function_apply == Some(id) {
        return Some(shared.borrow().v8_function_apply.clone());
    }
    let function_proto = vm.intrinsics.function_proto?;
    let proto_value = Value::from_object(function_proto);
    let mut scope = VmRootScope::enter(vm);
    for (index, name) in ["bind", "toString"].iter().enumerate() {
        let key = Value::from_string(strings::intern_string(scope.vm(), (*name).to_string()));
        scope.root(key);
        let Ok(Some(desc)) = get_own_property_desc(scope.vm(), host, proto_value, key) else {
            continue;
        };
        if desc.value.and_then(Value::as_object) != Some(id) {
            continue;
        }
        let state = shared.borrow();
        return Some(if index == 0 {
            state.v8_function_bind.clone()
        } else {
            state.v8_function_to_string.clone()
        });
    }
    None
}

fn root_desc_values(scope: &mut VmRootScope<'_>, desc: &PropDesc) {
    for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
        scope.root(value);
    }
}

pub(super) fn descriptor_to_v8(
    desc: PropDesc,
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
) -> Option<Object> {
    let mut scope = VmRootScope::enter(vm);
    root_desc_values(&mut scope, &desc);
    let value = desc
        .value
        .map(|v| wind_to_v8_in(scope.vm(), host, shared, v, 0));
    let get = desc
        .get
        .map(|v| wind_to_v8_in(scope.vm(), host, shared, v, 0));
    let set = desc
        .set
        .map(|v| wind_to_v8_in(scope.vm(), host, shared, v, 0));
    if scope.vm().pending_error.is_some() || scope.vm().is_terminated() {
        return None;
    }
    let mut mask = 0u32;
    let mut value_js = JsValue::UNDEFINED;
    let mut get_js = JsValue::UNDEFINED;
    let mut set_js = JsValue::UNDEFINED;
    if let Some(v8) = value {
        mask |= 1;
        value_js = v8;
    }
    if let Some(v8) = get {
        mask |= 2;
        get_js = v8;
    }
    if let Some(v8) = set {
        mask |= 4;
        set_js = v8;
    }
    let mut writable_js = JsValue::UNDEFINED;
    if let Some(writable) = desc.writable {
        mask |= 8;
        writable_js = JsValue::from_bool(writable);
    }
    let mut enumerable_js = JsValue::UNDEFINED;
    if let Some(enumerable) = desc.enumerable {
        mask |= 16;
        enumerable_js = JsValue::from_bool(enumerable);
    }
    let mut configurable_js = JsValue::UNDEFINED;
    if let Some(configurable) = desc.configurable {
        mask |= 32;
        configurable_js = JsValue::from_bool(configurable);
    }
    Some(glue::descriptor(
        mask,
        &value_js,
        &get_js,
        &set_js,
        &writable_js,
        &enumerable_js,
        &configurable_js,
    ))
}

fn own_data_field(desc: &JsValue, name: &str) -> Option<JsValue> {
    let entry = glue::own_descriptor(desc, &JsValue::from_str(name)).ok()?;
    if !entry.is_object() {
        return None;
    }
    Reflect::get(&entry, &JsValue::from_str("value")).ok()
}

fn desc_field(desc: &JsValue, name: &str) -> JsValue {
    own_data_field(desc, name).unwrap_or(JsValue::UNDEFINED)
}

fn desc_present(desc: &JsValue, name: &str) -> Option<JsValue> {
    own_data_field(desc, name)
}

fn fixed_slot_accepts(slot: &JsValue, desc: &JsValue) -> bool {
    if desc_present(desc, "configurable").is_some_and(|c| c.is_truthy()) {
        return false;
    }
    if desc_present(desc, "enumerable")
        .is_some_and(|e| e.is_truthy() != desc_field(slot, "enumerable").is_truthy())
    {
        return false;
    }
    let desc_acc = desc_present(desc, "get").is_some() || desc_present(desc, "set").is_some();
    let desc_data =
        desc_present(desc, "value").is_some() || desc_present(desc, "writable").is_some();
    if desc_acc && desc_data {
        return false;
    }
    let slot_acc = desc_present(slot, "get").is_some() || desc_present(slot, "set").is_some();
    if (desc_acc && !slot_acc) || (desc_data && slot_acc) {
        return false;
    }
    if slot_acc {
        if let Some(g) = desc_present(desc, "get") {
            if !Object::is(&g, &desc_field(slot, "get")) {
                return false;
            }
        }
        if let Some(s) = desc_present(desc, "set") {
            if !Object::is(&s, &desc_field(slot, "set")) {
                return false;
            }
        }
        return true;
    }
    if !desc_field(slot, "writable").is_truthy() {
        if desc_present(desc, "writable").is_some_and(|w| w.is_truthy()) {
            return false;
        }
        if let Some(v) = desc_present(desc, "value") {
            if !Object::is(&v, &desc_field(slot, "value")) {
                return false;
            }
        }
    }
    true
}

fn shell_accepts_define(shell: &Object, key: &JsValue, desc: &JsValue) -> Option<(JsValue, bool)> {
    let slot = Reflect::get_own_property_descriptor(shell, key).unwrap_or(JsValue::UNDEFINED);
    let slot_fixed = slot.is_object() && !desc_field(&slot, "configurable").is_truthy();
    if !slot.is_object() && !Reflect::is_extensible(shell).unwrap_or(true) {
        return None;
    }
    if slot_fixed && !fixed_slot_accepts(&slot, desc) {
        return None;
    }
    Some((slot, slot_fixed))
}

fn v8_desc_to_wind(
    scope: &mut VmRootScope<'_>,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    desc: &JsValue,
) -> PropDesc {
    let value = desc_present(desc, "value").map(|v| {
        let converted = v8_to_wind_in(scope.vm(), host, shared, &v, 0);
        scope.root(converted);
        converted
    });
    let get = desc_present(desc, "get").map(|v| {
        let converted = v8_to_wind_in(scope.vm(), host, shared, &v, 0);
        scope.root(converted);
        converted
    });
    let set = desc_present(desc, "set").map(|v| {
        let converted = v8_to_wind_in(scope.vm(), host, shared, &v, 0);
        scope.root(converted);
        converted
    });
    PropDesc {
        value,
        writable: desc_present(desc, "writable").map(|v| v.is_truthy()),
        get,
        set,
        enumerable: desc_present(desc, "enumerable").map(|v| v.is_truthy()),
        configurable: desc_present(desc, "configurable").map(|v| v.is_truthy()),
    }
}

fn mirror_into_shell(
    shell: &Object,
    key: &JsValue,
    mirror: &Object,
    slot: &JsValue,
    slot_fixed: bool,
    desc: &JsValue,
) -> bool {
    if slot_fixed {
        for name in ["get", "set"] {
            let k = JsValue::from_str(name);
            if Reflect::has(slot, &k).unwrap_or(false) {
                let _ = glue::set_own_data(mirror, &k, &desc_field(slot, name));
            }
        }
    }
    for name in ["get", "set", "value"] {
        if let Some(v) = desc_present(desc, name) {
            let _ = glue::set_own_data(mirror, &JsValue::from_str(name), &v);
        }
    }
    Reflect::define_property(shell, key, mirror).unwrap_or(false)
}

// Sync the proxy target's prototype before preventing extensions so V8's
// getPrototypeOf and setPrototypeOf invariants accept null prototypes.
fn sync_shell_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: Value,
    shell: &Object,
) -> Result<(), JsError> {
    let proto = wind::builtins::reflect::object_get_proto(vm, host, value)?;
    let proto_js = match proto {
        Some(proto_id) => {
            let proto_val = Value::from_object(proto_id);
            let mut scope = VmRootScope::enter(vm);
            scope.root(proto_val);
            let converted = wind_to_v8_in(scope.vm(), host, shared, proto_val, 0);
            check_crossing(scope.vm())?;
            converted
        }
        None => JsValue::NULL,
    };
    if proto_js.is_null() || proto_js.is_object() || proto_js.is_function() {
        let _ = Reflect::set_prototype_of(shell, &proto_js);
    }
    Ok(())
}

fn close_shell(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: Value,
    shell: &Object,
) -> Result<(), JsError> {
    if !Reflect::is_extensible(shell).unwrap_or(false) {
        return Ok(());
    }
    let mut scope = VmRootScope::enter(vm);
    scope.root(value);
    let keys = own_property_keys(scope.vm(), host, value)?;
    for key in &keys {
        scope.root(*key);
    }
    for key in keys {
        let Some(desc) = get_own_property_desc(scope.vm(), host, value, key)? else {
            continue;
        };
        root_desc_values(&mut scope, &desc);
        let key_js = wind_to_v8_in(scope.vm(), host, shared, key, 0);
        let mirror = descriptor_to_v8(desc, scope.vm(), host, shared);
        check_crossing(scope.vm())?;
        if let Some(mirror) = mirror {
            let _ = Reflect::define_property(shell, &key_js, &mirror);
        }
    }
    sync_shell_proto(scope.vm(), host, shared, value, shell)?;
    let _ = Reflect::prevent_extensions(shell);
    Ok(())
}

fn prune_stale_shell_key(shell: &Object, key: &JsValue) {
    let slot = Reflect::get_own_property_descriptor(shell, key).unwrap_or(JsValue::UNDEFINED);
    if slot.is_object() && desc_field(&slot, "configurable").is_truthy() {
        let _ = Reflect::delete_property(shell, key);
    }
}

fn v8_object(value: &JsValue) -> bool {
    value.is_object() || value.is_function()
}

fn shell_object(value: &JsValue) -> Option<&Object> {
    v8_object(value).then(|| value.unchecked_ref())
}

fn v8_desc_field(desc: &JsValue, name: &str) -> JsValue {
    Reflect::get(desc, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

fn call_v8_setter(
    vm: &mut Vm,
    shared: &SharedRef,
    setter: &JsValue,
    receiver: &JsValue,
    val: &JsValue,
) -> Result<bool, JsError> {
    let Some(setter) = setter.dyn_ref::<Function>() else {
        return Ok(false);
    };
    let args = Array::of1(val);
    let result = {
        let _swap = VmSwap::enter(vm, shared.clone()).ok_or_else(crossing_error)?;
        Reflect::apply(setter, receiver, &args)
    };
    crate::js::wind_dom_fastpath::arm_v8_ran();
    result
        .map(|_| true)
        .map_err(|error| v8_error_to_wind(vm, shared, &error))
}

fn define_on_v8_receiver(
    vm: &mut Vm,
    shared: &SharedRef,
    receiver: &JsValue,
    key: &JsValue,
    val: &JsValue,
) -> Result<bool, JsError> {
    if !v8_object(receiver) {
        return Ok(false);
    }
    let existing = {
        let _swap = VmSwap::enter(vm, shared.clone()).ok_or_else(crossing_error)?;
        let object: &Object = receiver.unchecked_ref();
        Reflect::get_own_property_descriptor(object, key)
    };
    crate::js::wind_dom_fastpath::arm_v8_ran();
    let existing = match existing {
        Ok(desc) => desc,
        Err(error) => return Err(v8_error_to_wind(vm, shared, &error)),
    };
    if existing.is_object() {
        if Reflect::has(&existing, &JsValue::from_str("get")).unwrap_or(false)
            || Reflect::has(&existing, &JsValue::from_str("set")).unwrap_or(false)
        {
            let setter = v8_desc_field(&existing, "set");
            return call_v8_setter(vm, shared, &setter, receiver, val);
        }
        if !v8_desc_field(&existing, "writable").is_truthy() {
            return Ok(false);
        }
        let value_descriptor = glue::null_object();
        let _ = glue::set_own_data(&value_descriptor, &JsValue::from_str("value"), val);
        let object: &Object = receiver.unchecked_ref();
        let result = {
            let _swap = VmSwap::enter(vm, shared.clone()).ok_or_else(crossing_error)?;
            Reflect::define_property(object, key, &value_descriptor)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        return result.map_err(|error| v8_error_to_wind(vm, shared, &error));
    }
    let descriptor = glue::null_object();
    let _ = glue::set_own_data(&descriptor, &JsValue::from_str("value"), val);
    let _ = glue::set_own_data(&descriptor, &JsValue::from_str("writable"), &JsValue::TRUE);
    let _ = glue::set_own_data(
        &descriptor,
        &JsValue::from_str("enumerable"),
        &JsValue::TRUE,
    );
    let _ = glue::set_own_data(
        &descriptor,
        &JsValue::from_str("configurable"),
        &JsValue::TRUE,
    );
    let object: &Object = receiver.unchecked_ref();
    let result = {
        let _swap = VmSwap::enter(vm, shared.clone()).ok_or_else(crossing_error)?;
        Reflect::define_property(object, key, &descriptor)
    };
    crate::js::wind_dom_fastpath::arm_v8_ran();
    result.map_err(|error| v8_error_to_wind(vm, shared, &error))
}

fn reflect_set_with_receiver(
    vm: &mut Vm,
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
    val: &JsValue,
    receiver: &JsValue,
) -> Result<bool, JsError> {
    let result = {
        let _swap = VmSwap::enter(vm, shared.clone()).ok_or_else(crossing_error)?;
        Reflect::set_with_receiver(target, key, val, receiver)
    };
    crate::js::wind_dom_fastpath::arm_v8_ran();
    result.map_err(|error| v8_error_to_wind(vm, shared, &error))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn set_with_v8_receiver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: Value,
    key: &JsValue,
    key_wind: Value,
    val: &JsValue,
    val_wind: Value,
    receiver: &JsValue,
    receiver_wind: Value,
) -> Result<bool, JsError> {
    let mut scope = VmRootScope::enter(vm);
    scope.root(value);
    let mut current = value.as_object();
    while let Some(id) = current {
        let rooted = scope.root_object(id);
        let id = rooted.id();
        if !scope.vm().heap.is_live(id) {
            return Ok(false);
        }
        if scope.vm().heap.kind_of(id) == wind::heap::ObjectKind::Host {
            let raw = scope.vm().heap.header(id).host_handle().raw();
            let v8_target = shared.borrow().lookup(raw);
            let Some(v8_target) = v8_target else {
                return Ok(false);
            };
            if !v8_object(&v8_target) {
                return Ok(false);
            }
            return reflect_set_with_receiver(scope.vm(), shared, &v8_target, key, val, receiver);
        }
        if scope.vm().heap.kind_of(id) == wind::heap::ObjectKind::Proxy {
            let atom = wind::builtins::reflect::key_to_atom(scope.vm(), &mut *host, key_wind)?;
            let out = wind::builtins::reflect::object_set(
                scope.vm(),
                &mut *host,
                Value::from_object(id),
                atom,
                val_wind,
                receiver_wind,
            );
            crate::js::wind_dom_fastpath::arm_v8_ran();
            return out;
        }
        let desc = get_own_property_desc(scope.vm(), &mut *host, Value::from_object(id), key_wind)?;
        if let Some(desc) = desc.as_ref() {
            root_desc_values(&mut scope, desc);
        }
        match desc {
            Some(desc) => {
                if desc.get.is_some() || desc.set.is_some() {
                    let Some(setter) = desc.set else {
                        return Ok(false);
                    };
                    if !wind::vm::is_callable(scope.vm(), setter) {
                        return Ok(false);
                    }
                    return scope
                        .vm()
                        .call_value(setter, receiver_wind, &[val_wind], &mut *host)
                        .map(|_| true);
                }
                if desc.writable == Some(false) {
                    return Ok(false);
                }
                return define_on_v8_receiver(scope.vm(), shared, receiver, key, val);
            }
            None => current = scope.vm().heap.proto_of(id),
        }
    }
    define_on_v8_receiver(scope.vm(), shared, receiver, key, val)
}

pub(super) fn proxy_has(
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
) -> Result<JsValue, JsValue> {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::FALSE);
    };
    with_active_host(shared, Ok(JsValue::FALSE), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        let key_wind = key_to_wind(scope.vm(), host, shared, key);
        scope.root(key_wind);
        trap_crossing(scope.vm(), host, shared)?;
        let found = match has_element(scope.vm(), host, value, key_wind) {
            Ok(found) => found,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        if let Some(shell) = shell_object(target) {
            if !found {
                prune_stale_shell_key(shell, key);
            }
            let slot =
                Reflect::get_own_property_descriptor(shell, key).unwrap_or(JsValue::UNDEFINED);
            if slot.is_object() && !desc_field(&slot, "configurable").is_truthy() {
                return Ok(JsValue::TRUE);
            }
        }
        Ok(JsValue::from_bool(found))
    })
}

pub(super) fn proxy_own_keys(shared: &SharedRef, target: &JsValue) -> Result<JsValue, JsValue> {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(Array::new().into());
    };
    with_active_host(shared, Ok(JsValue::from(Array::new())), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        if let Some(shell) = shell_object(target) {
            if Reflect::is_extensible(shell).unwrap_or(false) {
                let extensible = match is_extensible(scope.vm(), host, value) {
                    Ok(extensible) => extensible,
                    Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
                };
                if !extensible {
                    if let Err(error) = close_shell(scope.vm(), host, shared, value, shell) {
                        return result_to_v8(scope.vm(), host, shared, Err(error));
                    }
                }
            }
        }
        let keys = match own_property_keys(scope.vm(), host, value) {
            Ok(keys) => keys,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        for key in &keys {
            scope.root(*key);
        }
        let out = Array::new();
        for key in keys {
            let converted = wind_to_v8_in(scope.vm(), host, shared, key, 0);
            trap_crossing(scope.vm(), host, shared)?;
            out.push(&converted);
        }
        if let Some(shell) = shell_object(target) {
            if let Ok(shell_keys) = Reflect::own_keys(shell) {
                for index in 0..shell_keys.length() {
                    let sk = shell_keys.get(index);
                    let present = (0..out.length()).any(|i| Object::is(&out.get(i), &sk));
                    if present {
                        continue;
                    }
                    let slot = Reflect::get_own_property_descriptor(shell, &sk)
                        .unwrap_or(JsValue::UNDEFINED);
                    if slot.is_object() && !desc_field(&slot, "configurable").is_truthy() {
                        out.push(&sk);
                    } else {
                        let _ = Reflect::delete_property(shell, &sk);
                    }
                }
            }
        }
        Ok(out.into())
    })
}

fn prototype_descriptor_on_shell(
    target: &JsValue,
    desc: Option<PropDesc>,
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
) -> JsValue {
    let Some(shell) = shell_object(target) else {
        return JsValue::UNDEFINED;
    };
    let key = JsValue::from_str("prototype");
    if let Some(desc) = desc {
        let mirror = descriptor_to_v8(desc, vm, host, shared);
        if let Some(mirror) = mirror.as_ref() {
            let _ = Reflect::define_property(shell, &key, mirror);
        }
        let updated =
            Reflect::get_own_property_descriptor(shell, &key).unwrap_or(JsValue::UNDEFINED);
        return if updated.is_object() {
            updated
        } else {
            mirror.map_or(JsValue::UNDEFINED, JsValue::from)
        };
    }
    let slot = Reflect::get_own_property_descriptor(shell, &key).unwrap_or(JsValue::UNDEFINED);
    if slot.is_object() && desc_field(&slot, "writable").is_truthy() {
        let mirror = glue::null_object();
        let _ = glue::set_own_data(&mirror, &JsValue::from_str("value"), &JsValue::UNDEFINED);
        let _ = glue::set_own_data(&mirror, &JsValue::from_str("writable"), &JsValue::FALSE);
        let _ = glue::set_own_data(&mirror, &JsValue::from_str("enumerable"), &JsValue::FALSE);
        let _ = glue::set_own_data(&mirror, &JsValue::from_str("configurable"), &JsValue::FALSE);
        let _ = Reflect::define_property(shell, &key, &mirror);
        let updated =
            Reflect::get_own_property_descriptor(shell, &key).unwrap_or(JsValue::UNDEFINED);
        return if updated.is_object() {
            updated
        } else {
            mirror.into()
        };
    }
    if slot.is_object() {
        return slot;
    }
    JsValue::UNDEFINED
}

pub(super) fn proxy_gopd(
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
    name: i32,
) -> Result<JsValue, JsValue> {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::UNDEFINED);
    };
    with_active_host(shared, Ok(JsValue::UNDEFINED), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        let key_wind = if name >= 0 {
            let found = shared.borrow().read_names.names.get(name as usize).copied();
            match found {
                Some(key) => key,
                None => return Ok(JsValue::UNDEFINED),
            }
        } else {
            key_to_wind(scope.vm(), host, shared, key)
        };
        scope.root(key_wind);
        trap_crossing(scope.vm(), host, shared)?;
        let desc = match get_own_property_desc(scope.vm(), host, value, key_wind) {
            Ok(desc) => desc,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        if key.as_string().as_deref() == Some("prototype") && target.is_function() {
            let out = prototype_descriptor_on_shell(target, desc, scope.vm(), host, shared);
            trap_crossing(scope.vm(), host, shared)?;
            return Ok(out);
        }
        let Some(desc) = desc else {
            if let Some(shell) = shell_object(target) {
                let slot =
                    Reflect::get_own_property_descriptor(shell, key).unwrap_or(JsValue::UNDEFINED);
                if slot.is_object() && !desc_field(&slot, "configurable").is_truthy() {
                    return Ok(slot);
                }
                prune_stale_shell_key(shell, key);
            }
            return Ok(JsValue::UNDEFINED);
        };
        let fixed = desc.configurable == Some(false);
        let mirror = descriptor_to_v8(desc, scope.vm(), host, shared);
        trap_crossing(scope.vm(), host, shared)?;
        if let Some(shell) = shell_object(target) {
            if fixed {
                if let Some(mirror) = mirror.as_ref() {
                    let _ = Reflect::define_property(shell, key, mirror);
                }
            } else {
                let extensible = match is_extensible(scope.vm(), host, value) {
                    Ok(extensible) => extensible,
                    Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
                };
                if !extensible {
                    if let Err(error) = close_shell(scope.vm(), host, shared, value, shell) {
                        return result_to_v8(scope.vm(), host, shared, Err(error));
                    }
                }
            }
        }
        Ok(mirror.map_or(JsValue::UNDEFINED, JsValue::from))
    })
}

pub(super) fn proxy_define_property(
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
    desc_js: &JsValue,
) -> Result<JsValue, JsValue> {
    let (Some(value), Some(shell)) = (proxy_value_for_target(shared, target), shell_object(target))
    else {
        return Ok(JsValue::FALSE);
    };
    define_property_on(shared, value, shell, key, desc_js)
}

fn define_property_on(
    shared: &SharedRef,
    value: Value,
    shell: &Object,
    key: &JsValue,
    desc_js: &JsValue,
) -> Result<JsValue, JsValue> {
    let Some((slot, slot_fixed)) = shell_accepts_define(shell, key, desc_js) else {
        return Ok(JsValue::FALSE);
    };
    let asked_fixed = desc_present(desc_js, "configurable").is_some_and(|c| !c.is_truthy());
    with_active_host(shared, Ok(JsValue::FALSE), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        let key_wind = key_to_wind(scope.vm(), host, shared, key);
        scope.root(key_wind);
        trap_crossing(scope.vm(), host, shared)?;
        let prop_desc = v8_desc_to_wind(&mut scope, host, shared, desc_js);
        trap_crossing(scope.vm(), host, shared)?;
        let ok = match define_own_property(scope.vm(), host, value, key_wind, &prop_desc) {
            Ok(ok) => ok,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        if !ok {
            return Ok(JsValue::FALSE);
        }
        let own = match get_own_property_desc(scope.vm(), host, value, key_wind) {
            Ok(own) => own,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        let fixed = own
            .as_ref()
            .map_or(asked_fixed, |d| d.configurable == Some(false));
        let shell_closed = !Reflect::is_extensible(shell).unwrap_or(true);
        if !fixed && !slot_fixed && !shell_closed {
            return Ok(JsValue::TRUE);
        }
        let Some(own) = own else {
            return Ok(JsValue::FALSE);
        };
        let Some(mirror) = descriptor_to_v8(own, scope.vm(), host, shared) else {
            return Ok(JsValue::FALSE);
        };
        trap_crossing(scope.vm(), host, shared)?;
        let synced = mirror_into_shell(shell, key, &mirror, &slot, slot_fixed, desc_js);
        Ok(JsValue::from_bool(synced))
    })
}

pub(super) fn proxy_delete_property(
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
) -> Result<JsValue, JsValue> {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::FALSE);
    };
    with_active_host(shared, Ok(JsValue::FALSE), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        let key_wind = key_to_wind(scope.vm(), host, shared, key);
        scope.root(key_wind);
        trap_crossing(scope.vm(), host, shared)?;
        let ok = match delete_element(scope.vm(), host, value, key_wind) {
            Ok(ok) => ok,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        if ok {
            if let Some(shell) = shell_object(target) {
                let _ = Reflect::delete_property(shell, key);
            }
        }
        Ok(JsValue::from_bool(ok))
    })
}

pub(super) fn proxy_is_extensible(
    shared: &SharedRef,
    target: &JsValue,
) -> Result<JsValue, JsValue> {
    let Some(shell) = shell_object(target) else {
        return Ok(JsValue::FALSE);
    };
    if !Reflect::is_extensible(shell).unwrap_or(false) {
        return Ok(JsValue::FALSE);
    }
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::TRUE);
    };
    with_active_host(shared, Ok(JsValue::TRUE), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        let extensible = match is_extensible(scope.vm(), host, value) {
            Ok(extensible) => extensible,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        if !extensible {
            if let Err(error) = close_shell(scope.vm(), host, shared, value, shell) {
                return result_to_v8(scope.vm(), host, shared, Err(error));
            }
        }
        Ok(JsValue::from_bool(
            Reflect::is_extensible(shell).unwrap_or(false),
        ))
    })
}

pub(super) fn proxy_prevent_extensions(
    shared: &SharedRef,
    target: &JsValue,
) -> Result<JsValue, JsValue> {
    let (Some(value), Some(shell)) = (proxy_value_for_target(shared, target), shell_object(target))
    else {
        return Ok(JsValue::FALSE);
    };
    with_active_host(shared, Ok(JsValue::FALSE), |vm, host| {
        let mut scope = VmRootScope::enter(vm);
        scope.root(value);
        let ok = match prevent_extensions(scope.vm(), host, value) {
            Ok(ok) => ok,
            Err(error) => return result_to_v8(scope.vm(), host, shared, Err(error)),
        };
        if ok {
            if let Err(error) = close_shell(scope.vm(), host, shared, value, shell) {
                return result_to_v8(scope.vm(), host, shared, Err(error));
            }
        }
        Ok(JsValue::from_bool(
            ok && !Reflect::is_extensible(shell).unwrap_or(true),
        ))
    })
}
