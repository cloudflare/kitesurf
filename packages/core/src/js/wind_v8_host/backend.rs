// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The V8 host backend: implements `V8HostCallbacks` over `js_sys::Reflect`.

use std::cell::RefCell;
use std::rc::Rc;

use js_sys::{Array, Function, Object, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wind::DefaultHost;
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHandle, PropDesc, RejectionOp};
use wind::value::{ObjectId, StringId, Value};
use wind::vm::{Vm, get_property};

use super::convert::{host_object_for_slot, nested_host, v8_to_wind, wind_to_v8, wind_to_v8_in};
use super::handles::{HandleEntry, Shared, SharedRef, VmSwap};
use super::prng;
use crate::js::wind_bridge::{HostOwnDesc, HostOwnKeys, HostPropInfo, V8HostCallbacks};

/// Per-realm V8 host implementation over the shared handle table.
pub(crate) struct V8Host {
    shared: SharedRef,
}

impl V8Host {
    pub(crate) fn new(target: JsValue) -> Self {
        Self {
            shared: Shared::new(target),
        }
    }

    pub(crate) fn from_shared(shared: SharedRef) -> Self {
        Self { shared }
    }

    pub(crate) fn shared(&self) -> &SharedRef {
        &self.shared
    }

    fn value(&self, slot: u32) -> Option<JsValue> {
        self.shared.borrow().lookup(slot)
    }

    fn is_global(&self, slot: u32) -> bool {
        slot == self.shared.borrow().global_handle
    }

    fn receiver_v8(&self, vm: &mut Vm, slot: u32, recv: Value) -> Option<JsValue> {
        let id = recv.as_object()?;
        if !vm.heap.is_live(id) {
            return None;
        }
        if vm.heap.kind_of(id) == wind::heap::ObjectKind::Host {
            let raw = vm.heap.header(id).host_handle().raw();
            if raw == slot {
                return None;
            }
            return self.value(raw);
        }
        Some(wind_to_v8(vm, &self.shared, recv))
    }
}

thread_local! {
    static METHOD_PAIRS: RefCell<js_sys::WeakMap<JsValue, JsValue>> =
        RefCell::new(js_sys::WeakMap::new_typed());
}

fn pair_key(shared: &SharedRef, fn_slot: u32) -> JsValue {
    let id = Rc::as_ptr(shared) as usize;
    JsValue::from_str(&format!("{id:x}:{fn_slot}"))
}

fn cached_method_pair(
    shared: &SharedRef,
    value: &JsValue,
    receiver: &JsValue,
    fn_slot: u32,
) -> Option<u32> {
    let key = pair_key(shared, fn_slot);
    let raw = METHOD_PAIRS.with(|cell| {
        let weak = cell.borrow();
        let map_js = weak.get(receiver);
        if !map_js.is_object() {
            return None;
        }
        let map: js_sys::Map<JsValue, JsValue> = map_js.unchecked_into();
        map.get(&key).as_f64()
    })?;
    let raw = raw as u32;
    let valid = {
        let state = shared.borrow();
        state
            .method_receivers
            .get(&raw)
            .is_some_and(|stored| Object::is(stored, receiver))
            && state
                .entries
                .get(raw as usize)
                .and_then(Option::as_ref)
                .is_some_and(|entry| Object::is(&entry.value, value))
    };
    valid.then_some(raw)
}

fn cache_method_pair(shared: &SharedRef, receiver: &JsValue, fn_slot: u32, raw: u32) {
    let key = pair_key(shared, fn_slot);
    let slot = JsValue::from_f64(f64::from(raw));
    METHOD_PAIRS.with(|cell| {
        let weak = cell.borrow();
        let map_js = weak.get(receiver);
        if map_js.is_object() {
            let map: js_sys::Map<JsValue, JsValue> = map_js.unchecked_into();
            map.set(&key, &slot);
            return;
        }
        let map: js_sys::Map<JsValue, JsValue> = js_sys::Map::new_typed();
        map.set(&key, &slot);
        let map_value: JsValue = map.into();
        weak.set(receiver, &map_value);
    });
}

