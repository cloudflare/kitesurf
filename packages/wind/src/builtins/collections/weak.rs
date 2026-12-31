// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `WeakMap`, `WeakSet`, `WeakRef`, and `FinalizationRegistry`.

use alloc::boxed::Box;

use crate::atom::Atom;
use crate::builtins::meta::{MethodSpec, install_method_one, install_methods};
use crate::builtins::{FALSE, R, TRUE, arg, ctor, err};
use crate::error::ErrorKind;
use crate::heap::{FinalizationRegistration, FinalizationRegistryData, ObjectKind, WeakRefData};
use crate::shape::PropertyFlags;
use crate::value::Value;
use crate::vm::{NativeFnPtr, Vm};

use super::iterable_fast::capture_array_iterator_originals;

pub(super) use super::shared::{
    ACCESSOR_FLAGS, CollectionKind, HIDDEN_ITER_PROTO, Host, METHOD_FLAGS, Sink, SYMBOL_ITERATOR,
    alloc_payload_object, bool_value, construct_collection, create_shaped_proto, ctor_proto,
    global_proto, hidden_slot_atom, is_callable_value, require_new, set_proto_entry,
    this_object_payload, this_payload,
};
pub(crate) use super::shared::{
    MAP_ENTRIES, MAP_KEYS, MAP_VALUES, SET_ENTRIES, SET_VALUES, for_each_iterable,
};

pub(super) fn can_be_held_weakly(vm: &Vm, value: Value) -> bool {
    if value.as_object().is_some() {
        return true;
    }
    let Some(id) = value.as_symbol() else {
        return false;
    };
    match vm.heap.symbol(id) {
        Some(data) => !data.registered,
        None => id.is_well_known(),
    }
}

pub(super) fn weak_map_key_error() -> crate::error::JsError {
    err(ErrorKind::TypeError, "Invalid value used as weak map key")
}

pub(crate) const WEAK_MAP_CACHE_SLOTS: usize = 1024;

/// Caches WeakMap key lookups in a direct-mapped table so alternating reactive keys
/// skip both FxHashMap probing and single-entry cache revision on every read.
#[derive(Clone, Copy)]
pub(crate) struct WeakMapCacheEntry {
    pub(crate) tag: u64,
    pub(crate) value: Value,
}

impl WeakMapCacheEntry {
    pub(crate) const EMPTY: Self = Self {
        tag: 0,
        value: Value::EMPTY,
    };
}

/// Packs the WeakMap payload and object key into one tag so one compare rejects stale slots.
/// Tag zero stays reserved for empty entries because object keys are never zero.
#[inline(always)]
fn weak_cache_tag(map: u32, key_raw: u32) -> u64 {
    u64::from(map) | (u64::from(key_raw) << 32)
}

/// Mixes map and key ids into the fixed table so unrelated reactive targets spread apart.
/// Keeps alternating keys of one reactive map from evicting each other in hot loops.
#[inline(always)]
fn weak_cache_slot(map: u32, key_raw: u32) -> usize {
    let mixed = key_raw.wrapping_mul(0x9E37_79B1) ^ map.wrapping_mul(0x85EB_CA6B);
    ((mixed >> 18) as usize) & (WEAK_MAP_CACHE_SLOTS - 1)
}

pub(crate) fn weak_map_store(vm: &mut Vm, payload: u32, key: Value, value: Value) {
    if let Some(mut data) = vm.heap.weak_maps.get_raw_mut(payload) {
        data.entries.insert(key, value);
        data.last_key = key;
        data.last_value = value;
    }
    if let Some(key_id) = key.as_object()
        && vm.proto_cache.weak_cache_gc == vm.heap.gc_count()
        && let Some(table) = vm.proto_cache.weak_map_cache.as_deref_mut()
    {
        table[weak_cache_slot(payload, key_id.raw())] = WeakMapCacheEntry {
            tag: weak_cache_tag(payload, key_id.raw()),
            value,
        };
    }
}

pub(super) fn weak_map_get_value(vm: &Vm, payload: u32, key: Value) -> Option<Value> {
    let data = vm.heap.weak_maps.get_raw(payload)?;
    if data.last_key.to_bits() == key.to_bits() {
        return Some(data.last_value);
    }
    data.entries.get(&key).copied()
}

