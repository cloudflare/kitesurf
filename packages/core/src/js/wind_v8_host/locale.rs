// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Gives a page isolated per-realm `Intl`, locale methods, and disposable stacks.

use std::cell::RefCell;
use js_sys::{Object, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, define_own_property, get_property};

use super::convert::v8_to_wind;
use super::handles::SharedRef;
use super::roots::VmRootScope;

const LOCALE_METHODS: [(&str, &[&str]); 1] = [(
    "String",
    &["localeCompare", "toLocaleLowerCase", "toLocaleUpperCase"],
)];

const DATE_LOCALE_METHODS: [&str; 3] =
    ["toLocaleString", "toLocaleDateString", "toLocaleTimeString"];

const INTL_CTORS: [&str; 10] = [
    "Collator",
    "DateTimeFormat",
    "DisplayNames",
    "DurationFormat",
    "ListFormat",
    "Locale",
    "NumberFormat",
    "PluralRules",
    "RelativeTimeFormat",
    "Segmenter",
];

const INTL_FNS: [&str; 2] = ["getCanonicalLocales", "supportedValuesOf"];

/// A class and its locale methods in V8.
type ClassMethods = (&'static str, Vec<(&'static str, JsValue)>);

#[derive(Clone)]
struct CapturedIntl {
    ctors: Vec<(&'static str, JsValue, Option<JsValue>, Option<JsValue>)>,
    fns: Vec<(&'static str, JsValue)>,
    locale_methods: Vec<ClassMethods>,
    date_locale_methods: [Option<JsValue>; 3],
}

thread_local! {
    static CAPTURED_INTL: RefCell<Option<CapturedIntl>> = const { RefCell::new(None) };
}

// Per-realm factory built from pristine Reflect/Object/Symbol so every Intl member and locale
// method is a realm-owned Wind function, never V8's shared function or prototype.
const WRAP_FACTORY_SRC: &str = r#"(function(){
const A=Reflect.apply,C=Reflect.construct,D=Object.defineProperty,R=Reflect.get,
N=Object.getOwnPropertyNames,S=Object.getOwnPropertySymbols,G=Object.getOwnPropertyDescriptor;
function wrapFn(t,n){function f(){return A(t,this,arguments)}D(f,"name",{value:n,configurable:true});return f}
function copyProto(P,p,F){
if(!p)return;
for(const k of N(p).concat(S(p))){
if(k==="constructor")continue;
const d=G(p,k);if(!d)continue;
const n=typeof k==="string"?k:String(k);
if("value" in d){
const v=d.value,val=typeof v==="function"?wrapFn(v,n):v;
if(typeof val==="object"&&val!==null)continue;
D(P,k,{value:val,writable:true,enumerable:d.enumerable,configurable:true});
}else D(P,k,{get:d.get?wrapFn(d.get,"get "+n):undefined,set:d.set?wrapFn(d.set,"set "+n):undefined,enumerable:d.enumerable,configurable:true});
}
D(P,"constructor",{value:F,writable:true,enumerable:false,configurable:true});
}
function wrapCtor(t,n,s,p,c){
function F(){if(!new.target)return c?C(t,arguments,F):A(t,undefined,arguments);return C(t,arguments,new.target)}
D(F,"name",{value:n,configurable:true});
const P={};copyProto(P,p||R(t,"prototype"),F);
D(F,"prototype",{value:P,writable:false,enumerable:false,configurable:false});
if(s)D(F,"supportedLocalesOf",{value:wrapFn(s,"supportedLocalesOf"),writable:true,enumerable:false,configurable:true});
return F}
return{wrapFn:wrapFn,wrapCtor:wrapCtor}})()"#;

fn v8_get(object: &JsValue, name: &str) -> Option<JsValue> {
    let value = Reflect::get(object, &JsValue::from_str(name)).ok()?;
    (value.is_object() || value.is_function()).then_some(value)
}

fn wind_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(name);
    get_property(vm, host, object, atom)
}

fn define_rooted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    to: Value,
    name: &str,
    value: Value,
) -> Result<(), JsError> {
    let mut scope = VmRootScope::enter(vm);
    scope.root(to);
    scope.root(value);
    let key = v8_to_wind(scope.vm(), shared, &JsValue::from_str(name));
    scope.root(key);
    let desc = PropDesc {
        value: Some(value),
        writable: Some(true),
        enumerable: Some(false),
        configurable: Some(true),
        ..PropDesc::default()
    };
    define_own_property(scope.vm(), host, to, key, &desc).map(drop)
}

