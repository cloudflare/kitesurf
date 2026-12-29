// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-402 `Intl` namespace, locale identifiers, and `Intl.Locale`.

#[cfg(test)]
mod ctor_rooting_tests;
mod date_time_format;
mod formatter;
#[cfg(test)]
mod gaps_tests;
mod misc;
pub(crate) mod number_format;
mod parts;
#[cfg(test)]
mod reuse_tests;
#[cfg(test)]
mod rope_tests;
#[cfg(test)]
mod slots_tests;
mod tables;

use alloc::rc::Rc;
use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::platform::math;
use crate::builtins::meta::{
    MethodImpl, MethodSpec, define_method_native, install_magic_getters, install_methods, set_flags,
};
use crate::builtins::object::{add_method, define_data, own_entry};
use crate::builtins::symbol::SYMBOL_TO_STRING_TAG;
#[rustfmt::skip] use crate::builtins::{FALSE, R, TRUE, arg, err, fresh_object, make_array_owned, sval, to_bool, to_num, to_text, with_roots};
use crate::error::ErrorKind;
#[rustfmt::skip] use crate::heap::{FLAG_CTOR, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::small_map::SmallSet;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;
pub(super) const BRAND_SLOT: &str = "\0ksIntlBrand";
pub(super) const STATE_SLOT: &str = "\0ksIntlState";
pub(super) const BOUND_SLOT: &str = "\0ksIntlBound";
const BOXED_SYMBOL_SLOT: &str = "\0ksIntlBoxedSymbol";
pub(super) const INPUT_SLOT: &str = "\0ksIntlInput";
pub(super) const BRAND_LOCALE: i32 = 1;
pub(super) const BRAND_NUMBER_FORMAT: i32 = 2;
pub(super) const BRAND_DATE_TIME_FORMAT: i32 = 3;
pub(super) const BRAND_COLLATOR: i32 = 4;
pub(super) const BRAND_PLURAL_RULES: i32 = 5;
pub(super) const BRAND_LIST_FORMAT: i32 = 6;
pub(super) const BRAND_RELATIVE_TIME_FORMAT: i32 = 7;
pub(super) const BRAND_SEGMENTER: i32 = 8;
pub(super) const BRAND_DISPLAY_NAMES: i32 = 9;
pub(super) const BRAND_DURATION_FORMAT: i32 = 10;
pub(super) type Host<'a> = &'a mut dyn HostHooks<Vm>;

/// Returns the hidden-slot atom for a slot name, invisible to property reflection.
fn slot_atom(vm: &mut Vm, slot: &str) -> Atom {
    let raw = vm.atoms.intern(slot);
    Atom::from_symbol(SymbolId(raw.0 | PRIVATE_SYMBOL_BIT))
}
/// Returns the hidden-slot atom when it was interned, without inserting it.
fn known_slot_atom(vm: &Vm, slot: &str) -> Option<Atom> {
    let raw = vm.atoms.lookup(slot)?;
    Some(Atom::from_symbol(SymbolId(raw.0 | PRIVATE_SYMBOL_BIT)))
}
pub(super) fn define_hidden(vm: &mut Vm, id: ObjectId, slot: &str, value: Value) -> R<()> {
    let atom = slot_atom(vm, slot);
    define_data(vm, id, atom, value, PropertyFlags::NONE)?;
    Ok(())
}
pub(super) fn hidden_value(vm: &Vm, id: ObjectId, slot: &str) -> Option<Value> {
    let atom = known_slot_atom(vm, slot)?;
    own_entry(vm, id, atom).map(|entry| entry.value)
}
#[rustfmt::skip] pub(super) fn object_proto(vm: &Vm) -> Option<ObjectId> { vm.intrinsics.object_proto }
#[rustfmt::skip] pub(super) fn new_object(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId { fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, proto) }
#[rustfmt::skip] pub(super) fn get_prop(vm: &mut Vm, host: Host<'_>, target: Value, name: &str) -> R<Value> { let atom = vm.atoms.intern(name); get_property(vm, host, target, atom) }
#[rustfmt::skip] pub(super) fn is_construct_call(vm: &Vm, this: Value, func: NativeFnPtr) -> bool {
    let Some(id) = this.as_object() else { return false };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn { return false }
    vm.natives.get(header.aux_u32 as usize).is_some_and(|native| core::ptr::fn_addr_eq(native.func, func))
}
#[rustfmt::skip] pub(super) fn get_global_value(vm: &mut Vm, name: &str) -> Option<Value> {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).filter(|binding| binding.defined).map(|binding| binding.value)
}
#[rustfmt::skip] pub(super) fn default_proto(vm: &mut Vm, host: Host<'_>, ctor: &str) -> R<ObjectId> {
    let hidden = match ctor { "NumberFormat" => Some("__ks_intl_number_format"), "DateTimeFormat" => Some("__ks_intl_date_time_format"), _ => None };
    let ctor_value = match hidden.and_then(|name| intrinsic_intl_ctor(vm, name)) {
        Some(value) => value,
        None => {
            let intl = get_global_value(vm, "Intl").ok_or_else(|| err(ErrorKind::Error, "Intl missing"))?;
            get_prop(vm, host, intl, ctor)?
        }
    };
    let proto = get_prop(vm, host, ctor_value, "prototype")?;
    proto.as_object().ok_or_else(|| err(ErrorKind::TypeError, "prototype missing"))
}
#[rustfmt::skip] pub(super) fn proto_for_call(vm: &mut Vm, host: Host<'_>, this: Value, func: NativeFnPtr, ctor: &str) -> R<ObjectId> {
    if is_construct_call(vm, this, func) {
        let proto = get_prop(vm, host, this, "prototype")?;
        if let Some(id) = proto.as_object() { return Ok(id) }
    }
    default_proto(vm, host, ctor)
}
#[rustfmt::skip] pub(super) enum Receiver { New(ObjectId), Existing(Value), Legacy { target: Value, proto: ObjectId } }
#[rustfmt::skip] fn inherits_proto(vm: &Vm, mut id: ObjectId, target: ObjectId) -> bool {
    for _ in 0..64 {
        if id == target { return true }
        let Some(proto) = vm.heap.header(id).proto else { return false };
        id = proto;
    }
    false
}
#[rustfmt::skip] pub(super) fn receiver_for_call(vm: &mut Vm, host: Host<'_>, this: Value, func: NativeFnPtr, ctor: &str, legacy: bool) -> R<Receiver> {
    if is_construct_call(vm, this, func) { return Ok(Receiver::New(proto_for_call(vm, host, this, func, ctor)?)) }
    let proto = default_proto(vm, host, ctor)?;
    if let Some(id) = this.as_object() {
        let in_construct = vm.frames.last().is_some_and(|frame| frame.has_flag(crate::vm::FRAME_IS_CONSTRUCT));
        if in_construct && hidden_value(vm, id, BRAND_SLOT).is_none() && inherits_proto(vm, id, proto) {
            return Ok(Receiver::Existing(this))
        }
        if legacy && inherits_proto(vm, id, proto) { return Ok(Receiver::Legacy { target: this, proto }) }
    }
    if legacy { return Ok(Receiver::New(proto)) }
    Err(err(ErrorKind::TypeError, "constructor requires new"))
}
#[rustfmt::skip] pub(super) fn with_proto<T>(vm: &mut Vm, host: Host<'_>, this: Value, func: NativeFnPtr, ctor: &str, body: impl FnOnce(&mut Vm, Host<'_>, ObjectId) -> R<T>) -> R<T> {
    with_roots(vm, |vm| {
        let proto = proto_for_call(vm, &mut *host, this, func, ctor)?;
        vm.root_temp(Value::from_object(proto));
        body(vm, host, proto)
    })
}
/// Runs a constructor body with the receiver's prototype or target rooted, so page code it
/// runs cannot free the object the instance is built on.
#[rustfmt::skip] pub(super) fn with_receiver<T>(vm: &mut Vm, host: Host<'_>, this: Value, func: NativeFnPtr, ctor: &str, legacy: bool, body: impl FnOnce(&mut Vm, Host<'_>, Receiver) -> R<T>) -> R<T> {
    with_roots(vm, |vm| {
        let receiver = receiver_for_call(vm, &mut *host, this, func, ctor, legacy)?;
        match &receiver {
            Receiver::New(proto) => vm.root_temp(Value::from_object(*proto)),
            Receiver::Existing(value) => vm.root_temp(*value),
            Receiver::Legacy { target, proto } => { vm.root_temp(*target); vm.root_temp(Value::from_object(*proto)); }
        }
        body(vm, host, receiver)
    })
}
#[rustfmt::skip] fn init_intl_instance(vm: &mut Vm, value: Value, brand: i32, state: &str) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let id = value.as_object().ok_or_else(|| err(ErrorKind::TypeError, "invalid receiver"))?;
        define_hidden(vm, id, BRAND_SLOT, Value::from_i32(brand))?;
        let state_value = sval(vm, state); vm.root_temp(state_value);
        define_hidden(vm, id, STATE_SLOT, state_value)?; Ok(value)
    })
}
#[rustfmt::skip] const FALLBACK_SYMBOL_KEY: &str = "\u{0}ks_intl_fallback_symbol";
#[rustfmt::skip] fn ensure_fallback_symbol(vm: &mut Vm) -> R<SymbolId> {
    let atom = vm.atoms.intern(FALLBACK_SYMBOL_KEY);
    if let Some(symbol) = vm.hidden_global(atom).and_then(Value::as_symbol) { return Ok(symbol) }
    let description = sval(vm, "IntlLegacyConstructedSymbol"); vm.root_temp(description);
    let string_id = description.as_string().ok_or_else(|| err(ErrorKind::InternalError, "missing symbol description"))?;
    let symbol = vm.heap.alloc_symbol(Some(string_id), false);
    vm.declare_hidden(atom, Value::from_symbol(symbol)); Ok(symbol)
}
#[rustfmt::skip] fn legacy_fallback_symbol(vm: &Vm) -> Option<SymbolId> {
    let atom = vm.atoms.lookup(FALLBACK_SYMBOL_KEY)?;
    vm.hidden_global(atom).and_then(Value::as_symbol)
}
#[rustfmt::skip] pub(super) fn finish_instance(vm: &mut Vm, receiver: Receiver, brand: i32, state: &str) -> R<Value> {
    match receiver {
        Receiver::New(proto) => alloc_intl_instance(vm, proto, brand, state),
        Receiver::Existing(value) => init_intl_instance(vm, value, brand, state),
        Receiver::Legacy { target, proto } => with_roots(vm, |vm| {
            let internal = alloc_intl_instance(vm, proto, brand, state)?; vm.root_temp(internal);
            vm.root_temp(target);
            let target_id = target.as_object().ok_or_else(|| err(ErrorKind::TypeError, "invalid receiver"))?;
            let symbol = ensure_fallback_symbol(vm)?;
            define_data(vm, target_id, Atom::from_symbol(symbol), internal, PropertyFlags::NONE)?;
            Ok(target)
        }),
    }
}
#[rustfmt::skip] pub(super) fn alloc_intl_instance(vm: &mut Vm, proto: ObjectId, brand: i32, state: &str) -> R<Value> {
    with_roots(vm, |vm| {
        let id = new_object(vm, Some(proto)); let value = Value::from_object(id); vm.root_temp(value);
        define_hidden(vm, id, BRAND_SLOT, Value::from_i32(brand))?;
        let state_value = sval(vm, state); vm.root_temp(state_value);
        define_hidden(vm, id, STATE_SLOT, state_value)?; Ok(value)
    })
}
#[rustfmt::skip] pub(super) fn brand_state(vm: &mut Vm, host: Host<'_>, this: Value, brand: i32) -> R<(ObjectId, String)> {
    let (id, state) = formatter::branded(vm, host, this, brand)?;
    Ok((id, vm.heap.strings.to_rust_string_lossy(state)))
}
#[rustfmt::skip] pub(super) fn make_native(vm: &mut Vm, func: NativeFnPtr, name: &str, length: u32) -> Value {
    let atom = vm.atoms.intern(name);
    define_method_native(vm, atom, name, MethodImpl::Direct(func), length).map_or(Value::UNDEFINED, Value::from_object)
}
/// Returns the one function object for `func` that all instances share.
pub(super) fn shared_native(vm: &mut Vm, func: NativeFnPtr, name: &str, length: u32) -> Value {
    let known = vm
        .shared_natives
        .iter()
        .find(|(known, _)| core::ptr::fn_addr_eq(*known, func));
    if let Some(&(_, value)) = known {
        return value;
    }
    let value = make_native(vm, func, name, length);
    vm.shared_natives.push((func, value));
    value
}