fn method_pair_slot(shared: &SharedRef, value: &JsValue, fn_slot: u32, receiver: &JsValue) -> u32 {
    if let Some(existing) = cached_method_pair(shared, value, receiver, fn_slot) {
        return existing;
    }
    let raw = {
        let mut state = shared.borrow_mut();
        let raw = if let Some(raw) = state.free.pop() {
            raw
        } else {
            let raw = state.entries.len() as u32;
            state.entries.push(None);
            raw
        };
        state.entries[raw as usize] = Some(HandleEntry {
            value: value.clone(),
        });
        state.v8_pins += 1;
        state.method_receivers.insert(raw, receiver.clone());
        raw
    };
    cache_method_pair(shared, receiver, fn_slot, raw);
    raw
}

fn release_method_pair(shared: &SharedRef, slot: u32) -> bool {
    let mut state = shared.borrow_mut();
    if state.method_receivers.remove(&slot).is_none() {
        return false;
    }
    state.wind_objs.remove(&slot);
    let cleared = state
        .entries
        .get_mut(slot as usize)
        .is_some_and(|entry| entry.take().is_some());
    if cleared {
        state.free.push(slot);
        state.v8_pins = state.v8_pins.saturating_sub(1);
    }
    true
}

fn should_bind_method(
    vm: &mut Vm,
    shared: &SharedRef,
    slot: u32,
    key: &str,
    value: &JsValue,
) -> bool {
    if matches!(key, "constructor" | "DOMException") {
        return false;
    }
    let fast_dom_method = crate::js::wind_dom_fastpath::is_fast_key(key)
        && crate::js::wind_dom_fastpath::brand_verdict(HostHandle::new(slot))
            .is_some_and(|nid| nid >= 0);
    !fast_dom_method && super::convert::v8_intrinsic_proto(vm, shared, value).is_none()
}

fn error_kind(name: &str) -> ErrorKind {
    match name {
        "TypeError" => ErrorKind::TypeError,
        "SyntaxError" => ErrorKind::SyntaxError,
        "ReferenceError" => ErrorKind::ReferenceError,
        "RangeError" => ErrorKind::RangeError,
        "URIError" => ErrorKind::UriError,
        "EvalError" => ErrorKind::EvalError,
        "AggregateError" => ErrorKind::AggregateError,
        _ => ErrorKind::Error,
    }
}

fn error_field(error: &JsValue, field: &str) -> Option<String> {
    Reflect::get(error, &JsValue::from_str(field))
        .ok()
        .and_then(|value| value.as_string())
}

/// Builds the Wind error for a V8 exception without linking its V8 object.
pub(crate) fn js_error_from_v8(error: &JsValue) -> JsError {
    let name = error_field(error, "name").unwrap_or_else(|| "Error".to_owned());
    let raw = error_field(error, "message")
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"));
    // V8 names and messages stay separate; drop a leading `Name: ` carried from boa errors.
    let prefix = format!("{name}: ");
    let message = raw.strip_prefix(&prefix).unwrap_or(&raw).to_owned();
    JsError::new(error_kind(&name), message)
}

pub(crate) fn v8_error_to_wind(vm: &mut Vm, shared: &SharedRef, error: &JsValue) -> JsError {
    let converted = js_error_from_v8(error);
    shared
        .borrow_mut()
        .record_v8_error(converted.clone(), error);
    if error.is_object() || error.is_function() {
        let thrown = v8_to_wind(vm, shared, error);
        vm.record_thrown_value(converted.clone(), thrown);
    }
    converted
}

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

fn wind_global_binding(vm: &mut Vm, name: &str) -> Option<Value> {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom)
        .filter(|binding| binding.defined)
        .map(|binding| binding.value)
}

fn wind_key_value(vm: &mut Vm, shared: &SharedRef, key: Value) -> JsValue {
    wind_to_v8(vm, shared, key)
}

fn js_object(value: &JsValue) -> Option<&Object> {
    if value.is_object() || value.is_function() {
        Some(value.unchecked_ref())
    } else {
        None
    }
}

fn field_bool(desc: &JsValue, name: &str) -> Option<bool> {
    Reflect::get(desc, &JsValue::from_str(name))
        .ok()
        .and_then(|value| value.as_bool())
}

fn field_js(desc: &JsValue, name: &str) -> Option<JsValue> {
    Reflect::get(desc, &JsValue::from_str(name))
        .ok()
        .filter(|value| !value.is_undefined())
}

fn own_descriptor(target: &JsValue, key: &JsValue) -> Option<JsValue> {
    let object = js_object(target)?;
    Reflect::get_own_property_descriptor(object, key)
        .ok()
        .filter(JsValue::is_object)
}

