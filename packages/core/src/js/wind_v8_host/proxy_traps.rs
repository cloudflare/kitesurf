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
    global_value, key_to_wind, prop_named, proxy_value_for_target, v8_to_wind_in, wind_to_v8_in,
    with_active_host,
};
use super::handles::{SharedRef, VmSwap};

pub(super) fn reflect_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: &str,
    args: &[Value],
) -> Result<Option<Value>, JsError> {
    let Some(reflect) = global_value(vm, "Reflect") else {
        return Ok(None);
    };
    let Some(method_value) = prop_named(vm, host, reflect, method) else {
        return Ok(None);
    };
    if !wind::vm::is_callable(vm, method_value) {
        return Ok(None);
    }
    let result = vm.call_value(method_value, reflect, args, host);
    crate::js::wind_dom_fastpath::arm_v8_ran();
    result.map(Some)
}

pub(super) fn sync_function_shell_meta(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    shell: &JsValue,
    fn_value: Value,
) {
    let Some(shell_obj) = shell.dyn_ref::<Object>() else {
        return;
    };
    for key_name in ["length", "name"] {
        let key_js = JsValue::from_str(key_name);
        let key_wind = key_to_wind(vm, &mut *host, shared, &key_js);
        let Ok(Some(desc)) = get_own_property_desc(vm, &mut *host, fn_value, key_wind) else {
            continue;
        };
        let mirror = descriptor_to_v8(desc, vm, &mut *host, shared);
        if let Some(mirror_obj) = mirror.dyn_ref::<Object>() {
            let _ = Reflect::define_property(shell_obj, &key_js, mirror_obj);
        }
    }
}

fn define_function_meta(target: &JsValue, length: f64, name: &str) {
    let Some(object) = target.dyn_ref::<Object>() else {
        return;
    };
    for (key_name, value) in [
        ("length", JsValue::from_f64(length)),
        ("name", JsValue::from_str(name)),
    ] {
        let descriptor = Object::new();
        let _ = Reflect::set(&descriptor, &JsValue::from_str("value"), &value);
        let _ = Reflect::set(&descriptor, &JsValue::from_str("writable"), &JsValue::FALSE);
        let _ = Reflect::set(
            &descriptor,
            &JsValue::from_str("enumerable"),
            &JsValue::FALSE,
        );
        let _ = Reflect::set(
            &descriptor,
            &JsValue::from_str("configurable"),
            &JsValue::TRUE,
        );
        let _ = Reflect::define_property(object, &JsValue::from_str(key_name), &descriptor);
    }
}

fn constructible_function_target() -> JsValue {
    if let Some(wrap) =
        crate::js::internals::get("wrapBoaFunction").and_then(|v| v.dyn_into::<Function>().ok())
    {
        let noop = Reflect::get(&super::global_this(), &JsValue::from_str("Function"))
            .ok()
            .and_then(|f| Reflect::get(&f, &JsValue::from_str("prototype")).ok())
            .unwrap_or(JsValue::UNDEFINED);
        if let Ok(target) = wrap.call3(&JsValue::UNDEFINED, &noop, &noop, &JsValue::from_f64(0.0)) {
            if target.is_function() {
                define_function_meta(&target, 0.0, "");
                return target;
            }
        }
    }
    let global = super::global_this();
    let target = Reflect::get(&global, &JsValue::from_str("Array"))
        .ok()
        .and_then(|ctor| {
            let bind = Reflect::get(&ctor, &JsValue::from_str("bind")).ok()?;
            let bind: Function = bind.dyn_into().ok()?;
            let args = Array::new();
            args.push(&JsValue::NULL);
            Reflect::apply(&bind, &ctor, &args).ok()
        })
        .filter(JsValue::is_function)
        .unwrap_or(JsValue::NULL);
    if target.is_function() {
        define_function_meta(&target, 0.0, "");
    }
    target
}

pub(super) fn function_proxy_target() -> JsValue {
    constructible_function_target()
}

