// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builtin function metadata, property attributes, and install-phase helpers.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use crate::atom::Atom;
use crate::heap::{FLAG_CTOR, ObjectKind};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm};

use super::object::{define_data, own_entry};
use super::symbol::{
    SYMBOL_ASYNC_DISPOSE, SYMBOL_ASYNC_ITERATOR, SYMBOL_DISPOSE, SYMBOL_HAS_INSTANCE,
    SYMBOL_ITERATOR, SYMBOL_MATCH, SYMBOL_MATCH_ALL, SYMBOL_REPLACE, SYMBOL_SEARCH, SYMBOL_SPLIT,
    SYMBOL_TO_PRIMITIVE,
};
use super::{sval, with_roots};

/// Header flag: native function is not a constructor.
pub(crate) const FLAG_NON_CONSTRUCTIBLE: u16 = 1 << 8;
const META_FLAGS: PropertyFlags = PropertyFlags::CONFIGURABLE;
const METHOD_FLAGS: PropertyFlags =
    PropertyFlags(PropertyFlags::WRITABLE.0 | PropertyFlags::CONFIGURABLE.0);

/// The atoms of the function metadata properties, interned once per install.
#[derive(Clone, Copy)]
struct MetaAtoms {
    name: Atom,
    length: Atom,
    prototype: Atom,
}

thread_local! {
    static INSTALL_DEPTH: Cell<u32> = const { Cell::new(0) };
    static META_ATOMS: RefCell<Option<(usize, MetaAtoms)>> = const { RefCell::new(None) };
}

/// Marks the current thread as installing builtin properties until dropped.
pub(crate) struct InstallScope;

impl InstallScope {
    pub(crate) fn enter() -> Self {
        INSTALL_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self
    }
}

impl Drop for InstallScope {
    fn drop(&mut self) {
        INSTALL_DEPTH.with(|depth| {
            let next = depth.get().saturating_sub(1);
            depth.set(next);
            if next == 0 {
                META_ATOMS.with(|atoms| *atoms.borrow_mut() = None);
            }
        });
    }
}

fn intern_meta_atoms(vm: &mut Vm) -> MetaAtoms {
    MetaAtoms {
        name: vm.atoms.intern("name"),
        length: vm.atoms.intern("length"),
        prototype: vm.atoms.intern("prototype"),
    }
}

fn meta_atoms(vm: &mut Vm) -> MetaAtoms {
    if !installing() {
        return intern_meta_atoms(vm);
    }
    let key = vm as *const Vm as usize;
    META_ATOMS.with(|cell| {
        let cached = cell
            .borrow()
            .and_then(|(owner, atoms)| (owner == key).then_some(atoms));
        if let Some(atoms) = cached {
            return atoms;
        }
        let atoms = intern_meta_atoms(vm);
        *cell.borrow_mut() = Some((key, atoms));
        atoms
    })
}

fn installing() -> bool {
    INSTALL_DEPTH.with(|depth| depth.get() > 0)
}

fn set_flags(vm: &mut Vm, value: Value, flags: u16) {
    let Some(id) = value.as_object() else {
        return;
    };
    let mut header = vm.heap.header(id);
    header.flags = (header.flags & !(FLAG_CTOR | FLAG_NON_CONSTRUCTIBLE)) | flags;
    vm.heap.set_header(id, &header);
}

fn mark_constructible(vm: &mut Vm, value: Value) {
    set_flags(vm, value, FLAG_CTOR);
}

fn mark_non_constructible(vm: &mut Vm, value: Value) {
    set_flags(vm, value, FLAG_NON_CONSTRUCTIBLE);
}

fn set_function_metadata(vm: &mut Vm, func: Value, name: &str, length: u32, atoms: MetaAtoms) {
    let Some(id) = func.as_object() else {
        return;
    };
    let _ = with_roots(vm, |vm| {
        let value = sval(vm, name);
        vm.root_temp(value);
        let _ = define_data(vm, id, atoms.name, value, META_FLAGS);
        let _ = define_data(
            vm,
            id,
            atoms.length,
            Value::from_i32(length as i32),
            META_FLAGS,
        );
        Ok(())
    });
}

