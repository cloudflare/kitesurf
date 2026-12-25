// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The V8 host backend: implements `V8HostCallbacks` over `js_sys::Reflect`.

use std::thread::LocalKey;

use js_sys::{Array, Function, Object, Reflect};
use smallvec::SmallVec;
use wasm_bindgen::{JsCast, JsValue};
use wind::builtins::promise::Job;
use wind::error::{ErrorKind, JsError};
use wind::host::{BufferViewSpec, HostHandle, PropDesc, RejectionOp};
use wind::value::{ObjectId, StringId, Value};
use wind::vm::Vm;

use super::convert::{
    copy_plain_list, host_object_for_slot, v8_kind_to_wind, v8_to_wind, wind_to_v8, wind_to_v8_in,
    with_nested_host,
};
use super::glue::{self, V8Kind};
use super::handles::{Shared, SharedRef, VmSwap, crossing_error};
use super::prng;
use crate::js::wind_bridge::{HostOwnDesc, HostOwnKeys, HostPropInfo, V8HostCallbacks};

pub(super) fn enter_crossing<'a>(
    vm: &'a mut Vm,
    shared: &SharedRef,
) -> Result<VmSwap<'a>, JsError> {
    VmSwap::enter(vm, shared.clone()).ok_or_else(crossing_error)
}

thread_local! {
    /// Whether local time is UTC, which holds on Cloudflare. The zone is fixed when the isolate
    /// starts. A per-page zone override has to be checked before this.
    static LOCAL_TIME_IS_UTC: bool = {
        let epoch = js_sys::Date::new(&JsValue::from_f64(0.0));
        String::from(epoch.to_string()).ends_with("(Coordinated Universal Time)")
    };
}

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

    fn realm_id(&self) -> usize {
        super::dom::realm_id(&self.shared)
    }

    fn value(&self, slot: u32) -> Option<JsValue> {
        self.shared.borrow().lookup(slot)
    }

    fn is_global(&self, slot: u32) -> bool {
        slot == self.shared.borrow().global_handle
    }

    fn property_value(
        &self,
        vm: &mut Vm,
        slot: u32,
        receiver: &JsValue,
        key: &str,
        value: &JsValue,
    ) -> Value {
        let kind = self.shared.borrow().classify(value);
        // The bridge translates its own proxies and the intrinsics, and binds other functions.
        let is_page_function = match kind {
            V8Kind::Function => true,
            V8Kind::Handle(_) => value.is_function(),
            _ => false,
        };
        if is_page_function
            && !self.is_global(slot)
            && should_bind_method(self.realm_id(), slot, key)
            && (receiver.is_object() || receiver.is_function())
        {
            let raw = self.shared.borrow_mut().intern_method(receiver, value);
            return host_object_for_slot(vm, &self.shared, raw, true);
        }
        v8_kind_to_wind(vm, &self.shared, value, kind)
    }

    fn receiver_v8(&self, vm: &mut Vm, slot: u32, recv: Value) -> Option<JsValue> {
        if let Some(id) = recv.as_object() {
            if !vm.heap.is_live(id) {
                return None;
            }
            if vm.global_object == Some(id) && self.is_global(slot) {
                return None;
            }
            if vm.heap.kind_of(id) == wind::heap::ObjectKind::Host {
                let raw = vm.heap.header(id).host_handle().raw();
                if raw == slot {
                    return None;
                }
                return self.value(raw);
            }
        }
        Some(wind_to_v8(vm, &self.shared, recv))
    }

    fn apply(
        &self,
        vm: &mut Vm,
        function: &Function,
        this: &JsValue,
        args: &[Value],
    ) -> Result<Value, JsError> {
        let args: SmallVec<[JsValue; 4]> = args
            .iter()
            .map(|&arg| wind_to_v8(vm, &self.shared, arg))
            .collect();
        let result = {
            let _swap = enter_crossing(vm, &self.shared)?;
            glue::call(function, this, &args)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        match result {
            Ok(value) => Ok(v8_to_wind(vm, &self.shared, &value)),
            Err(error) => Err(v8_error_to_wind(vm, &self.shared, &error)),
        }
    }

    fn set_v8_property(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key_js: &JsValue,
        value: Value,
    ) -> Result<bool, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(false);
        };
        let value_js = wind_to_v8(vm, &self.shared, value);
        let result = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
            Reflect::set(&target, key_js, &value_js)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }
}

