// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Module namespace objects: native Rust eager and deferred proxies over live bindings.

use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::object::{define_data, own_entry};
use crate::builtins::proxy::same_value;
use crate::builtins::symbol::SYMBOL_TO_STRING_TAG;
use crate::builtins::{fresh_object, make_array_owned, sval, with_roots};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ObjHeader, ObjectKind, ProxyData, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::module::graph::{BindingName, ModuleGraph, ModuleId};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::ops::value_to_atom;
use crate::vm::property_cold::define_hidden_slot;
use crate::vm::{NativeFnPtr, Vm, define_own_property, get_property, prevent_extensions};

type Res<T> = Result<T, JsError>;

const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;
const NS_MAP_SLOT: &str = "\0ksModNsMap";
const NS_KEYS_SLOT: &str = "\0ksModNsKeys";
const NS_DEFERRED_SLOT: &str = "\0ksModNsDeferred";
const NS_ENSURE_SLOT: &str = "\0ksModNsEnsure";
const NS_DONE_SLOT: &str = "\0ksModNsDone";

pub(crate) fn mangle_name(seed: u32, module: ModuleId, atom: Atom) -> String {
    format!("\0ksm${seed}${}${}", module.0, atom.0)
}
pub(crate) fn ns_name(seed: u32, module: ModuleId) -> String {
    format!("\0ksn${seed}${}", module.0)
}
pub(crate) fn dns_name(seed: u32, module: ModuleId) -> String {
    format!("\0ksd${seed}${}", module.0)
}
/// Whether `name` is a NUL-prefixed module slot atom that stays off `globalThis`/`window`.
pub(crate) fn is_module_slot(name: &str) -> bool {
    ["\0ksm$", "\0ksn$", "\0ksd$", "\0kse$", "\0ksi$"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}
pub(crate) fn intern_module_slot_atom(vm: &mut Vm, name: &str) -> Atom {
    let atom = vm.atoms.intern(name);
    vm.mark_module_slot_atom(atom);
    atom
}
pub(crate) fn mangle_atom(vm: &mut Vm, seed: u32, module: ModuleId, atom: Atom) -> Atom {
    let name = mangle_name(seed, module, atom);
    intern_module_slot_atom(vm, &name)
}
pub(crate) fn ns_atom(vm: &mut Vm, seed: u32, module: ModuleId) -> Atom {
    let name = ns_name(seed, module);
    intern_module_slot_atom(vm, &name)
}
pub(crate) fn dns_atom(vm: &mut Vm, seed: u32, module: ModuleId) -> Atom {
    let name = dns_name(seed, module);
    intern_module_slot_atom(vm, &name)
}

fn bool_val(flag: bool) -> Value {
    if flag { Value::TRUE } else { Value::FALSE }
}

pub(crate) fn run_chunk(
    vm: &mut Vm,
    chunk: crate::value::ChunkId,
    host: &mut dyn HostHooks<Vm>,
) -> Res<Value> {
    let id = crate::vm::make_closure_value(vm, chunk);
    vm.call_value(Value::from_object(id), Value::UNDEFINED, &[], host)
}

fn hidden_slot_atom(vm: &mut Vm, name: &str) -> Atom {
    let raw = vm.atoms.intern(name);
    Atom::from_symbol(SymbolId(raw.0 | PRIVATE_SYMBOL_BIT))
}

fn read_slot(vm: &mut Vm, id: ObjectId, name: &str) -> Option<Value> {
    let atom = hidden_slot_atom(vm, name);
    own_entry(vm, id, atom).map(|entry| entry.value)
}

fn write_slot(vm: &mut Vm, id: ObjectId, name: &str, value: Value) -> Res<()> {
    let atom = hidden_slot_atom(vm, name);
    define_hidden_slot(vm, id, atom, value)
}

fn is_deferred_handler(vm: &mut Vm, handler_id: ObjectId) -> bool {
    read_slot(vm, handler_id, NS_DEFERRED_SLOT) == Some(Value::TRUE)
}

fn tag_text(deferred: bool) -> &'static str {
    if deferred {
        "Deferred Module"
    } else {
        "Module"
    }
}