/// Defines a property on a builtin object with spec attributes during install.
pub(crate) fn set_builtin_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
    value: Value,
) {
    let atom = vm.atoms.intern(name);
    let Some(id) = target.as_object() else {
        let _ = crate::vm::set_property(vm, host, target, atom, value, false);
        return;
    };
    let header = vm.heap.header(id);
    if !installing() || matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy) {
        let _ = crate::vm::set_property(vm, host, target, atom, value, false);
        return;
    }
    let is_function = header.kind == ObjectKind::NativeFn;
    let flags = if name == "name" || name == "length" || (is_function && name == "prototype") {
        META_FLAGS
    } else if value.is_number() {
        PropertyFlags::NONE
    } else {
        METHOD_FLAGS
    };
    let _ = define_data(vm, id, atom, value, flags);
}

/// Registers a non-constructor builtin method and installs its attributes.
pub(crate) fn install_method(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
    func: NativeFnPtr,
) {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    let length = method_length(vm, target, name);
    let atoms = meta_atoms(vm);
    set_function_metadata(vm, native, name, length, atoms);
    mark_non_constructible(vm, native);
    if let Some(id) = target.as_object() {
        let _ = define_data(vm, id, atom, native, METHOD_FLAGS);
    }
}

/// Registers a builtin constructor and declares its global binding.
pub(crate) fn install_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    name: &str,
    func: NativeFnPtr,
    proto: Option<ObjectId>,
) -> Value {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    mark_constructible(vm, native);
    let atoms = meta_atoms(vm);
    if let Some(proto_id) = proto
        && let Some(id) = native.as_object()
    {
        let _ = define_data(
            vm,
            id,
            atoms.prototype,
            Value::from_object(proto_id),
            METHOD_FLAGS,
        );
    }
    let length = length_by_name(name).unwrap_or(0);
    set_function_metadata(vm, native, name, length, atoms);
    vm.declare_global(atom, native, true);
    native
}

/// Registers a non-constructor global function binding.
pub(crate) fn install_global_fn(vm: &mut Vm, name: &str, func: NativeFnPtr) -> Value {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    let length = length_by_name(name).unwrap_or(0);
    let atoms = meta_atoms(vm);
    set_function_metadata(vm, native, name, length, atoms);
    mark_non_constructible(vm, native);
    vm.declare_global(atom, native, true);
    native
}

fn symbol_name(id: SymbolId) -> Option<(&'static str, u32)> {
    match id {
        SYMBOL_ITERATOR => Some(("iterator", 0)),
        SYMBOL_ASYNC_ITERATOR => Some(("asyncIterator", 0)),
        SYMBOL_TO_PRIMITIVE => Some(("toPrimitive", 1)),
        SYMBOL_HAS_INSTANCE => Some(("hasInstance", 1)),
        SYMBOL_MATCH => Some(("match", 1)),
        SYMBOL_MATCH_ALL => Some(("matchAll", 1)),
        SYMBOL_REPLACE => Some(("replace", 2)),
        SYMBOL_SEARCH => Some(("search", 1)),
        SYMBOL_SPLIT => Some(("split", 2)),
        SYMBOL_DISPOSE => Some(("dispose", 0)),
        SYMBOL_ASYNC_DISPOSE => Some(("asyncDispose", 0)),
        _ => None,
    }
}

fn has_own(vm: &mut Vm, id: ObjectId, name: &str) -> bool {
    let atom = vm.atoms.intern(name);
    own_entry(vm, id, atom).is_some()
}

fn method_length(vm: &mut Vm, target: Value, name: &str) -> u32 {
    let Some(target_id) = target.as_object() else {
        return length_by_name(name).unwrap_or(0);
    };
    let header = vm.heap.header(target_id);
    let is_proto = header.flags & crate::heap::FLAG_IS_PROTO != 0;
    match name {
        "apply" => {
            if target_id == vm.intrinsics.function_proto.unwrap_or(target_id) {
                2
            } else {
                3
            }
        }
        "get" | "has" => {
            if is_proto {
                1
            } else {
                2
            }
        }
        "set" => {
            if !is_proto {
                3
            } else if has_own(vm, target_id, "buffer") {
                1
            } else {
                2
            }
        }
        "parse" => {
            if header.kind == ObjectKind::NativeFn {
                1
            } else {
                2
            }
        }
        _ => length_by_name(name).unwrap_or(0),
    }
}

