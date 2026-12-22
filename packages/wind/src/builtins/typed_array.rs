// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ArrayBuffer, SharedArrayBuffer, and TypedArray builtins.

pub mod view;

mod buffer;
mod construct;
mod methods;
use buffer::*;
use methods::*;

use super::object::{define_data, get_global, set_function_meta};
use super::symbol::{SYMBOL_ITERATOR, SYMBOL_SPECIES, SYMBOL_TO_STRING_TAG};
use super::typed_array_ops::TypedArrayKind as Kind;
use crate::atom::Atom;
use crate::shape::PropertyFlags;
use crate::builtins::{
    FALSE, R, TRUE, arg, ctor, fresh_object, make_array_owned, method, set_prop, sval, to_bool,
    to_text, with_roots,
};
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property, set_property};
use view::{
    TAG_AB, TAG_SAB, TAG_TA, buffer_ref, define_getter, dict_proto, element_to_value,
    install_data_view, install_getter_atom, re, ta_at, ta_buffer, ta_byte_length, ta_byte_offset,
    ta_checked, ta_fill, ta_length, ta_reverse, ta_reversed, ta_slice, tag_ctor, te, to_index,
};

const TA_ITER_TARGET: SymbolId = SymbolId(24);
const TA_ITER_INDEX: SymbolId = SymbolId(25);
const TA_ITER_KIND: SymbolId = SymbolId(26);
const METHOD_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

const DETACHED: &str = "detached ArrayBuffer";

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Int8 => "Int8Array",
        Kind::Uint8 => "Uint8Array",
        Kind::Uint8Clamped => "Uint8ClampedArray",
        Kind::Int16 => "Int16Array",
        Kind::Uint16 => "Uint16Array",
        Kind::Int32 => "Int32Array",
        Kind::Uint32 => "Uint32Array",
        Kind::Float16 => "Float16Array",
        Kind::Float32 => "Float32Array",
        Kind::Float64 => "Float64Array",
        Kind::BigInt64 => "BigInt64Array",
        Kind::BigUint64 => "BigUint64Array",
    }
}

fn ta_intrinsic_ctor(_vm: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, _: &[Value]) -> R<Value> {
    Err(te("%TypedArray% is not directly constructible"))
}

fn ta_species_getter(_: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    Ok(this)
}

fn ab_species_getter(_: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    Ok(this)
}

fn install_species_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_value: Value,
    getter_func: NativeFnPtr,
) {
    let species_atom = Atom::from_symbol(SYMBOL_SPECIES);
    let species_getter = vm.register_native(species_atom, getter_func);
    set_function_meta(vm, species_getter, "get [Symbol.species]", 0);
    if let Some(object_value) = get_global(vm, "Object") {
        let get_atom = vm.atoms.intern("get");
        let configurable_atom = vm.atoms.intern("configurable");
        let desc_id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class0,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let desc = Value::from_object(desc_id);
        let _ = define_data(
            vm,
            desc_id,
            get_atom,
            species_getter,
            PropertyFlags::DEFAULT,
        );
        let _ = define_data(vm, desc_id, configurable_atom, TRUE, PropertyFlags::DEFAULT);
        let define_property_atom = vm.atoms.intern("defineProperty");
        if let Ok(define_property) = get_property(vm, host, object_value, define_property_atom) {
            let species_key = Value::from_symbol(SYMBOL_SPECIES);
            let _ = vm.call_value(
                define_property,
                object_value,
                &[ctor_value, species_key, desc],
                host,
            );
        }
    }
}

fn ta_to_string_tag(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    if vm.heap.kind_of(id) != ObjectKind::TypedArray {
        return Ok(Value::UNDEFINED);
    }
    let header = vm.heap.header(id);
    let Some(view) = vm.heap.typed_arrays.get_raw(header.payload as u32).copied() else {
        return Ok(Value::UNDEFINED);
    };
    match Kind::from_code(view.kind) {
        Some(kind) => Ok(sval(vm, kind_name(kind))),
        None => Ok(Value::UNDEFINED),
    }
}

fn make_iter_result(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    done: bool,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class0,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let result = Value::from_object(id);
        vm.root_temp(result);
        let value_atom = vm.atoms.intern("value");
        let done_atom = vm.atoms.intern("done");
        set_property(vm, host, result, value_atom, value, false)?;
        let flag = if done { TRUE } else { FALSE };
        set_property(vm, host, result, done_atom, flag, false)?;
        Ok(result)
    })
}

