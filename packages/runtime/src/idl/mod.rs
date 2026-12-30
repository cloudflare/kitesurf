// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WebIDL runtime metadata, dictionary helpers, and generated typed bindings.

#[path = "runtime.generated.rs"]
pub mod runtime;

#[path = "types.generated.rs"]
pub mod types;

use wind::error::JsError;
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, define_own_property, get_own_property_desc, get_property, is_callable};

use std::cell::RefCell;

use crate::binding_macros::{FromJs, IntoJs, js_to_f64};
use crate::state::install_data;
use crate::strings::intern_js_str;

/// Borrowed VM and host pair carried by generated WebIDL trait bindings for one native call.
pub struct BindingContext<'a> {
    vm: RefCell<&'a mut Vm>,
    host: RefCell<&'a mut dyn HostHooks<Vm>>,
}

impl<'a> BindingContext<'a> {
    /// Binds the active VM and host for one callback invocation.
    pub fn new(vm: &'a mut Vm, host: &'a mut dyn HostHooks<Vm>) -> Self {
        Self {
            vm: RefCell::new(vm),
            host: RefCell::new(host),
        }
    }

    /// Runs `f` with exclusive access to the bound VM and host.
    pub fn with<R>(&self, f: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>) -> R) -> R {
        let mut vm = self.vm.borrow_mut();
        let mut host = self.host.borrow_mut();
        f(&mut vm, &mut **host)
    }
}

/// Numeric or boolean WebIDL interface constant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WebIdlConst {
    Int(i64),
    Float(f64),
    Bool(bool),
}

/// Metadata for one WebIDL interface exposed on Window.
#[derive(Clone, Copy, Debug)]
pub struct WebIdlInterfaceMeta {
    pub name: &'static str,
    pub parent: Option<&'static str>,
    pub constructible: bool,
    pub ctor_length: u8,
    pub constants: &'static [(&'static str, WebIdlConst)],
    pub methods: &'static [(&'static str, u8)],
    pub static_methods: &'static [(&'static str, u8)],
    pub unscopables: &'static [&'static str],
    pub put_forwards: &'static [(&'static str, &'static str)],
    pub window_aliases: &'static [&'static str],
}

/// Looks up interface metadata by its WebIDL name.
pub fn lookup_interface(name: &str) -> Option<&'static WebIdlInterfaceMeta> {
    runtime::WEBIDL_INTERFACES
        .binary_search_by(|meta| meta.name.cmp(name))
        .ok()
        .map(|index| &runtime::WEBIDL_INTERFACES[index])
}

/// Applies WebIDL metadata to installed constructors, prototypes, methods, and aliases.
pub fn apply_webidl_metadata(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let Some(global) = vm.global_object else {
        return;
    };
    let global_value = Value::from_object(global);
    let to_string_tag = symbol_member(vm, host, "toStringTag");
    let unscopables_symbol = symbol_member(vm, host, "unscopables");
    let prototype_atom = vm.intern("prototype");
    for meta in runtime::WEBIDL_INTERFACES {
        let Some(ctor) = installed_global(vm, host, global, meta.name) else {
            continue;
        };
        let prototype = get_property(vm, host, ctor, prototype_atom)
            .ok()
            .and_then(|value| value.as_object());
        if let (Some(proto), Some(tag_symbol)) = (prototype, to_string_tag)
            && !has_own_property(vm, host, proto, tag_symbol)
        {
            let tag = intern_js_str(vm, meta.name);
            let desc = PropDesc::data(tag, false, false, true);
            let _ = define_own_property(vm, host, Value::from_object(proto), tag_symbol, &desc);
        }
        if let Some(ctor_id) = ctor.as_object() {
            for &(name, constant) in meta.constants {
                let key = intern_js_str(vm, name);
                if !has_own_property(vm, host, ctor_id, key) {
                    install_data(
                        vm,
                        host,
                        ctor_id,
                        name,
                        const_to_js(constant),
                        false,
                        true,
                        false,
                    );
                }
            }
            set_function_length(vm, host, ctor, meta.ctor_length);
            set_function_name(vm, host, ctor, meta.name);
            for &(name, length) in meta.static_methods {
                ensure_webidl_method(vm, host, ctor_id, name, length);
            }
        }
        if let Some(proto) = prototype {
            for &(name, constant) in meta.constants {
                let key = intern_js_str(vm, name);
                if !has_own_property(vm, host, proto, key) {
                    install_data(
                        vm,
                        host,
                        proto,
                        name,
                        const_to_js(constant),
                        false,
                        true,
                        false,
                    );
                }
            }
            for &(name, length) in meta.methods {
                ensure_webidl_method(vm, host, proto, name, length);
            }
            if let Some(symbol) = unscopables_symbol
                && !meta.unscopables.is_empty()
            {
                ensure_unscopables(vm, host, proto, symbol, meta.unscopables);
            }
        }
        for &alias in meta.window_aliases {
            if alias.is_empty() || alias == "*" {
                continue;
            }
            let key = intern_js_str(vm, alias);
            if get_own_property_desc(vm, host, global_value, key)
                .ok()
                .flatten()
                .is_none()
            {
                install_data(vm, host, global, alias, ctor, true, false, true);
            }
        }
    }
}