/// Returns the function that a getter like `format` keeps for its object, bound to that object.
pub(super) fn make_bound_function(
    vm: &mut Vm,
    id: ObjectId,
    func: NativeFnPtr,
    length: u32,
) -> R<Value> {
    if let Some(value) = hidden_value(vm, id, BOUND_SLOT)
        && value.is_object()
    {
        return Ok(value);
    }
    let target = shared_native(vm, func, "", 0);
    let bound = crate::builtins::function::bind_native(vm, target, Value::from_object(id), length)?;
    with_roots(vm, |vm| {
        vm.root_temp(bound);
        define_hidden(vm, id, BOUND_SLOT, bound)
    })?;
    Ok(bound)
}
#[rustfmt::skip] pub(super) fn add_to_intl(vm: &mut Vm, intl: Value, name: &str, value: Value) { let atom = vm.atoms.intern(name); if let Some(id) = intl.as_object() { let _ = define_data(vm, id, atom, value, PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE)); } }
#[rustfmt::skip] pub(super) fn install_constructor(vm: &mut Vm, intl: Value, name: &str, func: NativeFnPtr, proto: ObjectId, length: u32) -> Value {
    let native = make_native(vm, func, name, length);
    if let Some(id) = native.as_object() {
        let atom = crate::atom::Atom::PROTOTYPE;
        let _ = define_data(vm, id, atom, Value::from_object(proto), PropertyFlags::NONE);
        set_flags(vm, native, FLAG_CTOR);
    }
    add_to_intl(vm, intl, name, native); native
}
#[rustfmt::skip] pub(super) fn define_proto_constructor(vm: &mut Vm, proto: ObjectId, ctor: Value) { let atom = crate::atom::Atom::CONSTRUCTOR; let _ = define_data(vm, proto, atom, ctor, PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE)); }
#[rustfmt::skip] pub(super) fn define_to_string_tag(vm: &mut Vm, proto: ObjectId, tag: &str) { let value = sval(vm, tag); let _ = define_data(vm, proto, Atom::from_symbol(SYMBOL_TO_STRING_TAG), value, PropertyFlags::CONFIGURABLE); }
#[rustfmt::skip] pub(super) fn set_data_prop(vm: &mut Vm, target: Value, name: &str, value: Value) -> R<()> { let atom = vm.atoms.intern(name); if let Some(id) = target.as_object() { define_data(vm, id, atom, value, PropertyFlags::DEFAULT)?; } Ok(()) }

/// Creates the prototype and constructor of an `Intl` class.
#[inline(never)]
#[optimize(size)]
pub(super) fn install_intl_proto_ctor(
    vm: &mut Vm,
    intl: Value,
    name: &str,
    func: NativeFnPtr,
    length: u32,
) -> (ObjectId, Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, name, func, proto, length);
    define_proto_constructor(vm, proto, ctor);
    (proto, ctor)
}

/// Creates an `Intl` class, adds prototype members, then its static `supportedLocalesOf`
/// and `@@toStringTag`.
#[inline(never)]
#[optimize(size)]
pub(super) fn install_intl_class(
    vm: &mut Vm,
    intl: Value,
    name: &str,
    func: NativeFnPtr,
    length: u32,
    members: impl FnOnce(&mut Vm, Value),
) -> ObjectId {
    let (proto, ctor) = install_intl_proto_ctor(vm, intl, name, func, length);
    members(vm, Value::from_object(proto));
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of, 1);
    define_to_string_tag(vm, proto, &format!("Intl.{name}"));
    proto
}

pub(super) fn supported_locales_of(
    vm: &mut Vm,
    host: Host<'_>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let requested = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    formatter::locale_matcher(vm, host, options)?;
    let supported: Vec<String> = requested
        .into_iter()
        .filter(|tag| tag.split('-').next() != Some("zxx"))
        .collect();
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(supported.len());
        for tag in supported {
            let value = sval(vm, &tag);
            vm.root_temp(value);
            values.push(value);
        }
        make_array_owned(vm, values)
    })
}

/// Returns a field of a formatter state, or the default when it is missing.
pub(super) fn field<'a>(fields: &'a [String], index: usize, default: &'a str) -> &'a str {
    fields.get(index).map(String::as_str).unwrap_or(default)
}

