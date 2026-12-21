// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! V8 Proxy traps and target-shell invariant sync for Wind objects exposed to V8.

use std::cell::RefCell;

use js_sys::{Array, Function, Object, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wind::host::{HostHooks, PropDesc};
use wind::value::Value;
use wind::vm::{
    Vm, define_own_property, delete_element, get_own_property_desc, get_property, has_element,
    is_extensible, own_property_keys, prevent_extensions,
};

use super::convert::{
    convert_args, descriptor_to_v8, ensure_closure_meta, function_has_prototype, global_value,
    key_to_wind, make_closure, make_closure2, make_fallible_closure, nested_host, prop_named,
    proxy_value_for_target, set_trap, v8_to_wind_in, wind_to_v8_in,
};
use super::handles::{SharedRef, with_active_vm};

thread_local! {
    static METHOD_TRAMPOLINES: RefCell<js_sys::WeakMap<JsValue, JsValue>> =
        RefCell::new(js_sys::WeakMap::new_typed());
}

pub(super) fn reflect_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: &str,
    args: &[Value],
) -> Option<Value> {
    let reflect = global_value(vm, "Reflect")?;
    let method_value = prop_named(vm, host, reflect, method)?;
    if !wind::vm::is_callable(vm, method_value) {
        return None;
    }
    vm.call_value(method_value, reflect, args, host).ok()
}

pub(super) fn is_wind_callable(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    matches!(
        vm.heap.kind_of(id),
        wind::heap::ObjectKind::Closure
            | wind::heap::ObjectKind::NativeFn
            | wind::heap::ObjectKind::BoundFn
    )
}

fn cached_method_trampoline(target: &JsValue, fn_value: Value) -> Option<JsValue> {
    let key = JsValue::from_str(&format!("{:016x}", fn_value.to_bits()));
    METHOD_TRAMPOLINES.with(|cell| {
        let weak = cell.borrow();
        let map_js = weak.get(target);
        if !map_js.is_object() {
            return None;
        }
        let map: js_sys::Map<JsValue, JsValue> = map_js.unchecked_into();
        let found = map.get(&key);
        found.is_function().then_some(found)
    })
}

fn cache_method_trampoline(target: &JsValue, fn_value: Value, wrapper: &JsValue) {
    let key = JsValue::from_str(&format!("{:016x}", fn_value.to_bits()));
    METHOD_TRAMPOLINES.with(|cell| {
        let weak = cell.borrow();
        let map_js = weak.get(target);
        if map_js.is_object() {
            let map: js_sys::Map<JsValue, JsValue> = map_js.unchecked_into();
            map.set(&key, wrapper);
            return;
        }
        let map: js_sys::Map<JsValue, JsValue> = js_sys::Map::new_typed();
        map.set(&key, wrapper);
        let map_value: JsValue = map.into();
        weak.set(target, &map_value);
    });
}

fn trampoline_get(shared: &SharedRef, fn_value: Value, key: &JsValue) -> JsValue {
    if let Some(name) = key.as_string() {
        if matches!(name.as_str(), "call" | "apply" | "bind" | "toString") {
            let proto = shared.borrow().v8_function_proto.clone();
            if let Ok(native) = Reflect::get(&proto, &JsValue::from_str(&name)) {
                if !native.is_undefined() {
                    return native;
                }
            }
        }
    }
    with_active_vm(shared, JsValue::UNDEFINED, |vm| {
        let mut host = nested_host(shared.clone());
        let key_wind = key_to_wind(vm, &mut host, shared, key);
        ensure_closure_meta(vm, &mut host, fn_value, key, key_wind);
        let out =
            wind::vm::get_element(vm, &mut host, fn_value, key_wind).unwrap_or(Value::UNDEFINED);
        wind_to_v8_in(vm, &mut host, shared, out, 0)
    })
}