#[inline(always)]
pub(crate) fn weak_map_shortcut(vm: &mut Vm, this: Value, key: Value, has_only: bool) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let (kind, map) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::WeakMap {
        return Value::EMPTY;
    }
    let Some(key_id) = key.as_object() else {
        return Value::EMPTY;
    };
    let Some(data) = vm.heap.weak_maps.get_raw(map) else {
        return Value::EMPTY;
    };
    if data.last_key.to_bits() == key.to_bits() {
        return if has_only { TRUE } else { data.last_value };
    }
    let key_raw = key_id.raw();
    let tag = weak_cache_tag(map, key_raw);
    let slot = weak_cache_slot(map, key_raw);
    if vm.proto_cache.weak_cache_gc == vm.heap.gc_count()
        && let Some(table) = vm.proto_cache.weak_map_cache.as_deref()
    {
        let entry = table[slot];
        if entry.tag == tag {
            return if entry.value.is_empty() {
                if has_only { FALSE } else { Value::UNDEFINED }
            } else if has_only {
                TRUE
            } else {
                entry.value
            };
        }
    }
    weak_map_shortcut_miss(vm, map, key, tag, slot, has_only)
}

#[inline(never)]
fn weak_map_shortcut_miss(
    vm: &mut Vm,
    map: u32,
    key: Value,
    tag: u64,
    slot: usize,
    has_only: bool,
) -> Value {
    let Some(data) = vm.heap.weak_maps.get_raw(map) else {
        return Value::EMPTY;
    };
    let found = data.entries.get(&key).copied();
    let stored = found.unwrap_or(Value::EMPTY);
    let table = vm
        .proto_cache
        .weak_map_cache
        .get_or_insert_with(|| Box::new([WeakMapCacheEntry::EMPTY; WEAK_MAP_CACHE_SLOTS]));
    let gc = vm.heap.gc_count();
    if vm.proto_cache.weak_cache_gc != gc {
        table.fill(WeakMapCacheEntry::EMPTY);
        vm.proto_cache.weak_cache_gc = gc;
    }
    table[slot] = WeakMapCacheEntry { tag, value: stored };
    match found {
        Some(value) => {
            if has_only {
                TRUE
            } else {
                value
            }
        }
        None => {
            if has_only {
                FALSE
            } else {
                Value::UNDEFINED
            }
        }
    }
}

/// Checks `WeakSet.prototype.has` for object keys without entering `call_native_slow`.
/// Non-WeakSet receivers and non-object keys return `Value::EMPTY` for the full built-in.
#[inline(never)]
pub(crate) fn weak_set_shortcut(vm: &Vm, this: Value, key: Value) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let (kind, set) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::WeakSet || key.as_object().is_none() {
        return Value::EMPTY;
    }
    let found = vm
        .heap
        .weak_sets
        .get_raw(set)
        .is_some_and(|data| data.entries.contains(&key));
    bool_value(found)
}

/// Adds an object key to a `WeakSet` without entering `call_native_slow`.
/// Non-WeakSet receivers and non-object keys return `Value::EMPTY` for the full built-in.
#[inline(never)]
pub(crate) fn weak_set_add_shortcut(vm: &mut Vm, this: Value, key: Value) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let (kind, set) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::WeakSet || key.as_object().is_none() {
        return Value::EMPTY;
    }
    let inserted = vm.heap.weak_sets.mutate_bytes(set, |data| {
        let before_cap = data.entries.capacity();
        if !data.entries.insert(key) {
            return (false, None);
        }
        let after_cap = data.entries.capacity();
        let delta = (after_cap != before_cap).then(|| {
            let stride = core::mem::size_of::<Value>() + 1;
            (before_cap * stride, after_cap * stride)
        });
        (true, delta)
    });
    if inserted == Some(true) {
        vm.heap.weak_sets.note_write(set);
    }
    this
}

const WEAK_COLLECTION_METHODS: [&str; 7] = [
    "WeakMap.prototype.get",
    "WeakMap.prototype.set",
    "WeakMap.prototype.has",
    "WeakMap.prototype.delete",
    "WeakSet.prototype.add",
    "WeakSet.prototype.has",
    "WeakSet.prototype.delete",
];