fn prop_info(shared: &SharedRef, value: &JsValue, descriptor: &Option<JsValue>) -> HostPropInfo {
    let mut info = HostPropInfo::default();
    let Some(desc) = descriptor else {
        info.ran_js = true;
        if value.is_function() {
            info.is_fn = true;
            info.fn_slot = shared.borrow_mut().intern(value);
        }
        return info;
    };
    let getter = field_js(desc, "get").is_some_and(|v| v.is_function());
    let setter = field_js(desc, "set").is_some_and(|v| v.is_function());
    info.writable = field_bool(desc, "writable").unwrap_or(false);
    info.enumerable = field_bool(desc, "enumerable").unwrap_or(false);
    info.configurable = field_bool(desc, "configurable").unwrap_or(false);
    info.ran_js = getter || setter;
    if value.is_function() {
        info.is_fn = true;
        info.fn_slot = shared.borrow_mut().intern(value);
    }
    info.leaseable = !info.ran_js;
    info
}

fn reflect_get(
    target: &JsValue,
    key: &JsValue,
    receiver: Option<&JsValue>,
) -> Result<JsValue, JsValue> {
    let Some(receiver) = receiver else {
        return Reflect::get(target, key);
    };
    let global = js_sys::global();
    let reflect = Reflect::get(&global, &JsValue::from_str("Reflect"))?;
    let get_fn = Reflect::get(&reflect, &JsValue::from_str("get"))?;
    let get_fn: Function = get_fn.dyn_into()?;
    let args = Array::of3(target, key, receiver);
    Reflect::apply(&get_fn, &reflect, &args)
}

fn get_v8_property(
    vm: &mut Vm,
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
    receiver: Option<&JsValue>,
) -> Result<(JsValue, Option<JsValue>), JsError> {
    let (desc, value) = {
        let _swap = VmSwap::enter(vm, shared.clone());
        (
            own_descriptor(target, key),
            reflect_get(target, key, receiver),
        )
    };
    match value {
        Ok(value) => Ok((value, desc)),
        Err(_) if !crate::js::wind_wasm_exports::boa_strict_enabled() => {
            Ok((JsValue::UNDEFINED, desc))
        }
        Err(error) => Err(v8_error_to_wind(vm, shared, &error)),
    }
}

impl V8HostCallbacks for V8Host {
    fn intern_key(&mut self, key: &str) -> u32 {
        self.shared.borrow_mut().intern_key(key)
    }

    fn intern_string(&mut self, vm: &mut Vm, units: &[u16]) -> Value {
        let mut scratch = Vec::new();
        let id = crate::js::wind_bridge::strings::intern_units(vm, units, &mut scratch);
        Value::from_string(id)
    }

    fn string_units(&self, vm: &Vm, id: StringId) -> Vec<u16> {
        vm.heap.string_code_units(id)
    }

    fn host_fn_value(&mut self, vm: &mut Vm, slot: u32) -> Value {
        if self.shared.borrow().method_receivers.contains_key(&slot) {
            return host_object_for_slot(vm, &self.shared, slot, true);
        }
        let Some(value) = self.value(slot) else {
            return Value::UNDEFINED;
        };
        let shared = self.shared.clone();
        v8_to_wind(vm, &shared, &value)
    }

    fn get_prop(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        recv: Value,
        key_id: u32,
    ) -> Result<(Value, HostPropInfo), JsError> {
        let Some(key) = self.shared.borrow().key_text(key_id) else {
            return Ok((Value::UNDEFINED, HostPropInfo::default()));
        };
        if self.is_global(slot) {
            if let Some(value) = wind_global_binding(vm, &key) {
                let info = HostPropInfo {
                    writable: true,
                    enumerable: true,
                    configurable: true,
                    leaseable: false,
                    is_fn: false,
                    fn_slot: 0,
                    ran_js: false,
                };
                return Ok((value, info));
            }
        }
        let Some(target) = self.value(slot) else {
            return Ok((Value::UNDEFINED, HostPropInfo::default()));
        };
        let recv_js = self.receiver_v8(vm, slot, recv);
        let key_js = JsValue::from_str(&key);
        let shared = self.shared.clone();
        let (value_js, desc) = get_v8_property(vm, &shared, &target, &key_js, recv_js.as_ref())?;
        let mut info = prop_info(&shared, &value_js, &desc);
        if info.ran_js {
            crate::js::wind_dom_fastpath::arm_v8_ran();
        }
        let value = if info.is_fn
            && info.fn_slot != 0
            && !self.is_global(slot)
            && should_bind_method(vm, &shared, slot, &key, &value_js)
        {
            let receiver = recv_js.as_ref().unwrap_or(&target);
            let pair_slot = method_pair_slot(&shared, &value_js, info.fn_slot, receiver);
            info.fn_slot = pair_slot;
            host_object_for_slot(vm, &shared, pair_slot, true)
        } else {
            v8_to_wind(vm, &shared, &value_js)
        };
        Ok((value, info))
    }