fn define_to_string_tag(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    to: Value,
    tag: &str,
) -> Result<(), JsError> {
    let mut scope = VmRootScope::enter(vm);
    scope.root(to);
    let key = v8_to_wind(scope.vm(), shared, &js_sys::Symbol::to_string_tag().into());
    scope.root(key);
    let value = v8_to_wind(scope.vm(), shared, &JsValue::from_str(tag));
    scope.root(value);
    let desc = PropDesc {
        value: Some(value),
        writable: Some(false),
        enumerable: Some(false),
        configurable: Some(true),
        ..PropDesc::default()
    };
    define_own_property(scope.vm(), host, to, key, &desc).map(drop)
}

fn copy_from_v8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    (from, to): (&JsValue, Value),
    name: &str,
) -> Result<(), JsError> {
    let Some(value) = v8_get(from, name) else {
        return Ok(());
    };
    let mut scope = VmRootScope::enter(vm);
    scope.root(to);
    let converted = v8_to_wind(scope.vm(), shared, &value);
    scope.root(converted);
    define_rooted(scope.vm(), host, shared, to, name, converted)
}

fn wrap_v8_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    wrap_fn: Value,
    target: &JsValue,
    name: &str,
) -> Result<Value, JsError> {
    let mut scope = VmRootScope::enter(vm);
    scope.root(wrap_fn);
    let target_w = v8_to_wind(scope.vm(), shared, target);
    scope.root(target_w);
    let name_w = v8_to_wind(scope.vm(), shared, &JsValue::from_str(name));
    scope.root(name_w);
    scope
        .vm()
        .call_value(wrap_fn, Value::UNDEFINED, &[target_w, name_w], host)
}

#[allow(clippy::too_many_arguments)]
fn wrap_v8_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    wrap_ctor: Value,
    target: &JsValue,
    name: &str,
    supported: Option<&JsValue>,
    proto_source: Option<&JsValue>,
) -> Result<Value, JsError> {
    let mut scope = VmRootScope::enter(vm);
    scope.root(wrap_ctor);
    let target_w = v8_to_wind(scope.vm(), shared, target);
    scope.root(target_w);
    let name_w = v8_to_wind(scope.vm(), shared, &JsValue::from_str(name));
    scope.root(name_w);
    let supported_w = match supported {
        Some(func) => {
            let val = v8_to_wind(scope.vm(), shared, func);
            scope.root(val);
            val
        }
        None => Value::UNDEFINED,
    };
    let proto_w = proto_source.map_or(Value::UNDEFINED, |source| {
        v8_to_wind(scope.vm(), shared, source)
    });
    scope.root(proto_w);
    let callable = matches!(name, "Collator" | "DateTimeFormat" | "NumberFormat");
    let callable = if callable { Value::TRUE } else { Value::FALSE };
    scope.vm().call_value(
        wrap_ctor,
        Value::UNDEFINED,
        &[target_w, name_w, supported_w, proto_w, callable],
        host,
    )
}

fn install_isolated_intl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    members: &CapturedIntl,
    global: Value,
    wrap_fn: Value,
    wrap_ctor: Value,
) -> Result<(), JsError> {
    let intl_obj =
        vm.alloc_plain_object(wind::heap::SlabClass::Class0, wind::value::ShapeId::EMPTY);
    if let Some(id) = intl_obj.as_object() {
        let mut header = vm.heap.header(id);
        header.proto = vm.intrinsics.object_proto;
        vm.heap.set_header(id, &header);
    }
    let mut scope = VmRootScope::enter(vm);
    scope.root(intl_obj);
    scope.root(wrap_fn);
    scope.root(wrap_ctor);
    for (member, v8_ctor, supported, snapshot) in &members.ctors {
        let wrapped = wrap_v8_ctor(
            scope.vm(),
            host,
            shared,
            wrap_ctor,
            v8_ctor,
            member,
            supported.as_ref(),
            snapshot.as_ref(),
        )?;
        define_rooted(scope.vm(), host, shared, intl_obj, member, wrapped)?;
    }
    for (member, v8_fn) in &members.fns {
        let wrapped = wrap_v8_fn(scope.vm(), host, shared, wrap_fn, v8_fn, member)?;
        define_rooted(scope.vm(), host, shared, intl_obj, member, wrapped)?;
    }
    define_to_string_tag(scope.vm(), host, shared, intl_obj, "Intl")?;
    define_rooted(scope.vm(), host, shared, global, "Intl", intl_obj)
}

fn snapshot_proto(ctor: &JsValue) -> Option<JsValue> {
    let proto_val = v8_get(ctor, "prototype")?;
    let proto: &Object = proto_val.unchecked_ref();
    let snap = Object::new();
    let lists = [
        Object::get_own_property_names(proto),
        Object::get_own_property_symbols(proto),
    ];
    for list in lists {
        for i in 0..list.length() {
            let key = list.get(i);
            let desc = Object::get_own_property_descriptor(proto, &key);
            if key != JsValue::from_str("constructor") && desc.is_object() {
                Object::define_property(&snap, &key, desc.unchecked_ref());
            }
        }
    }
    Some(JsValue::from(snap))
}