pub(super) fn function_prototype_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    id: ObjectId,
) -> Option<JsValue> {
    let function_proto = vm.intrinsics.function_proto?;
    let proto_value = Value::from_object(function_proto);
    for (index, name) in ["call", "apply", "bind", "toString"].iter().enumerate() {
        let atom = vm.atoms.intern(name);
        let matched = wind::vm::get_property(vm, host, proto_value, atom)
            .ok()
            .and_then(|method| method.as_object())
            == Some(id);
        if !matched {
            continue;
        }
        let state = shared.borrow();
        return Some(match index {
            0 => state.v8_function_call.clone(),
            1 => state.v8_function_apply.clone(),
            2 => state.v8_function_bind.clone(),
            _ => state.v8_function_to_string.clone(),
        });
    }
    None
}

fn set_field(object: &Object, name: &str, value: &JsValue) {
    let _ = Reflect::set(object, &JsValue::from_str(name), value);
}

pub(super) fn descriptor_to_v8(
    desc: PropDesc,
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
) -> JsValue {
    let object = Object::new();
    if let Some(value) = desc.value {
        let v8 = wind_to_v8_in(vm, host, shared, value, 0);
        set_field(&object, "value", &v8);
    }
    if let Some(get) = desc.get {
        let v8 = wind_to_v8_in(vm, host, shared, get, 0);
        set_field(&object, "get", &v8);
    }
    if let Some(set) = desc.set {
        let v8 = wind_to_v8_in(vm, host, shared, set, 0);
        set_field(&object, "set", &v8);
    }
    if let Some(writable) = desc.writable {
        set_field(&object, "writable", &JsValue::from_bool(writable));
    }
    if let Some(enumerable) = desc.enumerable {
        set_field(&object, "enumerable", &JsValue::from_bool(enumerable));
    }
    if let Some(configurable) = desc.configurable {
        set_field(&object, "configurable", &JsValue::from_bool(configurable));
    }
    object.into()
}