fn array_iterator_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<ObjectId> {
    let Some(array_proto) = vm.intrinsics.array_proto else {
        return Err(te("missing Array.prototype"));
    };
    with_roots(vm, |vm| {
        let atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let values = get_property(vm, host, Value::from_object(array_proto), atom)?;
        vm.root_temp(values);
        let empty = make_array_owned(vm, Vec::new())?;
        vm.root_temp(empty);
        let iter = vm.call_value(values, empty, &[], host)?;
        let Some(id) = iter.as_object() else {
            return Err(te("missing iterator prototype"));
        };
        vm.heap
            .proto_of(id)
            .ok_or_else(|| te("missing iterator prototype"))
    })
}

fn ta_make_iterator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, kind: i32) -> R<Value> {
    ta_checked(vm, this)?;
    let iter_proto = array_iterator_proto(vm, host)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class0,
            ShapeId::EMPTY,
            Some(iter_proto),
        );
        let iterator = Value::from_object(id);
        vm.root_temp(iterator);
        let target_atom = Atom::from_symbol(TA_ITER_TARGET);
        let index_atom = Atom::from_symbol(TA_ITER_INDEX);
        let kind_atom = Atom::from_symbol(TA_ITER_KIND);
        set_property(vm, host, iterator, target_atom, this, false)?;
        set_property(vm, host, iterator, index_atom, Value::from_i32(0), false)?;
        set_property(vm, host, iterator, kind_atom, Value::from_i32(kind), false)?;
        method(vm, host, iterator, "next", ta_iter_next);
        Ok(iterator)
    })
}

fn ta_iter_next(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let kind_atom = Atom::from_symbol(TA_ITER_KIND);
        let kind_value = get_property(vm, host, this, kind_atom)?;
        let Some(kind) = kind_value.as_i32() else {
            return Err(te(
                "TypedArray Iterator next called on incompatible receiver",
            ));
        };
        let target_atom = Atom::from_symbol(TA_ITER_TARGET);
        let target = get_property(vm, host, this, target_atom)?;
        if target.is_undefined() {
            return make_iter_result(vm, host, Value::UNDEFINED, true);
        }
        vm.root_temp(target);
        let parts = ta_checked(vm, target)?;
        let index_atom = Atom::from_symbol(TA_ITER_INDEX);
        let index_value = get_property(vm, host, this, index_atom)?;
        let index = to_index(vm, host, index_value)?;
        if index >= parts.view.length {
            set_property(vm, host, this, target_atom, Value::UNDEFINED, false)?;
            return make_iter_result(vm, host, Value::UNDEFINED, true);
        }
        let value = if kind == 0 {
            Value::from_number(f64::from(index))
        } else {
            let data = buffer_ref(vm, parts.buf)?;
            let element = super::typed_array_ops::get_elem(data, &parts.view, index)?
                .ok_or_else(|| te("TypedArray view is out of bounds"))?;
            let value = element_to_value(vm, parts.kind, element)?;
            vm.root_temp(value);
            if kind == 1 {
                value
            } else {
                let pair = make_array_owned(vm, vec![Value::from_number(f64::from(index)), value])?;
                vm.root_temp(pair);
                pair
            }
        };
        vm.root_temp(value);
        let next_index = Value::from_number(f64::from(index + 1));
        set_property(vm, host, this, index_atom, next_index, false)?;
        make_iter_result(vm, host, value, false)
    })
}

fn ta_keys(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    ta_make_iterator(vm, host, this, 0)
}

fn ta_values(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    ta_make_iterator(vm, host, this, 1)
}

fn ta_entries(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    ta_make_iterator(vm, host, this, 2)
}

fn ta_to_locale_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let len = parts.view.length;
    if len == 0 {
        return Ok(sval(vm, ""));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let mut out = String::new();
        for index in 0..len {
            if index > 0 {
                out.push(',');
            }
            if !has_iter_index(vm, this, index)? {
                continue;
            }
            let value = get_iter_value(vm, this, index)?;
            if value.is_undefined() {
                continue;
            }
            vm.root_temp(value);
            let atom = vm.atoms.intern("toLocaleString");
            let func = get_property(vm, host, value, atom)?;
            let text_value = vm.call_value(func, value, &[], host)?;
            vm.root_temp(text_value);
            out.push_str(&to_text(vm, text_value)?);
        }
        Ok(sval(vm, &out))
    })
}

