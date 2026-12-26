// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::builtins::collections::{array_fast_path_ok, plain_array_values};
use crate::builtins::number_ops::to_int32;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::builtins::typed_array_ops::{TypedArrayKind as Kind, number_bits, write_le};
use crate::builtins::{R, arg, with_roots};
use crate::heap::{ElementsKind, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::property::current_array_length;
use crate::vm::{Vm, get_property};

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;

use super::bytes::{alloc_ta_from_bytes, copy_view_as};
use super::methods::{
    collect_iterable_values, collect_source, convert_values, is_callable, source_length,
};
use super::view::{
    VIEW_TRACKING, alloc_buffer, alloc_ta_filled, alloc_view, alloc_view_flags, buffer_meta,
    buffer_ref, buffer_state, ctor_proto, re, resolve_ta, sync_external_buffer, sync_view_buffer,
    te, to_index, to_typed_array_length,
};
use super::{DETACHED, kind_name};

#[derive(Clone, Copy)]
enum ProtoSource {
    Ctor(ObjectId),
    Proto(ObjectId),
}

impl ProtoSource {
    #[optimize(size)]
    fn resolve(self, vm: &mut Vm, host: HostRef<'_>, kind: Kind) -> R<ObjectId> {
        match self {
            Self::Ctor(ctor) => {
                let i = usize::from(kind.code());
                if vm.intrinsics.typed_array_ctors[i] == Some(ctor)
                    && let Some(proto) = vm.intrinsics.typed_array_protos[i]
                {
                    return Ok(proto);
                }
                ctor_proto(vm, host, ctor)
            }
            Self::Proto(proto) => Ok(proto),
        }
    }
}

#[optimize(size)]
pub(super) fn make_typed_array(
    vm: &mut Vm,
    host: HostRef<'_>,
    args: &[Value],
    kind: Kind,
    ctor: ObjectId,
) -> R<Value> {
    make_typed_array_with(vm, host, args, kind, ProtoSource::Ctor(ctor))
}

#[optimize(size)]
pub(super) fn make_typed_array_proto(
    vm: &mut Vm,
    host: HostRef<'_>,
    args: &[Value],
    kind: Kind,
    proto: ObjectId,
) -> R<Value> {
    make_typed_array_with(vm, host, args, kind, ProtoSource::Proto(proto))
}

#[inline]
fn f64_le_bytes(value: f64) -> [u8; 8] {
    let bits = if value.is_nan() {
        f64::NAN.to_bits()
    } else {
        value.to_bits()
    };
    bits.to_le_bytes()
}

fn encode_f64_into(kind: Kind, items: &[f64], bytes: &mut [u8]) {
    match kind {
        Kind::Float32 => {
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(4)) {
                chunk.copy_from_slice(&(value as f32).to_bits().to_le_bytes());
            }
        }
        Kind::Float64 => {
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(8)) {
                chunk.copy_from_slice(&f64_le_bytes(value));
            }
        }
        Kind::Uint16 | Kind::Int16 => {
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(2)) {
                chunk.copy_from_slice(&(to_int32(value) as u16).to_le_bytes());
            }
        }
        _ => {
            let size = kind.elem_size() as usize;
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(size)) {
                write_le(chunk, number_bits(kind, value).unwrap_or(0));
            }
        }
    }
}

fn encode_i32_into(kind: Kind, items: &[i32], bytes: &mut [u8]) {
    match kind {
        Kind::Float32 => {
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(4)) {
                chunk.copy_from_slice(&(f64::from(value) as f32).to_bits().to_le_bytes());
            }
        }
        Kind::Uint16 | Kind::Int16 => {
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(2)) {
                chunk.copy_from_slice(&(value as u16).to_le_bytes());
            }
        }
        Kind::Int32 | Kind::Uint32 => {
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(4)) {
                chunk.copy_from_slice(&(value as u32).to_le_bytes());
            }
        }
        Kind::Int8 | Kind::Uint8 => {
            for (&value, slot) in items.iter().zip(bytes.iter_mut()) {
                *slot = value as u8;
            }
        }
        Kind::Uint8Clamped => {
            for (&value, slot) in items.iter().zip(bytes.iter_mut()) {
                *slot = value.clamp(0, 255) as u8;
            }
        }
        Kind::Float64 => {
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(8)) {
                chunk.copy_from_slice(&f64::from(value).to_bits().to_le_bytes());
            }
        }
        _ => {
            let size = kind.elem_size() as usize;
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(size)) {
                write_le(chunk, number_bits(kind, f64::from(value)).unwrap_or(0));
            }
        }
    }
}