fn ensure_deferred(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, handler_id: ObjectId) -> Res<()> {
    if read_slot(vm, handler_id, NS_DONE_SLOT) == Some(Value::TRUE) {
        return Ok(());
    }
    let Some(helper) = read_slot(vm, handler_id, NS_ENSURE_SLOT) else {
        return Ok(());
    };
    if helper.is_undefined() {
        return Ok(());
    }
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(handler_id));
        vm.root_temp(helper);
        vm.call_value(helper, Value::UNDEFINED, &[], host)?;
        write_slot(vm, handler_id, NS_DONE_SLOT, Value::TRUE)
    })
}

fn lookup_export_slot(vm: &mut Vm, handler_id: ObjectId, key: Atom) -> Option<Atom> {
    let map_id = read_slot(vm, handler_id, NS_MAP_SLOT)?.as_object()?;
    let raw = own_entry(vm, map_id, key)?.value.as_f64()?;
    if raw < 0.0 || raw > f64::from(u32::MAX) {
        return None;
    }
    Some(Atom(raw as u32))
}

fn read_module_binding(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, slot_atom: Atom) -> Res<Value> {
    if let Some(&(ns_atom, prop_atom)) = vm.live_globals.get(&slot_atom) {
        let Some(namespace) = vm.global_binding(ns_atom).map(|b| b.value) else {
            return Err(JsError::new(
                ErrorKind::ReferenceError,
                "Cannot access module binding before initialization",
            ));
        };
        return get_property(vm, host, namespace, prop_atom);
    }
    let Some(binding) = vm.global_binding(slot_atom) else {
        return Err(JsError::new(
            ErrorKind::ReferenceError,
            "Cannot access module binding before initialization",
        ));
    };
    if !binding.defined {
        return Err(JsError::new(
            ErrorKind::ReferenceError,
            "Cannot access module binding before initialization",
        ));
    }
    Ok(binding.value)
}

fn make_desc(vm: &mut Vm, value: Value, open: bool) -> Res<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            None,
        );
        let obj = Value::from_object(id);
        vm.root_temp(obj);
        let open_val = bool_val(open);
        let value_atom = vm.atoms.intern("value");
        let writable_atom = vm.atoms.intern("writable");
        let enumerable_atom = vm.atoms.intern("enumerable");
        let configurable_atom = vm.atoms.intern("configurable");
        let _ = define_data(vm, id, value_atom, value, PropertyFlags::DEFAULT)?;
        let _ = define_data(vm, id, writable_atom, open_val, PropertyFlags::DEFAULT)?;
        let _ = define_data(vm, id, enumerable_atom, open_val, PropertyFlags::DEFAULT)?;
        let _ = define_data(
            vm,
            id,
            configurable_atom,
            Value::FALSE,
            PropertyFlags::DEFAULT,
        )?;
        Ok(obj)
    })
}

fn accepts_descriptor(vm: &mut Vm, desc_val: Value, expected: Value, open: bool) -> bool {
    let Some(desc_id) = desc_val.as_object() else {
        return false;
    };
    let get_atom = vm.atoms.intern("get");
    let set_atom = vm.atoms.intern("set");
    if own_entry(vm, desc_id, get_atom).is_some() || own_entry(vm, desc_id, set_atom).is_some() {
        return false;
    }
    let configurable_atom = vm.atoms.intern("configurable");
    if let Some(entry) = own_entry(vm, desc_id, configurable_atom)
        && entry.value != Value::FALSE
    {
        return false;
    }
    let open_val = bool_val(open);
    let enumerable_atom = vm.atoms.intern("enumerable");
    if let Some(entry) = own_entry(vm, desc_id, enumerable_atom)
        && entry.value != open_val
    {
        return false;
    }
    let writable_atom = vm.atoms.intern("writable");
    if let Some(entry) = own_entry(vm, desc_id, writable_atom)
        && entry.value != open_val
    {
        return false;
    }
    let value_atom = vm.atoms.intern("value");
    if let Some(entry) = own_entry(vm, desc_id, value_atom) {
        return same_value(vm, entry.value, expected);
    }
    true
}

fn handler_id_of(this: Value) -> Res<ObjectId> {
    this.as_object()
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "namespace handler missing"))
}