fn installed_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    global: ObjectId,
    name: &str,
) -> Option<Value> {
    let atom = vm.intern(name);
    if let Some(binding) = vm.global_binding(atom)
        && binding.value.is_object()
    {
        return Some(binding.value);
    }
    get_property(vm, host, Value::from_object(global), atom)
        .ok()
        .filter(|value| value.is_object())
}

fn symbol_member(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> Option<Value> {
    let symbol_atom = vm.intern("Symbol");
    let symbol = vm
        .global_binding(symbol_atom)
        .map(|binding| binding.value)
        .filter(|value| value.is_object())?;
    let member_atom = vm.intern(name);
    get_property(vm, host, symbol, member_atom).ok()
}

fn has_own_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    key: Value,
) -> bool {
    get_own_property_desc(vm, host, Value::from_object(target), key)
        .ok()
        .flatten()
        .is_some()
}

fn const_to_js(value: WebIdlConst) -> Value {
    match value {
        WebIdlConst::Int(n) => {
            if let Ok(i) = i32::try_from(n) {
                Value::from_i32(i)
            } else if let Ok(u) = u32::try_from(n) {
                Value::from_u32(u)
            } else {
                Value::from_number(n as f64)
            }
        }
        WebIdlConst::Float(n) => Value::from_number(n),
        WebIdlConst::Bool(b) => {
            if b {
                Value::TRUE
            } else {
                Value::FALSE
            }
        }
    }
}

fn ensure_webidl_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    length: u8,
) {
    let key = intern_js_str(vm, name);
    let Some(desc) = get_own_property_desc(vm, host, Value::from_object(target), key)
        .ok()
        .flatten()
    else {
        return;
    };
    let Some(func) = desc.value else {
        return;
    };
    if !func.is_object() || !is_callable(vm, func) {
        return;
    }
    set_function_length(vm, host, func, length);
    set_function_name(vm, host, func, name);
    if desc.enumerable != Some(true) && desc.configurable != Some(false) {
        let next = PropDesc::data(func, desc.writable.unwrap_or(true), true, true);
        let _ = define_own_property(vm, host, Value::from_object(target), key, &next);
    }
}

fn set_function_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, func: Value, name: &str) {
    if func.as_object().is_none() {
        return;
    }
    let key = intern_js_str(vm, "name");
    let existing = get_own_property_desc(vm, host, func, key).ok().flatten();
    if let Some(desc) = existing
        && desc.configurable == Some(false)
    {
        return;
    }
    let name_val = intern_js_str(vm, name);
    let next = PropDesc::data(name_val, false, false, true);
    let _ = define_own_property(vm, host, func, key, &next);
}