/// Reads V8's `Intl` members and locale methods.
fn read_members() -> CapturedIntl {
    let global: JsValue = super::global_this();
    let intl = v8_get(&global, "Intl").unwrap_or_default();
    let ctors = INTL_CTORS
        .iter()
        .filter_map(|&name| {
            let ctor = v8_get(&intl, name)?;
            let supported = v8_get(&ctor, "supportedLocalesOf");
            let prototype = snapshot_proto(&ctor);
            Some((name, ctor, supported, prototype))
        })
        .collect();
    let fns = INTL_FNS
        .iter()
        .filter_map(|&name| Some((name, v8_get(&intl, name)?)))
        .collect();
    let mut locale_methods = Vec::new();
    for (class, methods) in LOCALE_METHODS {
        let from = v8_get(&global, class).and_then(|ctor| v8_get(&ctor, "prototype"));
        let Some(from) = from else {
            continue;
        };
        let found = methods
            .iter()
            .filter_map(|&name| Some((name, v8_get(&from, name)?)));
        locale_methods.push((class, found.collect()));
    }
    let date_proto = v8_get(&global, "Date").and_then(|ctor| v8_get(&ctor, "prototype"));
    let date_locale_methods = std::array::from_fn(|index| {
        date_proto
            .as_ref()
            .and_then(|proto| v8_get(proto, DATE_LOCALE_METHODS[index]))
    });
    CapturedIntl {
        ctors,
        fns,
        locale_methods,
        date_locale_methods,
    }
}

/// Captures V8's pristine `Intl` members and locale methods before any page code runs.
pub(crate) fn capture_intl() {
    captured_intl();
}

fn captured_intl() -> CapturedIntl {
    CAPTURED_INTL.with(|cell| cell.borrow_mut().get_or_insert_with(read_members).clone())
}

pub(super) fn captured_date_locale_method(name: &str) -> Option<JsValue> {
    let index = DATE_LOCALE_METHODS
        .iter()
        .position(|&known| known == name)?;
    captured_intl().date_locale_methods[index].clone()
}

// Formats Wind and V8 dates through V8's captured locale methods without requiring
// proxied Wind dates to carry a V8 [[DateValue]] internal slot.
fn date_locale_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let Some(&name) = DATE_LOCALE_METHODS.get(usize::from(magic)) else {
        return Err(JsError::from_static(
            ErrorKind::TypeError,
            "this is not a Date object",
        ));
    };
    let valid = this.as_object().is_some_and(|id| {
        vm.heap.is_live(id)
            && matches!(
                vm.heap.kind_of(id),
                wind::heap::ObjectKind::Date | wind::heap::ObjectKind::Host
            )
    });
    if !valid {
        return Err(JsError::from_static(
            ErrorKind::TypeError,
            "this is not a Date object",
        ));
    }
    host.host_call_builtin(vm, "DateLocale", name, this, args)
        .unwrap_or_else(|| {
            Err(JsError::from_static(
                ErrorKind::TypeError,
                "this is not a Date object",
            ))
        })
}

fn make_date_locale_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    index: usize,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(name);
    let func = vm.register_magic_native(atom, date_locale_native, index as u16);
    if let Some(id) = func.as_object() {
        let mut header = vm.heap.header(id);
        header.flags &= !wind::heap::FLAG_CTOR;
        vm.heap.set_header(id, &header);
    }
    let mut scope = VmRootScope::enter(vm);
    scope.root(func);
    let meta_desc = |value| PropDesc {
        value: Some(value),
        writable: Some(false),
        enumerable: Some(false),
        configurable: Some(true),
        ..PropDesc::default()
    };
    let name_key = v8_to_wind(scope.vm(), shared, &JsValue::from_str("name"));
    scope.root(name_key);
    let name_val = v8_to_wind(scope.vm(), shared, &JsValue::from_str(name));
    scope.root(name_val);
    define_own_property(scope.vm(), host, func, name_key, &meta_desc(name_val))?;
    let len_key = v8_to_wind(scope.vm(), shared, &JsValue::from_str("length"));
    scope.root(len_key);
    define_own_property(
        scope.vm(),
        host,
        func,
        len_key,
        &meta_desc(Value::from_i32(0)),
    )?;
    Ok(func)
}