fn trap_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Res<Value> {
    let handler_id = handler_id_of(this)?;
    let deferred = is_deferred_handler(vm, handler_id);
    let key = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    if key.as_symbol() == Some(SYMBOL_TO_STRING_TAG) {
        return Ok(sval(vm, tag_text(deferred)));
    }
    if key.is_symbol() {
        return Ok(Value::UNDEFINED);
    }
    let atom = value_to_atom(vm, host, key)?;
    if deferred && atom != vm.atom_then {
        ensure_deferred(vm, host, handler_id)?;
    }
    match lookup_export_slot(vm, handler_id, atom) {
        Some(slot_atom) => read_module_binding(vm, host, slot_atom),
        None => Ok(Value::UNDEFINED),
    }
}

fn trap_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Res<Value> {
    let handler_id = handler_id_of(this)?;
    if !is_deferred_handler(vm, handler_id) {
        let key = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        if !key.is_symbol() {
            let atom = value_to_atom(vm, host, key)?;
            if let Some(slot_atom) = lookup_export_slot(vm, handler_id, atom) {
                let _ = read_module_binding(vm, host, slot_atom)?;
            }
        }
    }
    Ok(Value::FALSE)
}

fn trap_has(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Res<Value> {
    let handler_id = handler_id_of(this)?;
    let deferred = is_deferred_handler(vm, handler_id);
    let key = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    if key.as_symbol() == Some(SYMBOL_TO_STRING_TAG) {
        return Ok(Value::TRUE);
    }
    if key.is_symbol() {
        return Ok(Value::FALSE);
    }
    let atom = value_to_atom(vm, host, key)?;
    if deferred && atom != vm.atom_then {
        ensure_deferred(vm, host, handler_id)?;
    }
    Ok(bool_val(lookup_export_slot(vm, handler_id, atom).is_some()))
}

fn trap_delete_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Res<Value> {
    let handler_id = handler_id_of(this)?;
    let deferred = is_deferred_handler(vm, handler_id);
    let key = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    if key.as_symbol() == Some(SYMBOL_TO_STRING_TAG) {
        return Ok(Value::FALSE);
    }
    if key.is_symbol() {
        return Ok(Value::TRUE);
    }
    let atom = value_to_atom(vm, host, key)?;
    if deferred && atom != vm.atom_then {
        ensure_deferred(vm, host, handler_id)?;
    }
    Ok(bool_val(lookup_export_slot(vm, handler_id, atom).is_none()))
}

fn trap_own_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Res<Value> {
    let handler_id = handler_id_of(this)?;
    if is_deferred_handler(vm, handler_id) {
        ensure_deferred(vm, host, handler_id)?;
    }
    read_slot(vm, handler_id, NS_KEYS_SLOT)
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "namespace keys missing"))
}

fn trap_get_own_property_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Res<Value> {
    let handler_id = handler_id_of(this)?;
    let deferred = is_deferred_handler(vm, handler_id);
    let key = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    if key.as_symbol() == Some(SYMBOL_TO_STRING_TAG) {
        let tag = sval(vm, tag_text(deferred));
        return make_desc(vm, tag, false);
    }
    if key.is_symbol() {
        return Ok(Value::UNDEFINED);
    }
    let atom = value_to_atom(vm, host, key)?;
    if deferred && atom != vm.atom_then {
        ensure_deferred(vm, host, handler_id)?;
    }
    match lookup_export_slot(vm, handler_id, atom) {
        Some(slot_atom) => {
            let value = read_module_binding(vm, host, slot_atom)?;
            make_desc(vm, value, true)
        }
        None => Ok(Value::UNDEFINED),
    }
}

fn trap_define_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Res<Value> {
    let handler_id = handler_id_of(this)?;
    let deferred = is_deferred_handler(vm, handler_id);
    let key = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let desc = args.get(2).copied().unwrap_or(Value::UNDEFINED);
    if key.as_symbol() == Some(SYMBOL_TO_STRING_TAG) {
        let tag = sval(vm, tag_text(deferred));
        return Ok(bool_val(accepts_descriptor(vm, desc, tag, false)));
    }
    if key.is_symbol() {
        return Ok(Value::FALSE);
    }
    let atom = value_to_atom(vm, host, key)?;
    if deferred && atom != vm.atom_then {
        ensure_deferred(vm, host, handler_id)?;
    }
    match lookup_export_slot(vm, handler_id, atom) {
        Some(slot_atom) => {
            let value = read_module_binding(vm, host, slot_atom)?;
            Ok(bool_val(accepts_descriptor(vm, desc, value, true)))
        }
        None => Ok(Value::FALSE),
    }
}