fn set_function_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, func: Value, length: u8) {
    if func.as_object().is_none() {
        return;
    }
    let key = intern_js_str(vm, "length");
    let existing = get_own_property_desc(vm, host, func, key).ok().flatten();
    let desired = f64::from(length);
    let matches = existing.as_ref().is_some_and(|desc| {
        desc.value.and_then(Value::as_f64) == Some(desired)
            && desc.writable == Some(false)
            && desc.enumerable == Some(false)
            && desc.configurable == Some(true)
    });
    if matches {
        return;
    }
    if let Some(desc) = existing
        && desc.configurable == Some(false)
    {
        return;
    }
    let next = PropDesc::data(Value::from_i32(i32::from(length)), false, false, true);
    let _ = define_own_property(vm, host, func, key, &next);
}

fn ensure_unscopables(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: ObjectId,
    symbol: Value,
    names: &'static [&'static str],
) {
    let existing = get_own_property_desc(vm, host, Value::from_object(proto), symbol)
        .ok()
        .flatten()
        .and_then(|desc| desc.value)
        .and_then(Value::as_object);
    let target = match existing {
        Some(id) => id,
        None => {
            let mut header = ObjHeader::new(ObjectKind::Ordinary);
            header.proto = None;
            let id = vm.heap.alloc_object(SlabClass::Class0, header);
            let desc = PropDesc::data(Value::from_object(id), false, false, true);
            let _ = define_own_property(vm, host, Value::from_object(proto), symbol, &desc);
            id
        }
    };
    for &name in names {
        let key = intern_js_str(vm, name);
        if !has_own_property(vm, host, target, key) {
            install_data(vm, host, target, name, Value::TRUE, true, true, true);
        }
    }
}

/// Reads a dictionary member, returning `default` when it is absent or undefined.
pub fn dict_prop<T: FromJs>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: &str,
    default: T,
) -> Result<T, JsError> {
    if !obj.is_object() {
        return Ok(default);
    }
    let atom = vm.intern(key);
    let value = get_property(vm, host, obj, atom)?;
    if value.is_undefined() {
        Ok(default)
    } else {
        T::from_js(vm, host, value)
    }
}

/// Reads an optional dictionary member, returning `None` when it is absent or undefined.
pub fn dict_prop_opt<T: FromJs>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: &str,
) -> Result<Option<T>, JsError> {
    if !obj.is_object() {
        return Ok(None);
    }
    let atom = vm.intern(key);
    let value = get_property(vm, host, obj, atom)?;
    if value.is_undefined() {
        Ok(None)
    } else {
        Ok(Some(T::from_js(vm, host, value)?))
    }
}

/// Reads a required dictionary member, throwing when it is absent or undefined.
pub fn dict_prop_required<T: FromJs>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: &str,
) -> Result<T, JsError> {
    dict_prop_opt::<T>(vm, host, obj, key)?.ok_or_else(|| required_member_error(key))
}

/// Reads a required nullable dictionary member, throwing only when undefined.
pub fn dict_prop_required_nullish<T: FromJs>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: &str,
) -> Result<Option<T>, JsError> {
    if !obj.is_object() {
        return Err(required_member_error(key));
    }
    let atom = vm.intern(key);
    let value = get_property(vm, host, obj, atom)?;
    if value.is_undefined() {
        return Err(required_member_error(key));
    }
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(T::from_js(vm, host, value)?))
}

/// Reads an optional nullable member, returning `None` for absent, undefined, or null.
pub fn dict_prop_opt_nullish<T: FromJs>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: &str,
) -> Result<Option<T>, JsError> {
    if !obj.is_object() {
        return Ok(None);
    }
    let atom = vm.intern(key);
    let value = get_property(vm, host, obj, atom)?;
    if value.is_nullish() {
        Ok(None)
    } else {
        Ok(Some(T::from_js(vm, host, value)?))
    }
}

/// Reads a nullable member with a default, mapping null to `None` and undefined to `default`.
pub fn dict_prop_nullable<T: FromJs>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: &str,
    default: Option<T>,
) -> Result<Option<T>, JsError> {
    if !obj.is_object() {
        return Ok(default);
    }
    let atom = vm.intern(key);
    let value = get_property(vm, host, obj, atom)?;
    if value.is_undefined() {
        return Ok(default);
    }
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(T::from_js(vm, host, value)?))
}

