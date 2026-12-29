// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Map`, `Set`, collection iterators, and ES2025 Set algebra builtins.

mod iterable_fast;
pub(crate) use iterable_fast::plain_array_values;
#[cfg(test)]
mod iterable_tests;
mod set_ops;
mod shared;

pub(crate) use iterable_fast::string_fast_path_ok;
pub(crate) use weak::for_each_iterable;

use crate::atom::Atom;
use crate::builtins::meta::{
    MethodImpl, MethodSpec, define_method_native, install_method_one, install_methods,
};
use crate::builtins::symbol::{SYMBOL_ITERATOR, SYMBOL_SPECIES};
use crate::builtins::{R, arg, ctor, err, make_array_owned, method, with_roots};
use crate::error::ErrorKind;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, array_from_values, get_property, set_element, with_callback_dyn};
use set_ops::{capture_set_ops, set_op_dispatch};
use weak::{
};

}

    weak::alloc_payload_object(vm, ObjectKind::Set, proto, raw)
}

fn map_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "Map")?;
    let proto = ctor_proto(vm, host, this, "Map")?;
    let base = vm.enter_roots();
    vm.root_temp(map);
    vm.exit_roots(base);
}

fn set_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "Set")?;
    let proto = ctor_proto(vm, host, this, "Set")?;
    let base = vm.enter_roots();
    vm.root_temp(set);
    vm.exit_roots(base);
}

#[rustfmt::skip]
fn map_size_getter(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "get Map.prototype.size")?;
}

#[rustfmt::skip]
fn set_size_getter(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Set, "get Set.prototype.size")?;
}

}

#[rustfmt::skip]
fn map_get(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map.prototype.get")?;
}

fn map_set(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    Ok(this)
}

fn map_has(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map.prototype.has")?;
}

fn map_delete(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map.prototype.delete")?;
}

fn map_clear(vm: &mut Vm, _h: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map.prototype.clear")?;
    Ok(Value::UNDEFINED)
}

#[rustfmt::skip]
fn map_get_or_insert(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let key = canonical_key(arg(args, 0)); let value = arg(args, 1);
}

#[rustfmt::skip]
fn map_get_or_insert_computed(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let callback = arg(args, 1);
    if !is_callable_value(vm, callback) { return Err(err(ErrorKind::TypeError, "getOrInsertComputed callback is not callable")); }
    let key = canonical_key(arg(args, 0));
}

#[rustfmt::skip]
fn weak_map_get_or_insert(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::WeakMap, "WeakMap.prototype.getOrInsert")?;
    let key = arg(args, 0); let value = arg(args, 1);
    if !can_be_held_weakly(vm, key) { return Err(weak_map_key_error()); }
    if let Some(found) = weak_map_get_value(vm, p, key) { return Ok(found); }
}

#[rustfmt::skip]
fn weak_map_get_or_insert_computed(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::WeakMap, "WeakMap.prototype.getOrInsertComputed")?;
    let key = arg(args, 0); let callback = arg(args, 1);
    if !can_be_held_weakly(vm, key) { return Err(weak_map_key_error()); }
    if !is_callable_value(vm, callback) { return Err(err(ErrorKind::TypeError, "getOrInsertComputed callback is not callable")); }
    if let Some(found) = weak_map_get_value(vm, p, key) { return Ok(found); }
}

fn set_add(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    Ok(this)
}

fn set_has(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Set, "Set.prototype.has")?;
}

fn set_delete(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Set, "Set.prototype.delete")?;
}

fn set_clear(vm: &mut Vm, _h: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Set, "Set.prototype.clear")?;
    Ok(Value::UNDEFINED)
}

    let method = match kind {
        ObjectKind::Map => "Map.prototype.forEach",
        _ => "Set.prototype.forEach",
    let payload = this_payload(vm, this, kind, method)?;
    let callback = arg(args, 0);
    with_callback_dyn(
        vm,
        host,
        callback,
        arg(args, 1),
        &mut |vm, host, callback| {
            let mut cursor = 0;
            loop {
                let entry = if kind == ObjectKind::Map {
                    next_entry::<MapEntry>(vm, payload, &mut cursor)
                } else {
                    next_entry::<Value>(vm, payload, &mut cursor).map(|value| (value, value))
                };
                let Some((key, value)) = entry else {
                    return Ok(());
                };
                callback.call(vm, host, &[value, key, this])?;
            }
        },
    )?;
    Ok(Value::UNDEFINED)
}