    fn get_prop_value(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        recv: Value,
        key: Value,
    ) -> Result<Value, JsError> {
        if self.is_global(slot) {
            if let Some(id) = key.as_string() {
                let name = String::from_utf16_lossy(&vm.heap.string_code_units(id));
                if let Some(value) = wind_global_binding(vm, &name) {
                    return Ok(value);
                }
            }
        }
        let Some(target) = self.value(slot) else {
            return Ok(Value::UNDEFINED);
        };
        let recv_js = self.receiver_v8(vm, slot, recv);
        let key_js = wind_key_value(vm, &self.shared, key);
        let shared = self.shared.clone();
        let (value_js, _) = get_v8_property(vm, &shared, &target, &key_js, recv_js.as_ref())?;
        Ok(v8_to_wind(vm, &shared, &value_js))
    }

    fn set_prop(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key_id: u32,
        value: Value,
    ) -> Result<bool, JsError> {
        let Some(key) = self.shared.borrow().key_text(key_id) else {
            return Ok(false);
        };
        let Some(target) = self.value(slot) else {
            return Ok(false);
        };
        let key_js = JsValue::from_str(&key);
        let value_js = wind_to_v8(vm, &self.shared, value);
        let result = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::set(&target, &key_js, &value_js)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }

    fn get_elem(&mut self, vm: &mut Vm, slot: u32, idx: u32) -> Result<Value, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(Value::UNDEFINED);
        };
        let key = JsValue::from_f64(f64::from(idx));
        let shared = self.shared.clone();
        let (value_js, _) = get_v8_property(vm, &shared, &target, &key, None)?;
        Ok(v8_to_wind(vm, &shared, &value_js))
    }

    fn set_elem(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        idx: u32,
        value: Value,
    ) -> Result<bool, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(false);
        };
        let key = JsValue::from_f64(f64::from(idx));
        let value_js = wind_to_v8(vm, &self.shared, value);
        let result = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::set(&target, &key, &value_js)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }

    fn call(
        &mut self,
        vm: &mut Vm,
        fn_slot: u32,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        if super::handles::reentry_depth() >= 12 {
            return Err(JsError::new(
                wind::error::ErrorKind::RangeError,
                "RuntimeLimitError: Maximum call stack size exceeded",
            ));
        }
        let Some(callee) = self.value(fn_slot) else {
            return Err(type_error("host value is not callable"));
        };
        let function: Function = callee
            .clone()
            .dyn_into()
            .map_err(|_| type_error("host value is not callable"))?;
        let default_receiver = if this.is_undefined() {
            self.shared.borrow().method_receivers.get(&fn_slot).cloned()
        } else {
            None
        };
        let this_js = default_receiver.unwrap_or_else(|| wind_to_v8(vm, &self.shared, this));
        let array = Array::new();
        for &arg in args {
            array.push(&wind_to_v8(vm, &self.shared, arg));
        }
        let result = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::apply(&function, &this_js, &array)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        match result {
            Ok(value) => Ok(v8_to_wind(vm, &self.shared, &value)),
            Err(error) => Err(v8_error_to_wind(vm, &self.shared, &error)),
        }
    }

    fn construct(
        &mut self,
        vm: &mut Vm,
        ctor_slot: u32,
        args: &[Value],
        new_target: Value,
    ) -> Result<Value, JsError> {
        let Some(callee) = self.value(ctor_slot) else {
            return Err(type_error("host value is not a constructor"));
        };
        let function: Function = callee
            .clone()
            .dyn_into()
            .map_err(|_| type_error("host value is not a constructor"))?;
        let array = Array::new();
        for &arg in args {
            array.push(&wind_to_v8(vm, &self.shared, arg));
        }
        let new_target_js = if !new_target.is_undefined() && new_target.is_object() {
            let shared = self.shared.clone();
            let mut host = nested_host(shared.clone());
            wind_to_v8_in(vm, &mut host, &shared, new_target, 0)
        } else {
            JsValue::UNDEFINED
        };
        let result = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            match new_target_js.dyn_ref::<Function>() {
                Some(new_target_fn) => {
                    Reflect::construct_with_new_target(&function, &array, new_target_fn)
                }
                None => Reflect::construct(&function, &array),
            }
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        match result {
            Ok(value) => Ok(v8_to_wind(vm, &self.shared, &value)),
            Err(error) => Err(v8_error_to_wind(vm, &self.shared, &error)),
        }
    }

    fn instanceof(
        &mut self,
        vm: &mut Vm,
        lhs: Value,
        ctor_slot: u32,
    ) -> Option<Result<bool, JsError>> {
        let Some(ctor) = self.value(ctor_slot) else {
            return None;
        };
        let lhs_js = wind_to_v8(vm, &self.shared, lhs);
        let has_instance = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            let has_instance_key: JsValue = js_sys::Symbol::has_instance().into();
            match Reflect::get(&ctor, &has_instance_key) {
                Ok(has_inst) if !has_inst.is_undefined() && !has_inst.is_null() => {
                    if !has_inst.is_function() {
                        return Some(Err(type_error("Symbol.hasInstance is not callable")));
                    }
                    let args = Array::of1(&lhs_js);
                    Reflect::apply(has_inst.unchecked_ref::<Function>(), &ctor, &args)
                        .map(|value| Some(value.is_truthy()))
                }
                _ => Ok(None),
            }
        };
        match has_instance {
            Err(error) => return Some(Err(v8_error_to_wind(vm, &self.shared, &error))),
            Ok(Some(result)) => return Some(Ok(result)),
            Ok(None) => {}
        }
        if !lhs_js.is_object() && !lhs_js.is_function() {
            return Some(Ok(false));
        }
        let ctor_proto = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::get(&ctor, &JsValue::from_str("prototype"))
        };
        let ctor_proto = match ctor_proto {
            Ok(value) => value,
            Err(error) => return Some(Err(v8_error_to_wind(vm, &self.shared, &error))),
        };
        if !ctor_proto.is_object() && !ctor_proto.is_function() {
            return Some(Err(type_error(
                "Function has non-object prototype in instanceof check",
            )));
        }
        let found = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            let mut cur = Object::get_prototype_of(&lhs_js);
            let mut found = false;
            for _ in 0..256 {
                if cur.is_null() || cur.is_undefined() {
                    break;
                }
                if Object::is(&cur, &ctor_proto) {
                    found = true;
                    break;
                }
                cur = Object::get_prototype_of(&cur);
            }
            found
        };
        Some(Ok(found))
    }

    fn has_key(&mut self, vm: &mut Vm, slot: u32, key: Value) -> Result<bool, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(false);
        };
        let key_js = wind_key_value(vm, &self.shared, key);
        if self.is_global(slot) {
            if let Some(name) = key_js.as_string() {
                if wind_global_binding(vm, &name).is_some() {
                    return Ok(true);
                }
            }
        }
        let result = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::has(&target, &key_js)
        };
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }

    fn delete_key(&mut self, vm: &mut Vm, slot: u32, key: Value) -> Result<bool, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(true);
        };
        let Some(object) = js_object(&target) else {
            return Ok(true);
        };
        let key_js = wind_key_value(vm, &self.shared, key);
        let result = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::delete_property(object, &key_js)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }

    fn own_keys(&mut self, vm: &mut Vm, slot: u32) -> Result<HostOwnKeys, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(HostOwnKeys {
                keys: Vec::new(),
                ran_js: false,
            });
        };
        let keys = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::own_keys(&target)
        };
        let keys = keys.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))?;
        let shared = self.shared.clone();
        let mut out = Vec::with_capacity(keys.length() as usize);
        for index in 0..keys.length() {
            out.push(v8_to_wind(vm, &shared, &keys.get(index)));
        }
        Ok(HostOwnKeys {
            keys: out,
            ran_js: false,
        })
    }

    fn get_own_desc(&mut self, vm: &mut Vm, slot: u32, key: Value) -> Result<HostOwnDesc, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(HostOwnDesc {
                desc: None,
                ran_js: false,
            });
        };
        let key_js = wind_key_value(vm, &self.shared, key);
        let desc = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            own_descriptor(&target, &key_js)
        };
        let Some(desc) = desc else {
            return Ok(HostOwnDesc {
                desc: None,
                ran_js: false,
            });
        };
        let prop = PropDesc {
            value: field_js(&desc, "value").map(|v| v8_to_wind(vm, &self.shared, &v)),
            get: field_js(&desc, "get")
                .filter(JsValue::is_function)
                .map(|v| v8_to_wind(vm, &self.shared, &v)),
            set: field_js(&desc, "set")
                .filter(JsValue::is_function)
                .map(|v| v8_to_wind(vm, &self.shared, &v)),
            writable: field_bool(&desc, "writable"),
            enumerable: field_bool(&desc, "enumerable"),
            configurable: field_bool(&desc, "configurable"),
        };
        Ok(HostOwnDesc {
            desc: Some(prop),
            ran_js: false,
        })
    }

    fn define_own(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key: Value,
        desc: PropDesc,
    ) -> Result<bool, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(false);
        };
        let Some(object) = js_object(&target) else {
            return Ok(false);
        };
        let key_js = wind_key_value(vm, &self.shared, key);
        let descriptor = Object::new();
        set_descriptor_field(vm, &self.shared, &descriptor, "value", desc.value);
        set_descriptor_field(vm, &self.shared, &descriptor, "get", desc.get);
        set_descriptor_field(vm, &self.shared, &descriptor, "set", desc.set);
        set_bool_field(&descriptor, "writable", desc.writable);
        set_bool_field(&descriptor, "enumerable", desc.enumerable);
        set_bool_field(&descriptor, "configurable", desc.configurable);
        let result = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::define_property(object, &key_js, &descriptor)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }

    fn get_proto(&mut self, vm: &mut Vm, slot: u32) -> Result<Option<ObjectId>, JsError> {
        let closed = {
            let shared = self.shared.borrow();
            shared.wind_objs.get(&slot).copied().and_then(|id| {
                if !vm.heap.is_live(id) {
                    return None;
                }
                let header = vm.heap.header(id);
                (header.kind == wind::heap::ObjectKind::Host
                    && header.host_handle().raw() == slot
                    && header.flags & wind::heap::FLAG_EXTENSIBLE == 0)
                    .then_some(header.proto)
            })
        };
        if let Some(proto) = closed {
            return Ok(proto);
        }
        let Some(target) = self.value(slot) else {
            return Ok(None);
        };
        let proto = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::get_prototype_of(&target)
        };
        let proto = proto.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))?;
        let shared = self.shared.clone();
        let value = v8_to_wind(vm, &shared, &JsValue::from(proto));
        Ok(value.as_object())
    }

    fn set_proto(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        proto: Option<ObjectId>,
    ) -> Result<bool, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(false);
        };
        let Some(object) = js_object(&target) else {
            return Ok(false);
        };
        let proto_js = proto.map_or(JsValue::NULL, |id| {
            wind_to_v8(vm, &self.shared, Value::from_object(id))
        });
        let result = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::set_prototype_of(object, &proto_js)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }

    fn is_extensible(&mut self, vm: &mut Vm, slot: u32) -> Result<bool, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(false);
        };
        let Some(object) = js_object(&target) else {
            return Ok(false);
        };
        let result = {
            let _swap = VmSwap::enter(vm, self.shared.clone());
            Reflect::is_extensible(object)
        };
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }

    fn is_array(&mut self, vm: &mut Vm, slot: u32) -> Result<bool, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(false);
        };
        let _swap = VmSwap::enter(vm, self.shared.clone());
        Ok(js_sys::Array::is_array(&target))
    }

    fn on_swept(&mut self, slot: u32) {
        if !release_method_pair(&self.shared, slot) {
            self.shared.borrow_mut().release_v8_handle(slot);
        }
        crate::js::wind_dom_fastpath::evict_handle(HostHandle::new(slot));
    }

    fn dom_fast_get(&mut self, vm: &mut Vm, slot: u32, key_id: u32) -> Option<Value> {
        let key = self.shared.borrow().key_text(key_id)?;
        if !crate::js::wind_dom_fastpath::is_fast_key(&key) {
            return None;
        }
        let shared = self.shared.clone();
        super::dom::with_shared(shared, || {
            crate::js::wind_dom_fastpath::try_fast_get(vm, HostHandle::new(slot), &key)
        })
    }

    fn dom_fast_call(
        &mut self,
        vm: &mut Vm,
        key_id: u32,
        recv: Value,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        let key = {
            let shared = self.shared.borrow();
            let index = (key_id as usize).checked_sub(1)?;
            let text = shared.keys.get(index)?;
            if !crate::js::wind_dom_fastpath::is_fast_key(text) {
                return None;
            }
            text.clone()
        };
        let id = recv.as_object()?;
        if !vm.heap.is_live(id) {
            return None;
        }
        let header = vm.heap.header(id);
        if header.kind != wind::heap::ObjectKind::Host {
            return None;
        }
        let slot = header.host_handle().raw();
        let handle = HostHandle::new(slot);
        let shared = self.shared.clone();
        if let Some(value) = super::dom::with_shared(shared.clone(), || {
            crate::js::wind_dom_fastpath::try_fast_call(vm, handle, &key, args)
        }) {
            return Some(Ok(value));
        }
        let op = super::dom::with_shared(shared, || {
            crate::js::wind_dom_fastpath::fastpath_method_gate(handle, &key)
        })?;
        let result = V8HostCallbacks::call_method(self, vm, slot, key_id, recv, args);
        match &result {
            Ok(_) => crate::js::wind_dom_fastpath::fastpath_record_hit(op),
            Err(_) => crate::js::wind_dom_fastpath::fastpath_record_fallback(),
        }
        Some(result)
    }

    fn on_promise_rejection(&mut self, vm: &mut Vm, promise: ObjectId, op: RejectionOp) {
        let unhandled = op == RejectionOp::Reject;
        let atom = vm.atoms.intern("__ks_value");
        let reason = get_property(vm, &mut DefaultHost, Value::from_object(promise), atom)
            .unwrap_or(Value::UNDEFINED);
        let reason_v8 = wind_to_v8(vm, &self.shared, reason);
        let promise_v8 = wind_to_v8(vm, &self.shared, Value::from_object(promise));
        let kind = if unhandled { "unhandled" } else { "handled" };
        let shared = self.shared.clone();
        super::runtime::fire_rejection(vm, &shared, kind, promise_v8, reason_v8);
    }

    fn now_ms(&self) -> f64 {
        js_sys::Date::now()
    }

    fn local_tz_offset_ms(&self, utc_ms: f64) -> i32 {
        let date = js_sys::Date::new(&JsValue::from_f64(utc_ms));
        (-date.get_timezone_offset() * 60_000.0) as i32
    }

    fn random_f64(&mut self) -> f64 {
        prng::random_f64()
    }

    fn resolve_module(
        &mut self,
        spec: &str,
        referrer: Option<&str>,
        mod_type: Option<&str>,
    ) -> Result<String, String> {
        super::modules::resolve_module(spec, referrer, mod_type)
    }

    fn host_import_dynamic(
        &mut self,
        vm: &mut Vm,
        spec: Value,
        referrer: Option<&str>,
        opts: Value,
    ) -> Result<ObjectId, JsError> {
        let spec = wind_to_v8(vm, &self.shared, spec);
        let opts = wind_to_v8(vm, &self.shared, opts);
        let referrer = referrer.map_or(JsValue::UNDEFINED, JsValue::from_str);
        let result = super::modules::call_v8_import(vm, &self.shared, &spec, &referrer, &opts)?;
        let value = v8_to_wind(vm, &self.shared, &result);
        value
            .as_object()
            .ok_or_else(|| type_error("import() did not return a promise"))
    }
}

fn set_descriptor_field(
    vm: &mut Vm,
    shared: &SharedRef,
    object: &Object,
    name: &str,
    value: Option<Value>,
) {
    if let Some(value) = value {
        let v8 = wind_to_v8(vm, shared, value);
        let _ = Reflect::set(object, &JsValue::from_str(name), &v8);
    }
}

fn set_bool_field(object: &Object, name: &str, value: Option<bool>) {
    if let Some(value) = value {
        let _ = Reflect::set(object, &JsValue::from_str(name), &JsValue::from_bool(value));
    }
}