/// One member of the object that `resolvedOptions` returns, in property insertion order.
pub(super) enum Field {
    Text(&'static str, usize, &'static str),
    Flag(&'static str, usize),
}

/// Builds the object that `resolvedOptions` returns, in property insertion order.
pub(super) struct ResolvedOptions {
    object: Value,
}

impl ResolvedOptions {
    pub(super) fn new(vm: &mut Vm) -> Self {
        let id = new_object(vm, object_proto(vm));
        let object = Value::from_object(id);
        vm.root_temp(object);
        Self { object }
    }
    pub(super) fn text(&self, vm: &mut Vm, name: &str, text: &str) -> R<()> {
        let value = sval(vm, text);
        vm.root_temp(value);
        set_data_prop(vm, self.object, name, value)
    }
    pub(super) fn text_nonempty(&self, vm: &mut Vm, name: &str, text: &str) -> R<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.text(vm, name, text)
    }
    #[optimize(size)]
    pub(super) fn text_or(
        &self,
        vm: &mut Vm,
        name: &str,
        fields: &[String],
        index: usize,
        default: &str,
    ) -> R<()> {
        self.text(vm, name, field(fields, index, default))
    }
    /// Writes the state fields a table lists, in its order.
    pub(super) fn fields(&self, vm: &mut Vm, state: &[String], spec: &[Field]) -> R<()> {
        for item in spec {
            match item {
                Field::Text(name, index, default) => {
                    self.text(vm, name, field(state, *index, default))?;
                }
                Field::Flag(name, index) => {
                    self.boolean(vm, name, field(state, *index, "") == "true")?;
                }
            }
        }
        Ok(())
    }
    pub(super) fn value(&self, vm: &mut Vm, name: &str, value: Value) -> R<()> {
        set_data_prop(vm, self.object, name, value)
    }
    pub(super) fn number(&self, vm: &mut Vm, name: &str, number: u32) -> R<()> {
        self.value(vm, name, Value::from_i32(number as i32))
    }
    pub(super) fn boolean(&self, vm: &mut Vm, name: &str, flag: bool) -> R<()> {
        self.value(vm, name, if flag { TRUE } else { FALSE })
    }
    pub(super) fn finish(self) -> Value {
        self.object
    }
}
#[rustfmt::skip] pub(super) fn to_object(vm: &mut Vm, value: Value) -> R<Value> {
    if value.is_object() { return Ok(value) }
    if value.is_nullish() { return Err(err(ErrorKind::TypeError, "cannot convert undefined or null to object")) }
    let proto = if value.is_number() { vm.intrinsics.number_proto } else if value.is_string() { vm.intrinsics.string_proto } else if value.is_bool() { vm.intrinsics.boolean_proto } else { vm.intrinsics.object_proto };
    with_roots(vm, |vm| Ok(Value::from_object(new_object(vm, proto))))
}
#[rustfmt::skip] fn boxed_symbol_value_of(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else { return Err(err(ErrorKind::TypeError, "Symbol method called on non-symbol")) };
    hidden_value(vm, id, BOXED_SYMBOL_SLOT).ok_or_else(|| err(ErrorKind::TypeError, "Symbol method called on non-symbol"))
}
#[rustfmt::skip] fn box_symbol(vm: &mut Vm, host: Host<'_>, symbol: SymbolId) -> R<Value> {
    with_roots(vm, |vm| {
        let ctor = get_global_value(vm, "Symbol").ok_or_else(|| err(ErrorKind::Error, "Symbol missing"))?;
        let proto = get_prop(vm, host, ctor, "prototype")?.as_object();
        let id = new_object(vm, proto); let value = Value::from_object(id); vm.root_temp(value);
        define_hidden(vm, id, BOXED_SYMBOL_SLOT, Value::from_symbol(symbol))?;
        let method = shared_native(vm, boxed_symbol_value_of, "valueOf", 0);
        let atom = vm.atoms.intern("valueOf");
        define_data(vm, id, atom, method, PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE))?;
        Ok(value)
    })
}
#[rustfmt::skip] pub(super) fn options_object(vm: &mut Vm, value: Value) -> R<Option<Value>> { if value.is_undefined() { Ok(None) } else { Ok(Some(to_object(vm, value)?)) } }
#[rustfmt::skip] pub(super) fn options_object_strict(_vm: &mut Vm, value: Value) -> R<Option<Value>> {
    if value.is_undefined() { return Ok(None) }
    if value.is_object() { return Ok(Some(value)) }
    Err(err(ErrorKind::TypeError, "options must be an object"))
}
#[rustfmt::skip] pub(super) fn option_get(vm: &mut Vm, host: Host<'_>, options: Option<Value>, name: &str) -> R<Value> { let Some(options) = options else { return Ok(Value::UNDEFINED) }; get_prop(vm, host, options, name) }
#[rustfmt::skip] pub(super) fn get_option_string(vm: &mut Vm, host: Host<'_>, options: Option<Value>, name: &str) -> R<Option<String>> { let value = option_get(vm, host, options, name)?; if value.is_undefined() { Ok(None) } else { to_text(vm, host, value).map(Some) } }
#[rustfmt::skip] pub(super) fn get_option_enum(vm: &mut Vm, host: Host<'_>, options: Option<Value>, name: &str, allowed: &[&'static str]) -> R<Option<String>> {
    Ok(formatter::choice(vm, host, options, name, allowed)?.map(str::to_owned))
}
#[rustfmt::skip] pub(super) fn get_option_bool(vm: &mut Vm, host: Host<'_>, options: Option<Value>, name: &str) -> R<Option<bool>> { let value = option_get(vm, host, options, name)?; if value.is_undefined() { Ok(None) } else { Ok(Some(to_bool(vm, value))) } }
#[rustfmt::skip] pub(super) fn get_option_number(vm: &mut Vm, host: Host<'_>, options: Option<Value>, name: &str, min: f64, max: f64) -> R<Option<f64>> {
    let value = option_get(vm, host, options, name)?; if value.is_undefined() { return Ok(None) }
    let number = to_num(vm, host, value)?;
    if number.is_nan() || number < min || number > max { Err(err(ErrorKind::RangeError, "value is out of range for the given option")) } else { Ok(Some(math::floor(number))) }
}
#[rustfmt::skip] pub(super) fn to_length_u32(vm: &mut Vm, host: Host<'_>, value: Value) -> R<u32> {
    if let Some(int) = value.as_i32() { return Ok(int.max(0) as u32) }
    let number = to_num(vm, host, value)?;
    if number.is_nan() || number <= 0.0 { Ok(0) } else if number.is_infinite() || number >= f64::from(u32::MAX) { Ok(u32::MAX) } else { Ok(math::trunc(number) as u32) }
}
pub(super) fn join_fields<T: AsRef<str>>(fields: &[T]) -> String {
    let texts: Vec<&str> = fields.iter().map(AsRef::as_ref).collect();
    texts.join("\u{1f}")
}
#[rustfmt::skip] pub(super) fn split_fields(text: &str) -> Vec<String> { if text.is_empty() { Vec::new() } else { text.split('\u{1f}').map(str::to_owned).collect() } }