fn trampoline_apply(
    shared: &SharedRef,
    fn_value: Value,
    holder: Value,
    this: &JsValue,
    args: &JsValue,
) -> Result<JsValue, JsValue> {
    with_active_vm(shared, Ok(JsValue::UNDEFINED), |vm| {
        let mut host = nested_host(shared.clone());
        let this_wind = if this.is_undefined() {
            holder
        } else {
            v8_to_wind_in(vm, &mut host, shared, this, 0)
        };
        let args_wind = convert_args(vm, &mut host, shared, args);
        let out = vm.call_value(fn_value, this_wind, &args_wind, &mut host);
        let _ = wind::builtins::promise::drain_microtasks(vm, &mut host, 4096);
        match out {
            Ok(v) => {
                shared.borrow_mut().clear_v8_errors();
                Ok(wind_to_v8_in(vm, &mut host, shared, v, 0))
            }
            Err(error) => {
                let rt = super::runtime::RuntimeError::from_js(&error, None, Some(shared));
                Err(super::runtime::error_to_js(&rt))
            }
        }
    })
}

fn trampoline_construct(shared: &SharedRef, fn_value: Value, args: &JsValue) -> JsValue {
    with_active_vm(shared, JsValue::UNDEFINED, |vm| {
        let mut host = nested_host(shared.clone());
        let args_wind = convert_args(vm, &mut host, shared, args);
        let out = vm
            .construct_value(&mut host, fn_value, &args_wind)
            .unwrap_or(Value::UNDEFINED);
        shared.borrow_mut().clear_v8_errors();
        wind_to_v8_in(vm, &mut host, shared, out, 0)
    })
}

pub(super) fn bound_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    holder: Value,
    fn_value: Value,
    target: &JsValue,
) -> JsValue {
    if let Some(cached) = cached_method_trampoline(target, fn_value) {
        return cached;
    }
    let constructible = function_has_prototype(vm, host, shared, fn_value);
    let shell = function_proxy_target(constructible);
    let handler = Object::new();
    let s = shared.clone();
    let get = make_closure(move |_t, k, _r| trampoline_get(&s, fn_value, &k));
    let s = shared.clone();
    let apply = make_fallible_closure(move |_t, this, args| {
        trampoline_apply(&s, fn_value, holder, &this, &args)
    });
    let s = shared.clone();
    let construct = make_closure2(move |_t, args| trampoline_construct(&s, fn_value, &args));
    set_trap(&handler, "get", &get);
    set_trap(&handler, "apply", &apply);
    set_trap(&handler, "construct", &construct);
    let proxy: JsValue = js_sys::Proxy::new(&shell, &handler).into();
    cache_method_trampoline(target, fn_value, &proxy);
    proxy
}

fn constructible_function_target() -> JsValue {
    if let Some(wrap) =
        crate::js::internals::get("wrapBoaFunction").and_then(|v| v.dyn_into::<Function>().ok())
    {
        let noop = Reflect::get(&js_sys::global(), &JsValue::from_str("Function"))
            .ok()
            .and_then(|f| Reflect::get(&f, &JsValue::from_str("prototype")).ok())
            .unwrap_or(JsValue::UNDEFINED);
        if let Ok(target) = wrap.call3(&JsValue::UNDEFINED, &noop, &noop, &JsValue::from_f64(0.0)) {
            if target.is_function() {
                return target;
            }
        }
    }
    let global = js_sys::global();
    Reflect::get(&global, &JsValue::from_str("Array"))
        .ok()
        .and_then(|ctor| {
            let bind = Reflect::get(&ctor, &JsValue::from_str("bind")).ok()?;
            let bind: Function = bind.dyn_into().ok()?;
            let args = Array::new();
            args.push(&JsValue::NULL);
            Reflect::apply(&bind, &ctor, &args).ok()
        })
        .filter(JsValue::is_function)
        .unwrap_or(JsValue::NULL)
}

fn bound_function_target() -> JsValue {
    let function_proto = Reflect::get(&js_sys::global(), &JsValue::from_str("Function"))
        .ok()
        .and_then(|ctor| Reflect::get(&ctor, &JsValue::from_str("prototype")).ok())
        .filter(JsValue::is_function);
    if let Some(proto) = function_proto {
        if let Some(bind) = Reflect::get(&proto, &JsValue::from_str("bind"))
            .ok()
            .and_then(|value| value.dyn_into::<Function>().ok())
        {
            let args = Array::of1(&JsValue::NULL);
            if let Ok(target) = Reflect::apply(&bind, &proto, &args) {
                if target.is_function() {
                    return target;
                }
            }
        }
    }
    constructible_function_target()
}