fn length_by_name(name: &str) -> Option<u32> {
    static SORTED: OnceLock<Vec<(&'static str, u32)>> = OnceLock::new();
    let table = SORTED.get_or_init(|| {
        let mut entries = NAME_LENGTHS.to_vec();
        entries.sort_unstable_by_key(|&(entry, _)| entry);
        entries
    });
    table
        .binary_search_by(|&(entry, _)| entry.cmp(name))
        .ok()
        .map(|index| table[index].1)
}

fn native_name(vm: &Vm, atom: Atom) -> String {
    if let Some(id) = atom.symbol_id() {
        return symbol_name(id)
            .map(|(name, _)| format!("[Symbol.{name}]"))
            .unwrap_or_else(|| "[Symbol]".to_owned());
    }
    vm.atoms.resolve(atom).unwrap_or("").to_owned()
}

fn existing_text(vm: &Vm, id: ObjectId, name_atom: Atom) -> Option<String> {
    let entry = own_entry(vm, id, name_atom)?;
    let string_id = entry.value.as_string()?;
    Some(vm.heap.strings.to_rust_string_lossy(string_id))
}

fn existing_length(vm: &Vm, id: ObjectId, length_atom: Atom) -> Option<u32> {
    let value = own_entry(vm, id, length_atom)?.value;
    if let Some(int) = value.as_i32() {
        return u32::try_from(int).ok();
    }
    let number = value.as_f64()?;
    let valid = number.is_finite() && number >= 0.0 && number.fract() == 0.0;
    valid.then_some(number as u32)
}

fn is_constructible(vm: &Vm, id: ObjectId, atom: Atom, atoms: MetaAtoms) -> bool {
    if atom.symbol_id().is_none() {
        match vm.atoms.resolve(atom) {
            Some("Symbol" | "BigInt") => return false,
            Some("Proxy") => return true,
            _ => {}
        }
    }
    own_entry(vm, id, atoms.prototype).is_some()
}

fn normalize_native(vm: &mut Vm, id: ObjectId, atom: Atom, atoms: MetaAtoms) {
    let has_metadata = [atoms.name, atoms.length]
        .iter()
        .all(|&key| own_entry(vm, id, key).is_some_and(|entry| !entry.flags.is_accessor()));
    if is_constructible(vm, id, atom, atoms) {
        mark_constructible(vm, Value::from_object(id));
    } else {
        mark_non_constructible(vm, Value::from_object(id));
    }
    if has_metadata {
        return;
    }
    let name = existing_text(vm, id, atoms.name).unwrap_or_else(|| native_name(vm, atom));
    let length =
        existing_length(vm, id, atoms.length).unwrap_or_else(|| length_by_name(&name).unwrap_or(0));
    set_function_metadata(vm, Value::from_object(id), &name, length, atoms);
}

/// Installs own `name`/`length` and constructor flags on every native function.
pub(crate) fn normalize_native_metadata(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) {
    let atoms = meta_atoms(vm);
    for index in 0..vm.native_objects.len() {
        let Some(value) = vm.native_objects.get(index).copied() else {
            continue;
        };
        let Some(id) = value.as_object() else {
            continue;
        };
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::NativeFn {
            continue;
        }
        let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
            continue;
        };
        normalize_native(vm, id, native.name, atoms);
    }
}