/// Whether `value` is a Unicode type value such as `gregory` or `latn`.
pub(super) fn valid_type_value(value: &str) -> bool {
    !value.is_empty()
        && value.split('-').all(|part| {
            (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

/// Reads a type-value option such as `calendar`, lowercased and checked.
pub(super) fn type_value_option(
    vm: &mut Vm,
    host: Host<'_>,
    options: Option<Value>,
    name: &str,
) -> R<Option<String>> {
    let Some(value) = get_option_string(vm, host, options, name)? else {
        return Ok(None);
    };
    let lower = value.to_ascii_lowercase();
    if !valid_type_value(&lower) {
        return Err(err(ErrorKind::RangeError, &format!("invalid {name}")));
    }
    Ok(Some(lower))
}

/// The locale a constructor starts from: the first requested one, or the default.
pub(super) fn requested_locale(locales: &[String]) -> String {
    locales
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned())
}

/// The canonical parts of `requested_locale`.
pub(super) fn requested_parts(locales: &[String]) -> Rc<LocaleId> {
    canonicalize_tag(&requested_locale(locales)).unwrap_or_default()
}

/// The numbering system of a locale keyword and an option, and whether the keyword is kept.
pub(super) fn numbering_system_name(
    locale_nu: Option<String>,
    option: Option<String>,
) -> (String, bool) {
    if let Some(option) = option
        && tables::lists(NUMBERING_SYSTEMS, &option)
    {
        let keep = locale_nu.as_deref() == Some(option.as_str());
        return (option, keep);
    }
    if let Some(ext) = locale_nu
        && tables::lists(NUMBERING_SYSTEMS, &ext)
    {
        return (ext, true);
    }
    ("latn".to_owned(), false)
}

/// The resolved locale with the `nu` keyword that does not match the chosen system removed.
pub(super) fn resolved_locale_with_numbering(parsed: &LocaleId, numbering_system: &str) -> String {
    let mut locale = resolved_locale_id(parsed);
    if parsed.keyword("nu").is_some() && parsed.keyword("nu").as_deref() != Some(numbering_system) {
        locale.remove_keyword("nu");
    }
    locale.to_string()
}

/// The resolved locale with only the `nu` keyword that the chosen system keeps.
pub(super) fn resolved_numbering_locale(parsed: &LocaleId, numbering_system: &str) -> String {
    let mut locale = resolved_locale_id(parsed);
    locale.keywords.retain(|(key, _)| key == "nu");
    if locale
        .keyword("nu")
        .is_some_and(|nu| !tables::lists(NUMBERING_SYSTEMS, &nu) || nu != numbering_system)
    {
        locale.remove_keyword("nu");
    }
    locale.to_string()
}

// Locale identifiers and BCP-47 canonicalization.

#[derive(Clone, Debug, Default)]
#[rustfmt::skip] pub(super) struct LocaleId { pub language: String, pub script: Option<String>, pub region: Option<String>, pub variants: Vec<String>, pub attrs: Vec<String>, pub keywords: Vec<(String, String)>, pub transformed: Option<String>, pub others: Vec<String>, pub private_use: Vec<String> }

const LANGUAGE_ALIASES: &str = "aam=aas aar=aa abk=ab adp=dz afr=af aju=jrb aka=ak alb=sq als=sq amh=am ara=ar arb=ar arg=an arm=hy asd=snz asm=as aue=ktz ava=av ave=ae aym=ay ayr=ay ayx=nun aze=az azj=az bak=ba bam=bm baq=eu bcc=bal bcl=bik bel=be ben=bn bgm=bcg bh=bho bih=bho bis=bi bjd=drl bod=bo bos=bs bre=br bul=bg bur=my bxk=luy bxr=bua cat=ca ccq=rki ces=cs cha=ch che=ce chi=zh chu=cu chv=cv cjr=mom cka=cmr cld=syr cmk=xch cmn=zh cor=kw cos=co coy=pij cqu=quh cre=cr cwd=cr cym=cy cze=cs dan=da deu=de dgo=doi dhd=mwr dik=din diq=zza dit=dif div=dv drh=mn dut=nl dzo=dz ekk=et ell=el emk=man eng=en epo=eo esk=ik est=et eus=eu ewe=ee fao=fo fas=fa fat=ak fij=fj fin=fi fra=fr fre=fr fry=fy fuc=ff ful=ff gav=dev gaz=om gbo=grb geo=ka ger=de gfx=vaj ggn=gvr gla=gd gle=ga glg=gl glv=gv gno=gon gre=el grn=gn gti=nyc gug=gn guj=gu guv=duz gya=gba hat=ht hau=ha hdn=hai hea=hmn heb=he her=hz him=srx hin=hi hmo=ho hrr=jal hrv=hr hun=hu hye=hy ibi=opa ibo=ig ice=is ido=io iii=ii ike=iu iku=iu ile=ie ilw=gal in=id ina=ia ind=id ipk=ik isl=is ita=it iw=he jav=jv jeg=oyb ji=yi jpn=ja jw=jv kal=kl kan=kn kas=ks kat=ka kau=kr kaz=kk kgc=tdf kgh=kml khk=mn khm=km kik=ki kin=rw kir=ky kmr=ku knc=kr kng=kg knn=kok koj=kwv kom=kv kon=kg kor=ko kpv=kv krm=bmf ktr=dtp kua=kj kur=ku kvs=gdj kwq=yam kxe=tvd kzj=dtp kzt=dtp lao=lo lat=la lav=lv lbk=bnc lii=raq lim=li lin=ln lit=lt llo=ngt lmm=rmx ltz=lb lub=lu lug=lg lvs=lv mac=mk mah=mh mal=ml mao=mi mar=mr may=ms meg=cir mhr=chm mkd=mk mlg=mg mlt=mt mnk=man mo=ro mol=ro mon=mn mri=mi msa=ms mst=mry mup=raj mwj=vaj mya=my myd=aog myt=mry nad=xny nau=na nav=nv nbl=nr ncp=kdz nde=nd ndo=ng nep=ne nld=nl nno=nn nns=nbr nnx=ngv no=nb nob=nb nor=nb npi=ne nts=pij nya=ny oci=oc ojg=oj oji=oj ori=or orm=om ory=or oss=os oun=vaj pan=pa pbu=ps pcr=adx per=fa pes=fa pli=pi plt=mg pmc=huw pmu=phr pnb=lah pol=pl por=pt ppa=bfy ppr=lcq pry=prt pus=ps puz=pub que=qu quz=qu rmy=rom roh=rm ron=ro rum=ro run=rn rus=ru sag=sg san=sa sca=hle scc=sr scr=hr sin=si skk=oyb slk=sk slo=sk slv=sl sme=se smo=sm sna=sn snd=sd som=so sot=st spa=es spy=kln sqi=sq src=sc srd=sc srp=sr ssw=ss sun=su swa=sw swe=sv swh=sw tah=ty tam=ta tat=tt tdu=dtp tel=te tgk=tg tgl=fil tha=th thc=tpo thx=oyb tib=bo tie=ras tir=ti tkk=twm tl=fil tlw=weo tmp=tyj tne=kak ton=to tsf=taj tsn=tn tso=ts ttq=tmh tuk=tk tur=tr tw=ak twi=ak uig=ug ukr=uk umu=del uok=ema urd=ur uzb=uz uzn=uz ven=ve vie=vi vol=vo wel=cy wln=wa wol=wo xba=cax xho=xh xia=acn xkh=waw xpe=kpe xsj=suj xsl=den ybd=rki ydd=yi yid=yi yma=lrr ymt=mtm yor=yo yos=zom yuu=yug zai=zap zha=za zho=zh zsm=ms zul=zu zyb=za";
const REGION_ALIASES: &str = "004=AF 008=AL 010=AQ 012=DZ 016=AS 020=AD 024=AO 028=AG 031=AZ 032=AR 036=AU 040=AT 044=BS 048=BH 050=BD 051=AM 052=BB 056=BE 060=BM 062=034 064=BT 068=BO 070=BA 072=BW 074=BV 076=BR 084=BZ 086=IO 090=SB 092=VG 096=BN 100=BG 104=MM 108=BI 112=BY 116=KH 120=CM 124=CA 132=CV 136=KY 140=CF 144=LK 148=TD 152=CL 156=CN 158=TW 162=CX 166=CC 170=CO 174=KM 175=YT 178=CG 180=CD 184=CK 188=CR 191=HR 192=CU 196=CY 203=CZ 204=BJ 208=DK 212=DM 214=DO 218=EC 222=SV 226=GQ 230=ET 231=ET 232=ER 233=EE 234=FO 238=FK 239=GS 242=FJ 246=FI 248=AX 249=FR 250=FR 254=GF 258=PF 260=TF 262=DJ 266=GA 268=GE 270=GM 275=PS 276=DE 278=DE 280=DE 288=GH 292=GI 296=KI 300=GR 304=GL 308=GD 312=GP 316=GU 320=GT 324=GN 328=GY 332=HT 334=HM 336=VA 340=HN 344=HK 348=HU 352=IS 356=IN 360=ID 364=IR 368=IQ 372=IE 376=IL 380=IT 384=CI 388=JM 392=JP 398=KZ 400=JO 404=KE 408=KP 410=KR 414=KW 417=KG 418=LA 422=LB 426=LS 428=LV 430=LR 434=LY 438=LI 440=LT 442=LU 446=MO 450=MG 454=MW 458=MY 462=MV 466=ML 470=MT 474=MQ 478=MR 480=MU 484=MX 492=MC 496=MN 498=MD 499=ME 500=MS 504=MA 508=MZ 512=OM 516=NA 520=NR 524=NP 528=NL 531=CW 533=AW 534=SX 535=BQ 540=NC 548=VU 554=NZ 558=NI 562=NE 566=NG 570=NU 574=NF 578=NO 580=MP 581=UM 583=FM 584=MH 585=PW 586=PK 591=PA 598=PG 600=PY 604=PE 608=PH 612=PN 616=PL 620=PT 624=GW 626=TL 630=PR 634=QA 638=RE 642=RO 643=RU 646=RW 652=BL 654=SH 659=KN 660=AI 662=LC 663=MF 666=PM 670=VC 674=SM 678=ST 682=SA 686=SN 688=RS 690=SC 694=SL 702=SG 703=SK 704=VN 705=SI 706=SO 710=ZA 716=ZW 720=YE 724=ES 728=SS 729=SD 732=EH 736=SD 740=SR 744=SJ 748=SZ 752=SE 756=CH 760=SY 762=TJ 764=TH 768=TG 772=TK 776=TO 780=TT 784=AE 788=TN 792=TR 795=TM 796=TC 798=TV 800=UG 804=UA 807=MK 818=EG 826=GB 830=JE 831=GG 832=JE 833=IM 834=TZ 840=US 850=VI 854=BF 858=UY 860=UZ 862=VE 876=WF 882=WS 886=YE 887=YE 891=RS 894=ZM 958=AA 959=QM 960=QN 962=QP 963=QQ 964=QR 965=QS 966=QT 967=EU 968=QV 969=QW 970=QX 971=QY 972=QZ 973=XA 974=XB 975=XC 976=XD 977=XE 978=XF 979=XG 980=XH 981=XI 982=XJ 983=XK 984=XL 985=XM 986=XN 987=XO 988=XP 989=XQ 990=XR 991=XS 992=XT 993=XU 994=XV 995=XW 996=XX 997=XY 998=XZ 999=ZZ BU=MM CS=RS CT=KI DD=DE DY=BJ FQ=AQ FX=FR HV=BF JT=UM MI=UM NH=VU NQ=AQ PU=UM PZ=PA QU=EU RH=ZW TP=TL UK=GB VD=VN WK=UM YD=YE YU=RS ZR=CD";
const CALENDARS: &str = "buddhist chinese coptic dangi ethioaa ethiopic gregory hebrew indian islamic-civil islamic-tbla islamic-umalqura iso8601 japanese persian roc";
const COLLATIONS: &str = "big5han compat dict direct ducet emoji eor gb2312 phonebk phonetic pinyin reformed searchjl stroke trad unihan zhuyin";
const UNITS: &str = "acre bit byte celsius centimeter day degree fahrenheit fluid-ounce foot gallon gigabit gigabyte gram hectare hour inch kilobit kilobyte kilogram kilometer liter megabit megabyte meter microsecond mile mile-scandinavian milliliter millimeter millisecond minute month nanosecond ounce percent petabyte pound second stone terabit terabyte week yard year";
const NUMBERING_SYSTEMS: &str = "adlm ahom arab arabext armn armnlow bali beng bhks brah cakm cham cyrl deva diak ethi fullwide gara geor gong gonm grek greklow gujr gukh guru hanidays hanidec hans hansfin hant hantfin hebr hmng hmnp java jpan jpanfin jpanyear kali kawi khmr knda krai lana lanatham laoo latn lepc limb mathbold mathdbl mathmono mathsanb mathsans mlym modi mong mroo mtei mymr mymrepka mymrpao mymrshan mymrtlng nagm newa nkoo olck onao orya osma outlined rohg roman romanlow saur segment shrd sind sinh sora sund sunu takr talu taml tamldec telu thai tibt tirh tnsa tols vaii wara wcho";
pub(super) const CURRENCIES: &str = "AUD BRL CAD CHF CNY CZK DKK EUR GBP HKD INR JPY KRW MXN NOK NZD PLN SEK SGD THB TRY USD XTS ZAR";
const TIME_ZONES: &str = "Africa/Cairo Africa/Johannesburg Africa/Lagos Africa/Nairobi America/Chicago America/Denver America/Los_Angeles America/Mexico_City America/New_York America/Sao_Paulo America/Toronto Asia/Bangkok Asia/Dubai Asia/Hong_Kong Asia/Jakarta Asia/Kolkata Asia/Manila Asia/Seoul Asia/Shanghai Asia/Singapore Asia/Taipei Asia/Tokyo Australia/Melbourne Australia/Sydney Etc/GMT+1 Etc/GMT+10 Etc/GMT+11 Etc/GMT+12 Etc/GMT+2 Etc/GMT+3 Etc/GMT+4 Etc/GMT+5 Etc/GMT+6 Etc/GMT+7 Etc/GMT+8 Etc/GMT+9 Etc/GMT-1 Etc/GMT-10 Etc/GMT-11 Etc/GMT-12 Etc/GMT-13 Etc/GMT-14 Etc/GMT-2 Etc/GMT-3 Etc/GMT-4 Etc/GMT-5 Etc/GMT-6 Etc/GMT-7 Etc/GMT-8 Etc/GMT-9 Europe/Amsterdam Europe/Berlin Europe/Brussels Europe/Dublin Europe/Lisbon Europe/London Europe/Madrid Europe/Moscow Europe/Paris Europe/Rome Europe/Stockholm Europe/Vienna Europe/Warsaw Europe/Zurich Pacific/Auckland Pacific/Honolulu UTC";

#[rustfmt::skip] pub(super) fn sorted_list(text: &'static str) -> Vec<&'static str> { let mut values: Vec<&'static str> = text.split_ascii_whitespace().collect(); crate::cold_sort::cold_sort_strs(&mut values); values }
#[rustfmt::skip] fn complete_tag_mapping(tag: &str) -> Option<&'static str> { match tag { "art-lojban" => Some("jbo"), "cel-gaulish" => Some("xtg"), "zh-guoyu" => Some("zh"), "zh-hakka" => Some("hak"), "zh-xiang" => Some("hsn"), "sgn-gr" => Some("gss"), _ => None } }
#[rustfmt::skip] fn complex_region(region: &str, language: &str, script: Option<&str>) -> Option<String> {
    let key = match script { Some(script) => format!("{language}-{script}"), None => language.to_owned() };
    let fixed = |value: &'static str| Some(value.to_owned());
    match region {
        "172" | "810" | "SU" => {
            if region == "172" && matches!(key.as_str(), "et" | "lt" | "sgs" | "ltg" | "lv" | "vro") { return fixed("RU") }
            let mapped = match key.as_str() {
                "ab" | "xmf" | "ka" | "ku-Yezi" | "os" | "und-Geor" | "und-Yezi" => "GE",
                "az" | "tkr" | "tly" | "ttt" => "AZ",
                "be" | "crh" | "got" | "ji" | "rue" | "uk" | "und-Goth" => "UA",
                "et" | "vro" => "EE", "gag" => "MD", "hy" => "AM",
                "kaa" | "kk" | "ug-Cyrl" | "uz" | "xco" | "sog" => "UZ",
                "ky" => "KG", "lt" | "sgs" | "ltg" | "lv" => "LT", "tg" => "TJ", "tk" => "TM",
                "und-Armn" => "AM", "und-Chrs" | "und-Sogd" | "und-Sogo" => "UZ", _ => "RU",
            };
            fixed(mapped)
        }
        "200" => fixed(if key == "sk" { "SK" } else { "CZ" }),
        "530" | "532" | "AN" => fixed(if key == "vic" { "SX" } else { "CW" }),
        "536" | "NT" => fixed(if matches!(key.as_str(), "akk" | "ckb" | "ku-Arab" | "mis" | "syr" | "und-Hatr" | "und-Syrc" | "und-Xsux") { "IQ" } else { "SA" }),
        "582" | "PC" => fixed(if key == "mh" { "MH" } else if key == "pau" { "PW" } else { "FM" }),
        "890" => fixed(match key.as_str() { "bs" => "BA", "hr" => "HR", "mk" => "MK", "sl" => "SI", _ => "RS" }),
        _ => None,
    }
}
#[rustfmt::skip] fn is_alpha(text: &str) -> bool { text.bytes().all(|byte| byte.is_ascii_alphabetic()) }
#[rustfmt::skip] fn is_alnum(text: &str) -> bool { text.bytes().all(|byte| byte.is_ascii_alphanumeric()) }
#[rustfmt::skip] fn is_variant(text: &str) -> bool {
    let bytes = text.as_bytes();
    ((5..=8).contains(&bytes.len()) && is_alnum(text)) || (bytes.len() == 4 && bytes[0].is_ascii_digit() && is_alnum(text))
}
#[rustfmt::skip] fn is_type_value(text: &str) -> bool {
    !text.is_empty() && text.split('-').all(|part| (3..=8).contains(&part.len()) && is_alnum(part))
}
#[rustfmt::skip] fn canonicalize_uvalue(key: &str, value: &str) -> String {
    let mapped = match (key, value) {
        ("ca", "islamicc") => Some("islamic-civil"), ("ca", "ethiopic-amete-alem") => Some("ethioaa"),
        ("ms", "imperial") => Some("uksystem"), ("ks", "primary") => Some("level1"),
        ("ks", "tertiary") => Some("level3"), ("ks", "usnavajo") => Some("usden"), ("ks", "zulu") => Some("utc"),
        ("kb" | "kc" | "kh" | "kk" | "kn", "yes") => Some("true"),
        ("rg" | "sd", "no23") => Some("no50"), ("rg" | "sd", "cn11") => Some("cnbj"),
        ("rg" | "sd", "cz10a") => Some("cz110"), ("rg" | "sd", "fra" | "frg") => Some("frges"),
        ("rg" | "sd", "lud") => Some("lucl"), ("tz", "cnckg") => Some("cnsha"), ("tz", "eire") => Some("iedub"),
        ("tz", "est") => Some("papty"), ("tz", "gmt0") => Some("gmt"), ("tz", "uct" | "zulu") => Some("utc"),
        _ => None,
    };
    mapped.unwrap_or(value).to_owned()
}
#[rustfmt::skip] fn parse_u_extension(subtags: &[&str], loc: &mut LocaleId) -> Option<()> {
    let mut index = 0;
    while index < subtags.len() {
        let subtag = subtags[index];
        if !(3..=8).contains(&subtag.len()) { break }
        if !is_alnum(subtag) { return None }
        loc.attrs.push(subtag.to_owned()); index += 1;
    }
    while index < subtags.len() {
        let key = subtags[index]; let bytes = key.as_bytes();
        if bytes.len() != 2 || !bytes[0].is_ascii_alphanumeric() || !bytes[1].is_ascii_alphabetic() { return None }
        index += 1;
        let mut values = Vec::new();
        while index < subtags.len() {
            let part = subtags[index];
            if (3..=8).contains(&part.len()) && is_alnum(part) { values.push(part.to_owned()); index += 1; } else { break }
        }
        if !loc.keywords.iter().any(|(existing, _)| existing == key) {
            let value = canonicalize_uvalue(key, &values.join("-")); loc.keywords.push((key.to_owned(), value));
        }
    }
    Some(())
}
#[rustfmt::skip] fn parse_t_extension(subtags: &[&str], loc: &mut LocaleId) -> Option<()> {
    if subtags.is_empty() { return None }
    let field_start = subtags.iter().position(|part| {
        let bytes = part.as_bytes(); bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1].is_ascii_digit()
    }).unwrap_or(subtags.len());
    let tlang = &subtags[..field_start]; let mut text = String::from("t");
    if !tlang.is_empty() {
        let parsed = canonicalize_id(parse_tag_parts(&tlang.join("-"), false)?);
        text.push('-'); text.push_str(&parsed.to_string().to_ascii_lowercase());
    }
    let mut index = field_start; let mut fields: Vec<(String, String)> = Vec::new();
    while index < subtags.len() {
        let key = subtags[index]; let bytes = key.as_bytes();
        if bytes.len() != 2 || !bytes[0].is_ascii_alphabetic() || !bytes[1].is_ascii_digit() { return None }
        index += 1; let mut values = Vec::new();
        while index < subtags.len() {
            let part = subtags[index];
            if (3..=8).contains(&part.len()) && is_alnum(part) { values.push(part.to_owned()); index += 1; } else { break }
        }
        if values.is_empty() { return None }
        let mut value = values.join("-");
        if key == "d0" && value == "name" { value = "charname".to_owned() }
        else if key == "m0" && value == "names" { value = "prprname".to_owned() }
        fields.push((key.to_owned(), value));
    }
    if tlang.is_empty() && fields.is_empty() { return None }
    crate::cold_sort::cold_sort_string_pairs(&mut fields);
    for (key, value) in fields { text.push('-'); text.push_str(&key); text.push('-'); text.push_str(&value); }
    loc.transformed = Some(text); Some(())
}
#[rustfmt::skip] fn parse_tag_parts(tag: &str, canonical: bool) -> Option<LocaleId> {
    let lower = tag.to_ascii_lowercase();
    if lower.is_empty() || !lower.is_ascii() { return None }
    if lower.starts_with('-') || lower.ends_with('-') || lower.contains("--") { return None }
    for byte in lower.bytes() { if !byte.is_ascii_alphanumeric() && byte != b'-' { return None } }
    let text: &str = match if canonical { complete_tag_mapping(&lower) } else { None } { Some(value) => value, None => &lower };
    let subtags: Vec<&str> = text.split('-').collect(); let language = subtags[0];
    if !((2..=3).contains(&language.len()) || (5..=8).contains(&language.len())) || !is_alpha(language) { return None }
    let mut loc = LocaleId { language: language.to_owned(), ..LocaleId::default() };
    let mut index = 1;
    if index < subtags.len() && subtags[index].len() == 4 && is_alpha(subtags[index]) {
        let script = subtags[index];
        loc.script = Some(format!("{}{}", script[..1].to_ascii_uppercase(), script[1..].to_ascii_lowercase())); index += 1;
    }
    if index < subtags.len() && ((subtags[index].len() == 2 && is_alpha(subtags[index]))
        || (subtags[index].len() == 3 && subtags[index].bytes().all(|b| b.is_ascii_digit()))) {
        loc.region = Some(subtags[index].to_ascii_uppercase()); index += 1;
    }
    while index < subtags.len() && subtags[index].len() > 1 && is_variant(subtags[index]) {
        let variant = subtags[index];
        if loc.variants.iter().any(|existing| existing == variant) { return None }
        loc.variants.push(variant.to_owned()); index += 1;
    }
    let mut seen = Vec::new();
    while index < subtags.len() && subtags[index] != "x" {
        let singleton = subtags[index]; let bytes = singleton.as_bytes();
        if bytes.len() != 1 || !bytes[0].is_ascii_alphanumeric() || bytes[0] == b'x' { return None }
        if seen.contains(&bytes[0]) { return None } seen.push(bytes[0]); index += 1;
        let start = index;
        while index < subtags.len() && subtags[index].len() > 1 { index += 1 }
        let body = &subtags[start..index];
        if body.is_empty() { return None }
        if bytes[0] == b'u' { parse_u_extension(body, &mut loc)?; }
        else if bytes[0] == b't' { parse_t_extension(body, &mut loc)?; }
        else {
            if !body.iter().all(|part| (2..=8).contains(&part.len()) && is_alnum(part)) { return None }
            loc.others.push(format!("{}-{}", bytes[0] as char, body.join("-")));
        }
    }
    if index < subtags.len() {
        index += 1;
        if index >= subtags.len() { return None }
        while index < subtags.len() {
            let part = subtags[index];
            if !(1..=8).contains(&part.len()) || !is_alnum(part) { return None }
            loc.private_use.push(part.to_owned()); index += 1;
        }
    }
    Some(loc)
}
#[rustfmt::skip] fn base_string(loc: &LocaleId) -> String {
    let mut out = loc.language.clone();
    if let Some(script) = &loc.script { out.push('-'); out.push_str(script); }
    if let Some(region) = &loc.region { out.push('-'); out.push_str(region); }
    for variant in &loc.variants { out.push('-'); out.push_str(variant); }
    out
}
#[rustfmt::skip] pub(super) fn resolved_locale_id(parsed: &LocaleId) -> LocaleId {
    let mut resolved = parsed.clone(); resolved.attrs.clear(); resolved
}
#[rustfmt::skip] fn canonicalize_id(mut loc: LocaleId) -> LocaleId {
    crate::cold_sort::cold_sort_strings(&mut loc.attrs); loc.attrs.dedup();
    let base = base_string(&loc).to_ascii_lowercase();
    if let Some(mapped) = complete_tag_mapping(&base) {
        loc.language = mapped.to_owned(); loc.script = None; loc.region = None; loc.variants.clear();
    } else {
        canonicalize_language(&mut loc); canonicalize_region(&mut loc); canonicalize_variants(&mut loc);
        misc::canonicalize_grandfathered_variants(&mut loc);
    }
    crate::cold_sort::cold_sort_strings(&mut loc.variants); crate::cold_sort::cold_sort_string_pairs_by_key(&mut loc.keywords); crate::cold_sort::cold_sort_strings(&mut loc.others);
    loc.transformed = loc.transformed.take().map(|text| text.to_ascii_lowercase());
    loc
}
#[rustfmt::skip] fn canonicalize_language(loc: &mut LocaleId) {
    let language = loc.language.as_str();
    if let Some(mapped) = tables::find(LANGUAGE_ALIASES, '=', language) { loc.language = mapped.to_owned(); return }
    let mapped = match language {
        "cnr" => Some(("sr", None, Some("ME"))), "drw" | "prs" | "tnf" => Some(("fa", None, Some("AF"))),
        "hbs" | "sh" => Some(("sr", Some("Latn"), None)), "swc" => Some(("sw", None, Some("CD"))), _ => None,
    };
    if let Some((language, script, region)) = mapped {
        loc.language = language.to_owned();
        if loc.script.is_none() && let Some(script) = script { loc.script = Some(script.to_owned()); }
        if loc.region.is_none() && let Some(region) = region { loc.region = Some(region.to_owned()); }
    }
}
#[rustfmt::skip] fn canonicalize_region(loc: &mut LocaleId) {
    let Some(region) = loc.region.clone() else { return };
    let script = loc.script.clone();
    if let Some(mapped) = tables::find(REGION_ALIASES, '=', &region) { loc.region = Some(mapped.to_owned()); }
    else if let Some(mapped) = complex_region(&region, &loc.language, script.as_deref()) { loc.region = Some(mapped); }
}
#[rustfmt::skip] fn canonicalize_variants(loc: &mut LocaleId) {
    let has_heploc = loc.variants.iter().any(|v| v == "heploc");
    let mut out: Vec<String> = Vec::new();
    for variant in loc.variants.drain(..) {
        let replacement: Option<Option<&'static str>> = match variant.as_str() {
            "aaland" => { loc.region = Some("AX".to_owned()); Some(None) }
            "arevela" => { loc.language = "hy".to_owned(); Some(None) }
            "arevmda" => { loc.language = "hyw".to_owned(); Some(None) }
            "heploc" => Some(Some("alalc97")), "hepburn" if has_heploc => Some(None),
            "polytoni" => Some(Some("polyton")), _ => None,
        };
        match replacement {
            Some(Some(mapped)) => { let mapped = mapped.to_owned(); if !out.contains(&mapped) { out.push(mapped); } }
            Some(None) => {}
            None => if !out.contains(&variant) { out.push(variant); },
        }
    }
    loc.variants = out;
}
impl LocaleId {
    #[rustfmt::skip] #[allow(clippy::inherent_to_string)]
    fn to_string(&self) -> String {
        let mut out = self.language.clone();
        if let Some(script) = &self.script { out.push('-'); out.push_str(script); }
        if let Some(region) = &self.region { out.push('-'); out.push_str(region); }
        for variant in &self.variants { out.push('-'); out.push_str(variant); }
        let mut extensions: Vec<String> = self.others.clone();
        if let Some(transformed) = &self.transformed { extensions.push(transformed.clone()); }
        if !self.attrs.is_empty() || !self.keywords.is_empty() {
            let mut extension = String::from("u");
            for attr in &self.attrs { extension.push('-'); extension.push_str(attr); }
            for (key, value) in &self.keywords {
                extension.push('-'); extension.push_str(key);
                if !value.is_empty() && value != "true" { extension.push('-'); extension.push_str(value); }
            }
            extensions.push(extension);
        }
        crate::cold_sort::cold_sort_strings(&mut extensions);
        for extension in extensions { out.push('-'); out.push_str(&extension); }
        if !self.private_use.is_empty() {
            out.push_str("-x");
            for part in &self.private_use { out.push('-'); out.push_str(part); }
        }
        out
    }
    #[rustfmt::skip]    fn keyword(&self, key: &str) -> Option<String> {
        self.keywords.iter().find(|(name, _)| name == key).map(|(_, value)| value.clone())
    }
    #[rustfmt::skip]    fn set_keyword(&mut self, key: &str, value: String) {
        if let Some(entry) = self.keywords.iter_mut().find(|(name, _)| name == key) { entry.1 = value; }
        else { self.keywords.push((key.to_owned(), value)); }
    }
    #[rustfmt::skip]    fn remove_keyword(&mut self, key: &str) { self.keywords.retain(|(name, _)| name != key); }
}