fn map_for_each(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
}

fn set_for_each(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
}

    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::DICT;
    header.aux_u32 = kind;
}

    this_payload(vm, this, ObjectKind::Map, "Map.prototype.keys")?;
}

    this_payload(vm, this, ObjectKind::Map, "Map.prototype.values")?;
}

    this_payload(vm, this, ObjectKind::Map, "Map.prototype.entries")?;
}

    this_payload(vm, this, ObjectKind::Set, "Set.prototype.values")?;
}

    this_payload(vm, this, ObjectKind::Set, "Set.prototype.entries")?;
}

#[derive(Clone, Copy)]
enum IterKind {
    Map,
    Set,
}

impl IterKind {
    fn range(self) -> core::ops::RangeInclusive<u32> {
        match self {
            Self::Map => MAP_KEYS..=MAP_ENTRIES,
            Self::Set => SET_VALUES..=SET_ENTRIES,
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::Map => "not a Map Iterator",
            Self::Set => "not a Set Iterator",
        }
    }

    fn item(self, vm: &mut Vm, payload: u32, cursor: &mut u64, kind: u32) -> Option<Value> {
        match self {
            Self::Map => {
                let (key, value) = next_entry(vm, payload, cursor)?;
                Some(match kind {
                    MAP_KEYS => key,
                    MAP_VALUES => value,
                    _ => array_from_values(vm, &[key, value]),
                })
            }
            Self::Set => {
                let value = next_entry(vm, payload, cursor)?;
                if kind == SET_VALUES {
                    return Some(value);
                }
                Some(array_from_values(vm, &[value, value]))
            }
        }
    }
}

fn collection_step(vm: &mut Vm, this: Value, iter: IterKind) -> R<Option<Value>> {
    let incompatible = || err(ErrorKind::TypeError, iter.message());
    let header = vm.heap.header(id);
    let kind = header.aux_u32;
    if header.kind != ObjectKind::Ordinary || !iter.range().contains(&kind) {
    };
    let item = iter.item(vm, payload, &mut cursor, kind);
}

    collection_step(vm, this, IterKind::Map)
}

    collection_step(vm, this, IterKind::Set)
}

fn iter_next(vm: &mut Vm, this: Value, iter: IterKind) -> R<Value> {
    let item = collection_step(vm, this, iter)?;
fn map_iter_next(vm: &mut Vm, _host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    iter_next(vm, this, IterKind::Map)
}

    iter_next(vm, this, IterKind::Set)
fn map_group_by(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let items = arg(args, 0);
    let callback = arg(args, 1);
    if !is_callable_value(vm, callback) {
        return Err(err(
            ErrorKind::TypeError,
            "Map.groupBy callback is not callable",
        ));
    }
    let proto = vm
        .intrinsics
        .map_proto
        .ok_or_else(|| err(ErrorKind::InternalError, "Map prototype missing"))?;
    let base = vm.enter_roots();
    vm.root_temp(map_value);
    let outcome = (|| -> R<()> {
        let Some(map_id) = map_value.as_object() else {
            return Err(err(ErrorKind::InternalError, "Map allocation failed"));
        };
        let mut index = 0i32;
        for_each_iterable(vm, host, items, |vm, host, item| {
            let mapped = vm.call_value(
                callback,
                Value::UNDEFINED,
                &[item, Value::from_i32(index)],
                host,
            )?;
            index += 1;
            let key = canonical_key(mapped);
            let inner = vm.enter_roots();
            vm.root_temp(item);
            vm.root_temp(mapped);
            vm.root_temp(key);
            vm.exit_roots(inner);
            result
        })
    })();
    vm.exit_roots(base);
    outcome.map(|()| map_value)
}

            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
    }
    let group = make_array_owned(vm, vec![item])?;
    Ok(())
}