/// Reads a dictionary member whose default is built lazily from `vm` and `host`.
pub fn dict_prop_with<T, F>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: &str,
    default: F,
) -> Result<T, JsError>
where
    T: FromJs,
    F: FnOnce(&mut Vm, &mut dyn HostHooks<Vm>) -> T,
{
    if !obj.is_object() {
        return Ok(default(vm, host));
    }
    let atom = vm.intern(key);
    let value = get_property(vm, host, obj, atom)?;
    if value.is_undefined() {
        Ok(default(vm, host))
    } else {
        T::from_js(vm, host, value)
    }
}

/// Builds the WebIDL default empty array as a JavaScript `Value`.
pub fn empty_array_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    crate::state::make_js_array(vm, host, &[], None)
}

/// Builds the WebIDL default empty object as a JavaScript `Value`.
pub fn empty_object_value(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Value {
    Value::from_object(crate::state::make_proto(vm, None))
}

/// Reads a string-valued member whose WebIDL default is a string literal.
pub fn dict_prop_with_str(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: &str,
    default: &'static str,
) -> Result<Value, JsError> {
    if !obj.is_object() {
        return Ok(intern_js_str(vm, default));
    }
    let atom = vm.intern(key);
    let value = get_property(vm, host, obj, atom)?;
    if value.is_undefined() {
        Ok(intern_js_str(vm, default))
    } else {
        Value::from_js(vm, host, value)
    }
}

fn required_member_error(key: &str) -> JsError {
    crate::state::type_error(&format!("Required dictionary member '{key}' is missing"))
}

fn to_integer_f64(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<f64, JsError> {
    let number = js_to_f64(vm, host, value)?;
    Ok(if number.is_finite() {
        number.trunc()
    } else {
        0.0
    })
}

macro_rules! impl_integer_from_js {
    ($($ty:ty),* $(,)?) => {
        $(
            impl FromJs for $ty {
                #[inline]
                fn from_js(
                    vm: &mut Vm,
                    host: &mut dyn HostHooks<Vm>,
                    value: Value,
                ) -> Result<Self, JsError> {
                    Ok(to_integer_f64(vm, host, value)? as $ty)
                }
            }
        )*
    };
}

impl_integer_from_js!(i8, i16, i64, u8, u16, u64);

impl FromJs for f32 {
    #[inline]
    fn from_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {
        Ok(js_to_f64(vm, host, value)? as f32)
    }
}

impl IntoJs for i8 {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_i32(i32::from(self)))
    }
}

impl IntoJs for i16 {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_i32(i32::from(self)))
    }
}

impl IntoJs for i64 {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_number(self as f64))
    }
}

impl IntoJs for u8 {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_i32(i32::from(self)))
    }
}

impl IntoJs for u16 {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_i32(i32::from(self)))
    }
}

impl IntoJs for u64 {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_number(self as f64))
    }
}