pub(super) fn function_proxy_target(constructible: bool) -> JsValue {
    if constructible {
        constructible_function_target()
    } else {
        bound_function_target()
    }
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
) {
    if !Reflect::is_extensible(shell).unwrap_or(false) {
        return;
    }
    let keys = own_property_keys(vm, host, value).unwrap_or_default();
    for key in keys {
        let Some(desc) = get_own_property_desc(vm, host, value, key).ok().flatten() else {
            continue;
        };
        let key_js = wind_to_v8_in(vm, host, shared, key, 0);
        let mirror = descriptor_to_v8(desc, vm, host, shared);
        if let Some(mirror_obj) = mirror.dyn_ref::<Object>() {
            let _ = Reflect::define_property(shell, &key_js, mirror_obj);
        }
    }
    let _ = Reflect::prevent_extensions(shell);
}

fn prune_stale_shell_key(shell: &Object, key: &JsValue) {
    let slot = Reflect::get_own_property_descriptor(shell, key).unwrap_or(JsValue::UNDEFINED);
    if slot.is_object() && desc_field(&slot, "configurable").is_truthy() {
        let _ = Reflect::delete_property(shell, key);
    }
}

pub(super) fn proxy_has(shared: &SharedRef, target: &JsValue, key: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::FALSE;
    };
    with_active_vm(shared, JsValue::FALSE, |vm| {
        let mut host = nested_host(shared.clone());
        let key_wind = key_to_wind(vm, &mut host, shared, key);
        let found = has_element(vm, &mut host, value, key_wind).unwrap_or(false);
        if let Some(shell) = target.dyn_ref::<Object>() {
            if !found {
                prune_stale_shell_key(shell, key);
            }
            let slot =
                Reflect::get_own_property_descriptor(shell, key).unwrap_or(JsValue::UNDEFINED);
            if slot.is_object() && !desc_field(&slot, "configurable").is_truthy() {
                return JsValue::TRUE;
            }
        }
        JsValue::from_bool(found)
    })
}

pub(super) fn proxy_own_keys(shared: &SharedRef, target: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return Array::new().into();
    };
    with_active_vm(shared, JsValue::from(Array::new()), |vm| {
        let mut host = nested_host(shared.clone());
        if let Some(shell) = target.dyn_ref::<Object>() {
            if Reflect::is_extensible(shell).unwrap_or(false)
                && !is_extensible(vm, &mut host, value).unwrap_or(true)
            {
                close_shell(vm, &mut host, shared, value, shell);
            }
        }
        let keys = own_property_keys(vm, &mut host, value).unwrap_or_default();
        let out = Array::new();
        for key in keys {
            let converted = wind_to_v8_in(vm, &mut host, shared, key, 0);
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
        out.into()
    })
}

pub(super) fn proxy_gopd(shared: &SharedRef, target: &JsValue, key: &JsValue) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::UNDEFINED;
    };
    with_active_vm(shared, JsValue::UNDEFINED, |vm| {
        let mut host = nested_host(shared.clone());
        let key_wind = key_to_wind(vm, &mut host, shared, key);
        if key.as_string().as_deref() == Some("length") && Array::is_array(target) {
            let atom = vm.atoms.intern("length");
            let len = get_property(vm, &mut host, value, atom).unwrap_or(Value::from_number(0.0));
            let mirror = Object::new();
            let v8_len = wind_to_v8_in(vm, &mut host, shared, len, 0);
            let _ = Reflect::set(&mirror, &JsValue::from_str("value"), &v8_len);
            let _ = Reflect::set(&mirror, &JsValue::from_str("writable"), &JsValue::TRUE);
            let _ = Reflect::set(&mirror, &JsValue::from_str("enumerable"), &JsValue::FALSE);
            let _ = Reflect::set(&mirror, &JsValue::from_str("configurable"), &JsValue::FALSE);
            if let Some(shell) = target.dyn_ref::<Object>() {
                let _ = Reflect::define_property(shell, key, &mirror);
            }
            return mirror.into();
        }
        let desc = get_own_property_desc(vm, &mut host, value, key_wind)
            .ok()
            .flatten();
        let Some(desc) = desc else {
            if let Some(shell) = target.dyn_ref::<Object>() {
                let slot =
                    Reflect::get_own_property_descriptor(shell, key).unwrap_or(JsValue::UNDEFINED);
                if slot.is_object() && !desc_field(&slot, "configurable").is_truthy() {
                    return slot;
                }
                prune_stale_shell_key(shell, key);
            }
            return JsValue::UNDEFINED;
        };
        let fixed = desc.configurable == Some(false);
        let mirror = descriptor_to_v8(desc, vm, &mut host, shared);
        if let Some(shell) = target.dyn_ref::<Object>() {
            if fixed {
                if let Some(mirror_obj) = mirror.dyn_ref::<Object>() {
                    let _ = Reflect::define_property(shell, key, mirror_obj);
                }
            } else if !is_extensible(vm, &mut host, value).unwrap_or(true) {
                close_shell(vm, &mut host, shared, value, shell);
            }
        }
        mirror
    })
}