const COLLECTION_CTORS: [(&str, NativeFnPtr); 2] = [("Map", map_ctor), ("Set", set_ctor)];
#[rustfmt::skip]
const MAP_METHODS: [MethodSpec; 8] = [
    MethodSpec::direct("get", map_get),
    MethodSpec::direct("set", map_set),
    MethodSpec::direct("has", map_has),
    MethodSpec::direct("delete", map_delete),
    MethodSpec::direct("clear", map_clear),
    MethodSpec::direct("forEach", map_for_each),
    MethodSpec::direct("keys", map_keys),
    MethodSpec::direct("values", map_values),
];
#[rustfmt::skip]
const SET_METHODS: [MethodSpec; 13] = [
    MethodSpec::direct("add", set_add),
    MethodSpec::direct("has", set_has),
    MethodSpec::direct("delete", set_delete),
    MethodSpec::direct("clear", set_clear),
    MethodSpec::direct("forEach", set_for_each),
    MethodSpec::direct("entries", set_entries),
    MethodSpec::magic_named("union", set_op_dispatch, 0, 1),
    MethodSpec::magic_named("intersection", set_op_dispatch, 1, 1),
    MethodSpec::magic_named("difference", set_op_dispatch, 2, 1),
    MethodSpec::magic_named("symmetricDifference", set_op_dispatch, 3, 1),
    MethodSpec::magic_named("isSubsetOf", set_op_dispatch, 4, 1),
    MethodSpec::magic_named("isSupersetOf", set_op_dispatch, 5, 1),
    MethodSpec::magic_named("isDisjointFrom", set_op_dispatch, 6, 1),
];
const COLLECTION_ALIASES: [(&[&str], NativeFnPtr); 2] = [
    (&["entries"], map_entries),
    (&["values", "keys"], set_values),
];
const COLLECTION_SIZES: [NativeFnPtr; 2] = [map_size_getter, set_size_getter];
const COLLECTION_NEXT: [NativeFnPtr; 2] = [map_iter_next, set_iter_next];
const COLLECTION_TAGS: [&str; 2] = ["Map Iterator", "Set Iterator"];

/// The caller has a root frame open, which keeps the functions for the whole operation.
#[rustfmt::skip]
#[optimize(size)]
#[inline(never)]
fn install_proto(
    vm: &mut Vm,
    host: Host<'_>,
    proto: ObjectId,
    ctor_value: Value,
    index: usize,
    symbol: Atom,
    hidden_proto: ObjectId,
) {
    let methods: &[MethodSpec] = if index == 0 { &MAP_METHODS } else { &SET_METHODS };
    install_methods(vm, host, Value::from_object(proto), methods);
    let (names, func) = COLLECTION_ALIASES[index];
    let first = names.first().copied().unwrap_or("method");
    let name_atom = vm.atoms.intern(first);
    let Some(native_id) = define_method_native(vm, name_atom, first, MethodImpl::Direct(func), 0)
    else {
        return;
    };
    let native = Value::from_object(native_id);
    for &name in names {
        let atom = vm.atoms.intern(name);
    }
    let get_name = "get size";
    let get_atom = vm.atoms.intern(get_name);
    let Some(getter_id) =
        define_method_native(vm, get_atom, get_name, MethodImpl::Direct(COLLECTION_SIZES[index]), 0)
    else {
        return;
    };
    let getter = Value::from_object(getter_id);
    let atom = vm.atoms.intern("size");
    let hidden = hidden_slot_atom(vm, HIDDEN_ITER_PROTO);
        vm,
        proto,
        hidden,
        crate::shape::PropertyFlags::NONE,
        Value::from_object(hidden_proto),
    );
}