impl IntoJs for f32 {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_number(f64::from(self)))
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use wind::error::ErrorKind;
    use wind::value::Value;

    use super::{lookup_interface, types};
    use crate::WaveWindEngine;
    use crate::binding_macros::FromJs;
    use crate::state::{StateGuard, WaveWindHost};
    use crate::strings::intern_js_str;

    #[test]
    fn lookup_interface_finds_key_webidl_entries() {
        for name in ["Element", "URL", "CanvasRenderingContext2D", "Observable"] {
            let meta = lookup_interface(name).expect(name);
            assert_eq!(meta.name, name);
        }
        assert_eq!(lookup_interface("Element").unwrap().parent, Some("Node"));
        assert!(lookup_interface("URL").unwrap().constructible);
        assert!(lookup_interface("DefinitelyNotAnInterface").is_none());
    }

    #[test]
    fn scroll_behavior_from_js_accepts_idl_values_and_rejects_unknown() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let mut host = WaveWindHost::new(Rc::clone(&engine.state));
        let _guard = StateGuard::enter(&engine.state);
        for (text, expected) in [
            ("auto", types::ScrollBehavior::Auto),
            ("instant", types::ScrollBehavior::Instant),
            ("smooth", types::ScrollBehavior::Smooth),
        ] {
            let value = intern_js_str(&mut engine.realm.vm, text);
            let parsed = types::ScrollBehavior::from_js(&mut engine.realm.vm, &mut host, value)
                .expect("valid ScrollBehavior");
            assert_eq!(parsed, expected);
            assert_eq!(parsed.as_idl_str(), text);
        }
        let invalid = intern_js_str(&mut engine.realm.vm, "bogus");
        let error = types::ScrollBehavior::from_js(&mut engine.realm.vm, &mut host, invalid)
            .expect_err("unknown ScrollBehavior must fail");
        assert_eq!(error.kind, ErrorKind::TypeError);
    }

    #[test]
    fn scroll_to_options_from_js_preserves_getters_and_defaults() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        engine
            .eval_js(
                r#"(function(){
                    window.__scrollCalls = [];
                    window.__scrollOptions = {
                        get behavior(){ window.__scrollCalls.push("behavior"); return "smooth"; },
                        get left(){ window.__scrollCalls.push("left"); return 12.5; },
                        get top(){ window.__scrollCalls.push("top"); return -4; }
                    };
                    return "ok";
                })()"#,
            )
            .expect("install options");
        let mut host = WaveWindHost::new(Rc::clone(&engine.state));
        let options = {
            let _guard = StateGuard::enter(&engine.state);
            let global = engine.realm.vm.global_object.expect("global");
            let atom = engine.realm.vm.intern("__scrollOptions");
            let raw = wind::vm::get_property(
                &mut engine.realm.vm,
                &mut host,
                Value::from_object(global),
                atom,
            )
            .expect("options value");
            let base = engine.realm.vm.enter_roots();
            engine.realm.vm.root_temp(raw);
            let parsed = types::ScrollToOptions::from_js(&mut engine.realm.vm, &mut host, raw);
            engine.realm.vm.exit_roots(base);
            parsed.expect("scroll options")
        };
        assert_eq!(options.behavior, types::ScrollBehavior::Smooth);
        assert_eq!(options.left, Some(12.5));
        assert_eq!(options.top, Some(-4.0));
        let calls = engine
            .eval_js("window.__scrollCalls.join(',')")
            .expect("calls");
        assert_eq!(calls, "behavior,left,top");
        let defaults = {
            let _guard = StateGuard::enter(&engine.state);
            types::ScrollToOptions::from_js(&mut engine.realm.vm, &mut host, Value::UNDEFINED)
                .expect("default options")
        };
        assert_eq!(defaults.behavior, types::ScrollBehavior::Auto);
        assert_eq!(defaults.left, None);
        assert_eq!(defaults.top, None);
    }

    #[test]
    fn apply_webidl_metadata_enforces_dom_shape() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let result = engine
            .eval_js(
                r#"(function(){
                    var out = [];
                    if (Blob.prototype[Symbol.toStringTag] !== "Blob") out.push("tag");
                    var unscopables = Element.prototype[Symbol.unscopables];
                    if (!unscopables || unscopables.slot !== true) out.push("unscopables");
                    if (Node.prototype.insertBefore.length !== 2) {
                        out.push("length:" + Node.prototype.insertBefore.length);
                    }
                    if (Node.ELEMENT_NODE !== 1) out.push("const");
                    if (WebKitCSSMatrix !== DOMMatrix) out.push("alias");
                    if (typeof window.scroll !== "function") out.push("scroll");
                    if (window.scroll.length !== 0) out.push("scrollLen");
                    if (window.scroll.name !== "scroll") out.push("scrollName");
                    return out.length === 0 ? "ok" : out.join(",");
                })()"#,
            )
            .expect("metadata");
        assert_eq!(result, "ok");
    }
}