#[optimize(size)]
fn weak_collection_op(
    vm: &mut Vm,
    _h: Host<'_>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    let index = usize::from(magic);
    if index >= WEAK_COLLECTION_METHODS.len() {
        return Err(err(
            ErrorKind::InternalError,
            "unknown weak collection method",
        ));
    }
    let method = WEAK_COLLECTION_METHODS[index];
    let key = arg(args, 0);
    match magic {
        0 => {
            let payload = this_payload(vm, this, ObjectKind::WeakMap, method)?;
            if !can_be_held_weakly(vm, key) {
                return Ok(Value::UNDEFINED);
            }
            Ok(weak_map_get_value(vm, payload, key).unwrap_or(Value::UNDEFINED))
        }
        1 => {
            let payload = this_payload(vm, this, ObjectKind::WeakMap, method)?;
            if !can_be_held_weakly(vm, key) {
                return Err(weak_map_key_error());
            }
            weak_map_store(vm, payload, key, arg(args, 1));
            Ok(this)
        }
        2 => {
            let payload = this_payload(vm, this, ObjectKind::WeakMap, method)?;
            let found =
                can_be_held_weakly(vm, key) && weak_map_get_value(vm, payload, key).is_some();
            Ok(bool_value(found))
        }
        3 => {
            let payload = this_payload(vm, this, ObjectKind::WeakMap, method)?;
            if !can_be_held_weakly(vm, key) {
                return Ok(FALSE);
            }
            let data = vm.heap.weak_maps.get_raw_mut(payload);
            let removed = data.and_then(|mut data| {
                if data.last_key.to_bits() == key.to_bits() {
                    data.last_key = Value::EMPTY;
                    data.last_value = Value::EMPTY;
                }
                data.entries.remove(&key)
            });
            if let Some(key_id) = key.as_object()
                && let Some(table) = vm.proto_cache.weak_map_cache.as_deref_mut()
            {
                let slot = &mut table[weak_cache_slot(payload, key_id.raw())];
                if slot.tag == weak_cache_tag(payload, key_id.raw()) {
                    *slot = WeakMapCacheEntry::EMPTY;
                }
            }
            Ok(bool_value(removed.is_some()))
        }
        4 => {
            let payload = this_payload(vm, this, ObjectKind::WeakSet, method)?;
            if !can_be_held_weakly(vm, key) {
                return Err(err(ErrorKind::TypeError, "Invalid value used in weak set"));
            }
            if let Some(mut data) = vm.heap.weak_sets.get_raw_mut(payload) {
                data.entries.insert(key);
            }
            Ok(this)
        }
        5 => {
            let payload = this_payload(vm, this, ObjectKind::WeakSet, method)?;
            if !can_be_held_weakly(vm, key) {
                return Ok(FALSE);
            }
            let data = vm.heap.weak_sets.get_raw(payload);
            Ok(bool_value(
                data.is_some_and(|data| data.entries.contains(&key)),
            ))
        }
        _ => {
            let payload = this_payload(vm, this, ObjectKind::WeakSet, method)?;
            if !can_be_held_weakly(vm, key) {
                return Ok(FALSE);
            }
            let data = vm.heap.weak_sets.get_raw_mut(payload);
            Ok(bool_value(
                data.is_some_and(|mut data| data.entries.remove(&key)),
            ))
        }
    }
}

const WEAK_REF_METHODS: [&str; 3] = [
    "WeakRef.prototype.deref",
    "FinalizationRegistry.prototype.register",
    "FinalizationRegistry.prototype.unregister",
];

#[optimize(size)]
fn weak_ref_op(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value], magic: u16) -> R<Value> {
    let index = usize::from(magic);
    if index >= WEAK_REF_METHODS.len() {
        return Err(err(
            ErrorKind::InternalError,
            "unknown weak reference method",
        ));
    }
    let method = WEAK_REF_METHODS[index];
    match magic {
        0 => {
            let payload = this_payload(vm, this, ObjectKind::WeakRef, method)?;
            let Some(value) = vm.heap.weak_refs.get_raw(payload).and_then(|d| d.target) else {
                return Ok(Value::UNDEFINED);
            };
            vm.keep_for_job(value);
            Ok(value)
        }
        1 => {
            let payload = this_payload(vm, this, ObjectKind::FinalizationRegistry, method)?;
            let target = arg(args, 0);
            if !can_be_held_weakly(vm, target) {
                return Err(err(
                    ErrorKind::TypeError,
                    "Invalid target for FinalizationRegistry",
                ));
            }
            let held = arg(args, 1);
            if Value::same_value(target, held) {
                return Err(err(ErrorKind::TypeError, "target and holdings must differ"));
            }
            let token = arg(args, 2);
            if !token.is_undefined() && !can_be_held_weakly(vm, token) {
                return Err(err(ErrorKind::TypeError, "Invalid unregisterToken"));
            }
            if let Some(mut data) = vm.heap.finalization_registries.get_raw_mut(payload) {
                data.registrations.push(FinalizationRegistration {
                    target,
                    held,
                    unregister_token: token,
                });
            }
            Ok(Value::UNDEFINED)
        }
        _ => {
            let payload = this_payload(vm, this, ObjectKind::FinalizationRegistry, method)?;
            let token = arg(args, 0);
            if !can_be_held_weakly(vm, token) {
                return Err(err(ErrorKind::TypeError, "Invalid unregisterToken"));
            }
            let Some(mut data) = vm.heap.finalization_registries.get_raw_mut(payload) else {
                return Ok(FALSE);
            };
            Ok(bool_value(data.unregister(token)))
        }
    }
}