#[derive(Clone, Copy)]
enum CbMode {
    Map,
    Filter,
    ForEach,
    Every,
    Some,
    Find,
    FindIndex,
    FindLast,
    FindLastIndex,
    Reduce,
    ReduceRight,
}

fn run_reduce(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    len: u32,
    callback: Value,
    args: &[Value],
    reverse: bool,
) -> R<Value> {
    let has_init = args.len() > 1;
    if !has_init && len == 0 {
        return Err(te("Reduce of empty typed array with no initial value"));
    }
    let mut index: i64 = if has_init {
        if reverse { i64::from(len) - 1 } else { 0 }
    } else if reverse {
        i64::from(len) - 2
    } else {
        1
    };
    let mut acc = if has_init {
        arg(args, 1)
    } else {
        get_iter_value(vm, this, if reverse { len - 1 } else { 0 })?
    };
    vm.root_temp(acc);
    while if reverse {
        index >= 0
    } else {
        index < i64::from(len)
    } {
        let k = index as u32;
        let value = get_iter_value(vm, this, k)?;
        vm.root_temp(value);
        let key = Value::from_number(f64::from(k));
        let next = vm.call_value(callback, Value::UNDEFINED, &[acc, value, key, this], host)?;
        vm.root_temp(next);
        acc = next;
        index += if reverse { -1 } else { 1 };
    }
    Ok(acc)
}

fn run_predicate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    len: u32,
    callback: Value,
    this_arg: Value,
    mode: CbMode,
) -> R<Value> {
    let reverse = matches!(mode, CbMode::FindLast | CbMode::FindLastIndex);
    let indices: Box<dyn Iterator<Item = u32>> = if reverse {
        Box::new((0..len).rev())
    } else {
        Box::new(0..len)
    };
    for index in indices {
        let value = get_iter_value(vm, this, index)?;
        vm.root_temp(value);
        let key = Value::from_number(f64::from(index));
        let result = vm.call_value(callback, this_arg, &[value, key, this], host)?;
        match mode {
            CbMode::ForEach => {}
            CbMode::Every if !to_bool(vm, result) => return Ok(FALSE),
            CbMode::Some if to_bool(vm, result) => return Ok(TRUE),
            CbMode::Find | CbMode::FindLast if to_bool(vm, result) => return Ok(value),
            CbMode::FindIndex | CbMode::FindLastIndex if to_bool(vm, result) => {
                return Ok(Value::from_number(f64::from(index)));
            }
            _ => {}
        }
    }
    match mode {
        CbMode::Every => Ok(TRUE),
        CbMode::Some => Ok(FALSE),
        CbMode::FindIndex | CbMode::FindLastIndex => Ok(Value::from_i32(-1)),
        _ => Ok(Value::UNDEFINED),
    }
}

fn is_sloppy_closure(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure {
        return false;
    }
    let Some(data) = vm.heap.closures.get_raw(header.payload as u32) else {
        return false;
    };
    let Some(chunk) = data.chunk else {
        return false;
    };
    !vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .is_some_and(|body| {
            body.flags
                .has(crate::compiler::bytecode::ChunkFlags::STRICT)
        })
}

fn callback_this(vm: &Vm, callback: Value, this_arg: Value) -> Value {
    if this_arg.is_nullish()
        && is_sloppy_closure(vm, callback)
        && let Some(global) = vm.global_object
    {
        return Value::from_object(global);
    }
    this_arg
}