/// Returns whether `target` shadows the fast-path key, caching only unshadowed answers for the
/// current revalidation epoch.
fn dom_key_shadowed(
    vm: &mut Vm,
    shared: &SharedRef,
    realm: usize,
    slot: u32,
    key_id: u32,
    target: &JsValue,
) -> bool {
    if crate::js::wind_dom_fastpath::shadow_cleared(realm, slot, key_id) {
        return false;
    }
    let key_js = shared.borrow_mut().key_string(key_id);
    let shadowed = match key_js {
        Some(key_js) => {
            let _swap = VmSwap::enter_unchecked(vm, shared.clone());
            glue::is_shadowed(target, &key_js)
        }
        None => true,
    };
    if !shadowed {
        crate::js::wind_dom_fastpath::record_shadow_cleared(realm, slot, key_id);
    }
    shadowed
}

fn should_bind_method(realm_id: usize, slot: u32, key: &str) -> bool {
    if matches!(key, "constructor" | "DOMException") {
        return false;
    }
    let fast_dom_method = crate::js::wind_dom_fastpath::is_fast_key(key)
        && crate::js::wind_dom_fastpath::brand_verdict(realm_id, HostHandle::new(slot))
            .is_some_and(|nid| nid >= 0);
    !fast_dom_method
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
    let thrown = v8_to_wind(vm, shared, error);
    vm.record_thrown_value(converted.clone(), thrown);
    converted
}

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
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

// Descriptor names are fixed and recur on every host read. Only these six strings
// stay in V8; page-supplied keys must not accumulate handles for the realm's lifetime.
thread_local! {
    static FIELD_GET: JsValue = JsValue::from_str("get");
    static FIELD_SET: JsValue = JsValue::from_str("set");
    static FIELD_VALUE: JsValue = JsValue::from_str("value");
    static FIELD_WRITABLE: JsValue = JsValue::from_str("writable");
    static FIELD_ENUMERABLE: JsValue = JsValue::from_str("enumerable");
    static FIELD_CONFIGURABLE: JsValue = JsValue::from_str("configurable");
}

fn field_own_value(desc: &JsValue, name: &'static LocalKey<JsValue>) -> Option<JsValue> {
    let object = js_object(desc)?;
    let found = name
        .with(|key| Reflect::get_own_property_descriptor(object, key))
        .ok()?;
    if !found.is_object() {
        return None;
    }
    FIELD_VALUE.with(|key| Reflect::get(&found, key)).ok()
}

fn field_bool(desc: &JsValue, name: &'static LocalKey<JsValue>) -> Option<bool> {
    field_own_value(desc, name).and_then(|value| value.as_bool())
}

fn field_js(desc: &JsValue, name: &'static LocalKey<JsValue>) -> Option<JsValue> {
    field_own_value(desc, name).filter(|value| !value.is_undefined())
}

fn own_descriptor(target: &JsValue, key: &JsValue) -> Result<Option<JsValue>, JsValue> {
    if js_object(target).is_none() {
        return Ok(None);
    }
    glue::gopd(target, key).map(|desc| desc.is_object().then_some(desc))
}

pub(super) struct ArmV8Ran;

impl Drop for ArmV8Ran {
    fn drop(&mut self) {
        crate::js::wind_dom_fastpath::arm_v8_ran();
    }
}

fn get_v8_property(
    vm: &mut Vm,
    shared: &SharedRef,
    target: &JsValue,
    key: &JsValue,
    receiver: Option<&JsValue>,
) -> Result<JsValue, JsError> {
    let _arm = ArmV8Ran;
    let value = {
        let _swap = VmSwap::enter_unchecked(vm, shared.clone());
        glue::get(target, key, receiver)
    };
    read_result(vm, shared, value)
}