fn weak_map_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    construct_collection(vm, host, CollectionKind::WeakMap, this, args)
}

fn weak_set_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    construct_collection(vm, host, CollectionKind::WeakSet, this, args)
}

#[optimize(size)]
fn weak_ref_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "WeakRef")?;
    let target = arg(args, 0);
    if !can_be_held_weakly(vm, target) {
        return Err(err(ErrorKind::TypeError, "WeakRef: invalid target"));
    }
    let proto = ctor_proto(vm, host, this, "WeakRef")?;
    vm.keep_for_job(target);
    let raw = vm.heap.weak_refs.alloc_raw(WeakRefData {
        target: Some(target),
    });
    Ok(alloc_payload_object(vm, ObjectKind::WeakRef, proto, raw))
}

#[optimize(size)]
fn finalization_registry_ctor(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    require_new(vm, this, "FinalizationRegistry")?;
    let callback = arg(args, 0);
    if !is_callable_value(vm, callback) {
        return Err(err(
            ErrorKind::TypeError,
            "FinalizationRegistry cleanup not callable",
        ));
    }
    let proto = ctor_proto(vm, host, this, "FinalizationRegistry")?;
    let base = vm.enter_roots();
    vm.root_temp(callback);
    let payload_raw = vm
        .heap
        .finalization_registries
        .alloc_raw(FinalizationRegistryData {
            cleanup: callback,
            ..FinalizationRegistryData::default()
        });
    let value = alloc_payload_object(vm, ObjectKind::FinalizationRegistry, proto, payload_raw);
    vm.exit_roots(base);
    Ok(value)
}

#[rustfmt::skip]
const WEAK_MAP_METHODS: [MethodSpec; 4] = [
    MethodSpec::magic("get", weak_collection_op, 0),
    MethodSpec::magic("set", weak_collection_op, 1),
    MethodSpec::magic("has", weak_collection_op, 2),
    MethodSpec::magic("delete", weak_collection_op, 3),
];
#[rustfmt::skip]
const WEAK_SET_METHODS: [MethodSpec; 3] = [
    MethodSpec::magic("add", weak_collection_op, 4),
    MethodSpec::magic("has", weak_collection_op, 5),
    MethodSpec::magic("delete", weak_collection_op, 6),
];
#[rustfmt::skip]
const WEAK_REF_METHOD_TABLE: [MethodSpec; 1] = [MethodSpec::magic("deref", weak_ref_op, 0)];
#[rustfmt::skip]
const FINALIZATION_METHODS: [MethodSpec; 2] = [
    MethodSpec::magic("register", weak_ref_op, 1),
    MethodSpec::magic("unregister", weak_ref_op, 2),
];

struct WeakTypeSpec {
    name: &'static str,
    ctor: NativeFnPtr,
    methods: &'static [MethodSpec],
    slot: u8,
}

const WEAK_TYPES: [WeakTypeSpec; 4] = [
    WeakTypeSpec {
        name: "WeakMap",
        ctor: weak_map_ctor,
        methods: &WEAK_MAP_METHODS,
        slot: 0,
    },
    WeakTypeSpec {
        name: "WeakSet",
        ctor: weak_set_ctor,
        methods: &WEAK_SET_METHODS,
        slot: 1,
    },
    WeakTypeSpec {
        name: "WeakRef",
        ctor: weak_ref_ctor,
        methods: &WEAK_REF_METHOD_TABLE,
        slot: 2,
    },
    WeakTypeSpec {
        name: "FinalizationRegistry",
        ctor: finalization_registry_ctor,
        methods: &FINALIZATION_METHODS,
        slot: 3,
    },
];