fn desc_field(desc: &JsValue, name: &str) -> JsValue {
    Reflect::get(desc, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

fn desc_present(desc: &JsValue, name: &str) -> Option<JsValue> {
    let key = JsValue::from_str(name);
    if Reflect::has(desc, &key).unwrap_or(false) {
        Reflect::get(desc, &key).ok()
    } else {
        None
    }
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
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    desc: &JsValue,
) -> PropDesc {
    PropDesc {
        value: desc_present(desc, "value").map(|v| v8_to_wind_in(vm, host, shared, &v, 0)),
        writable: desc_present(desc, "writable").map(|v| v.is_truthy()),
        get: desc_present(desc, "get").map(|v| v8_to_wind_in(vm, host, shared, &v, 0)),
        set: desc_present(desc, "set").map(|v| v8_to_wind_in(vm, host, shared, &v, 0)),
        enumerable: desc_present(desc, "enumerable").map(|v| v.is_truthy()),
        configurable: desc_present(desc, "configurable").map(|v| v.is_truthy()),
    }
}

fn mirror_into_shell(
    shell: &Object,
    key: &JsValue,
    mirror: &JsValue,
    slot: &JsValue,
    slot_fixed: bool,
    desc: &JsValue,
) -> bool {
    if slot_fixed {
        for name in ["get", "set"] {
            let k = JsValue::from_str(name);
            if Reflect::has(slot, &k).unwrap_or(false) {
                let _ = Reflect::set(mirror, &k, &desc_field(slot, name));
            }
        }
    }
    for name in ["get", "set", "value"] {
        if let Some(v) = desc_present(desc, name) {
            let _ = Reflect::set(mirror, &JsValue::from_str(name), &v);
        }
    }
    let Some(mirror_obj) = mirror.dyn_ref::<Object>() else {
        return false;
    };
    Reflect::define_property(shell, key, mirror_obj).unwrap_or(false)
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
    let keys = own_property_keys(vm, host, value)?;
    for key in keys {
        let Some(desc) = get_own_property_desc(vm, host, value, key)? else {
            continue;
        };
        let key_js = wind_to_v8_in(vm, host, shared, key, 0);
        let mirror = descriptor_to_v8(desc, vm, host, shared);
        if let Some(mirror_obj) = mirror.dyn_ref::<Object>() {
            let _ = Reflect::define_property(shell, &key_js, mirror_obj);
        }
    }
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
        let _swap = VmSwap::enter_unchecked(vm, shared.clone());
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
        let _swap = VmSwap::enter_unchecked(vm, shared.clone());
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
        let value_descriptor = Object::new();
        let _ = Reflect::set(&value_descriptor, &JsValue::from_str("value"), val);
        let object: &Object = receiver.unchecked_ref();
        let result = {
            let _swap = VmSwap::enter_unchecked(vm, shared.clone());
            Reflect::define_property(object, key, &value_descriptor)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        return result.map_err(|error| v8_error_to_wind(vm, shared, &error));
    }
    let descriptor = Object::new();
    let _ = Reflect::set(&descriptor, &JsValue::from_str("value"), val);
    let _ = Reflect::set(&descriptor, &JsValue::from_str("writable"), &JsValue::TRUE);
    let _ = Reflect::set(
        &descriptor,
        &JsValue::from_str("enumerable"),
        &JsValue::TRUE,
    );
    let _ = Reflect::set(
        &descriptor,
        &JsValue::from_str("configurable"),
        &JsValue::TRUE,
    );
    let object: &Object = receiver.unchecked_ref();
    let result = {
        let _swap = VmSwap::enter_unchecked(vm, shared.clone());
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
        let _swap = VmSwap::enter_unchecked(vm, shared.clone());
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
    let mut current = value.as_object();
    while let Some(id) = current {
        if !vm.heap.is_live(id) {
            return Ok(false);
        }
        if vm.heap.kind_of(id) == wind::heap::ObjectKind::Host {
            let raw = vm.heap.header(id).host_handle().raw();
            let v8_target = shared.borrow().lookup(raw);
            let Some(v8_target) = v8_target else {
                return Ok(false);
            };
            if !v8_object(&v8_target) {
                return Ok(false);
            }
            return reflect_set_with_receiver(vm, shared, &v8_target, key, val, receiver);
        }
        let desc = match get_own_property_desc(vm, &mut *host, Value::from_object(id), key_wind) {
            Ok(desc) => desc,
            Err(error) => return Err(error),
        };
        match desc {
            Some(desc) => {
                if desc.get.is_some() || desc.set.is_some() {
                    let Some(setter) = desc.set else {
                        return Ok(false);
                    };
                    if !wind::vm::is_callable(vm, setter) {
                        return Ok(false);
                    }
                    return vm
                        .call_value(setter, receiver_wind, &[val_wind], &mut *host)
                        .map(|_| true);
                }
                if desc.writable == Some(false) {
                    return Ok(false);
                }
                return define_on_v8_receiver(vm, shared, receiver, key, val);
            }
            None => current = vm.heap.proto_of(id),
        }
    }
    define_on_v8_receiver(vm, shared, receiver, key, val)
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
        let key_wind = key_to_wind(vm, host, shared, key);
        let found = match has_element(vm, host, value, key_wind) {
            Ok(found) => found,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
        };
        if let Some(shell) = target.dyn_ref::<Object>() {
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
        if let Some(shell) = target.dyn_ref::<Object>() {
            if Reflect::is_extensible(shell).unwrap_or(false) {
                let extensible = match is_extensible(vm, host, value) {
                    Ok(extensible) => extensible,
                    Err(error) => return result_to_v8(vm, host, shared, Err(error)),
                };
                if !extensible {
                    if let Err(error) = close_shell(vm, host, shared, value, shell) {
                        return result_to_v8(vm, host, shared, Err(error));
                    }
                }
            }
        }
        let keys = match own_property_keys(vm, host, value) {
            Ok(keys) => keys,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
        };
        let out = Array::new();
        for key in keys {
            let converted = wind_to_v8_in(vm, host, shared, key, 0);
            out.push(&converted);
        }
        if let Some(shell) = target.dyn_ref::<Object>() {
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
    let Some(shell) = target.dyn_ref::<Object>() else {
        return JsValue::UNDEFINED;
    };
    let key = JsValue::from_str("prototype");
    if let Some(desc) = desc {
        let mirror = descriptor_to_v8(desc, vm, host, shared);
        if let Some(mirror_obj) = mirror.dyn_ref::<Object>() {
            let _ = Reflect::define_property(shell, &key, mirror_obj);
        }
        let updated =
            Reflect::get_own_property_descriptor(shell, &key).unwrap_or(JsValue::UNDEFINED);
        return if updated.is_object() { updated } else { mirror };
    }
    let slot = Reflect::get_own_property_descriptor(shell, &key).unwrap_or(JsValue::UNDEFINED);
    if slot.is_object() && desc_field(&slot, "writable").is_truthy() {
        let mirror = Object::new();
        let _ = Reflect::set(&mirror, &JsValue::from_str("value"), &JsValue::UNDEFINED);
        let _ = Reflect::set(&mirror, &JsValue::from_str("writable"), &JsValue::FALSE);
        let _ = Reflect::set(&mirror, &JsValue::from_str("enumerable"), &JsValue::FALSE);
        let _ = Reflect::set(&mirror, &JsValue::from_str("configurable"), &JsValue::FALSE);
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
        let key_wind = if name >= 0 {
            let found = shared.borrow().read_names.names.get(name as usize).copied();
            match found {
                Some(key) => key,
                None => return Ok(JsValue::UNDEFINED),
            }
        } else {
            key_to_wind(vm, host, shared, key)
        };
        let desc = match get_own_property_desc(vm, host, value, key_wind) {
            Ok(desc) => desc,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
        };
        if key.as_string().as_deref() == Some("prototype") && target.is_function() {
            return Ok(prototype_descriptor_on_shell(
                target, desc, vm, host, shared,
            ));
        }
        let Some(desc) = desc else {
            if let Some(shell) = target.dyn_ref::<Object>() {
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
        let mirror = descriptor_to_v8(desc, vm, host, shared);
        if let Some(shell) = target.dyn_ref::<Object>() {
            if fixed {
                if let Some(mirror_obj) = mirror.dyn_ref::<Object>() {
                    let _ = Reflect::define_property(shell, key, mirror_obj);
                }
            } else {
                let extensible = match is_extensible(vm, host, value) {
                    Ok(extensible) => extensible,
                    Err(error) => return result_to_v8(vm, host, shared, Err(error)),
                };
                if !extensible {
                    if let Err(error) = close_shell(vm, host, shared, value, shell) {
                        return result_to_v8(vm, host, shared, Err(error));
                    }
                }
            }
        }
        Ok(mirror)
    })
}

pub(super) fn proxy_define_property(
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
    desc_js: &JsValue,
) -> Result<JsValue, JsValue> {
    let (Some(value), Some(shell)) = (
        proxy_value_for_target(shared, target),
        target.dyn_ref::<Object>(),
    ) else {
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
        let key_wind = key_to_wind(vm, host, shared, key);
        let prop_desc = v8_desc_to_wind(vm, host, shared, desc_js);
        let ok = match define_own_property(vm, host, value, key_wind, &prop_desc) {
            Ok(ok) => ok,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
        };
        if !ok {
            return Ok(JsValue::FALSE);
        }
        let own = match get_own_property_desc(vm, host, value, key_wind) {
            Ok(own) => own,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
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
        let mirror = descriptor_to_v8(own, vm, host, shared);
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
        let key_wind = key_to_wind(vm, host, shared, key);
        let ok = match delete_element(vm, host, value, key_wind) {
            Ok(ok) => ok,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
        };
        if ok {
            if let Some(shell) = target.dyn_ref::<Object>() {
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
    let Some(shell) = target.dyn_ref::<Object>() else {
        return Ok(JsValue::FALSE);
    };
    if !Reflect::is_extensible(shell).unwrap_or(false) {
        return Ok(JsValue::FALSE);
    }
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Ok(JsValue::TRUE);
    };
    with_active_host(shared, Ok(JsValue::TRUE), |vm, host| {
        let extensible = match is_extensible(vm, host, value) {
            Ok(extensible) => extensible,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
        };
        if !extensible {
            if let Err(error) = close_shell(vm, host, shared, value, shell) {
                return result_to_v8(vm, host, shared, Err(error));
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
    let (Some(value), Some(shell)) = (
        proxy_value_for_target(shared, target),
        target.dyn_ref::<Object>(),
    ) else {
        return Ok(JsValue::FALSE);
    };
    with_active_host(shared, Ok(JsValue::FALSE), |vm, host| {
        let ok = match prevent_extensions(vm, host, value) {
            Ok(ok) => ok,
            Err(error) => return result_to_v8(vm, host, shared, Err(error)),
        };
        if ok {
            if let Err(error) = close_shell(vm, host, shared, value, shell) {
                return result_to_v8(vm, host, shared, Err(error));
            }
        }
        Ok(JsValue::from_bool(
            ok && !Reflect::is_extensible(shell).unwrap_or(true),
        ))
    })
}