pub(super) fn proxy_define_property(
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
    desc_js: &JsValue,
) -> JsValue {
    let (Some(value), Some(shell)) = (
        proxy_value_for_target(shared, target),
        target.dyn_ref::<Object>(),
    ) else {
        return JsValue::FALSE;
    };
    let Some((slot, slot_fixed)) = shell_accepts_define(shell, key, desc_js) else {
        return JsValue::FALSE;
    };
    let asked_fixed = desc_present(desc_js, "configurable").is_some_and(|c| !c.is_truthy());
    with_active_vm(shared, JsValue::FALSE, |vm| {
        let mut host = nested_host(shared.clone());
        let key_wind = key_to_wind(vm, &mut host, shared, key);
        let prop_desc = v8_desc_to_wind(vm, &mut host, shared, desc_js);
        let ok = define_own_property(vm, &mut host, value, key_wind, &prop_desc).unwrap_or(false);
        if !ok {
            return JsValue::FALSE;
        }
        let own = get_own_property_desc(vm, &mut host, value, key_wind)
            .ok()
            .flatten();
        let fixed = own
            .as_ref()
            .map_or(asked_fixed, |d| d.configurable == Some(false));
        let shell_closed = !Reflect::is_extensible(shell).unwrap_or(true);
        if !fixed && !slot_fixed && !shell_closed {
            return JsValue::TRUE;
        }
        let Some(own) = own else {
            return JsValue::FALSE;
        };
        let mirror = descriptor_to_v8(own, vm, &mut host, shared);
        let synced = mirror_into_shell(shell, key, &mirror, &slot, slot_fixed, desc_js);
        JsValue::from_bool(synced)
    })
}

pub(super) fn proxy_delete_property(
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
) -> JsValue {
    let Some(value) = proxy_value_for_target(shared, target) else {
        return JsValue::FALSE;
    };
    with_active_vm(shared, JsValue::FALSE, |vm| {
        let mut host = nested_host(shared.clone());
        let key_wind = key_to_wind(vm, &mut host, shared, key);
        let ok = delete_element(vm, &mut host, value, key_wind).unwrap_or(false);
        if ok {
            if let Some(shell) = target.dyn_ref::<Object>() {
                let _ = Reflect::delete_property(shell, key);
            }
        }
        JsValue::from_bool(ok)
    })
}

pub(super) fn proxy_is_extensible(shared: &SharedRef, target: &JsValue) -> JsValue {
    let Some(shell) = target.dyn_ref::<Object>() else {
        return JsValue::FALSE;
    };
    if Reflect::is_extensible(shell).unwrap_or(false) {
        if let Some(value) = proxy_value_for_target(shared, target) {
            with_active_vm(shared, (), |vm| {
                let mut host = nested_host(shared.clone());
                if !is_extensible(vm, &mut host, value).unwrap_or(true) {
                    close_shell(vm, &mut host, shared, value, shell);
                }
            });
        }
    }
    JsValue::from_bool(Reflect::is_extensible(shell).unwrap_or(false))
}

pub(super) fn proxy_prevent_extensions(shared: &SharedRef, target: &JsValue) -> JsValue {
    let (Some(value), Some(shell)) = (
        proxy_value_for_target(shared, target),
        target.dyn_ref::<Object>(),
    ) else {
        return JsValue::FALSE;
    };
    let closed = with_active_vm(shared, false, |vm| {
        let mut host = nested_host(shared.clone());
        let ok = prevent_extensions(vm, &mut host, value).unwrap_or(false);
        if ok {
            close_shell(vm, &mut host, shared, value, shell);
        }
        ok
    });
    JsValue::from_bool(closed && !Reflect::is_extensible(shell).unwrap_or(true))
}