const NAME_LENGTHS: &[(&str, u32)] = &[
    ("__defineGetter__", 2),
    ("__defineSetter__", 2),
    ("__lookupGetter__", 1),
    ("__lookupSetter__", 1),
    ("abs", 1),
    ("acos", 1),
    ("acosh", 1),
    ("add", 1),
    ("AggregateError", 2),
    ("all", 1),
    ("allSettled", 1),
    ("anchor", 1),
    ("any", 1),
    ("apply", 2),
    ("Array", 1),
    ("ArrayBuffer", 1),
    ("asin", 1),
    ("asinh", 1),
    ("asIntN", 2),
    ("assign", 2),
    ("asUintN", 2),
    ("at", 1),
    ("atan", 1),
    ("atan2", 2),
    ("atanh", 1),
    ("big", 0),
    ("BigInt", 1),
    ("BigInt64Array", 3),
    ("BigUint64Array", 3),
    ("blink", 0),
    ("bold", 0),
    ("Boolean", 1),
    ("catch", 1),
    ("cbrt", 1),
    ("ceil", 1),
    ("charAt", 1),
    ("charCodeAt", 1),
    ("clear", 0),
    ("clz32", 1),
    ("codePointAt", 1),
    ("compile", 2),
    ("concat", 1),
    ("construct", 2),
    ("copyWithin", 2),
    ("cos", 1),
    ("cosh", 1),
    ("create", 2),
    ("DataView", 1),
    ("Date", 7),
    ("decodeURI", 1),
    ("decodeURIComponent", 1),
    ("defineProperties", 2),
    ("defineProperty", 3),
    ("delete", 1),
    ("deleteProperty", 2),
    ("difference", 1),
    ("deref", 0),
    ("encodeURI", 1),
    ("encodeURIComponent", 1),
    ("endsWith", 1),
    ("entries", 0),
    ("Error", 1),
    ("escape", 1),
    ("eval", 1),
    ("EvalError", 1),
    ("every", 1),
    ("exec", 1),
    ("exp", 1),
    ("expm1", 1),
    ("f16round", 1),
    ("fill", 1),
    ("filter", 1),
    ("FinalizationRegistry", 1),
    ("finally", 1),
    ("find", 1),
    ("findIndex", 1),
    ("findLast", 1),
    ("findLastIndex", 1),
    ("fixed", 0),
    ("flat", 0),
    ("flatMap", 1),
    ("Float16Array", 3),
    ("Float32Array", 3),
    ("Float64Array", 3),
    ("floor", 1),
    ("fontcolor", 1),
    ("fontsize", 1),
    ("for", 1),
    ("forEach", 1),
    ("freeze", 1),
    ("from", 1),
    ("fromBase64", 1),
    ("fromCharCode", 1),
    ("fromCodePoint", 1),
    ("fromEntries", 1),
    ("fromHex", 1),
    ("fround", 1),
    ("Function", 1),
    ("get", 1),
    ("getDate", 0),
    ("getDay", 0),
    ("getFullYear", 0),
    ("getHours", 0),
    ("getMilliseconds", 0),
    ("getMinutes", 0),
    ("getMonth", 0),
    ("getOwnPropertyDescriptor", 2),
    ("getOwnPropertyDescriptors", 1),
    ("getOwnPropertyNames", 1),
    ("getOwnPropertySymbols", 1),
    ("getPrototypeOf", 1),
    ("getSeconds", 0),
    ("getTime", 0),
    ("getTimezoneOffset", 0),
    ("getUTCDate", 0),
    ("getUTCDay", 0),
    ("getUTCFullYear", 0),
    ("getUTCHours", 0),
    ("getUTCMilliseconds", 0),
    ("getUTCMinutes", 0),
    ("getUTCMonth", 0),
    ("getUTCSeconds", 0),
    ("getYear", 0),
    ("groupBy", 2),
    ("grow", 1),
    ("has", 1),
    ("hasOwn", 2),
    ("hasOwnProperty", 1),
    ("hypot", 2),
    ("imul", 2),
    ("includes", 1),
    ("indexOf", 1),
    ("Int16Array", 3),
    ("Int32Array", 3),
    ("Int8Array", 3),
    ("intersection", 1),
    ("is", 2),
    ("isArray", 1),
    ("isDisjointFrom", 1),
    ("isError", 1),
    ("isExtensible", 1),
    ("isFinite", 1),
    ("isFrozen", 1),
    ("isInteger", 1),
    ("isNaN", 1),
    ("isPrototypeOf", 1),
    ("isRawJSON", 1),
    ("isSafeInteger", 1),
    ("isSealed", 1),
    ("isSubsetOf", 1),
    ("isSupersetOf", 1),
    ("isView", 1),
    ("isWellFormed", 0),
    ("italics", 0),
    ("join", 1),
    ("keyFor", 1),
    ("keys", 0),
    ("lastIndexOf", 1),
    ("link", 1),
    ("localeCompare", 1),
    ("log", 1),
    ("log10", 1),
    ("log1p", 1),
    ("log2", 1),
    ("map", 1),
    ("Map", 0),
    ("match", 1),
    ("matchAll", 1),
    ("max", 2),
    ("min", 2),
    ("normalize", 0),
    ("now", 0),
    ("Number", 1),
    ("Object", 1),
    ("of", 0),
    ("other", 1),
    ("ownKeys", 1),
    ("padEnd", 1),
    ("padStart", 1),
    ("parse", 1),
    ("parseFloat", 1),
    ("parseInt", 2),
    ("pop", 0),
    ("pow", 2),
    ("preventExtensions", 1),
    ("Promise", 1),
    ("propertyIsEnumerable", 1),
    ("Proxy", 2),
    ("push", 1),
    ("queueMicrotask", 1),
    ("race", 1),
    ("random", 0),
    ("RangeError", 1),
    ("raw", 1),
    ("rawJSON", 1),
    ("reduce", 1),
    ("reduceRight", 1),
    ("ReferenceError", 1),
    ("RegExp", 2),
    ("register", 2),
    ("reject", 1),
    ("repeat", 1),
    ("replace", 2),
    ("replaceAll", 2),
    ("resize", 1),
    ("resolve", 1),
    ("reverse", 0),
    ("revocable", 2),
    ("round", 1),
    ("seal", 1),
    ("search", 1),
    ("set", 2),
    ("Set", 0),
    ("setDate", 1),
    ("setFromBase64", 1),
    ("setFromHex", 1),
    ("setFullYear", 3),
    ("setHours", 4),
    ("setMilliseconds", 1),
    ("setMinutes", 3),
    ("setMonth", 2),
    ("setPrototypeOf", 2),
    ("setSeconds", 2),
    ("setTime", 1),
    ("setUTCDate", 1),
    ("setUTCFullYear", 3),
    ("setUTCHours", 4),
    ("setUTCMilliseconds", 1),
    ("setUTCMinutes", 3),
    ("setUTCMonth", 2),
    ("setUTCSeconds", 2),
    ("setYear", 1),
    ("SharedArrayBuffer", 1),
    ("shift", 0),
    ("sign", 1),
    ("sin", 1),
    ("sinh", 1),
    ("slice", 2),
    ("small", 0),
    ("some", 1),
    ("sort", 1),
    ("splice", 2),
    ("split", 2),
    ("sqrt", 1),
    ("startsWith", 1),
    ("strike", 0),
    ("String", 1),
    ("stringify", 3),
    ("sub", 0),
    ("subarray", 2),
    ("substr", 2),
    ("substring", 2),
    ("sup", 0),
    ("SuppressedError", 3),
    ("Symbol", 0),
    ("symmetricDifference", 1),
    ("SyntaxError", 1),
    ("tan", 1),
    ("tanh", 1),
    ("test", 1),
    ("then", 2),
    ("toBase64", 0),
    ("toDateString", 0),
    ("toExponential", 1),
    ("toFixed", 1),
    ("toHex", 0),
    ("toISOString", 0),
    ("toJSON", 1),
    ("toLocaleDateString", 0),
    ("toLocaleLowerCase", 0),
    ("toLocaleString", 0),
    ("toLocaleTimeString", 0),
    ("toLocaleUpperCase", 0),
    ("toLowerCase", 0),
    ("toPrecision", 1),
    ("toReversed", 0),
    ("toSorted", 1),
    ("toSpliced", 2),
    ("toString", 0),
    ("toTimeString", 0),
    ("toUpperCase", 0),
    ("toUTCString", 0),
    ("toWellFormed", 0),
    ("transfer", 0),
    ("transferToFixedLength", 0),
    ("trim", 0),
    ("trimEnd", 0),
    ("trimStart", 0),
    ("trunc", 1),
    ("try", 1),
    ("TypeError", 1),
    ("Uint16Array", 3),
    ("Uint32Array", 3),
    ("Uint8Array", 3),
    ("Uint8ClampedArray", 3),
    ("unescape", 1),
    ("union", 1),
    ("unregister", 1),
    ("unshift", 1),
    ("URIError", 1),
    ("UTC", 7),
    ("valueOf", 0),
    ("values", 0),
    ("WeakMap", 0),
    ("WeakRef", 1),
    ("WeakSet", 0),
    ("with", 2),
    ("withResolvers", 0),
    ("[Symbol.iterator]", 0),
    ("[Symbol.asyncIterator]", 0),
    ("[Symbol.toPrimitive]", 1),
    ("[Symbol.hasInstance]", 1),
    ("[Symbol.match]", 1),
    ("[Symbol.matchAll]", 1),
    ("[Symbol.replace]", 2),
    ("[Symbol.search]", 1),
    ("[Symbol.split]", 2),
    ("[Symbol.dispose]", 0),
    ("[Symbol.asyncDispose]", 0),
];

#[cfg(test)]
mod tests {
    #[test]
    fn native_metadata_survives_normalization() {
        let source = r#"
            var name = Object.getOwnPropertyDescriptor(console.log, 'name');
            var length = Object.getOwnPropertyDescriptor(console.log, 'length');
            var ctor = true;
            try { Reflect.construct(function () {}, [], console.log); } catch (e) { ctor = false; }
            [console.log.name, console.log.length, name.writable, name.enumerable,
             name.configurable, length.writable, length.enumerable, length.configurable,
             ctor, Iterator.prototype.map.name, Iterator.prototype.map.length,
             Object.getOwnPropertyDescriptor(Iterator.prototype.map, 'name').configurable].join('|')
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("metadata"),
            "log|0|false|false|true|false|false|true|false|map|1|true"
        );
    }
}