fn encode_values_into(kind: Kind, items: &[Value], bytes: &mut [u8]) {
    match kind {
        Kind::Float32 => {
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(4)) {
                let raw = (value.as_number_unchecked() as f32).to_bits();
                chunk.copy_from_slice(&raw.to_le_bytes());
            }
        }
        Kind::Float64 => {
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(8)) {
                chunk.copy_from_slice(&f64_le_bytes(value.as_number_unchecked()));
            }
        }
        Kind::Uint16 | Kind::Int16 => {
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(2)) {
                let raw = to_int32(value.as_number_unchecked()) as u16;
                chunk.copy_from_slice(&raw.to_le_bytes());
            }
        }
        _ => {
            let size = kind.elem_size() as usize;
            for (&value, chunk) in items.iter().zip(bytes.chunks_exact_mut(size)) {
                let raw = number_bits(kind, value.as_number_unchecked()).unwrap_or(0);
                write_le(chunk, raw);
            }
        }
    }
}

fn plain_numeric_array_bytes(vm: &mut Vm, id: ObjectId, kind: Kind) -> Option<R<Vec<u8>>> {
    if kind.is_bigint() || vm.heap.kind_of(id) != ObjectKind::Array || !array_fast_path_ok(vm, id) {
        return None;
    }
    let header = vm.heap.header(id);
    let length = current_array_length(vm, id, header, Atom::LENGTH);
    let Some(elem_id) = vm.heap.elements_of(id) else {
        return (length.as_f64() == Some(0.0)).then_some(Ok(Vec::new()));
    };
    let elems = vm.heap.elements.get(elem_id)?;
    let len = match elems {
        ElementsKind::Empty => 0,
        ElementsKind::PackedI32(items) => items.len(),
        ElementsKind::PackedF64(items) => items.len(),
        ElementsKind::InlineI32 { len, .. } => usize::from(*len),
        ElementsKind::InlineValue(value) if value.is_number() => 1,
        ElementsKind::PackedValues(items) if items.iter().all(|v| v.is_number()) => items.len(),
        _ => return None,
    };
    if length.as_f64() != Some(len as f64) {
        return None;
    }
    let byte_len = u32::try_from(len).ok()?.checked_mul(kind.elem_size())? as usize;
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(byte_len).is_err() {
        return Some(Err(re("ArrayBuffer allocation failed")));
    }
    bytes.resize(byte_len, 0);
    match elems {
        ElementsKind::Empty => {}
        ElementsKind::PackedI32(items) => encode_i32_into(kind, items, &mut bytes),
        ElementsKind::PackedF64(items) => encode_f64_into(kind, items, &mut bytes),
        ElementsKind::InlineI32 { len, data } => {
            encode_i32_into(kind, ElementsKind::inline_i32_slice(*len, data), &mut bytes);
        }
        ElementsKind::InlineValue(value) => {
            encode_f64_into(kind, &[value.as_number_unchecked()], &mut bytes);
        }
        ElementsKind::PackedValues(items) => encode_values_into(kind, items, &mut bytes),
        ElementsKind::Sparse(_) => unreachable!(),
    }
    Some(Ok(bytes))
}

fn make_from_iterable(
    vm: &mut Vm,
    host: HostRef<'_>,
    source: Value,
    id: ObjectId,
    method: Value,
    kind: Kind,
    proto_source: ProtoSource,
) -> R<Value> {
    if !is_callable(vm, method) {
        return Err(te("iterator is not callable"));
    }
    if let Some(bytes) = plain_numeric_array_bytes(vm, id, kind) {
        let bytes = bytes?;
        let proto = proto_source.resolve(vm, host, kind)?;
        vm.root_temp(Value::from_object(proto));
        return alloc_ta_from_bytes(vm, kind, Some(proto), bytes);
    }
    let values = match plain_array_values(vm, source) {
        Some(values) => values,
        None => collect_iterable_values(vm, host, source, method)?,
    };
    // The prototype getter can trigger a collection while values are still live.
    // Root every copied element before resolving the constructor prototype.
    for &value in &values {
        vm.root_temp(value);
    }
    let proto = proto_source.resolve(vm, host, kind)?;
    vm.root_temp(Value::from_object(proto));
    let elems = convert_values(vm, host, kind, &values)?;
    alloc_ta_filled(vm, kind, Some(proto), &elems)
}