#[rustfmt::skip]
fn species_get(_vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { Ok(this) }

#[rustfmt::skip]
#[optimize(size)]
#[inline(never)]
fn install_species(vm: &mut Vm, ctor: Value, proto: ObjectId) {
    let Some(id) = ctor.as_object() else { return; };
    let name_atom = vm.atoms.intern("get [Symbol.species]");
    let Some(getter_id) = define_method_native(vm, name_atom, "get [Symbol.species]", MethodImpl::Direct(species_get), 0) else { return; };
    let getter = Value::from_object(getter_id);
    let _ = crate::builtins::object::define_accessor(vm, id, Atom::from_symbol(SYMBOL_SPECIES), getter, Value::UNDEFINED, false, true);
    let proto_atom = crate::atom::Atom::PROTOTYPE;
    let _ = crate::builtins::object::define_data(vm, id, proto_atom, Value::from_object(proto), PropertyFlags::NONE);
}

#[rustfmt::skip]
#[optimize(size)]
#[inline(never)]
fn install_iter_proto(vm: &mut Vm, proto: ObjectId, next: NativeFnPtr, tag: &str) {
    let Some(native_id) =
        define_method_native(vm, crate::atom::Atom::NEXT, "next", MethodImpl::Direct(next), 0)
    else {
        return;
    };
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag_value = crate::builtins::sval(vm, tag);
    let _ = crate::builtins::object::define_data(
        vm,
        proto,
        tag_atom,
        tag_value,
        PropertyFlags::CONFIGURABLE,
    );
}

#[rustfmt::skip]
#[optimize(size)]
#[inline(never)]
fn install_all(vm: &mut Vm) {
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    capture_set_ops(vm, &mut host);
    let sym = SYMBOL_ITERATOR;
    let object_proto = vm.intrinsics.object_proto;

    let prototype_atom = crate::atom::Atom::PROTOTYPE;
    let iterator_proto = crate::builtins::object::get_global(vm, "Iterator")
        .and_then(|value| get_property(vm, &mut host, value, prototype_atom).ok())
        .and_then(Value::as_object);
    let symbol = Atom::from_symbol(sym);
    for (index, &(name, ctor_fn)) in COLLECTION_CTORS.iter().enumerate() {
        vm.root_temp(Value::from_object(proto));
        let ctor_value = ctor(vm, &mut host, name, ctor_fn, Some(proto));
        vm.root_temp(ctor_value);
        vm.root_temp(Value::from_object(iter_proto));
        install_proto(vm, &mut host, proto, ctor_value, index, symbol, iter_proto);
        install_species(vm, ctor_value, proto);
        install_iter_proto(vm, iter_proto, COLLECTION_NEXT[index], COLLECTION_TAGS[index]);
        let ids = crate::vm::iterator_ids(vm, iter_proto);
        let proto_value = Value::from_object(proto);
        if index == 0 {
            vm.intrinsics.map_proto = Some(proto);
            vm.intrinsics.map_iterator = ids;
            vm.intrinsics.map_entries = crate::builtins::object::own_entry(vm, proto, symbol)
                .and_then(|entry| entry.value.as_object());
            let _ = install_method_one(vm, &mut host, proto_value, MethodSpec::named("getOrInsert", map_get_or_insert, 2));
            let _ = install_method_one(vm, &mut host, proto_value, MethodSpec::named("getOrInsertComputed", map_get_or_insert_computed, 2));
            method(vm, &mut host, ctor_value, "groupBy", map_group_by);
        } else {
            vm.intrinsics.set_proto = Some(proto);
            vm.intrinsics.set_iterator = ids;
        }
    }
    weak::install(vm, &mut host);
    if let Ok(proto) = global_proto(vm, &mut host, "WeakMap") {
        let proto_value = Value::from_object(proto);
        let _ = install_method_one(vm, &mut host, proto_value, MethodSpec::named("getOrInsert", weak_map_get_or_insert, 2));
        let _ = install_method_one(vm, &mut host, proto_value, MethodSpec::named("getOrInsertComputed", weak_map_get_or_insert_computed, 2));
    }
    vm.heap.shapes.bump_all_proto_epochs();
    vm.exit_roots(base);
}

/// Installs `Map`, `Set`, `WeakMap`, `WeakSet`, `WeakRef`, and `FinalizationRegistry`.
#[optimize(size)]
#[inline(never)]
pub fn install_collections_builtins(vm: &mut Vm) {
    install_all(vm);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realm::Realm;

    #[rustfmt::skip]
    fn eval(src: &str) -> Result<Value, crate::error::JsError> { let mut realm = Realm::new().expect("realm"); install_all(&mut realm.vm); let mut host = crate::DefaultHost; realm.eval_value(src, &mut host) }

    #[rustfmt::skip]
    fn eval_i32(src: &str) -> i32 { let v = eval(src).unwrap_or_else(|e| panic!("eval failed for {src}: {e}")); v.as_i32().unwrap_or_else(|| panic!("not i32: {src}")) }

    #[rustfmt::skip]
    fn eval_text(src: &str) -> String {
        let mut realm = Realm::new().expect("realm");
        install_all(&mut realm.vm);
        let mut host = crate::DefaultHost;
        let value = realm.eval_value(src, &mut host).unwrap_or_else(|e| panic!("eval failed for {src}: {e}"));
        let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
            .unwrap_or_else(|e| panic!("to string failed for {src}: {e}"));
        let id = text.as_string().expect("string result");
        realm.vm.heap.strings.to_rust_string_lossy(id)
    }

    #[test]
    #[rustfmt::skip]
    fn set_algebra_observation_order_and_array_search_traps() {
        let rows: &[(&str, &str)] = &[
            ("(function(){var s=new Set([1,2,3]);var like={size:0,has:function(){throw new Error('has')},keys:function(){return {get next(){s.clear();s.add(4);return function(){return {done:true}}}}}};return [...s.union(like)].join(',')})()", "4"),
            ("(function(){var s=new Set([1,2,3]);var like={size:0,has:function(){throw new Error('has')},keys:function(){return {get next(){s.clear();s.add(4);return function(){return {done:true}}}}}};return [...s.symmetricDifference(like)].join(',')})()", "4"),
            ("(function(){var seen=[];var s=new Set([1,2,3]);var like={size:100,has:function(v){if(v===2&&seen.indexOf(v)<0){s.delete(v);s.add(v)}seen.push(v);return true},keys:function(){throw new Error('keys')}};var r=[...s.intersection(like)].join(',');return r+'|'+seen.join(',')})()", "1,2,3|1,2,3,2"),
            ("(function(){var s=new Set([1,2]);return [...s.union(new Set([2,3]))].join(',')+'|'+[...s.intersection(new Set([2,3]))].join(',')+'|'+[...s.symmetricDifference(new Set([2,3]))].join(',')})()", "1,2,3|2|1,3"),
            ("(function(){var b=new Set(['a','b','c','d','e']);var i=0,v=['x','b','c','c'];var like={size:4,get has(){b.add('q');return function(){throw new Error('has')}},keys(){return {next(){if(i===0){b.delete('b');b.delete('c');b.add('b');b.add('d')}return {done:i>=v.length,value:v[i++]}}}}};return [...b.symmetricDifference(like)].join(',')})()", "a,c,d,e,q,x"),
        ];
        for (source, expected) in rows {
            assert_eq!(eval_text(source), *expected, "{source}");
        }
    }

    #[test]
    #[rustfmt::skip]
    fn map_and_set_iterator_slots_are_not_page_visible() {
        let rows: &[(&str, &str)] = &[
            ("Object.getOwnPropertyNames(Map.prototype).filter(function(k){return k.indexOf('__ks')>=0}).length+'|'+Object.getOwnPropertyNames(Set.prototype).filter(function(k){return k.indexOf('__ks')>=0}).length", "0|0"),
            ("Object.getOwnPropertyNames(new Map().entries()).length+'|'+Object.getOwnPropertyNames(new Set().values()).length", "0|0"),
            ("(function(){var m=new Map([['a',1],['b',2]]),it=m.entries(),r=[];var s;while(!(s=it.next()).done)r.push(s.value.join(':'));return r.join(',')+'|'+it.next().done})()", "a:1,b:2|true"),
            ("(function(){var m=new Map([[1,'x'],[2,'y']]);var out=[];m.forEach(function(v,k){out.push(k+v)});return [...m.keys()].join(',')+'|'+[...m.values()].join(',')+'|'+out.join(',')+'|'+m.size})()", "1,2|x,y|1x,2y|2"),
            ("(function(){var s=new Set([1,2,3]);var it=s.values();it.next();s.delete(2);s.add(4);return [...it].join(',')})()", "3,4"),
            ("(function(){var m=new Map([[1,2],[3,4]]);return [...new Set([1,2]).union(m)].join(',')+'|'+[...new Map(m).keys()].join(',')})()", "1,2,3|1,3"),
            ("(function(){var it=new Map().entries();return [Object.getPrototypeOf(it)===Object.getPrototypeOf(new Set().values()) ? 'same' : 'different', Object.getPrototypeOf(Object.getPrototypeOf(it))===Iterator.prototype].join('|')})()", "different|true"),
        ];
        for (source, expected) in rows {
            assert_eq!(eval_text(source), *expected, "{source}");
        }
    }

    #[test]
    #[rustfmt::skip]
    fn map_order_and_same_value_zero() {
        assert_eq!(eval_i32("(() => { const m = new Map([['a', 1], ['b', 2]]); m.delete('a'); m.set('a', 3); const out = []; const it = m.keys(); let s = it.next(); while (!s.done) { out.push(s.value); s = it.next(); } return m.size === 2 && out.join(',') === 'b,a' && m.get('b') === 2 ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { const m = new Map(); m.set(-0, 1); m.set(NaN, 2); const k = m.keys().next().value; return m.has(0) && m.has(NaN) && m.size === 2 && k === 0 && 1 / k === Infinity ? 1 : 0; })()"), 1);
    }

    #[test]
    #[rustfmt::skip]
    fn iterators_observe_later_mutations() {
        assert_eq!(eval_i32("(() => { const m = new Map([['a', 1], ['b', 2], ['c', 3]]); const it = m.entries(); it.next(); m.delete('a'); m.set('d', 4); const out = []; let s = it.next(); while (!s.done) { out.push(s.value[0]); s = it.next(); } const set = new Set([1, 2, 3]); const si = set.values(); si.next(); set.delete(2); set.add(4); const sout = []; let t = si.next(); while (!t.done) { sout.push(t.value); t = si.next(); } return out.join(',') === 'b,c,d' && sout.join(',') === '3,4' ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { const s = new Set([1]); const it = s.values(); it.next(); const done = it.next(); s.add(2); const again = it.next(); return done.done && again.done && again.value === undefined ? 1 : 0; })()"), 1);
    }

    #[test]
    #[rustfmt::skip]
    fn set_algebra_group_by_and_errors() {
        assert_eq!(eval_i32("(() => { const s = new Set([1, 2, 2, -0, 0, NaN, NaN]); return s.size === 4 && s.has(0) && s.has(NaN) && s.delete(2) ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { const a = new Set([1, 2, 3]); const b = new Set([2, 3, 4]); return a.union(b).size === 4 && a.intersection(b).size === 2 && a.difference(b).size === 1 && a.symmetricDifference(b).size === 2 && a.isSubsetOf(new Set([1, 2, 3, 4])) && a.isSupersetOf(new Set([1, 2])) && a.isDisjointFrom(new Set([5])) ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { const g = Map.groupBy([1, 2, 3, 4], function (v) { return v % 2 === 0 ? 'even' : 'odd'; }); const e = g.get('even'); return g.size === 2 && e.length === 2 && e[0] === 2 ? 1 : 0; })()"), 1);
        assert_eq!(eval("new Map([1])").expect_err("non-entry").kind, ErrorKind::TypeError);
        assert_eq!(eval_i32("(() => { const s = new Set([1]); const it = { size: 1, has() { throw new Error('x'); }, keys() { return [1, 2].values(); } }; return [...s.symmetricDifference(it)].join(',') === '2' ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { let n = 0; const it = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, return() { n++; return {}; } }; } }; const add = Set.prototype.add; Set.prototype.add = function () { throw 7; }; let threw = false; try { new Set(it); } catch (e) { threw = e === 7; } Set.prototype.add = add; return threw && n === 1 ? 1 : 0; })()"), 1);
    }

    #[test]
    #[rustfmt::skip]
    fn weak_collections_reject_primitive_keys() {
        assert_eq!(eval("new WeakMap().set(1, 2)").expect_err("primitive").kind, ErrorKind::TypeError);
        assert_eq!(eval("new WeakSet().add('x')").expect_err("string").kind, ErrorKind::TypeError);
        assert_eq!(eval_i32("(() => { const k = {}; const wm = new WeakMap(); wm.set(k, 7); const ws = new WeakSet(); ws.add(k); const wr = new WeakRef(k); const fr = new FinalizationRegistry(function () {}); fr.register(k, 7, k); return wm.get(k) === 7 && wm.has(k) && ws.has(k) && wr.deref() === k && fr.unregister(k) && wm.get(1) === undefined ? 1 : 0; })()"), 1);
    }

    #[test]
    #[rustfmt::skip]
    fn iterator_results_and_symbol_iterator_alias() {
        assert_eq!(eval_i32("(() => { const m = new Map([[1, 2]]); const it = m.values(); const first = it.next(); const second = it.next(); return first.value === 2 && first.done === false && second.done === true && second.value === undefined ? 1 : 0; })()"), 1);
        let realm = Realm::new().expect("realm");
        let mut vm = realm.vm;
        install_all(&mut vm);
        let mut host = crate::DefaultHost;
        let map_atom = vm.atoms.intern("Map");
        let map_ctor = vm.global_binding(map_atom).expect("Map binding").value;
        let proto_atom = crate::atom::Atom::PROTOTYPE;
        let proto = get_property(&mut vm, &mut host, map_ctor, proto_atom).expect("Map.prototype");
        let symbol_iter = get_property(&mut vm, &mut host, proto, Atom::from_symbol(weak::SYMBOL_ITERATOR)).expect("symbol iterator");
        assert!(is_callable_value(&vm, symbol_iter));
    }

    #[test]
    #[rustfmt::skip]
    fn map_and_weakmap_upsert_methods() {
        assert_eq!(eval_i32("(() => { const m = new Map([['a', 1]]); const added = m.getOrInsert('b', 2); const existing = m.getOrInsert('a', 9); const zero = m.getOrInsert(-0, 3); const computed = m.getOrInsertComputed('c', function (k) { return k + '!'; }); const skip = m.getOrInsertComputed('a', function () { return 0; }); let threw = false; try { m.getOrInsertComputed(1, 1); } catch (e) { threw = e instanceof TypeError; } let calls = 0; m.getOrInsertComputed('d', function () { m.set('d', 0); calls += 1; return 4; }); return added === 2 && existing === 1 && m.get(0) === 3 && zero === 3 && computed === 'c!' && skip === 1 && threw && m.get('d') === 4 && calls === 1 && m.size === 5 ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { const k = {}; const wm = new WeakMap(); const added = wm.getOrInsert(k, 5); const existing = wm.getOrInsert(k, 9); const computed = wm.getOrInsertComputed({}, function () { return 7; }); let keyArg; const sym = Symbol('s'); wm.getOrInsertComputed(sym, function (x) { keyArg = x; return 8; }); const s2 = Symbol('t'); wm.getOrInsert(s2, 9); const d = Object.getOwnPropertyDescriptor(Map.prototype, 'getOrInsert'); const wd = Object.getOwnPropertyDescriptor(WeakMap.prototype, 'getOrInsertComputed'); return added === 5 && existing === 5 && computed === 7 && keyArg === sym && wm.get(sym) === 8 && wm.get(s2) === 9 && d.writable && !d.enumerable && d.configurable && Map.prototype.getOrInsert.name === 'getOrInsert' && Map.prototype.getOrInsert.length === 2 && WeakMap.prototype.getOrInsertComputed.name === 'getOrInsertComputed' && WeakMap.prototype.getOrInsertComputed.length === 2 && wd.writable && !wd.enumerable && wd.configurable ? 1 : 0; })()"), 1);
        assert_eq!(eval("new Map().getOrInsertComputed(1, 1)").expect_err("callback").kind, ErrorKind::TypeError);
        assert_eq!(eval("new Map().getOrInsert.call(new WeakMap(), 1, 2)").expect_err("receiver").kind, ErrorKind::TypeError);
        assert_eq!(eval("new WeakMap().getOrInsert(1, 2)").expect_err("weak key").kind, ErrorKind::TypeError);
        assert_eq!(eval("new WeakMap().getOrInsertComputed(Symbol.for('x'), function () {})").expect_err("registered").kind, ErrorKind::TypeError);
    }

    use crate::eval_fresh;

    fn check(source: &str, expected: &str) {
        let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, expected, "{source}");
    }

    #[test]
    fn map_foreach_mutations_rehash_and_clear() {
        check(
            r#"
        const m = new Map([["a", 1], ["b", 2], ["c", 3]]);
        const out = [];
        m.forEach((v, k) => {
            out.push(k + ":" + v);
            if (k === "a") { m.delete("b"); m.set("d", 4); }
            if (k === "c" && v === 3) { m.delete("c"); m.set("c", 30); }
        });
        out.join(",")
        "#,
            "a:1,c:3,d:4,c:30",
        );
        check(
            r#"
        const m = new Map(Array.from({ length: 40 }, (_, i) => ["k" + i, i]));
        const out = [];
        m.forEach((v, k) => {
            out.push(k + ":" + v);
            if (v === 2) {
                for (let i = 3; i <= 34; i++) m.delete("k" + i);
                for (let i = 100; i < 110; i++) m.set("n" + i, i);
            }
            if (v === 36) {
                for (let i = 110; i < 140; i++) m.set("g" + i, i);
            }
        });
        out.length + ":" + out.slice(0, 6).join(",") + ":" + out.slice(-3).join(",")
        "#,
            "48:k0:0,k1:1,k2:2,k35:35,k36:36,k37:37:g137:137,g138:138,g139:139",
        );
        check(
            r#"
        const m = new Map([["a", 1], ["b", 2]]);
        const out = [];
        m.forEach((v, k) => {
            out.push(k + ":" + v);
            if (k === "a") { m.clear(); m.set("z", 9); }
        });
        out.join(",")
        "#,
            "a:1,z:9",
        );
    }

    #[test]
    fn set_foreach_mutations_and_rehash() {
        check(
            r#"
        const s = new Set([1, 2, 3, 4]);
        const out = [];
        s.forEach(function (v, k, self) {
            out.push(v + "=" + k + ":" + (self === s));
            if (v === 1) { s.delete(2); s.add(5); }
            if (v === 3) {
                for (let i = 10; i <= 44; i++) s.add(i);
                for (let i = 10; i <= 41; i++) s.delete(i);
            }
        });
        out.join(",")
        "#,
            "1=1:true,3=3:true,4=4:true,5=5:true,42=42:true,43=43:true,44=44:true",
        );
    }

    #[test]
    fn map_set_foreach_thisarg_extra_params_sub_proxy_empty_and_replaced() {
        check(
            r#"
        const m = new Map([["x", 7]]);
        let seen = "";
        m.forEach(function (v, k, self, extra) {
            seen = this.tag + ":" + k + ":" + v + ":" + (self === m) + ":" + extra;
        }, { tag: "C" });
        class SubMap extends Map {}
        let count = 0;
        new SubMap([[1, 1], [2, 2], [3, 3]]).forEach(() => count++);
        let proxy;
        try {
            Map.prototype.forEach.call(new Proxy(m, {}), () => {});
            proxy = "no";
        } catch (e) {
            proxy = e.name;
        }
        [seen, count, proxy].join("|")
        "#,
            "C:x:7:true:undefined|3|TypeError",
        );
        check(
            r#"
        const out = [];
        for (const list of [new Map(), new Set()]) {
            try { list.forEach(123); } catch (e) { out.push(e.name); }
        }
        let calls = 0;
        new Map().forEach(() => calls++);
        new Set().forEach(() => calls++);
        out.push(calls);
        const mapForEach = Map.prototype.forEach;
        Map.prototype.forEach = function () { return "M" };
        out.push(new Map([[1, 2]]).forEach(() => {}));
        Map.prototype.forEach = mapForEach;
        const setForEach = Set.prototype.forEach;
        Set.prototype.forEach = function () { return "S" };
        out.push(new Set([1]).forEach(() => {}));
        Set.prototype.forEach = setForEach;
        const arrayFrom = Array.from;
        Array.from = function () { return "F" };
        out.push(Array.from({ length: 2 }, (v) => v));
        Array.from = arrayFrom;
        out.join("|")
        "#,
            "TypeError|TypeError|0|M|S|F",
        );
        check(
            r#"
        const out1 = [];
        const captured1 = [];
        let label = "a";
        new Map([[1, 1], [2, 2], [3, 3]]).forEach((v) => {
            let local = v;
            captured1.push(() => local);
            out1.push(label + v);
            label = String.fromCharCode(label.charCodeAt(0) + 1);
        });
        const out2 = [];
        Array.from({ length: 3 }, function (v, k, extra) {
            out2.push([String(v), k, String(extra), arguments.length].join(":"));
            return 0;
        });
        const captured2 = [];
        const result = Array.from({ length: 3 }, (_, i) => {
            let local = i * 10;
            captured2.push(() => local);
            return local;
        });
        [out1.join(","), out2.join(","), result.join(",")].join("|")
        "#,
            "a1,b2,c3|undefined:0:undefined:2,undefined:1:undefined:2,undefined:2:undefined:2|0,10,20",
        );
    }
}