fn ta_callback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    mode: CbMode,
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(te("callback is not callable"));
    }
    let reduce = matches!(mode, CbMode::Reduce | CbMode::ReduceRight);
    let find_mode = matches!(
        mode,
        CbMode::Find | CbMode::FindIndex | CbMode::FindLast | CbMode::FindLastIndex
    );
    let this_arg = if reduce {
        Value::UNDEFINED
    } else if find_mode {
        callback_this(vm, callback, arg(args, 1))
    } else {
        arg(args, 1)
    };
    let len = parts.view.length;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        match mode {
            CbMode::Map => {
                let result = species_create(
                    vm,
                    host,
                    this,
                    parts.kind,
                    &[Value::from_number(f64::from(len))],
                    Some(len),
                )?;
                vm.root_temp(result);
                for index in 0..len {
                    let value = get_iter_value(vm, this, index)?;
                    vm.root_temp(value);
                    let key = Value::from_number(f64::from(index));
                    let mapped = vm.call_value(callback, this_arg, &[value, key, this], host)?;
                    vm.root_temp(mapped);
                    set_result_element(vm, host, result, index, mapped)?;
                }
                Ok(result)
            }
            CbMode::Filter => {
                let mut kept = Vec::new();
                for index in 0..len {
                    let value = get_iter_value(vm, this, index)?;
                    vm.root_temp(value);
                    let key = Value::from_number(f64::from(index));
                    let selected = vm.call_value(callback, this_arg, &[value, key, this], host)?;
                    if to_bool(vm, selected) {
                        kept.push(value);
                    }
                }
                let count =
                    u32::try_from(kept.len()).map_err(|_| re("TypedArray length too large"))?;
                let result = species_create(
                    vm,
                    host,
                    this,
                    parts.kind,
                    &[Value::from_number(f64::from(count))],
                    Some(count),
                )?;
                vm.root_temp(result);
                for (index, &value) in kept.iter().enumerate() {
                    set_result_element(vm, host, result, index as u32, value)?;
                }
                Ok(result)
            }
            CbMode::Reduce | CbMode::ReduceRight => {
                let reverse = matches!(mode, CbMode::ReduceRight);
                run_reduce(vm, host, this, len, callback, args, reverse)
            }
            _ => run_predicate(vm, host, this, len, callback, this_arg, mode),
        }
    })
}

macro_rules! ta_callbacks {
    ($($name:ident => $mode:ident;)+) => {
        $(
            fn $name(vm: &mut Vm, h: &mut dyn HostHooks<Vm>, t: Value, a: &[Value]) -> R<Value> {
                ta_callback(vm, h, t, a, CbMode::$mode)
            }
        )+
    };
}

ta_callbacks! {
    ta_map => Map;
    ta_filter => Filter;
    ta_for_each => ForEach;
    ta_every => Every;
    ta_some => Some;
    ta_find => Find;
    ta_find_index => FindIndex;
    ta_find_last => FindLast;
    ta_find_last_index => FindLastIndex;
    ta_reduce => Reduce;
    ta_reduce_right => ReduceRight;
}

fn tag_proto(vm: &mut Vm, proto: ObjectId, name: &str) {
    let atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = sval(vm, name);
    let _ = define_data(vm, proto, atom, tag, PropertyFlags::CONFIGURABLE);
}

fn install_ta_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    kind: Kind,
    func: NativeFnPtr,
    ta_proto: ObjectId,
    ta_ctor: ObjectId,
) -> ObjectId {
    let proto = dict_proto(vm, Some(ta_proto));
    let size = Value::from_i32(kind.elem_size() as i32);
    set_prop(
        vm,
        host,
        Value::from_object(proto),
        "BYTES_PER_ELEMENT",
        size,
    );
    let ctor_value = ctor(vm, host, name, func, Some(proto));
    if let Some(ctor_object) = ctor_value.as_object() {
        let mut header = vm.heap.header(ctor_object);
        header.proto = Some(ta_ctor);
        vm.heap.set_header(ctor_object, &header);
        let proto_atom = vm.atoms.intern("prototype");
        let _ = define_data(
            vm,
            ctor_object,
            proto_atom,
            Value::from_object(proto),
            PropertyFlags::NONE,
        );
    }
    set_prop(
        vm,
        host,
        Value::from_object(proto),
        "constructor",
        ctor_value,
    );
    tag_ctor(vm, ctor_value, TAG_TA + u64::from(kind.code()));
    set_prop(vm, host, ctor_value, "BYTES_PER_ELEMENT", size);
    proto
}