fn read_result(
    vm: &mut Vm,
    shared: &SharedRef,
    value: Result<JsValue, JsValue>,
) -> Result<JsValue, JsError> {
    match value {
        Err(error) if crate::js::wind_wasm_exports::boa_strict_enabled() => {
            Err(v8_error_to_wind(vm, shared, &error))
        }
        value => Ok(value.unwrap_or(JsValue::UNDEFINED)),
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
        if self.shared.borrow().has_method_receiver(slot) {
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
        let Some(target) = self.value(slot) else {
            return Ok((Value::UNDEFINED, HostPropInfo::default()));
        };
        let recv_js = self.receiver_v8(vm, slot, recv);
        let Some(key_js) = self.shared.borrow_mut().key_string(key_id) else {
            return Ok((Value::UNDEFINED, HostPropInfo::default()));
        };
        let _arm = ArmV8Ran;
        let (value_js, mut info) = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
            glue::get_with_info(&target, &key_js, recv_js.as_ref())
        };
        let value_js = read_result(vm, &self.shared, value_js)?;
        let receiver = recv_js.as_ref().unwrap_or(&target);
        let value = self.property_value(vm, slot, receiver, &key, &value_js);
        if wind::vm::is_callable(vm, value) {
            if let Some(id) = value.as_object() {
                if vm.heap.is_live(id) {
                    let header = vm.heap.header(id);
                    if header.kind == wind::heap::ObjectKind::Host {
                        info.is_fn = true;
                        info.fn_slot = header.host_handle().raw();
                    }
                }
                info.leaseable = !info.ran_js;
            }
        }
        Ok((value, info))
    }

    fn get_prop_value(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        recv: Value,
        key: Value,
    ) -> Result<Value, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(Value::UNDEFINED);
        };
        let recv_js = self.receiver_v8(vm, slot, recv);
        let key_js = wind_key_value(vm, &self.shared, key);
        let shared = self.shared.clone();
        let value_js = get_v8_property(vm, &shared, &target, &key_js, recv_js.as_ref())?;
        let receiver = recv_js.as_ref().unwrap_or(&target);
        let name = key_js.as_string().unwrap_or_default();
        Ok(self.property_value(vm, slot, receiver, &name, &value_js))
    }

    fn set_prop(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key_id: u32,
        value: Value,
    ) -> Result<bool, JsError> {
        let Some(key_js) = self.shared.borrow_mut().key_string(key_id) else {
            return Ok(false);
        };
        self.set_v8_property(vm, slot, &key_js, value)
    }

    fn set_prop_value(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key: Value,
        value: Value,
    ) -> Result<bool, JsError> {
        let key_js = wind_key_value(vm, &self.shared, key);
        self.set_v8_property(vm, slot, &key_js, value)
    }

    fn get_elem(&mut self, vm: &mut Vm, slot: u32, idx: u32) -> Result<Value, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(Value::UNDEFINED);
        };
        let key = JsValue::from_f64(f64::from(idx));
        let shared = self.shared.clone();
        let value_js = get_v8_property(vm, &shared, &target, &key, None)?;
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
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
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
        let Some(callee) = self.value(fn_slot) else {
            return Err(type_error("host value is not callable"));
        };
        let function: Function = callee
            .clone()
            .dyn_into()
            .map_err(|_| type_error("host value is not callable"))?;
        let default_receiver = if this.is_object() && this.as_object() == vm.global_object {
            let state = self.shared.borrow();
            state.lookup(state.global_handle)
        } else if this.is_undefined() {
            self.shared.borrow().method_receiver(fn_slot)
        } else {
            None
        };
        let this_js = default_receiver.unwrap_or_else(|| wind_to_v8(vm, &self.shared, this));
        self.apply(vm, &function, &this_js, args)
    }

    fn call_builtin(
        &mut self,
        vm: &mut Vm,
        class: &str,
        key: &str,
        this: Value,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        let method = {
            let _arm = ArmV8Ran;
            let _swap = match enter_crossing(vm, &self.shared) {
                Ok(swap) => swap,
                Err(error) => return Some(Err(error)),
            };
            let key_js = JsValue::from_str(key);
            if class == "globalThis" {
                super::handles::global_value(key)
            } else {
                let (proto, ctor) = match class {
                    "Math" => (super::handles::global_value("Math"), None),
                    "Uint8Array" => {
                        let ctor = super::handles::global_value("Uint8Array");
                        (super::handles::prop_of(&ctor, "prototype"), Some(ctor))
                    }
                    _ => {
                        let state = self.shared.borrow();
                        let proto = match class {
                            "Object" => state.v8_object_proto.clone(),
                            _ => state.v8_classes.proto(class)?.clone(),
                        };
                        let ctor = match class {
                            "Object" => None,
                            _ => state.v8_classes.ctor(class).cloned(),
                        };
                        (proto, ctor)
                    }
                };
                let desc = match own_descriptor(&proto, &key_js) {
                    Ok(Some(desc)) => Some(desc),
                    Ok(None) => match ctor.as_ref() {
                        Some(ctor) => match own_descriptor(ctor, &key_js) {
                            Ok(desc) => desc,
                            Err(error) => {
                                drop(_swap);
                                return Some(Err(v8_error_to_wind(vm, &self.shared, &error)));
                            }
                        },
                        None => None,
                    },
                    Err(error) => {
                        drop(_swap);
                        return Some(Err(v8_error_to_wind(vm, &self.shared, &error)));
                    }
                }?;
                field_js(&desc, &FIELD_GET).or_else(|| field_js(&desc, &FIELD_VALUE))?
            }
        };
        let method: Function = method.dyn_into().ok()?;
        let this_js = wind_to_v8(vm, &self.shared, this);
        Some(self.apply(vm, &method, &this_js, args))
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
        let copies_lists = js_sys::Object::is(&callee, &self.shared.borrow().v8_url_search_params);
        let array = Array::new();
        for &arg in args {
            let copy = copies_lists.then(|| copy_plain_list(vm, &self.shared, arg, 1));
            let arg = copy
                .flatten()
                .unwrap_or_else(|| wind_to_v8(vm, &self.shared, arg));
            array.push(&arg);
        }
        let new_target_js = if !new_target.is_undefined() && new_target.is_object() {
            let shared = self.shared.clone();
            with_nested_host(vm, &shared, |vm, host| {
                wind_to_v8_in(vm, host, &shared, new_target, 0)
            })
        } else {
            JsValue::UNDEFINED
        };
        let result = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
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
        let ctor = self.value(ctor_slot)?;
        let lhs_js = wind_to_v8(vm, &self.shared, lhs);
        let _arm = ArmV8Ran;
        let has_instance = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
            let has_instance_key: JsValue = js_sys::Symbol::has_instance().into();
            match Reflect::get(&ctor, &has_instance_key) {
                Err(error) => Err(error),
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
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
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
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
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
        let _arm = ArmV8Ran;
        let result = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
            Reflect::has(&target, &key_js)
        };
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }

    fn has_runs_traps(&mut self, slot: u32) -> bool {
        let Some(target) = self.value(slot) else {
            return false;
        };
        let _arm = ArmV8Ran;
        glue::runs_traps(&target, true)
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
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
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
        let _arm = ArmV8Ran;
        let (keys, ran_js) = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
            let keys = Reflect::own_keys(&target);
            let ran_js = glue::runs_traps(&target, false);
            (keys, ran_js)
        };
        let keys = keys.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))?;
        let shared = self.shared.clone();
        let mut out = Vec::with_capacity(keys.length() as usize);
        for index in 0..keys.length() {
            out.push(v8_to_wind(vm, &shared, &keys.get(index)));
        }
        Ok(HostOwnKeys { keys: out, ran_js })
    }

    fn get_own_desc(&mut self, vm: &mut Vm, slot: u32, key: Value) -> Result<HostOwnDesc, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(HostOwnDesc {
                desc: None,
                ran_js: false,
            });
        };
        let key_js = wind_key_value(vm, &self.shared, key);
        let _arm = ArmV8Ran;
        let (desc, ran_js) = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
            let desc = own_descriptor(&target, &key_js);
            let ran_js = glue::runs_traps(&target, false);
            (desc, ran_js)
        };
        let desc = match desc {
            Ok(desc) => desc,
            Err(error) => return Err(v8_error_to_wind(vm, &self.shared, &error)),
        };
        let Some(desc) = desc else {
            return Ok(HostOwnDesc { desc: None, ran_js });
        };
        let accessor = field_own_value(&desc, &FIELD_GET).is_some()
            || field_own_value(&desc, &FIELD_SET).is_some();
        let get = accessor.then(|| {
            field_js(&desc, &FIELD_GET)
                .filter(JsValue::is_function)
                .map_or(Value::UNDEFINED, |v| v8_to_wind(vm, &self.shared, &v))
        });
        let set = accessor.then(|| {
            field_js(&desc, &FIELD_SET)
                .filter(JsValue::is_function)
                .map_or(Value::UNDEFINED, |v| v8_to_wind(vm, &self.shared, &v))
        });
        let prop = PropDesc {
            value: field_js(&desc, &FIELD_VALUE).map(|v| v8_to_wind(vm, &self.shared, &v)),
            get,
            set,
            writable: field_bool(&desc, &FIELD_WRITABLE),
            enumerable: field_bool(&desc, &FIELD_ENUMERABLE),
            configurable: field_bool(&desc, &FIELD_CONFIGURABLE),
        };
        Ok(HostOwnDesc {
            desc: Some(prop),
            ran_js,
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
        set_descriptor_field(vm, &self.shared, &descriptor, &FIELD_VALUE, desc.value);
        set_descriptor_field(vm, &self.shared, &descriptor, &FIELD_GET, desc.get);
        set_descriptor_field(vm, &self.shared, &descriptor, &FIELD_SET, desc.set);
        set_bool_field(&descriptor, &FIELD_WRITABLE, desc.writable);
        set_bool_field(&descriptor, &FIELD_ENUMERABLE, desc.enumerable);
        set_bool_field(&descriptor, &FIELD_CONFIGURABLE, desc.configurable);
        let result = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
            Reflect::define_property(object, &key_js, &descriptor)
        };
        crate::js::wind_dom_fastpath::arm_v8_ran();
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }

    fn get_proto(&mut self, vm: &mut Vm, slot: u32) -> Result<Option<ObjectId>, JsError> {
        if !self.shared.borrow().has_live_handle(slot) {
            return Ok(None);
        }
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
        let _arm = ArmV8Ran;
        let proto = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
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
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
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
        let _arm = ArmV8Ran;
        let result = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
            Reflect::is_extensible(object)
        };
        result.map_err(|error| v8_error_to_wind(vm, &self.shared, &error))
    }

    fn is_array(&mut self, vm: &mut Vm, slot: u32) -> Result<bool, JsError> {
        let Some(target) = self.value(slot) else {
            return Ok(false);
        };
        let _arm = ArmV8Ran;
        let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
        Ok(js_sys::Array::is_array(&target))
    }

    fn on_swept(&mut self, slot: u32) {
        self.shared.borrow_mut().release_v8_handle(slot);
        crate::js::wind_dom_fastpath::evict_handle(self.realm_id(), slot);
    }

    fn host_buffer_len(&mut self, _vm: &mut Vm, h: HostHandle) -> Option<(u32, bool)> {
        super::buffers::host_buffer_len(&self.shared, h.raw())
    }

    fn host_view_len(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        is_data_view: bool,
    ) -> Option<(u32, u32)> {
        super::buffers::host_view_len(&self.shared, h, is_data_view)
    }

    fn host_buffer_read(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        offset: u32,
        out: &mut [u8],
    ) -> bool {
        super::buffers::host_buffer_read(&self.shared, h.raw(), offset, out)
    }

    fn host_buffer_write(&mut self, _vm: &mut Vm, h: HostHandle, offset: u32, src: &[u8]) -> bool {
        super::buffers::host_buffer_write(&self.shared, h.raw(), offset, src)
    }

    fn host_buffer_op(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        view: Option<BufferViewSpec>,
        method: &str,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        let shared = self.shared.clone();
        super::buffer_calls::host_buffer_op(vm, &shared, h, view, method, args)
    }

    fn on_external_swept(&mut self, h: HostHandle) {
        let shared = self.shared.clone();
        shared.borrow_mut().release_v8_handle(h.raw());
        crate::js::wind_dom_fastpath::evict_handle(self.realm_id(), h.raw());
    }

    fn buffer_entry(&mut self) {
        let shared = self.shared.clone();
        super::buffers::after_v8_call(&shared);
    }

    fn buffer_exit(&mut self) {
        let shared = self.shared.clone();
        super::buffers::before_v8_entry(&shared);
    }

    fn dom_fast_get(&mut self, vm: &mut Vm, slot: u32, key_id: u32) -> Option<Value> {
        let key = self.shared.borrow().fast_key(key_id)?;
        let target = self.value(slot)?;
        let shared = self.shared.clone();
        let realm = self.realm_id();
        super::dom::with_shared(shared.clone(), || {
            let handle = HostHandle::new(slot);
            let ready = crate::js::wind_dom_fastpath::prepare_fast_get(vm, handle, &key);
            if ready && dom_key_shadowed(vm, &shared, realm, slot, key_id, &target) {
                return None;
            }
            crate::js::wind_dom_fastpath::try_fast_get(vm, handle, &key)
        })
    }

    fn dom_fast_call(
        &mut self,
        vm: &mut Vm,
        key_id: u32,
        recv: Value,
        args: &[Value],
    ) -> Option<Value> {
        let key = self.shared.borrow().fast_key(key_id)?;
        let id = recv.as_object()?;
        if !vm.heap.is_live(id) {
            return None;
        }
        let header = vm.heap.header(id);
        if header.kind != wind::heap::ObjectKind::Host {
            return None;
        }
        let slot = header.host_handle().raw();
        let target = self.value(slot)?;
        let shared = self.shared.clone();
        let realm = self.realm_id();
        super::dom::with_shared(shared.clone(), || {
            let handle = HostHandle::new(slot);
            let ready = crate::js::wind_dom_fastpath::prepare_fast_call(vm, handle, &key);
            if ready && dom_key_shadowed(vm, &shared, realm, slot, key_id, &target) {
                return None;
            }
            crate::js::wind_dom_fastpath::try_fast_call(vm, handle, &key, args)
        })
    }

    fn on_promise_rejection(&mut self, vm: &mut Vm, promise: ObjectId, op: RejectionOp) {
        let unhandled = op == RejectionOp::Reject;
        let promise = Value::from_object(promise);
        let state = vm.promise_state(promise);
        let reason = state.map_or(Value::UNDEFINED, |(_, reason)| reason);
        let reason_v8 = wind_to_v8(vm, &self.shared, reason);
        let promise_v8 = wind_to_v8(vm, &self.shared, promise);
        let kind = if unhandled { "unhandled" } else { "handled" };
        let shared = self.shared.clone();
        super::runtime::fire_rejection(vm, &shared, kind, promise_v8, reason_v8);
    }

    fn now_ms(&self) -> f64 {
        js_sys::Date::now()
    }

    fn local_tz_offset_ms(&self, utc_ms: f64) -> i32 {
        if LOCAL_TIME_IS_UTC.with(|utc| *utc) {
            return 0;
        }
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

    fn queue_microtask(&mut self, vm: &mut Vm, job: Job) -> bool {
        let (queue, callback) = {
            let shared = self.shared.borrow();
            (
                shared.v8_queue_microtask.clone(),
                shared.job_callback.clone(),
            )
        };
        let Ok(queue) = queue.dyn_into::<Function>() else {
            return false;
        };
        if callback.is_undefined() {
            return false;
        }
        vm.push_host_microtask(job);
        let _arm = ArmV8Ran;
        let result = {
            let _swap = VmSwap::enter_unchecked(vm, self.shared.clone());
            queue.call1(&JsValue::UNDEFINED, &callback)
        };
        if result.is_err() {
            vm.drop_last_host_microtask(job);
            return false;
        }
        true
    }
}

fn set_descriptor_field(
    vm: &mut Vm,
    shared: &SharedRef,
    object: &Object,
    name: &'static LocalKey<JsValue>,
    value: Option<Value>,
) {
    if let Some(value) = value {
        let v8 = wind_to_v8(vm, shared, value);
        let _ = name.with(|key| Reflect::set(object, key, &v8));
    }
}

fn set_bool_field(object: &Object, name: &'static LocalKey<JsValue>, value: Option<bool>) {
    if let Some(value) = value {
        let _ = name.with(|key| Reflect::set(object, key, &JsValue::from_bool(value)));
    }
}