pub(super) const DEFAULT_LOCALE: &str = "en-US";
#[rustfmt::skip] pub(super) fn canonicalize_tag(tag: &str) -> Option<Rc<LocaleId>> {
    formatter::recall(tag, |tag| parse_tag_parts(tag, true).map(canonicalize_id).ok_or(())).ok()
}
#[rustfmt::skip] pub(super) fn parsed_locale(tag: &str) -> Rc<LocaleId> {
    canonicalize_tag(tag).unwrap_or_else(|| Rc::new(LocaleId { language: "en".to_owned(), ..LocaleId::default() }))
}
#[rustfmt::skip] pub(super) fn locale_object_tag(vm: &Vm, value: Value) -> Option<String> {
    let id = value.as_object()?;
    if hidden_value(vm, id, BRAND_SLOT).and_then(Value::as_i32) != Some(BRAND_LOCALE) { return None }
    hidden_value(vm, id, STATE_SLOT).and_then(|state| state.as_string()).map(|string| vm.heap.strings.to_rust_string_lossy(string))
}
#[rustfmt::skip] fn has_index_key(vm: &mut Vm, host: Host<'_>, target: Value, index: u32) -> R<bool> {
    let Some(mut id) = target.as_object() else {
        let atom = vm.atoms.intern(&index.to_string());
        return crate::vm::has_property(vm, host, target, atom);
    };
    let mut cached_atom: Option<Option<Atom>> = None;
    loop {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
            let atom = vm.atoms.intern(&index.to_string());
            return crate::builtins::proxy::proxy_has(vm, host, id, atom);
        }
        if let Some(elements) = header.elements && let Some(value) = vm.heap.elements.get_elem(elements, index) && !value.is_empty() { return Ok(true) }
        let atom = *cached_atom.get_or_insert_with(|| vm.atoms.find(&index.to_string()));
        if let Some(atom) = atom && own_entry(vm, id, atom).is_some() { return Ok(true) }
        match header.proto { Some(proto) => id = proto, None => return Ok(false) }
    }
}
#[rustfmt::skip] fn get_index_key(vm: &mut Vm, host: Host<'_>, target: Value, index: u32) -> R<Value> {
    let Some(mut id) = target.as_object() else { return crate::vm::get_element(vm, host, target, Value::from_f64(f64::from(index))) };
    let mut cached_atom: Option<Option<Atom>> = None;
    loop {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
            return crate::vm::get_element(vm, host, target, Value::from_f64(f64::from(index)));
        }
        let atom = *cached_atom.get_or_insert_with(|| vm.atoms.find(&index.to_string()));
        if let Some(atom) = atom && own_entry(vm, id, atom).is_some() { return crate::vm::get_property(vm, host, target, atom) }
        if let Some(elements) = header.elements && let Some(value) = vm.heap.elements.get_elem(elements, index) && !value.is_empty() { return Ok(value) }
        match header.proto { Some(proto) => id = proto, None => return Ok(Value::UNDEFINED) }
    }
}
#[rustfmt::skip] pub(super) fn canonicalize_locale_list(vm: &mut Vm, host: Host<'_>, locales: Value) -> R<Vec<String>> {
    if locales.is_undefined() { return Ok(Vec::new()) }
    if let Some(id) = locales.as_string() {
        let tag = vm.heap.strings.to_rust_string_lossy(id);
        let canonical = canonicalize_tag(&tag).ok_or_else(|| err(ErrorKind::RangeError, &format!("Invalid language tag: {tag}")))?;
        return Ok(vec![canonical.to_string()]);
    }
    if let Some(tag) = locale_object_tag(vm, locales) {
        let canonical = canonicalize_tag(&tag).ok_or_else(|| err(ErrorKind::RangeError, &format!("Invalid language tag: {tag}")))?;
        return Ok(vec![canonical.to_string()]);
    }
    if locales.is_nullish() { return Err(err(ErrorKind::TypeError, "cannot convert undefined or null to object")) }
    let object = if locales.is_object() { locales }
        else if let Some(symbol) = locales.as_symbol() { box_symbol(vm, host, symbol)? }
        else {
            let ctor = get_global_value(vm, "Object").ok_or_else(|| err(ErrorKind::Error, "Object missing"))?;
            vm.call_value(ctor, Value::UNDEFINED, &[locales], host)?
        };
    with_roots(vm, |vm| {
        vm.root_temp(object);
        let length = get_prop(vm, host, object, "length")?; let len = to_length_u32(vm, host, length)?;
        let mut out: Vec<String> = Vec::new();
        let mut seen: SmallSet<String> = SmallSet::default();
        for index in 0..len {
            vm.charge_work(1)?;
            if !has_index_key(vm, host, object, index)? { continue }
            let element = get_index_key(vm, host, object, index)?; vm.root_temp(element);
            let tag = if let Some(tag) = locale_object_tag(vm, element) { tag }
                else if element.is_string() || element.is_object() { to_text(vm, host, element)? }
                else { return Err(err(ErrorKind::TypeError, "locale must be a string or object")) };
            let canonical = canonicalize_tag(&tag).ok_or_else(|| err(ErrorKind::RangeError, &format!("Invalid language tag: {tag}")))?.to_string();
            if seen.insert(canonical.clone()) { out.push(canonical); }
        }
        Ok(out)
    })
}
#[rustfmt::skip] fn get_canonical_locales(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let tags = canonicalize_locale_list(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(tags.len());
        for tag in tags { let value = sval(vm, &tag); vm.root_temp(value); values.push(value); }
        make_array_owned(vm, values)
    })
}
#[rustfmt::skip] fn supported_values_of(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let key = to_text(vm, host, arg(args, 0))?;
    let values: Vec<&str> = match key.as_str() {
        "calendar" => sorted_list(CALENDARS), "collation" => sorted_list(COLLATIONS),
        "currency" => sorted_list(CURRENCIES), "numberingSystem" => sorted_list(NUMBERING_SYSTEMS),
        "timeZone" => sorted_list(TIME_ZONES), "unit" => sorted_list(UNITS),
        _ => return Err(err(ErrorKind::RangeError, "invalid key")),
    };
    with_roots(vm, |vm| {
        let mut out = Vec::with_capacity(values.len());
        for value in values { let value = sval(vm, value); vm.root_temp(value); out.push(value); }
        make_array_owned(vm, out)
    })
}