/// Installs ArrayBuffer, SharedArrayBuffer, DataView, and all TypedArrays.
pub fn install_typed_array_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    let object_proto = vm.intrinsics.object_proto;

    let ab_proto = dict_proto(vm, object_proto);
    tag_proto(vm, ab_proto, "ArrayBuffer");
    let ab_value = Value::from_object(ab_proto);
    define_getter(vm, ab_proto, "byteLength", ab_byte_length);
    define_getter(vm, ab_proto, "maxByteLength", ab_max_byte_length);
    define_getter(vm, ab_proto, "resizable", ab_resizable);
    define_getter(vm, ab_proto, "detached", ab_detached);
    define_getter(vm, ab_proto, "immutable", ab_immutable);
    view::install_method_with_length(vm, ab_value, "slice", ab_slice, 2);
    method(vm, &mut host, ab_value, "resize", ab_resize);
    method(vm, &mut host, ab_value, "transfer", ab_transfer);
    view::install_method_with_length(vm, ab_value, "sliceToImmutable", ab_slice_to_immutable, 2);
    method(
        vm,
        &mut host,
        ab_value,
        "transferToFixedLength",
        ab_to_fixed,
    );
    method(
        vm,
        &mut host,
        ab_value,
        "transferToImmutable",
        ab_transfer_immutable,
    );
    let ab_ctor_value = ctor(vm, &mut host, "ArrayBuffer", ab_ctor, Some(ab_proto));
    tag_ctor(vm, ab_ctor_value, TAG_AB);
    set_prop(vm, &mut host, ab_value, "constructor", ab_ctor_value);
    if let Some(id) = ab_ctor_value.as_object() {
        let atom = vm.atoms.intern("prototype");
        let _ = define_data(vm, id, atom, ab_value, PropertyFlags::NONE);
    }
    install_species_getter(vm, &mut host, ab_ctor_value, ab_species_getter);
    method(vm, &mut host, ab_ctor_value, "isView", ab_is_view);

    let sab_proto = dict_proto(vm, object_proto);
    tag_proto(vm, sab_proto, "SharedArrayBuffer");
    let sab_value = Value::from_object(sab_proto);
    define_getter(vm, sab_proto, "byteLength", sab_byte_length);
    define_getter(vm, sab_proto, "maxByteLength", sab_max_byte_length);
    define_getter(vm, sab_proto, "growable", sab_growable);
    method(vm, &mut host, sab_value, "slice", sab_slice);
    method(vm, &mut host, sab_value, "grow", sab_grow);
    let sab_ctor_value = ctor(
        vm,
        &mut host,
        "SharedArrayBuffer",
        sab_ctor,
        Some(sab_proto),
    );
    tag_ctor(vm, sab_ctor_value, TAG_SAB);
    set_prop(vm, &mut host, sab_value, "constructor", sab_ctor_value);
    if let Some(id) = sab_ctor_value.as_object() {
        let atom = vm.atoms.intern("prototype");
        let _ = define_data(vm, id, atom, sab_value, PropertyFlags::NONE);
    }

    let ta_proto = dict_proto(vm, object_proto);
    let ta_value = Value::from_object(ta_proto);
    define_getter(vm, ta_proto, "buffer", ta_buffer);
    define_getter(vm, ta_proto, "byteLength", ta_byte_length);
    define_getter(vm, ta_proto, "byteOffset", ta_byte_offset);
    define_getter(vm, ta_proto, "length", ta_length);
    install_getter_atom(
        vm,
        ta_proto,
        Atom::from_symbol(SYMBOL_TO_STRING_TAG),
        "get [Symbol.toStringTag]",
        ta_to_string_tag,
    );
    let methods: [(&str, NativeFnPtr); 30] = [
        ("at", ta_at),
        ("set", ta_set),
        ("subarray", ta_subarray),
        ("slice", ta_slice),
        ("fill", ta_fill),
        ("copyWithin", ta_copyin),
        ("reverse", ta_reverse),
        ("sort", ta_sort),
        ("indexOf", ta_index_of),
        ("lastIndexOf", ta_rindex),
        ("includes", ta_includes),
        ("join", ta_join),
        ("toLocaleString", ta_to_locale_string),
        ("map", ta_map),
        ("filter", ta_filter),
        ("reduce", ta_reduce),
        ("reduceRight", ta_reduce_right),
        ("forEach", ta_for_each),
        ("every", ta_every),
        ("some", ta_some),
        ("find", ta_find),
        ("findIndex", ta_find_index),
        ("findLast", ta_find_last),
        ("findLastIndex", ta_find_last_index),
        ("toReversed", ta_reversed),
        ("toSorted", ta_to_sorted),
        ("with", ta_with),
        ("keys", ta_keys),
        ("values", ta_values),
        ("entries", ta_entries),
    ];
    for (name, func) in methods {
        method(vm, &mut host, ta_value, name, func);
    }
    let values_atom = vm.atoms.intern("values");
    if let Ok(values_fn) = get_property(vm, &mut host, ta_value, values_atom) {
        let _ = define_data(
            vm,
            ta_proto,
            Atom::from_symbol(SYMBOL_ITERATOR),
            values_fn,
            METHOD_FLAGS,
        );
    }
    if let Some(array_proto) = vm.intrinsics.array_proto {
        let to_string_atom = vm.atoms.intern("toString");
        if let Ok(to_string_fn) = get_property(
            vm,
            &mut host,
            Value::from_object(array_proto),
            to_string_atom,
        ) {
            let _ = define_data(vm, ta_proto, to_string_atom, to_string_fn, METHOD_FLAGS);
        }
    }
    let ta_ctor_atom = vm.atoms.intern("TypedArray");
    let ta_ctor_value = vm.register_native(ta_ctor_atom, ta_intrinsic_ctor);
    set_function_meta(vm, ta_ctor_value, "TypedArray", 0);
    let Some(ta_ctor) = ta_ctor_value.as_object() else {
        vm.exit_roots(base);
        return;
    };
    let proto_atom = vm.atoms.intern("prototype");
    let _ = define_data(vm, ta_ctor, proto_atom, ta_value, PropertyFlags::NONE);
    let ctor_atom = vm.atoms.intern("constructor");
    let _ = define_data(vm, ta_proto, ctor_atom, ta_ctor_value, METHOD_FLAGS);
    install_species_getter(vm, &mut host, ta_ctor_value, ta_species_getter);
    let _ = ta_ctor;
    method(vm, &mut host, ta_ctor_value, "from", ta_from);
    method(vm, &mut host, ta_ctor_value, "of", ta_of);

    let specs: [(&str, Kind, NativeFnPtr); 12] = [
        ("Int8Array", Kind::Int8, int8_array_ctor),
        ("Uint8Array", Kind::Uint8, uint8_array_ctor),
        (
            "Uint8ClampedArray",
            Kind::Uint8Clamped,
            uint8_clamped_array_ctor,
        ),
        ("Int16Array", Kind::Int16, int16_array_ctor),
        ("Uint16Array", Kind::Uint16, uint16_array_ctor),
        ("Int32Array", Kind::Int32, int32_array_ctor),
        ("Uint32Array", Kind::Uint32, uint32_array_ctor),
        ("Float16Array", Kind::Float16, float16_array_ctor),
        ("Float32Array", Kind::Float32, float32_array_ctor),
        ("Float64Array", Kind::Float64, float64_array_ctor),
        ("BigInt64Array", Kind::BigInt64, big_int64_array_ctor),
        ("BigUint64Array", Kind::BigUint64, big_uint64_array_ctor),
    ];
    let mut protos = [None; 12];
    for (name, kind, func) in specs {
        let proto = install_ta_ctor(vm, &mut host, name, kind, func, ta_proto, ta_ctor);
        protos[kind.code() as usize] = Some(proto);
    }

    let dv_proto = install_data_view(vm, &mut host, object_proto);
    tag_proto(vm, dv_proto, "DataView");
    intrinsics.array_buffer_proto = Some(ab_proto);
    intrinsics.typed_array_proto = Some(ta_proto);
    intrinsics.uint8_array_proto = protos[Kind::Uint8.code() as usize];
    intrinsics.uint32_array_proto = protos[Kind::Uint32.code() as usize];
    intrinsics.int32_array_proto = protos[Kind::Int32.code() as usize];
    intrinsics.float64_array_proto = protos[Kind::Float64.code() as usize];
    intrinsics.data_view_proto = Some(dv_proto);
    vm.intrinsics = *intrinsics;
    vm.exit_roots(base);
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;

    fn check(src: &str, expected: &str) {
        let got = crate::eval_fresh(src).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(got, expected);
    }

    fn failure(src: &str) -> ErrorKind {
        crate::eval_fresh(src).expect_err("expected error").kind
    }

    #[test]
    fn all_twelve_typed_array_kinds_construct_and_expose_statics() {
        let specs = [
            ("Int8Array", 1),
            ("Uint8Array", 1),
            ("Uint8ClampedArray", 1),
            ("Int16Array", 2),
            ("Uint16Array", 2),
            ("Int32Array", 4),
            ("Uint32Array", 4),
            ("Float16Array", 2),
            ("Float32Array", 4),
            ("Float64Array", 8),
        ];
        for (name, size) in specs {
            let src = format!(
                "var a = new {name}([1, 2, 3]); var b = {name}.from([4, 5]); \
                 var c = {name}.of(6, 7); [a.length, a.byteLength, a.BYTES_PER_ELEMENT, \
                 {name}.BYTES_PER_ELEMENT, a.at(0), a.at(-1), a.join('-'), b.at(1), \
                 c.at(0), a.slice(1).at(0), a.indexOf(2), a.includes(3)].join(',')"
            );
            let expected = format!("3,{},{size},{size},1,3,1-2-3,5,6,2,1,true", 3 * size);
            check(&src, &expected);
        }
        for name in ["BigInt64Array", "BigUint64Array"] {
            let src = format!(
                "var a = new {name}([1n, 2n, 3n]); var b = {name}.from([4n, 5n]); \
                 var c = {name}.of(6n, 7n); [a.length, a.byteLength, a.at(0), a.at(-1), \
                 a.join('-'), b.at(1), c.at(0), a.indexOf(2n), a.includes(3n)].join(',')"
            );
            check(&src, "3,24,1,3,1-2-3,5,6,1,true");
        }
    }

    #[test]
    fn clamped_float16_and_typed_array_methods_work() {
        check(
            "new Uint8ClampedArray([0.5, 1.5, 2.5, 300, -5, NaN]).join(',')",
            "0,2,2,255,0,0",
        );
        check(
            "var a = new Float16Array([1.5, -2, 65504]); \
             [a.byteLength, a.at(0), a.at(1), a.at(2), a.BYTES_PER_ELEMENT].join(',')",
            "6,1.5,-2,65504,2",
        );
        let src = "var a = new Int16Array([5, 2, 8, 1]); \
             var arr = []; a.forEach(function(x){ arr.push(x * 2); }); \
             var v = [a.map(function(x){ return x + 1; }).join('-'), \
             a.filter(function(x){ return x > 2; }).join('-'), \
             a.reduce(function(acc, x){ return acc + x; }, 0), \
             a.reduceRight(function(acc, x){ return acc * 10 + x; }, 0), \
             a.every(function(x){ return x > 0; }), a.some(function(x){ return x === 8; }), \
             a.find(function(x){ return x === 8; }), a.findIndex(function(x){ return x === 8; }), \
             a.findLast(function(x){ return x > 2; }), \
             a.findLastIndex(function(x){ return x > 2; }), \
             a.toSorted().join('-'), a.toReversed().join('-'), a.with(1, 9).join('-'), \
             [...a.keys()].join(','), [...a.values()].join(','), arr.join('.')]; v.join('|')";
        check(
            src,
            "6-3-9-2|5-8|16|1825|true|true|8|2|8|2|1-2-5-8|1-8-2-5|5-9-8-1|0,1,2,3|5,2,8,1|10.4.16.2",
        );
        check(
            "var a = new Uint8Array([3, 1, 2]); a.sort(); a.fill(9, 1, 2); \
             a.copyWithin(1, 2, 3); a.reverse(); a.set([7, 8], 1); \
             [a.join(','), a.indexOf(8), a.lastIndexOf(3), a.includes(7)].join('|')",
            "3,7,8|2|0|true",
        );
        check(
            "var f = new Float64Array([NaN, 1, 2, 1]); \
             [f.indexOf(1), f.lastIndexOf(1), f.includes(NaN), f.indexOf(NaN)].join(',')",
            "1,3,true,-1",
        );
    }

    #[test]
    fn subarray_and_set_handle_aliasing() {
        check(
            "var a = new Uint8Array([1, 2, 3, 4]); a.set(a.subarray(0, 2), 2); a.join(',')",
            "1,2,1,2",
        );
        check(
            "var b = new Uint8Array(4); var s = b.subarray(1, 3); s.set([8, 9], 0); \
             [b.join(','), s.buffer === b.buffer, b.byteLength, s.byteOffset, \
             s.byteLength].join('|')",
            "0,8,9,0|true|4|1|2",
        );
    }

    #[test]
    fn data_view_reads_and_writes_both_endian_orders() {
        let src = "var b = new ArrayBuffer(56); var v = new DataView(b, 4, 48); \
             v.setUint16(0, 4660); v.setUint16(2, 4660, true); \
             v.setInt32(4, -2); v.setUint32(8, 4294967295, true); \
             v.setFloat16(12, 1.5); v.setFloat32(16, -2.5, true); \
             v.setFloat64(24, -0.0); v.setBigInt64(32, -2n, true); \
             v.setBigUint64(40, 18446744073709551615n); \
             [v.getUint8(0), v.getUint8(1), v.getUint8(2), v.getUint8(3), \
             v.getUint16(0), v.getUint16(2, true), v.getInt32(4), v.getUint32(8, true), \
             v.getFloat16(12), v.getFloat32(16, true), v.getUint8(24), \
             v.getFloat64(24) === 0 ? 'zero' : 'other', \
             v.getBigInt64(32, true), v.getBigUint64(40), v.byteLength, v.byteOffset, \
             v.buffer === b].join('|')";
        let expected = "18|52|52|18|4660|4660|-2|4294967295|1.5|-2.5|128|zero|-2|\
                        18446744073709551615|48|4|true";
        check(src, expected);
    }

    #[test]
    fn array_buffer_and_shared_array_buffer_lifecycle() {
        let src = "var b = new ArrayBuffer(4, { maxByteLength: 8 }); b.resize(6); \
             var s = b.slice(1, 4); var t = b.transfer(3); \
             [b.detached, b.byteLength, t.byteLength, t.resizable, t.maxByteLength, \
             new Uint8Array(t).length, new Uint8Array(s).length, \
             ArrayBuffer.isView(new Uint8Array(1)), ArrayBuffer.isView(new DataView(t)), \
             ArrayBuffer.isView(t)].join(',')";
        check(src, "true,0,3,true,8,3,3,true,true,false");
        let src = "var s = new SharedArrayBuffer(4, { maxByteLength: 8 }); s.grow(6); \
             var c = s.slice(1, 3); var d = s.slice(1, 3); \
             [s.byteLength, s.maxByteLength, s.growable, c.byteLength, c.growable, \
             c instanceof SharedArrayBuffer, d instanceof SharedArrayBuffer].join(',')";
        check(src, "6,8,true,2,false,true,true");
        check(
            "var b = new ArrayBuffer(4); var r = new Uint16Array(b); \
             [b.byteLength, r.byteOffset, r.byteLength, r.buffer === b].join(',')",
            "4,0,4,true",
        );
    }

    #[test]
    fn detached_buffers_reject_view_operations_with_type_error() {
        let bases = [
            "var b = new ArrayBuffer(8); var a = new Uint8Array(b); b.transfer(); ",
            "var b = new ArrayBuffer(8); var a = new Uint8Array(b); b.transfer(); ",
            "var b = new ArrayBuffer(8); var d = new DataView(b); b.transfer(); ",
            "var b = new ArrayBuffer(8); var d = new DataView(b); b.transfer(); ",
        ];
        let tails = ["a.at(0)", "a.slice(0)", "d.getInt8(0)", "d.byteLength"];
        for index in 0..bases.len() {
            let src = format!("{}{}", bases[index], tails[index]);
            assert_eq!(failure(&src), ErrorKind::TypeError);
        }
        check(
            "var b = new ArrayBuffer(8); var a = new Uint8Array(b); b.transfer(); \
             [b.detached, b.byteLength, a.byteLength].join(',')",
            "true,0,0",
        );
    }

    #[test]
    fn immutable_buffers_species_and_resizable_data_views() {
        check(
            "var ab = new ArrayBuffer(4); var iab = ab.transferToImmutable(); \
             [ab.detached, iab.immutable, iab.resizable, iab.byteLength].join(',')",
            "true,true,false,4",
        );
        check(
            "var ab = new ArrayBuffer(4); var copy = ab.sliceToImmutable(1, 3); \
             [ab.detached, copy.immutable, copy.byteLength].join(',')",
            "false,true,2",
        );
        check(
            "var ab = new ArrayBuffer(4); var species = {}; \
             species[Symbol.species] = function(n) { return new ArrayBuffer(n + 2); }; \
             Object.defineProperty(ab, 'constructor', { value: species }); \
             ab.slice().byteLength",
            "6",
        );
        check(
            "var ab = new ArrayBuffer(4, { maxByteLength: 8 }); \
             var dv = new DataView(ab, 1); ab.resize(6); \
             [dv.byteLength, dv.byteOffset, DataView.prototype.getUint8.length, \
             DataView.prototype.setUint8.length].join(',')",
            "5,1,1,2",
        );
        check(
            "var dv = new DataView((new ArrayBuffer(4)).transferToImmutable()); \
             var out = 'no'; try { dv.setUint8(0, 1); } catch (error) { \
             out = [error instanceof TypeError, dv.getUint8(0)].join(','); } out",
            "true,0",
        );
    }
}

#[cfg(test)]
#[path = "typed_array/extra_tests.rs"]
mod extra_tests;

#[cfg(test)]
#[path = "typed_array/immutable_write_tests.rs"]
mod immutable_write_tests;