fn trap_get_prototype_of(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Res<Value> {
    Ok(Value::NULL)
}

fn trap_set_prototype_of(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Res<Value> {
    let proto = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    Ok(bool_val(proto.is_null()))
}

fn trap_is_extensible(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Res<Value> {
    Ok(Value::FALSE)
}

fn trap_prevent_extensions(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Res<Value> {
    Ok(Value::TRUE)
}

fn cached_trap(vm: &mut Vm, cache_key: &str, prop_name: &str, func: NativeFnPtr) -> Value {
    let cache_atom = vm.atoms.intern(cache_key);
    vm.mark_module_slot_atom(cache_atom);
    if let Some(value) = vm.hidden_global(cache_atom) {
        return value;
    }
    let fn_atom = vm.atoms.intern(prop_name);
    let native = vm.register_native(fn_atom, func);
    vm.declare_hidden(cache_atom, native);
    native
}

const NS_TRAPS: [(&str, &str, NativeFnPtr); 11] = [
    ("\0ks_mod_ns_get", "get", trap_get),
    ("\0ks_mod_ns_set", "set", trap_set),
    ("\0ks_mod_ns_has", "has", trap_has),
    (
        "\0ks_mod_ns_deleteProperty",
        "deleteProperty",
        trap_delete_property,
    ),
    ("\0ks_mod_ns_ownKeys", "ownKeys", trap_own_keys),
    (
        "\0ks_mod_ns_getOwnPropertyDescriptor",
        "getOwnPropertyDescriptor",
        trap_get_own_property_descriptor,
    ),
    (
        "\0ks_mod_ns_defineProperty",
        "defineProperty",
        trap_define_property,
    ),
    (
        "\0ks_mod_ns_getPrototypeOf",
        "getPrototypeOf",
        trap_get_prototype_of,
    ),
    (
        "\0ks_mod_ns_setPrototypeOf",
        "setPrototypeOf",
        trap_set_prototype_of,
    ),
    (
        "\0ks_mod_ns_isExtensible",
        "isExtensible",
        trap_is_extensible,
    ),
    (
        "\0ks_mod_ns_preventExtensions",
        "preventExtensions",
        trap_prevent_extensions,
    ),
];

fn push_unique(out: &mut Vec<String>, name: &str) {
    if !out.iter().any(|seen| seen == name) {
        out.push(name.to_owned());
    }
}

fn collect_exports_rec(graph: &ModuleGraph, id: ModuleId, out: &mut Vec<String>) -> Res<()> {
    let mut seen = Vec::new();
    let mut work = vec![(id, true)];
    while let Some((current, root)) = work.pop() {
        if seen.contains(&current) {
            continue;
        }
        seen.push(current);
        let (names, star_targets) = {
            let record = graph.record(current);
            let local = record
                .info
                .local_exports
                .iter()
                .map(|entry| entry.0.clone());
            let indirect = record
                .info
                .indirect_exports
                .iter()
                .map(|entry| entry.0.clone());
            let names: Vec<String> = local.chain(indirect).collect();
            let mut star_targets = Vec::new();
            for &request in &record.info.star_exports {
                if let Some(Some(target)) = record.requested_modules.get(request).copied() {
                    star_targets.push(target);
                }
            }
            (names, star_targets)
        };
        for name in names {
            if root || name != "default" {
                push_unique(out, &name);
            }
        }
        for target in star_targets.into_iter().rev() {
            work.push((target, false));
        }
    }
    Ok(())
}

pub(crate) fn collect_export_names(graph: &ModuleGraph, id: ModuleId) -> Res<Vec<String>> {
    let mut raw = Vec::new();
    collect_exports_rec(graph, id, &mut raw)?;
    let mut names = Vec::new();
    for name in raw {
        if names.contains(&name) {
            continue;
        }
        if let Ok(Some(_)) = graph.resolve_export(id, name.as_str()) {
            names.push(name);
        }
    }
    crate::cold_sort::cold_sort_strings_utf16(&mut names);
    Ok(names)
}

/// Makes the target of the proxy. The proxy checks what the handler answers against it.
fn build_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    names: &[String],
    tag: Value,
) -> Res<Value> {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = None;
    let target = Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header));
    vm.root_temp(target);
    let fixed = PropDesc::data(tag, false, false, false);
    let live = PropDesc::data(Value::UNDEFINED, true, true, false);
    let tag_key = Value::from_symbol(SYMBOL_TO_STRING_TAG);
    let mut defined = define_own_property(vm, host, target, tag_key, &fixed)?;
    for name in names {
        let key = sval(vm, name);
        vm.root_temp(key);
        defined &= define_own_property(vm, host, target, key, &live)?;
    }
    defined &= prevent_extensions(vm, host, target)?;
    debug_assert!(defined, "namespace target");
    Ok(target)
}

/// Builds a native-Rust proxy handler and wraps `target` without synthesizing JS source.
fn build_namespace_proxy(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
    deferred_helper: Option<Value>,
) -> Res<Value> {
    let deferred = deferred_helper.is_some();
    with_roots(vm, |vm| {
        if let Some(helper) = deferred_helper {
            vm.root_temp(helper);
        }
        let tag = sval(vm, tag_text(deferred));
        vm.root_temp(tag);
        let target = build_target(vm, host, names, tag)?;

        let map_id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class0,
            ShapeId::EMPTY,
            None,
        );
        let map_val = Value::from_object(map_id);
        vm.root_temp(map_val);

        let mut key_vals = Vec::with_capacity(names.len().saturating_add(1));
        for name in names {
            let resolved = graph
                .resolve_export(id, name)?
                .ok_or_else(|| JsError::new(ErrorKind::InternalError, "unresolved export"))?;
            let slot_atom = match resolved.binding {
                BindingName::Name(atom) => mangle_atom(vm, seed, resolved.module, atom),
                BindingName::Namespace => ns_atom(vm, seed, resolved.module),
                BindingName::DeferredNamespace => dns_atom(vm, seed, resolved.module),
            };
            let key_val = sval(vm, name);
            vm.root_temp(key_val);
            let key_atom = value_to_atom(vm, host, key_val)?;
            define_hidden_slot(
                vm,
                map_id,
                key_atom,
                Value::from_number(f64::from(slot_atom.0)),
            )?;
            key_vals.push(key_val);
        }
        key_vals.push(Value::from_symbol(SYMBOL_TO_STRING_TAG));
        let keys_array = make_array_owned(vm, key_vals)?;
        if let Some(keys_id) = keys_array.as_object() {
            let mut header = vm.heap.header(keys_id);
            header.proto = None;
            vm.heap.set_header(keys_id, &header);
        }
        vm.root_temp(keys_array);

        let handler_id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class0,
            ShapeId::EMPTY,
            None,
        );
        let handler = Value::from_object(handler_id);
        vm.root_temp(handler);
        write_slot(vm, handler_id, NS_MAP_SLOT, map_val)?;
        write_slot(vm, handler_id, NS_KEYS_SLOT, keys_array)?;
        write_slot(vm, handler_id, NS_DEFERRED_SLOT, bool_val(deferred))?;
        write_slot(
            vm,
            handler_id,
            NS_ENSURE_SLOT,
            deferred_helper.unwrap_or(Value::UNDEFINED),
        )?;
        write_slot(vm, handler_id, NS_DONE_SLOT, Value::FALSE)?;

        for &(cache_key, prop_name, func) in &NS_TRAPS {
            let trap = cached_trap(vm, cache_key, prop_name, func);
            vm.root_temp(trap);
            let prop_atom = vm.atoms.intern(prop_name);
            let _ = define_data(vm, handler_id, prop_atom, trap, PropertyFlags::DEFAULT)?;
        }

        let header = ObjHeader::new(ObjectKind::Ordinary);
        let object = vm.heap.alloc_object(SlabClass::Class0, header);
        let raw = vm.heap.proxies.alloc_raw(ProxyData::new(target, handler));
        let mut patched = vm.heap.header(object);
        patched.kind = ObjectKind::Proxy;
        patched.shape = ShapeId::PROXY;
        patched.payload = u64::from(raw);
        vm.heap.set_header(object, &patched);
        vm.heap.keep_alive_until_job_end(Value::from_object(object));
        Ok(Value::from_object(object))
    })
}

pub(crate) fn build_namespace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
) -> Res<Value> {
    build_namespace_proxy(vm, host, seed, graph, id, names, None)
}

pub(crate) fn build_deferred_namespace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    names: &[String],
    ensure_helper: Value,
) -> Res<Value> {
    build_namespace_proxy(vm, host, seed, graph, id, names, Some(ensure_helper))
}