// Intl.Locale.

#[rustfmt::skip] fn locale_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    if !is_construct_call(vm, this, locale_ctor) { return Err(err(ErrorKind::TypeError, "Intl.Locale requires new")) }
    with_proto(vm, host, this, locale_ctor, "Locale", |vm, host, proto| {
        let tag_value = arg(args, 0);
        let raw = if let Some(tag) = locale_object_tag(vm, tag_value) { tag }
            else if tag_value.is_string() || tag_value.is_object() { to_text(vm, host, tag_value)? }
            else { return Err(err(ErrorKind::TypeError, "locale tag must be a string or object")) };
        let mut loc = canonicalize_id(parse_tag_parts(&raw, true).ok_or_else(|| err(ErrorKind::RangeError, &format!("Invalid language tag: {raw}")))?);
        let options = options_object(vm, arg(args, 1))?;
        apply_locale_options(vm, host, &mut loc, options)?;
        let loc = canonicalize_id(loc);
        alloc_intl_instance(vm, proto, BRAND_LOCALE, &loc.to_string())
    })
}
#[rustfmt::skip] fn apply_locale_options(vm: &mut Vm, host: Host<'_>, loc: &mut LocaleId, options: Option<Value>) -> R<()> {
    if let Some(language) = get_option_string(vm, host, options, "language")? {
        let language = language.to_ascii_lowercase();
        if !(((2..=3).contains(&language.len()) || (5..=8).contains(&language.len())) && is_alpha(&language)) {
            return Err(err(ErrorKind::RangeError, "invalid language"))
        }
        loc.language = language;
    }
    if let Some(script) = get_option_string(vm, host, options, "script")? {
        if script.len() != 4 || !is_alpha(&script) { return Err(err(ErrorKind::RangeError, "invalid script")) }
        loc.script = Some(format!("{}{}", script[..1].to_ascii_uppercase(), script[1..].to_ascii_lowercase()));
    }
    if let Some(region) = get_option_string(vm, host, options, "region")? {
        let valid = (region.len() == 2 && is_alpha(&region)) || (region.len() == 3 && region.bytes().all(|b| b.is_ascii_digit()));
        if !valid { return Err(err(ErrorKind::RangeError, "invalid region")) }
        loc.region = Some(region.to_ascii_uppercase());
    }
    if let Some(variants) = get_option_string(vm, host, options, "variants")? {
        let mut parsed = Vec::new();
        for part in variants.split('-') {
            let lower = part.to_ascii_lowercase();
            if !is_variant(&lower) || parsed.contains(&lower) { return Err(err(ErrorKind::RangeError, "invalid variants")) }
            parsed.push(lower);
        }
        loc.variants = parsed;
    }
    apply_keyword_option(vm, host, loc, options, "calendar", "ca")?;
    apply_keyword_option(vm, host, loc, options, "collation", "co")?;
    if let Some(day) = get_option_string(vm, host, options, "firstDayOfWeek")? {
        let day = normalize_weekday(&day);
        if !is_type_value(&day) { return Err(err(ErrorKind::RangeError, "invalid firstDayOfWeek")) }
        loc.set_keyword("fw", day);
    }
    if let Some(hour_cycle) = get_option_enum(vm, host, options, "hourCycle", &["h11", "h12", "h23", "h24"])? {
        loc.set_keyword("hc", hour_cycle);
    }
    if let Some(case_first) = get_option_enum(vm, host, options, "caseFirst", &["upper", "lower", "false"])? {
        loc.set_keyword("kf", case_first);
    }
    if let Some(numeric) = get_option_bool(vm, host, options, "numeric")? {
        loc.set_keyword("kn", if numeric { "true" } else { "false" }.to_owned());
    }
    apply_keyword_option(vm, host, loc, options, "numberingSystem", "nu")?;
    Ok(())
}
#[rustfmt::skip] fn normalize_weekday(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "0" | "7" | "sun" => "sun", "1" | "mon" => "mon", "2" | "tue" => "tue", "3" | "wed" => "wed",
        "4" | "thu" => "thu", "5" | "fri" => "fri", "6" | "sat" => "sat", other => other,
    };
    mapped.to_owned()
}
#[rustfmt::skip] fn apply_keyword_option(vm: &mut Vm, host: Host<'_>, loc: &mut LocaleId, options: Option<Value>, option: &str, key: &str) -> R<()> {
    let Some(value) = get_option_string(vm, host, options, option)? else { return Ok(()) };
    let value = value.to_ascii_lowercase();
    if !is_type_value(&value) { return Err(err(ErrorKind::RangeError, "invalid Unicode locale option")) }
    let value = canonicalize_uvalue(key, &value); loc.set_keyword(key, value); Ok(())
}
#[rustfmt::skip] fn locale_this_state(vm: &mut Vm, host: Host<'_>, this: Value) -> R<String> { brand_state(vm, host, this, BRAND_LOCALE).map(|(_, state)| state) }
#[rustfmt::skip] fn locale_parsed(vm: &mut Vm, host: Host<'_>, this: Value) -> R<LocaleId> {
    let state = locale_this_state(vm, host, this)?;
    parse_tag_parts(&state, false).ok_or_else(|| err(ErrorKind::TypeError, "invalid Locale object"))
}
#[rustfmt::skip] fn locale_to_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let state = locale_this_state(vm, host, this)?; Ok(sval(vm, &state))
}
#[rustfmt::skip] fn locale_base_name(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?; Ok(sval(vm, &base_string(&loc)))
}
#[rustfmt::skip] fn locale_string_prop(vm: &mut Vm, host: Host<'_>, this: Value, getter: fn(&LocaleId) -> Option<String>) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?; Ok(getter(&loc).map_or(Value::UNDEFINED, |text| sval(vm, &text)))
}
#[rustfmt::skip] fn locale_language(loc: &LocaleId) -> Option<String> { Some(loc.language.clone()) }
#[rustfmt::skip] fn locale_script(loc: &LocaleId) -> Option<String> { loc.script.clone() }
#[rustfmt::skip] fn locale_region(loc: &LocaleId) -> Option<String> { loc.region.clone() }
#[rustfmt::skip] fn locale_variants(loc: &LocaleId) -> Option<String> { (!loc.variants.is_empty()).then(|| loc.variants.join("-")) }
#[rustfmt::skip] fn locale_lang_prop(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { locale_string_prop(vm, host, this, locale_language) }
#[rustfmt::skip] fn locale_script_prop(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { locale_string_prop(vm, host, this, locale_script) }
#[rustfmt::skip] fn locale_region_prop(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { locale_string_prop(vm, host, this, locale_region) }
#[rustfmt::skip] fn locale_variants_prop(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { locale_string_prop(vm, host, this, locale_variants) }
#[rustfmt::skip] fn locale_keyword_prop(vm: &mut Vm, host: Host<'_>, this: Value, key: &str) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?;
    Ok(loc.keyword(key).filter(|value| !value.is_empty()).map_or(Value::UNDEFINED, |value| sval(vm, &value)))
}
macro_rules! keyword_getter {
    ($name:ident, $key:literal) => {
        #[rustfmt::skip]         fn $name(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { locale_keyword_prop(vm, host, this, $key) }
    };
}
keyword_getter!(locale_calendar_prop, "ca");
keyword_getter!(locale_collation_prop, "co");
keyword_getter!(locale_hour_cycle_prop, "hc");
keyword_getter!(locale_numbering_system_prop, "nu");
keyword_getter!(locale_first_day_prop, "fw");
#[rustfmt::skip] fn locale_case_first_prop(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?;
    let Some(value) = loc.keyword("kf") else { return Ok(Value::UNDEFINED) };
    let value = if value == "true" { String::new() } else { value };
    Ok(sval(vm, &value))
}
#[rustfmt::skip] fn locale_numeric_prop(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?;
    let Some(value) = loc.keyword("kn") else { return Ok(FALSE) };
    Ok(if value == "false" { FALSE } else { TRUE })
}
#[rustfmt::skip] fn clone_locale_with(vm: &mut Vm, host: Host<'_>, loc: LocaleId) -> R<Value> {
    let proto = default_proto(vm, host, "Locale")?; alloc_intl_instance(vm, proto, BRAND_LOCALE, &loc.to_string())
}
#[rustfmt::skip]
fn locale_field_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value], magic: u16) -> R<Value> {
    match magic {
        0 => locale_base_name(vm, host, this, &[]),
        1 => locale_lang_prop(vm, host, this, &[]),
        2 => locale_script_prop(vm, host, this, &[]),
        3 => locale_region_prop(vm, host, this, &[]),
        4 => locale_variants_prop(vm, host, this, &[]),
        5 => locale_calendar_prop(vm, host, this, &[]),
        6 => locale_collation_prop(vm, host, this, &[]),
        7 => locale_hour_cycle_prop(vm, host, this, &[]),
        8 => locale_case_first_prop(vm, host, this, &[]),
        9 => locale_numeric_prop(vm, host, this, &[]),
        10 => locale_numbering_system_prop(vm, host, this, &[]),
        11 => locale_first_day_prop(vm, host, this, &[]),
        _ => Ok(Value::UNDEFINED),
    }
}
#[rustfmt::skip] fn locale_maximize(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?; clone_locale_with(vm, host, misc::maximize_id(loc))
}
#[rustfmt::skip] fn locale_minimize(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?; clone_locale_with(vm, host, misc::minimize_id(loc))
}
#[rustfmt::skip] fn locale_array_prop(vm: &mut Vm, host: Host<'_>, this: Value, values: fn(&LocaleId) -> Vec<String>) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?; let list = values(&loc);
    with_roots(vm, |vm| {
        let mut out = Vec::with_capacity(list.len());
        for item in list { let value = sval(vm, &item); vm.root_temp(value); out.push(value); }
        make_array_owned(vm, out)
    })
}
#[rustfmt::skip] fn locale_get_calendars(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { locale_array_prop(vm, host, this, misc::calendars_for_locale) }
#[rustfmt::skip] fn locale_get_collations(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { locale_array_prop(vm, host, this, misc::collations_for_locale) }
#[rustfmt::skip] fn locale_get_hour_cycles(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { locale_array_prop(vm, host, this, misc::hour_cycles_for_locale) }
#[rustfmt::skip] fn locale_get_numbering_systems(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    locale_array_prop(vm, host, this, misc::numbering_systems_for_locale)
}
#[rustfmt::skip] fn locale_get_time_zones(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?;
    let Some(region) = loc.region.clone() else { return Ok(Value::UNDEFINED) };
    let zones: Vec<String> = misc::zones_for_region(&region).into_iter().map(str::to_owned).collect();
    with_roots(vm, |vm| {
        let mut out = Vec::with_capacity(zones.len());
        for item in zones { let value = sval(vm, &item); vm.root_temp(value); out.push(value); }
        make_array_owned(vm, out)
    })
}
#[rustfmt::skip] fn locale_get_text_info(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?;
    let direction = match loc.language.as_str() { "ar" | "he" | "fa" | "ur" | "ps" | "yi" => "rtl", _ => "ltr" };
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let value = Value::from_object(id); vm.root_temp(value);
        let dir = sval(vm, direction); vm.root_temp(dir); set_data_prop(vm, value, "direction", dir)?; Ok(value)
    })
}
#[rustfmt::skip] fn locale_get_week_info(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let loc = locale_parsed(vm, host, this)?; let (first_day, weekend) = misc::week_info_for_locale(&loc);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let value = Value::from_object(id); vm.root_temp(value);
        set_data_prop(vm, value, "firstDay", Value::from_i32(first_day))?;
        let weekend_values: Vec<Value> = weekend.iter().map(|day| Value::from_i32(*day)).collect();
        let weekend_id = make_array_owned(vm, weekend_values)?; vm.root_temp(weekend_id);
        set_data_prop(vm, value, "weekend", weekend_id)?; Ok(value)
    })
}