#[optimize(size)]
fn make_typed_array_with(
    vm: &mut Vm,
    host: HostRef<'_>,
    args: &[Value],
    kind: Kind,
    proto_source: ProtoSource,
) -> R<Value> {
    let base = vm.enter_roots();
    let source = arg(args, 0);
    vm.root_temp(source);
    if let ProtoSource::Ctor(ctor) = proto_source {
        vm.root_temp(Value::from_object(ctor));
    }
    let outcome = (|| -> R<Value> {
        if let Some(id) = source.as_object() {
            let source_kind = vm.heap.kind_of(id);
            if source_kind == ObjectKind::ArrayBuffer {
                let proto = proto_source.resolve(vm, host, kind)?;
                vm.root_temp(Value::from_object(proto));
                let offset = if arg(args, 1).is_undefined() {
                    0
                } else {
                    to_index(vm, host, arg(args, 1))?
                };
                let size = kind.elem_size();
                if offset % size != 0 {
                    return Err(re(&format!(
                        "start offset of {} should be a multiple of {}",
                        kind_name(kind),
                        size
                    )));
                }
                let explicit_length = if arg(args, 2).is_undefined() {
                    None
                } else {
                    Some(to_typed_array_length(vm, host, arg(args, 2))?)
                };
                sync_external_buffer(vm, host, id);
                let (total, detached) = buffer_state(vm, id)?;
                if detached {
                    return Err(te(DETACHED));
                }
                let (resizable, _, growable, _) = buffer_meta(vm, id);
                let tracking = explicit_length.is_none() && (resizable || growable);
                let total = total as u32;
                let length = match explicit_length {
                    Some(length) => {
                        let span = length
                            .checked_mul(size)
                            .and_then(|span| offset.checked_add(span))
                            .ok_or_else(|| re("byte length is out of bounds"))?;
                        if span > total {
                            return Err(re("byte length is out of bounds"));
                        }
                        length
                    }
                    None => {
                        if !tracking && !total.is_multiple_of(size) {
                            return Err(re(&format!(
                                "byte length of {} should be a multiple of {}",
                                kind_name(kind),
                                size
                            )));
                        }
                        if offset > total {
                            return Err(re("byte offset is out of bounds"));
                        }
                        (total - offset) / size
                    }
                };
                return with_roots(vm, |vm| {
                    vm.root_temp(Value::from_object(id));
                    let flags = if tracking { VIEW_TRACKING } else { 0 };
                    let view =
                        alloc_view_flags(vm, id, offset, length, kind.code(), Some(proto), flags);
                    Ok(Value::from_object(view))
                });
            }
            if source_kind == ObjectKind::TypedArray && resolve_ta(vm, source).is_ok() {
                let proto = proto_source.resolve(vm, host, kind)?;
                vm.root_temp(Value::from_object(proto));
                sync_view_buffer(vm, host, id);
                let parts = resolve_ta(vm, source)?;
                if buffer_ref(vm, parts.buf)?.is_detached() || parts.oob {
                    return Err(te(DETACHED));
                }
                if parts.kind.is_bigint() != kind.is_bigint() {
                    return Err(te("cannot convert between BigInt and Number TypedArrays"));
                }
                let bytes = copy_view_as(vm, host, &parts, kind)?;
                return alloc_ta_from_bytes(vm, kind, Some(proto), bytes);
            }
            let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
            let method = get_property(vm, host, source, iter_atom)?;
            if !method.is_nullish() {
                return make_from_iterable(vm, host, source, id, method, kind, proto_source);
            }
            let len = source_length(vm, host, source)?;
            len.checked_mul(kind.elem_size())
                .ok_or_else(|| re("byte length is out of bounds"))?;
            let proto = proto_source.resolve(vm, host, kind)?;
            vm.root_temp(Value::from_object(proto));
            let elems = collect_source(vm, host, source, kind, len)?;
            return alloc_ta_filled(vm, kind, Some(proto), &elems);
        }
        let len = if source.is_undefined() {
            0
        } else {
            to_typed_array_length(vm, host, source)?
        };
        let byte_len = len
            .checked_mul(kind.elem_size())
            .ok_or_else(|| re("byte length is out of bounds"))?;
        let proto = proto_source.resolve(vm, host, kind)?;
        vm.root_temp(Value::from_object(proto));
        with_roots(vm, |vm| {
            let ab_proto = vm.intrinsics.array_buffer_proto;
            let buf = alloc_buffer(vm, host, byte_len, byte_len, false, false, false, ab_proto)?;
            vm.root_temp(Value::from_object(buf));
            let view = alloc_view(vm, buf, 0, len, kind.code(), Some(proto));
            Ok(Value::from_object(view))
        })
    })();
    vm.exit_roots(base);
    outcome
}