#[rustfmt::skip]
#[optimize(size)]
#[inline(never)]
pub(super) fn install(vm: &mut Vm, host: Host<'_>) {
    capture_array_iterator_originals(vm, host);
    let object_proto = vm.intrinsics.object_proto;
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    for spec in WEAK_TYPES {
        let proto = create_shaped_proto(vm, object_proto);
        match spec.slot {
            0 => vm.intrinsics.weak_map_proto = Some(proto),
            1 => vm.intrinsics.weak_set_proto = Some(proto),
            _ => {}
        }
        vm.root_temp(Value::from_object(proto));
        let ctor_value = ctor(vm, host, spec.name, spec.ctor, Some(proto));
        vm.root_temp(ctor_value);
        if let Some(id) = ctor_value.as_object() {
            let _ = crate::builtins::object::define_data(
                vm,
                id,
                Atom::PROTOTYPE,
                Value::from_object(proto),
                PropertyFlags::NONE,
            );
        }
        if spec.slot >= 2 {
            let tag = crate::builtins::sval(vm, spec.name);
            let _ = crate::builtins::object::define_data(
                vm,
                proto,
                tag_atom,
                tag,
                PropertyFlags::CONFIGURABLE,
            );
        }
        install_methods(vm, host, Value::from_object(proto), spec.methods);
        set_proto_entry(vm, proto, Atom::CONSTRUCTOR, METHOD_FLAGS, ctor_value);
        if spec.slot == 3 && vm.proposals {
            let cleanup = MethodSpec::direct("cleanupSome", super::finalization::cleanup_some);
            let _ = install_method_one(vm, host, Value::from_object(proto), cleanup);
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn constructors_read_new_target_prototype_before_arguments() {
        let rows: &[(&str, &str)] = &[
            (
                "class M extends Map { set(k,v){ return super.set(k,v*2) } }; var m=new M([[1,2]]); [m.get(1), m instanceof M, Object.getPrototypeOf(m)===M.prototype].join()",
                "4,true,true",
            ),
            (
                "class S extends Set { add(v){ return super.add(v*2) } }; var s=new S([1]); s.has(2)",
                "true",
            ),
            (
                "class W extends WeakMap { set(k,v){ return super.set(k,v*2) } }; var k={}; var m=new W([[k,2]]); m.get(k)",
                "4",
            ),
            (
                "class W extends WeakSet { add(v){ return super.add(v) } }; var o={}; var s=new W([o]); s.has(o)",
                "true",
            ),
            (
                "class M extends Map { set(){ throw 'setter throws' } }; var closed=false; var it={ [Symbol.iterator](){ return { next(){ return {value:['k','v'],done:false}; }, return(){ closed=true; return {}; } }; } }; var out='none'; try { new M(it); } catch(e) { out=String(e); } [out, closed].join()",
                "setter throws,true",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); var proto=Object.create(Map.prototype); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return proto;}}); var it={ get [Symbol.iterator](){ log.push('iter'); return function(){ return { next: function(){ return {done:true}; } }; }; } }; Reflect.construct(Map,[it],nt); log.join()",
                "proto,iter",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return 5;}}); var m=Reflect.construct(Map,[],nt); Object.getPrototypeOf(m)===Map.prototype",
                "true",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return Array.prototype;}}); Object.getPrototypeOf(Reflect.construct(WeakRef,[{}],nt))===Array.prototype",
                "true",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return Array.prototype;}}); Object.getPrototypeOf(Reflect.construct(FinalizationRegistry,[function(){}],nt))===Array.prototype",
                "true",
            ),
            #[cfg(feature = "local-disposable")]
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return Array.prototype;}}); Object.getPrototypeOf(Reflect.construct(DisposableStack,[],nt))===Array.prototype",
                "true",
            ),
            #[cfg(feature = "local-disposable")]
            (
                "var nt=(function(){}).bind(null); var calls=0; Object.defineProperty(nt,'prototype',{get:function(){calls++; throw new Error('boom');}}); var out; try{Reflect.construct(DisposableStack,[],nt); out='no';}catch(e){out=e.message;} [out,calls].join()",
                "boom,1",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Error.prototype;}}); Reflect.construct(Error,[{toString:function(){log.push('msg'); return 'm';}},{get cause(){log.push('cause'); return 1;}}],nt); log.join()",
                "proto,msg,cause",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return SuppressedError.prototype;}}); Reflect.construct(SuppressedError,[{},{},{toString:function(){log.push('msg'); return 'm';}},{get cause(){log.push('cause'); return 1;}}],nt); log.join()",
                "proto,msg",
            ),
            (
                "var order=0; function ao(n){ if(order!==n) throw new Error('order '+order+' expected '+n); order++; } var proxy=new Proxy(Error,{get:function(t,k){ if(k==='prototype'){ ao(0); return Error.prototype;} return t[k]; }}); new proxy({toString:function(){ao(1); return 'Argument';}}); order",
                "2",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return AggregateError.prototype;}}); Reflect.construct(AggregateError,[[],[],{get cause(){log.push('cause'); return 1;}}],nt); log.join()",
                "proto,cause",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return ArrayBuffer.prototype;}}); var opts={get maxByteLength(){log.push('max'); return undefined;}}; try{Reflect.construct(ArrayBuffer,[4294967297,opts],nt)}catch(e){log.push(e.name)}; log.join()",
                "max,proto,RangeError",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }
}