const OPTION_KEYS: &[&str] = &[
    "localeMatcher",
    "numberingSystem",
    "style",
    "currency",
    "currencyDisplay",
    "currencySign",
    "unit",
    "unitDisplay",
    "minimumIntegerDigits",
    "minimumFractionDigits",
    "maximumFractionDigits",
    "minimumSignificantDigits",
    "maximumSignificantDigits",
    "useGrouping",
    "notation",
    "compactDisplay",
    "signDisplay",
    "roundingIncrement",
    "roundingMode",
    "roundingPriority",
    "trailingZeroDisplay",
    "calendar",
    "timeZone",
    "hour12",
    "hourCycle",
    "weekday",
    "era",
    "year",
    "month",
    "day",
    "dayPeriod",
    "hour",
    "minute",
    "second",
    "fractionalSecondDigits",
    "timeZoneName",
    "formatMatcher",
    "dateStyle",
    "timeStyle",
];
#[rustfmt::skip] fn copy_dtf_options(vm: &mut Vm, host: Host<'_>, provided: Value, into: Value) -> R<()> {
    for key in OPTION_KEYS {
        let value = get_prop(vm, host, provided, key)?;
        if !value.is_undefined() { set_data_prop(vm, into, key, value)?; }
    }
    Ok(())
}
#[rustfmt::skip] fn provided_has_any(vm: &mut Vm, host: Host<'_>, provided: Value, keys: &[&str]) -> R<bool> {
    if provided.is_undefined() || provided.is_nullish() { return Ok(false) }
    for key in keys {
        let value = get_prop(vm, host, provided, key)?;
        if !value.is_undefined() { return Ok(true) }
    }
    Ok(false)
}
#[rustfmt::skip] fn date_locale_string(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], mode: &str) -> R<Value> {
    let Some(id) = this.as_object() else { return Err(err(ErrorKind::TypeError, "not a Date")) };
    if vm.heap.kind_of(id) != ObjectKind::Date { return Err(err(ErrorKind::TypeError, "not a Date")) }
    let millis = f64::from_bits(vm.heap.header(id).payload);
    if !millis.is_finite() {
        return Ok(sval(vm, "Invalid Date"));
    }
    let provided = arg(args, 1);
    let date_keys = ["weekday", "era", "year", "month", "day", "dateStyle"];
    let time_keys = ["dayPeriod", "hour", "minute", "second", "fractionalSecondDigits", "timeStyle"];
    let has_date = provided_has_any(vm, host, provided, &date_keys)?;
    let has_time = provided_has_any(vm, host, provided, &time_keys)?;
    let all_keys: Vec<&str> = date_keys.iter().chain(time_keys.iter()).copied().collect();
    let has_any = has_date || has_time || provided_has_any(vm, host, provided, &all_keys)?;
    with_roots(vm, |vm| {
        let options_id = new_object(vm, object_proto(vm)); let options = Value::from_object(options_id); vm.root_temp(options);
        let add_defaults = |vm: &mut Vm, names: &[&str]| -> R<()> {
            for name in names { let value = sval(vm, "numeric"); vm.root_temp(value); set_data_prop(vm, options, name, value)?; }
            Ok(())
        };
        if mode == "date" {
            if !has_date { add_defaults(vm, &["year", "month", "day"])?; }
        } else if mode == "time" {
            if !has_time { add_defaults(vm, &["hour", "minute", "second"])?; }
        } else if !has_any {
            add_defaults(vm, &["year", "month", "day", "hour", "minute", "second"])?;
        }
        if provided.is_object() { copy_dtf_options(vm, host, provided, options)?; }
        date_time_format::to_locale_string(vm, host, millis, arg(args, 0), options)
    })
}
#[rustfmt::skip] fn date_to_locale_string(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> { date_locale_string(vm, host, this, args, "full") }
#[rustfmt::skip] fn date_to_locale_date_string(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> { date_locale_string(vm, host, this, args, "date") }
#[rustfmt::skip] fn date_to_locale_time_string(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> { date_locale_string(vm, host, this, args, "time") }
#[rustfmt::skip] fn intrinsic_intl_ctor(vm: &mut Vm, hidden: &str) -> Option<Value> {
    let atom = vm.atoms.intern(hidden);
    vm.hidden_global(atom)
}
#[rustfmt::skip] fn install_locale_string_overrides(vm: &mut Vm) {
    if let Some(date) = get_global_value(vm, "Date") && let Some(proto) = get_prop(vm, &mut crate::DefaultHost, date, "prototype").ok().and_then(Value::as_object) {
        install_methods(vm, &mut crate::DefaultHost, Value::from_object(proto), &[
            MethodSpec::named("toLocaleString", date_to_locale_string, 0),
            MethodSpec::named("toLocaleDateString", date_to_locale_date_string, 0),
            MethodSpec::named("toLocaleTimeString", date_to_locale_time_string, 0),
        ]);
    }
}