#[cfg(test)]
mod tests {
    fn run(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn constructors_read_new_target_prototype_at_the_spec_point() {
        let rows: &[(&str, &str)] = &[
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Uint8Array.prototype;}}); Reflect.construct(Uint8Array,[new ArrayBuffer(8),{valueOf:function(){log.push('offset'); return 0;}}],nt); log.join()",
                "proto,offset",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Uint8Array.prototype;}}); var o={get length(){log.push('length'); return 1;},get 0(){log.push('get0'); return 3;}}; var t=Reflect.construct(Uint8Array,[o],nt); log.join()+'|'+t[0]",
                "length,proto,get0|3",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Uint8Array.prototype;}}); var iterator={next:function(){log.push('next'); var first=!this.seen; this.seen=true; if(!first) return {done:true}; return {value:{valueOf:function(){log.push('valueOf'); return 7;}},done:false};}}; var it={get [Symbol.iterator](){log.push('iter'); return function(){return Object.create(iterator);};}}; var t=Reflect.construct(Uint8Array,[it],nt); log.join()+'|'+t[0]",
                "iter,next,next,proto,valueOf|7",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); throw new Error('boom');}}); try{Reflect.construct(Uint8Array,[Symbol()],nt); 'no'}catch(e){e.name+'|'+log.join()}",
                "TypeError|",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); throw new Error('boom');}}); try{Reflect.construct(Uint8Array,[new ArrayBuffer(8)],nt); 'no'}catch(e){e.message+'|'+log.join()}",
                "boom|proto",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){throw new Error('boom');}}); try{Reflect.construct(Uint8Array,[],nt); 'no'}catch(e){e.message}",
                "boom",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return 5;}}); Object.getPrototypeOf(Reflect.construct(Uint8Array,[2],nt))===Uint8Array.prototype",
                "true",
            ),
            (
                "class T extends Uint8Array{}; var t=new T([1,2]); [t.length, t instanceof T, Object.getPrototypeOf(t)===T.prototype].join()",
                "2,true,true",
            ),
            (
                "var ta=new Uint8Array([1,2]); var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return Array.prototype;}}); Object.getPrototypeOf(Reflect.construct(Uint8Array,[ta],nt))===Array.prototype",
                "true",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(run(source), *expected, "{source}");
        }
    }

    // The gc_zeal build collects before every allocation, so it frees a value without a root.
    #[test]
    fn iterated_values_survive_a_collection_in_the_prototype_getter() {
        let source = "var nt=(function(){}).bind(null); \
            Object.defineProperty(nt,'prototype',{get(){ \
                for(var i=0,x=[];i<50;i++)x.push({i}); return Float32Array.prototype;}}); \
            var list=(function*(){for(let i=1;i<4;i++)yield {valueOf(){return i;}};})(); \
            Reflect.construct(Float32Array,[list],nt).join()";
        assert_eq!(run(source), "1,2,3");
    }

    #[test]
    fn typed_array_ctor_distinguishes_typed_array_data_view_and_array_sources() {
        let rows: &[(&str, &str)] = &[
            ("new Float32Array([1, 2, 3]).join()", "1,2,3"),
            ("new Float32Array(new Int16Array([4, -5])).join()", "4,-5"),
            (
                "var dv = new DataView(new ArrayBuffer(8)); new Float32Array(dv).length",
                "0",
            ),
            (
                "var dv = new DataView(new ArrayBuffer(8)); dv.length = 2; dv[0] = 7; dv[1] = 8; \
                 new Float32Array(dv).join()",
                "7,8",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(run(source), *expected, "{source}");
        }
    }

    #[test]
    fn plain_numeric_array_fast_path_encodes_all_variants() {
        let rows: &[(&str, &str)] = &[
            (
                "new Float32Array([]).length + '|' + new Uint16Array([]).length \
                 + '|' + new BigInt64Array([]).length",
                "0|0|0",
            ),
            (
                "[new Float32Array([1,-2,300]).join(), new Uint16Array([1,-2,300]).join(), \
                 new Int8Array([1,-2,300]).join(), new Uint8ClampedArray([1,-2,300]).join(), \
                 new Float64Array([1,-2,300]).join(), new Int32Array([1,-2,300]).join(), \
                 new Uint32Array([1,-2,300]).join()].join('|')",
                "1,-2,300|1,65534,300|1,-2,44|1,0,255|1,-2,300|1,-2,300|1,4294967294,300",
            ),
            (
                "var a=[0,1,-1,256,70000,-5]; [new Uint16Array(a).join(), \
                 new Int16Array(a).join(), new Uint8ClampedArray(a).join(), \
                 new Uint8Array(a).join(), new Int8Array(a).join(), new Int32Array(a).join(), \
                 new Uint32Array(a).join(), new Float32Array(a).join(), \
                 new Float64Array(a).join()].join('|')",
                "0,1,65535,256,4464,65531|0,1,-1,256,4464,-5|0,1,0,255,255,0|\
                 0,1,255,0,112,251|0,1,-1,0,112,-5|0,1,-1,256,70000,-5|\
                 0,1,4294967295,256,70000,4294967291|0,1,-1,256,70000,-5|0,1,-1,256,70000,-5",
            ),
            (
                "var a=[1.5,-0,NaN,Infinity,-Infinity,255.6,-1.2]; \
                 var f32=new Float32Array(a); var f64=new Float64Array(a); \
                 [f32.join(), Object.is(f32[1],-0), Object.is(f64[1],-0), Number.isNaN(f64[2]), \
                 new Uint16Array(a).join(), new Int16Array(a).join(), \
                 new Uint8ClampedArray(a).join(), new Int32Array(a).join()].join('|')",
                "1.5,0,NaN,Infinity,-Infinity,255.60000610351562,-1.2000000476837158|\
                 true|true|true|1,0,0,0,0,255,65535|1,0,0,0,0,255,-1|\
                 2,0,0,255,0,255,0|1,0,0,0,0,255,-1",
            ),
            (
                "var a=[1.5,-0,NaN,Infinity,-2]; var b=[1,-2,3,4]; \
                 [new Float16Array(a).join(), Object.is(new Float16Array(a)[1],-0), \
                 new Float16Array(b).join()].join('|')",
                "1.5,0,NaN,Infinity,-2|true|1,-2,3,4",
            ),
            (
                "var a=['x']; a[0]=3.5; \
                 [new Float32Array(a).join(), new Uint16Array(a).join()].join('|')",
                "3.5|3",
            ),
            (
                "var a=['x',2,-0,4]; a[0]=1.5; var f32=new Float32Array(a); \
                 var f64=new Float64Array(a); [f32.join(), Object.is(f32[2],-0), \
                 Object.is(f64[2],-0), new Uint16Array(a).join(), \
                 new Uint8ClampedArray(a).join()].join('|')",
                "1.5,2,0,4|true|true|1,2,0,4|2,2,0,4",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(run(source), *expected, "{source}");
        }
    }

    #[test]
    fn plain_numeric_array_fast_path_fallbacks_and_spec_order() {
        let rows: &[(&str, &str)] = &[
            (
                "var a=[1,2]; a.length=4; [new Float32Array(new Array(3)).join(), \
                 new Uint16Array(new Array(3)).join(), new Float32Array([1,,3]).join(), \
                 new Float32Array(a).join()].join('|')",
                "NaN,NaN,NaN|0,0,0|1,NaN,3|1,2,NaN,NaN",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); \
                 Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); \
                 return Float32Array.prototype;}}); \
                 var a=[1,{valueOf:function(){log.push('v'); return 9;}},'4']; \
                 var t=Reflect.construct(Float32Array,[a],nt); log.join()+'|'+t.join()",
                "proto,v|1,9,4",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); \
                 Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); \
                 return BigInt64Array.prototype;}}); \
                 try{Reflect.construct(BigInt64Array,[[1,2]],nt); 'no'}\
                 catch(e){e.name+'|'+log.join()}",
                "TypeError|proto",
            ),
            (
                "var a=[1,2,3]; a[Symbol.iterator]=function*(){yield 10; yield 20;}; \
                 new Float32Array(a).join()",
                "10,20",
            ),
            (
                "var orig=Array.prototype[Symbol.iterator]; \
                 Array.prototype[Symbol.iterator]=function*(){yield 7; yield 8;}; \
                 var r=new Float32Array([1,2,3]).join(); \
                 Array.prototype[Symbol.iterator]=orig; r",
                "7,8",
            ),
            (
                "var a=[1.5,2.5,3.5,4.5]; var nt=(function(){}).bind(null); \
                 Object.defineProperty(nt,'prototype',{get:function(){a[0]=99; a.push(5); \
                 for(var i=0,x=[];i<50;i++)x.push({i}); return Float32Array.prototype;}}); \
                 Reflect.construct(Float32Array,[a],nt).join()+'|'+a.length",
                "1.5,2.5,3.5,4.5|5",
            ),
            (
                "var nt=(function(){}).bind(null); \
                 Object.defineProperty(nt,'prototype',{get:function(){\
                 throw new RangeError('stop');}}); \
                 try{Reflect.construct(Float32Array,[[1,2,3,4]],nt); 'no'}\
                 catch(e){e.name+':'+e.message}",
                "RangeError:stop",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(run(source), *expected, "{source}");
        }
    }
}