fn install_date_locale_methods(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    global: Value,
    captured: &CapturedIntl,
    v8_proto: Option<&JsValue>,
) -> Result<(), JsError> {
    let mut scope = VmRootScope::enter(vm);
    let ctor = wind_get(scope.vm(), host, global, "Date")?;
    scope.root(ctor);
    let to = wind_get(scope.vm(), host, ctor, "prototype")?;
    scope.root(to);
    for (index, &name) in DATE_LOCALE_METHODS.iter().enumerate() {
        let overridden = v8_proto.filter(|proto| {
            v8_get(proto, name)
                .zip(captured.date_locale_methods[index].as_ref())
                .is_some_and(|(current, pristine)| current != *pristine)
        });
        if let Some(proto) = overridden {
            copy_from_v8(scope.vm(), host, shared, (proto, to), name)?;
            continue;
        }
        let method = make_date_locale_method(scope.vm(), host, shared, index, name)?;
        scope.root(method);
        define_rooted(scope.vm(), host, shared, to, name, method)?;
    }
    Ok(())
}

/// Gives the page V8's own `Intl`, locale methods and disposable stacks, which it shares with its
/// scripts that run in V8. Returns the constructor that Number and BigInt format with.
fn install_in_page(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    global: Value,
    captured: &CapturedIntl,
) -> Result<Option<Value>, JsError> {
    let v8_global: JsValue = super::global_this();
    for name in ["Intl", "DisposableStack", "AsyncDisposableStack"] {
        copy_from_v8(vm, host, shared, (&v8_global, global), name)?;
    }
    for (class, methods) in LOCALE_METHODS {
        let from = v8_get(&v8_global, class).and_then(|ctor| v8_get(&ctor, "prototype"));
        let Some(from) = from else {
            continue;
        };
        let mut scope = VmRootScope::enter(vm);
        let ctor = wind_get(scope.vm(), host, global, class)?;
        scope.root(ctor);
        let to = wind_get(scope.vm(), host, ctor, "prototype")?;
        scope.root(to);
        for name in methods {
            copy_from_v8(scope.vm(), host, shared, (&from, to), name)?;
        }
    }
    let v8_date_proto = v8_get(&v8_global, "Date").and_then(|ctor| v8_get(&ctor, "prototype"));
    install_date_locale_methods(vm, host, shared, global, captured, v8_date_proto.as_ref())?;
    let format = captured
        .ctors
        .iter()
        .find(|(name, ..)| *name == "NumberFormat");
    Ok(format.map(|(_, ctor, ..)| v8_to_wind(vm, shared, ctor)))
}

/// Gives a frame its own wrappers of what was captured before page code ran, so that the page and
/// its frames cannot change or watch each other's formatting. Returns the frame's `NumberFormat`.
fn install_in_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    global: Value,
    captured: &CapturedIntl,
) -> Result<Option<Value>, JsError> {
    let mut scope = VmRootScope::enter(vm);
    let factory = scope
        .vm()
        .eval_source_named_owned(host, WRAP_FACTORY_SRC.to_owned(), None)?;
    scope.root(factory);
    let wrap_fn = wind_get(scope.vm(), host, factory, "wrapFn")?;
    scope.root(wrap_fn);
    let wrap_ctor = wind_get(scope.vm(), host, factory, "wrapCtor")?;
    scope.root(wrap_ctor);
    install_isolated_intl(
        scope.vm(),
        host,
        shared,
        captured,
        global,
        wrap_fn,
        wrap_ctor,
    )?;
    for (class, methods) in &captured.locale_methods {
        let ctor = wind_get(scope.vm(), host, global, class)?;
        scope.root(ctor);
        let to = wind_get(scope.vm(), host, ctor, "prototype")?;
        scope.root(to);
        for (name, v8_fn) in methods {
            let wrapped = wrap_v8_fn(scope.vm(), host, shared, wrap_fn, v8_fn, name)?;
            define_rooted(scope.vm(), host, shared, to, name, wrapped)?;
        }
    }
    install_date_locale_methods(scope.vm(), host, shared, global, captured, None)?;
    let intl = wind_get(scope.vm(), host, global, "Intl")?;
    let format = wind_get(scope.vm(), host, intl, "NumberFormat")?;
    Ok(format.is_object().then_some(format))
}

/// Replaces Wind's `Intl`, locale methods, and disposable stacks on a new realm's `global`.
pub(super) fn install(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    global: ObjectId,
    is_frame: bool,
) -> Result<(), JsError> {
    let captured = captured_intl();
    let global = Value::from_object(global);
    let mut scope = VmRootScope::enter(vm);
    scope.root(global);
    let format = if is_frame {
        install_in_frame(scope.vm(), host, shared, global, &captured)?
    } else {
        install_in_page(scope.vm(), host, shared, global, &captured)?
    };
    // Wind's own methods of Number and BigInt format with it, because V8's refuse a boxed number
    // of another engine.
    if let Some(format) = format {
        scope.root(format);
        let atom = scope.vm().atoms.intern("__ks_intl_number_format");
        scope.vm().declare_hidden(atom, format);
    }
    Ok(())
}