/// Installs the `Intl` namespace object and its constructors.
#[rustfmt::skip] pub fn install_intl_builtins(vm: &mut Vm) {
    let _scope = super::meta::InstallScope::enter();
    let intl_id = new_object(vm, object_proto(vm)); let intl = Value::from_object(intl_id); vm.root_temp(intl);
    install_methods(vm, &mut crate::DefaultHost, intl, &[
        MethodSpec::named("getCanonicalLocales", get_canonical_locales, 1),
        MethodSpec::named("supportedValuesOf", supported_values_of, 1),
    ]);
    define_to_string_tag(vm, intl_id, "Intl");
    let (locale_proto, _) = install_intl_proto_ctor(vm, intl, "Locale", locale_ctor, 1);
    let proto_value = Value::from_object(locale_proto);
    install_methods(vm, &mut crate::DefaultHost, proto_value, &[
        MethodSpec::named("toString", locale_to_string, 0),
        MethodSpec::named("maximize", locale_maximize, 0),
        MethodSpec::named("minimize", locale_minimize, 0),
        MethodSpec::named("getCalendars", locale_get_calendars, 0),
        MethodSpec::named("getCollations", locale_get_collations, 0),
        MethodSpec::named("getHourCycles", locale_get_hour_cycles, 0),
        MethodSpec::named("getNumberingSystems", locale_get_numbering_systems, 0),
        MethodSpec::named("getTextInfo", locale_get_text_info, 0),
        MethodSpec::named("getTimeZones", locale_get_time_zones, 0),
        MethodSpec::named("getWeekInfo", locale_get_week_info, 0),
    ]);
    let _ = install_magic_getters(vm, locale_proto, locale_field_getter, &[
        ("baseName", 0), ("language", 1), ("script", 2), ("region", 3), ("variants", 4),
        ("calendar", 5), ("collation", 6), ("hourCycle", 7), ("caseFirst", 8), ("numeric", 9),
        ("numberingSystem", 10), ("firstDayOfWeek", 11),
    ]);
    define_to_string_tag(vm, locale_proto, "Intl.Locale");
    number_format::install(vm, intl); date_time_format::install(vm, intl); misc::install(vm, intl);
    for (name, hidden) in [
        ("NumberFormat", "__ks_intl_number_format"),
        ("DateTimeFormat", "__ks_intl_date_time_format"),
    ] {
        if let Ok(ctor) = get_prop(vm, &mut crate::DefaultHost, intl, name) {
            let atom = vm.atoms.intern(hidden);
            vm.declare_hidden(atom, ctor);
        }
    }
    let atom = vm.atoms.intern("Intl"); vm.declare_global(atom, intl, true);
    install_locale_string_overrides(vm);
}
