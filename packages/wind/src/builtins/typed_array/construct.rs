// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::collections::{array_fast_path_ok, plain_array_values};
use crate::builtins::number_ops::to_int32;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::builtins::typed_array_ops::{TypedArrayKind as Kind, number_bits, write_le};
use crate::builtins::{R, arg, with_roots};
use crate::heap::{DenseView, ObjectKind};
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
    VIEW_TRACKING, alloc_buffer, alloc_inline_typed, alloc_ta_filled, alloc_view, alloc_view_flags,
    buffer_meta, buffer_ref, buffer_state, ctor_proto, re, resolve_ta, sync_external_buffer,
    sync_view_buffer, te, to_index, to_typed_array_length,
};
use super::DETACHED;

#[derive(Clone, Copy)]
enum ProtoSource {
    Ctor(ObjectId),
    Proto(ObjectId),
}

impl ProtoSource {
    /// Resolves and roots the prototype for `kind`.
    #[optimize(size)]
    fn resolve(self, vm: &mut Vm, host: HostRef<'_>, kind: Kind) -> R<ObjectId> {
        let proto = match self {
            Self::Ctor(ctor) => {
                let i = usize::from(kind.code());
                if vm.intrinsics.typed_array_ctors[i] == Some(ctor)
                    && let Some(proto) = vm.intrinsics.typed_array_protos[i]
                {
                    proto
                } else {
                    ctor_proto(vm, host, ctor)?
                }
            }
            Self::Proto(proto) => proto,
        };
        vm.root_temp(Value::from_object(proto));
        Ok(proto)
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

fn encode_into<T: Copy>(kind: Kind, items: &[T], bytes: &mut [u8], to_f64: impl Fn(T) -> f64) {
    match kind {
        Kind::Float32 => {
            for (&item, chunk) in items.iter().zip(bytes.chunks_exact_mut(4)) {
                chunk.copy_from_slice(&(to_f64(item) as f32).to_bits().to_le_bytes());
            }
        }
        Kind::Float64 => {
            for (&item, chunk) in items.iter().zip(bytes.chunks_exact_mut(8)) {
                chunk.copy_from_slice(&f64_le_bytes(to_f64(item)));
            }
        }
        Kind::Uint16 | Kind::Int16 => {
            for (&item, chunk) in items.iter().zip(bytes.chunks_exact_mut(2)) {
                chunk.copy_from_slice(&(to_int32(to_f64(item)) as u16).to_le_bytes());
            }
        }
        _ => {
            let size = kind.elem_size() as usize;
            for (&item, chunk) in items.iter().zip(bytes.chunks_exact_mut(size)) {
                write_le(chunk, number_bits(kind, to_f64(item)).unwrap_or(0));
            }
        }
    }
}

/// Encodes packed `i32` elements directly without `f64` NaN checks or float-to-int round-trips.
/// Kept apart from `encode_into` so `new TypedArray([i32...])` avoids `#[optimize(size)]` spills.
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

pub(crate) enum NumericArrayBytes {
    Inline {
        len: u32,
        byte_len: u32,
        words: [u64; 8],
    },
    Heap {
        len: u32,
        bytes: Vec<u8>,
    },
}

fn encode_inline_numeric_array(
    vm: &mut Vm,
    id: ObjectId,
    len32: u32,
    length: Value,
    kind: Kind,
) -> Option<R<NumericArrayBytes>> {
    if length.as_f64() != Some(f64::from(len32)) {
        return None;
    }
    let mut values = [Value::EMPTY; 4];
    let items = vm.heap.copy_inline_elements(id, len32, &mut values);
    if items.len() != len32 as usize || !items.iter().all(|v| v.is_number()) {
        return None;
    }
    let byte_len = len32.checked_mul(kind.elem_size())?;
    if len32 > 0 && vm.fuel != u64::MAX {
        let work = len32.checked_mul(crate::vm::ELEMENT_ACCESS_WORK as u32)?;
        if !vm.try_charge_work(work) {
            return None;
        }
    }
    let mut buf = [0u8; 64];
    encode_into(kind, items, &mut buf[..byte_len as usize], |value| {
        value.as_number_unchecked()
    });
    // Inline typed cells only support kind codes up to `TYPED_FLOAT64` (`Float16` reads
    // reject inline storage), so return heap bytes when the kind or byte length cannot inline.
    if kind.code() <= crate::realm::TYPED_FLOAT64 && byte_len <= crate::heap::INLINE_TYPED_MAX_BYTES
    {
        let mut words = [0u64; 8];
        for (i, chunk) in buf.chunks_exact(8).enumerate() {
            let mut word = [0u8; 8];
            word.copy_from_slice(chunk);
            words[i] = u64::from_le_bytes(word);
        }
        return Some(Ok(NumericArrayBytes::Inline {
            len: len32,
            byte_len,
            words,
        }));
    }
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(byte_len as usize).is_err() {
        return Some(Err(re("ArrayBuffer allocation failed")));
    }
    bytes.extend_from_slice(&buf[..byte_len as usize]);
    Some(Ok(NumericArrayBytes::Heap { len: len32, bytes }))
}

pub(crate) fn encode_plain_numeric_array(
    vm: &mut Vm,
    id: ObjectId,
    kind: Kind,
) -> Option<R<NumericArrayBytes>> {
    if kind.is_bigint() || vm.heap.kind_of(id) != ObjectKind::Array || !array_fast_path_ok(vm, id) {
        return None;
    }
    let header = vm.heap.header(id);
    let length = current_array_length(vm, id, header, Atom::LENGTH);
    let Some(elem_id) = header.elements else {
        if header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
            return encode_inline_numeric_array(vm, id, header.aux_u32, length, kind);
        }
        if length.as_f64() != Some(0.0) {
            return None;
        }
        return Some(Ok(if kind.code() <= crate::realm::TYPED_FLOAT64 {
            NumericArrayBytes::Inline {
                len: 0,
                byte_len: 0,
                words: [0; 8],
            }
        } else {
            NumericArrayBytes::Heap {
                len: 0,
                bytes: Vec::new(),
            }
        }));
    };
    let len = {
        let dense = vm.heap.elements.get_dense(elem_id)?;
        if let DenseView::Values(items) = dense
            && !items.iter().all(|v| v.is_number())
        {
            return None;
        }
        dense.len()
    };
    if length.as_f64() != Some(len as f64) {
        return None;
    }
    let len32 = u32::try_from(len).ok()?;
    let byte_len = len32.checked_mul(kind.elem_size())?;
    if byte_len > crate::heap::data::MAX_ARRAY_BUFFER_BYTES {
        return Some(Err(re("ArrayBuffer allocation failed")));
    }
    if len32 > 0 && vm.fuel != u64::MAX {
        let work = len32.checked_mul(crate::vm::ELEMENT_ACCESS_WORK as u32)?;
        if !vm.try_charge_work(work) {
            return None;
        }
    }
    if kind.code() <= crate::realm::TYPED_FLOAT64 && byte_len <= crate::heap::INLINE_TYPED_MAX_BYTES
    {
        let mut buf = [0u8; 64];
        let bytes = &mut buf[..byte_len as usize];
        match vm.heap.elements.get_dense(elem_id)? {
            DenseView::Empty => {}
            DenseView::I32(items) => encode_i32_into(kind, items, bytes),
            DenseView::F64(items) => encode_into(kind, items, bytes, |value| value),
            DenseView::Values(items) => {
                encode_into(kind, items, bytes, |value| value.as_number_unchecked());
            }
        }
        let mut words = [0u64; 8];
        for (i, chunk) in buf.chunks_exact(8).enumerate() {
            let mut word = [0u8; 8];
            word.copy_from_slice(chunk);
            words[i] = u64::from_le_bytes(word);
        }
        return Some(Ok(NumericArrayBytes::Inline {
            len: len32,
            byte_len,
            words,
        }));
    }
    let byte_len = byte_len as usize;
    if byte_len >= 128 * 1024 {
        vm.heap.ensure_room_below(byte_len);
    }
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(byte_len).is_err() {
        return Some(Err(re("ArrayBuffer allocation failed")));
    }
    bytes.resize(byte_len, 0);
    match vm.heap.elements.get_dense(elem_id)? {
        DenseView::Empty => {}
        DenseView::I32(items) => encode_i32_into(kind, items, &mut bytes),
        DenseView::F64(items) => encode_into(kind, items, &mut bytes, |value| value),
        DenseView::Values(items) => {
            encode_into(kind, items, &mut bytes, |value| value.as_number_unchecked());
        }
    }
    Some(Ok(NumericArrayBytes::Heap { len: len32, bytes }))
}

fn make_from_iterable(
    vm: &mut Vm,
    host: HostRef<'_>,
    source: Value,
    _id: ObjectId,
    method: Value,
    kind: Kind,
    proto_source: ProtoSource,
) -> R<Value> {
    if !is_callable(vm, method) {
        return Err(te("iterator is not callable"));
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
    let elems = convert_values(vm, host, kind, &values)?;
    alloc_ta_filled(vm, kind, Some(proto), &elems)
}

/// Builds a view over an ArrayBuffer source, resolving the prototype first.
#[optimize(size)]
fn view_from_buffer(
    vm: &mut Vm,
    host: HostRef<'_>,
    args: &[Value],
    id: ObjectId,
    kind: Kind,
    proto_source: ProtoSource,
) -> R<Value> {
    let proto = proto_source.resolve(vm, host, kind)?;
    let offset = if arg(args, 1).is_undefined() {
        0
    } else {
        to_index(vm, host, arg(args, 1))?
    };
    let size = kind.elem_size();
    if offset % size != 0 {
        return Err(re(&format!(
            "start offset of {} should be a multiple of {}",
            kind.name(),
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
                    kind.name(),
                    size
                )));
            }
            if offset > total {
                return Err(re("byte offset is out of bounds"));
            }
            (total - offset) / size
        }
    };
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let flags = if tracking { VIEW_TRACKING } else { 0 };
        let view = alloc_view_flags(vm, id, offset, length, kind.code(), Some(proto), flags);
        Ok(Value::from_object(view))
    })
}

/// Copies a TypedArray source, converting between BigInt and Number kinds only if equal.
#[optimize(size)]
fn copy_typed_source(
    vm: &mut Vm,
    host: HostRef<'_>,
    source: Value,
    id: ObjectId,
    kind: Kind,
    proto_source: ProtoSource,
) -> R<Value> {
    let proto = proto_source.resolve(vm, host, kind)?;
    if let Some((src_code, len)) = vm.heap.inline_typed_meta(id)
        && src_code == kind.code()
        && src_code <= crate::realm::TYPED_FLOAT64
    {
        let byte_len = len * kind.elem_size();
        let mut buf = [0u8; 64];
        vm.heap
            .inline_typed_read_bytes(id, &mut buf[..byte_len as usize]);
        let mut words = [0u64; 8];
        for (dst, chunk) in words.iter_mut().zip(buf.chunks_exact(8)) {
            let mut lane = [0u8; 8];
            lane.copy_from_slice(chunk);
            *dst = u64::from_le_bytes(lane);
        }
        let view = alloc_inline_typed(vm, proto, src_code, len, byte_len, Some(&words));
        return Ok(Value::from_object(view));
    }
    sync_view_buffer(vm, host, id);
    let parts = resolve_ta(vm, source)?;
    if buffer_ref(vm, parts.buf)?.is_detached() || parts.oob {
        return Err(te(DETACHED));
    }
    if parts.kind.is_bigint() != kind.is_bigint() {
        return Err(te("cannot convert between BigInt and Number TypedArrays"));
    }
    let bytes = copy_view_as(vm, host, &parts, kind)?;
    alloc_ta_from_bytes(vm, kind, Some(proto), bytes)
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
                return view_from_buffer(vm, host, args, id, kind, proto_source);
            }
            if source_kind == ObjectKind::TypedArray
                && crate::vm::property::is_integer_indexed(vm, id)
            {
                return copy_typed_source(vm, host, source, id, kind, proto_source);
            }
            if source_kind == ObjectKind::Array
                && let Some(encoded) = encode_plain_numeric_array(vm, id, kind)
            {
                let encoded = encoded?;
                let proto = proto_source.resolve(vm, host, kind)?;
                return match encoded {
                    NumericArrayBytes::Inline {
                        len,
                        byte_len,
                        words,
                    } => Ok(Value::from_object(alloc_inline_typed(
                        vm,
                        proto,
                        kind.code(),
                        len,
                        byte_len,
                        Some(&words),
                    ))),
                    NumericArrayBytes::Heap { bytes, .. } => {
                        alloc_ta_from_bytes(vm, kind, Some(proto), bytes)
                    }
                };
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
        if kind.code() <= crate::realm::TYPED_FLOAT64
            && byte_len <= crate::heap::INLINE_TYPED_MAX_BYTES
        {
            return Ok(Value::from_object(alloc_inline_typed(
                vm,
                proto,
                kind.code(),
                len,
                byte_len,
                None,
            )));
        }
        with_roots(vm, |vm| {
            vm.root_temp(Value::from_object(proto));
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
    use alloc::format;
    use alloc::string::String;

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

    #[test]
    fn inline_typed_array_sizes_kinds_access_and_materialization() {
        let mut engine = crate::Engine::new().expect("engine");
        let inline = |engine: &mut crate::Engine, source: &str| {
            let value = engine.eval_value(source).expect(source);
            let id = value.as_object().expect("object");
            engine.realm().vm.heap.is_inline_typed(id)
        };
        for source in [
            "new Uint8Array(0)",
            "new Uint8Array(1)",
            "new Int16Array(8)",
            "new Float64Array([1, 2, 3, 4])",
            "new Int32Array(12)",
            "new Uint8Array(64)",
            "new Float32Array(16)",
        ] {
            assert!(inline(&mut engine, source), "expected inline: {source}");
        }
        for source in [
            "new Uint8Array(65)",
            "new Float64Array(9)",
            "new Float16Array(4)",
            "new BigInt64Array(2)",
            "new BigUint64Array(2)",
            "new DataView(new ArrayBuffer(8))",
        ] {
            assert!(!inline(&mut engine, source), "expected heap: {source}");
        }
        let probe = engine
            .eval_value("var inline_probe = new Float64Array([1, 2, 3, 4]); inline_probe")
            .expect("probe")
            .as_object()
            .expect("object");
        assert!(engine.realm().vm.heap.is_inline_typed(probe));
        assert_eq!(
            engine
                .eval_script(
                    "inline_probe.length + '|' + inline_probe.byteLength + '|' + inline_probe.byteOffset"
                )
                .expect("fields"),
            "4|32|0"
        );
        assert!(engine.realm().vm.heap.is_inline_typed(probe));
        assert_eq!(
            engine
                .eval_script(
                    "var inline_buf = inline_probe.buffer; inline_probe.buffer === inline_buf"
                )
                .expect("buffer identity"),
            "true"
        );
        assert!(!engine.realm().vm.heap.is_inline_typed(probe));
        let fill_probe = engine
            .eval_value(
                "var fill_probe = new Float32Array(16); fill_probe.fill(1.5, 1, 4); fill_probe",
            )
            .expect("fill probe")
            .as_object()
            .expect("object");
        assert!(engine.realm().vm.heap.is_inline_typed(fill_probe));

        assert_eq!(
            run(r#"(() => {
                    const i8 = new Int8Array(4); i8[0] = 127; i8[1] = -129; i8[2] = 300;
                    const u8 = new Uint8Array(4); u8[0] = -1; u8[1] = 300; u8[2] = 1.9;
                    const cl = new Uint8ClampedArray(4);
                    cl[0] = -5; cl[1] = 300; cl[2] = 1.5; cl[3] = 2.5;
                    const i16 = new Int16Array(4); i16[0] = -1000; i16[1] = 70000;
                    const u16 = new Uint16Array(4); u16[0] = -1; u16[1] = 70000;
                    const i32 = new Int32Array(4); i32[0] = -100000; i32[1] = 4294967295;
                    const u32 = new Uint32Array(4); u32[0] = -1; u32[1] = 4294967296;
                    const f32 = new Float32Array(4); f32[0] = -0; f32[1] = NaN; f32[2] = 1.5;
                    const f64 = new Float64Array(4); f64[0] = -0; f64[1] = NaN; f64[2] = 1.5;
                    const all = [i8, u8, cl, i16, u16, i32, u32, f32, f64];
                    let oob = true;
                    for (const a of all) {
                        const len = a.length;
                        const before = a[len];
                        a[len] = 123;
                        oob = oob && before === undefined && a[len] === undefined && a.length === len;
                    }
                    const bufs = all.map((a) => a.buffer);
                    return [
                        i8[0], i8[1], i8[2], u8[0], u8[1], u8[2],
                        cl[0], cl[1], cl[2], cl[3], i16[0], i16[1], u16[0], u16[1],
                        i32[0], i32[1], u32[0], u32[1],
                        Object.is(f32[0], -0), Number.isNaN(f32[1]), f32[2],
                        Object.is(f64[0], -0), Number.isNaN(f64[1]), f64[2],
                        oob, bufs.length,
                    ].join('|');
                })()"#),
            "127|127|44|255|44|1|0|255|2|2|-1000|4464|65535|4464|-100000|-1|\
             4294967295|0|true|true|1.5|true|true|1.5|true|9"
        );
        assert_eq!(
            run(r#"(() => {
                    const u = new Uint8Array([1, 2, 3, 4]);
                    const b = u.buffer;
                    const same = u.buffer === b;
                    const shared = new Uint8Array(b);
                    shared[1] = 9;
                    return same + '|' + u[1];
                })()"#),
            "true|9"
        );
        assert_eq!(
            run(r#"(() => {
                    const s = new Uint8Array([1, 2, 3, 4, 5]);
                    const sub = s.subarray(1, 3);
                    const b = s.buffer;
                    const same = sub.buffer === b;
                    sub[0] = 20;
                    const a = s[1];
                    s[2] = 30;
                    const c = sub[1];
                    return [same, sub.length, a, c].join('|');
                })()"#),
            "true|2|20|30"
        );
        assert_eq!(
            run(r#"(() => {
                    const t = new Uint8Array([1, 2, 3, 4]);
                    const tb = t.buffer;
                    tb.transfer();
                    let fillErr = 'none';
                    try { t.fill(1); } catch (e) { fillErr = e.name; }
                    return [t.length, String(t[0]), fillErr].join('|');
                })()"#),
            "0|undefined|TypeError"
        );
        assert_eq!(
            run(r#"(() => {
                    const ta = new Uint8Array(4);
                    ta[0] = { valueOf() { ta.buffer.transfer(); return 9; } };
                    return [ta.length, ta[0], ta.byteLength].join();
                })()"#),
            "0,,0"
        );
        assert_eq!(
            run(r#"(() => {
                    const ta = new Uint8Array([1, 2, 3]);
                    return [
                        ta.length, ta.byteLength, ta.byteOffset,
                        Object.prototype.toString.call(ta),
                        ArrayBuffer.isView(ta),
                        Reflect.ownKeys(ta).join(),
                        Object.keys(ta).join(),
                        JSON.stringify(ta),
                        [...ta].join(),
                        Array.from(ta).join(),
                    ].join('|');
                })()"#),
            "3|3|0|[object Uint8Array]|true|0,1,2|0,1,2|{\"0\":1,\"1\":2,\"2\":3}|1,2,3|1,2,3"
        );
        assert_eq!(
            run(r#"(() => {
                    const err = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };
                    return [
                        err(() => Object.freeze(new Uint8Array(4))),
                        err(() => Object.seal(new Uint8Array(4))),
                        err(() => Object.freeze(new Uint8Array(0))),
                        err(() => Object.preventExtensions(new Uint8Array(4))),
                    ].join('|');
                })()"#),
            "TypeError|TypeError|none|none"
        );
        assert_eq!(
            run(r#"(() => {
                    const u8 = new Uint8Array(64); u8.fill(7);
                    const u16 = new Uint16Array(5); u16.fill(0x1234, 1, 4);
                    const f32 = new Float32Array(16); f32.fill(1.5, 1, 4);
                    const f64 = new Float64Array(4); f64.fill(-2.5, 0, 3);
                    return [
                        u8.length, u8[0], u8[63], u8.every((v) => v === 7),
                        u16.join(),
                        [f32[0], f32[1], f32[3], f32[4], f32[15]].join(),
                        f64.join(),
                    ].join('|');
                })()"#),
            "64|7|7|true|0,4660,4660,4660,0|0,1.5,1.5,0,0|-2.5,-2.5,-2.5,0"
        );
    }

    #[test]
    fn typed_array_from_fast_path_and_fallbacks() {
        assert_eq!(
            run(r#"(() => {
                    const kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array,
                        Int32Array, Uint32Array, Float32Array, Float64Array];
                    const fsrc = [1.5, -0, NaN, 255.6];
                    const explicit = kinds.map((K) => K.name + ':' + K.from(fsrc).join()).join('|');
                    const boxed = ['x']; boxed[0] = 1.5; boxed[1] = -0; boxed[2] = NaN; boxed[3] = 7;
                    const large20 = Array.from({ length: 20 }, (_, i) => i - 7);
                    const large65 = Array.from({ length: 65 }, (_, i) => i - 20);
                    const sources = [[], [1, -2, 300, 0], fsrc, boxed, large20, large65];
                    let same = true;
                    let lengths = true;
                    for (const K of kinds) {
                        for (const source of sources) {
                            const a = K.from(source);
                            const b = new K(source);
                            if (a.length !== b.length
                                || !a.every((v, i) => Object.is(v, b[i])
                                    || (Number.isNaN(v) && Number.isNaN(b[i])))) {
                                same = false;
                            }
                        }
                        lengths = lengths && K.from([]).length === 0 && K.from(large65).length === 65;
                    }
                    const f32 = Float32Array.from(fsrc);
                    const f64 = Float64Array.from(fsrc);
                    const cl = Uint8ClampedArray.from([-5, 300, 1.5, 2.5]);
                    return [
                        explicit, same, lengths,
                        Object.is(f32[1], -0), Number.isNaN(f32[2]),
                        Object.is(f64[1], -0), Number.isNaN(f64[2]),
                        cl.join(),
                    ].join('#');
                })()"#),
            "Int8Array:1,0,0,-1|Uint8Array:1,0,0,255|Uint8ClampedArray:2,0,0,255|\
             Int16Array:1,0,0,255|Uint16Array:1,0,0,255|Int32Array:1,0,0,255|\
             Uint32Array:1,0,0,255|Float32Array:1.5,0,NaN,255.60000610351562|\
             Float64Array:1.5,0,NaN,255.6#true#true#true#true#true#true#0,255,2,2"
        );
        assert_eq!(
            run(
                "Float64Array.from([1, 2, 3], function(v, i) { return v * this.k + i; }, \
                 { k: 10 }).join()"
            ),
            "10,21,32"
        );
        assert_eq!(
            run(r#"(() => {
                    const a = [1, 2, 3];
                    a[Symbol.iterator] = function*() { yield 10; yield 20; };
                    return new Float64Array(a).join() + '|' + Float64Array.from(a).join();
                })()"#),
            "10,20|10,20"
        );
        assert_eq!(
            run(r#"(() => {
                    const orig = Array.prototype[Symbol.iterator];
                    try {
                        Array.prototype[Symbol.iterator] = function*() { yield 7; yield 8; };
                        return new Float64Array([1, 2, 3]).join()
                            + '|' + Float64Array.from([1, 2, 3]).join();
                    } finally {
                        Array.prototype[Symbol.iterator] = orig;
                    }
                })()"#),
            "7,8|7,8"
        );
        assert_eq!(
            run(r#"(() => {
                    const proto = Object.getPrototypeOf([][Symbol.iterator]());
                    const orig = proto.next;
                    let i = 0;
                    try {
                        proto.next = function() {
                            return i < 2
                                ? { value: 10 + i++, done: false }
                                : { value: undefined, done: true };
                        };
                        i = 0;
                        const a = new Float64Array([1, 2, 3]).join();
                        i = 0;
                        const b = Float64Array.from([1, 2, 3]).join();
                        return a + '|' + b;
                    } finally {
                        proto.next = orig;
                    }
                })()"#),
            "10,11|10,11"
        );
        assert_eq!(
            run(r#"(() => {
                    const a = [1, , 3];
                    const b = [1, 2]; b.length = 4;
                    const c = new Array(3);
                    return [
                        new Float64Array(a).join(), Float64Array.from(a).join(),
                        new Float64Array(b).join(), Float64Array.from(b).join(),
                        new Float64Array(c).join(), Float64Array.from(c).join(),
                    ].join('|');
                })()"#),
            "1,NaN,3|1,NaN,3|1,2,NaN,NaN|1,2,NaN,NaN|NaN,NaN,NaN|NaN,NaN,NaN"
        );
        assert_eq!(
            run(r#"(() => {
                    const log = [];
                    const res = Float64Array.from([1, {
                        valueOf() { log.push('v'); return 7; }
                    }, '3']);
                    return res.join() + '|' + log.join();
                })()"#),
            "1,7,3|v"
        );
        assert_eq!(
            run(r#"(() => {
                    class Sub extends Float64Array {}
                    const s1 = Sub.from([1, 2, 3]);
                    const s2 = new Sub(4);
                    const s3 = new Sub([1, 2, 3]);
                    const info = (x) => [
                        x instanceof Sub,
                        Object.getPrototypeOf(x) === Sub.prototype,
                        x.join(),
                        x.buffer instanceof ArrayBuffer,
                        x.byteLength,
                    ].join(',');
                    return [info(s1), info(s2), info(s3)].join('|');
                })()"#),
            "true,true,1,2,3,true,24|true,true,0,0,0,0,true,32|true,true,1,2,3,true,24"
        );
        assert_eq!(
            run(r#"(() => {
                    const big = BigInt64Array.from([1n, 2n]).join();
                    const bigU = BigUint64Array.from([1n, 2n]).join();
                    let bigErr = 'none';
                    try { BigInt64Array.from([1, 2]); } catch (e) { bigErr = e.name; }
                    const f16 = Float16Array.from([1.5, -0]);
                    const f16out = f16.join() + ':' + Object.is(f16[1], -0);
                    const ab = new ArrayBuffer(8);
                    const d = new Uint8Array(ab);
                    ab.transfer();
                    let detErr = 'none';
                    try { new Uint8Array(ab); } catch (e) { detErr = e.name; }
                    const rab = new ArrayBuffer(8, { maxByteLength: 16 });
                    const rv = new Uint8Array(rab);
                    rv[0] = 5;
                    rab.resize(12);
                    rv[11] = 7;
                    const grow = [rv.length, rv[0], rv[11]].join();
                    rab.resize(4);
                    const shrink = [rv.length, rv[0], String(rv[11])].join();
                    return [big, bigU, bigErr, f16out, detErr, grow, shrink].join('|');
                })()"#),
            "1,2|1,2|TypeError|1.5,0:true|TypeError|12,5,7|4,5,undefined"
        );
    }

    #[test]
    fn inline_typed_array_custom_props_and_gc_accounting() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                r#"
                    var gcPlain = [];
                    var gcCustom = [];
                    var gcMaterialized = [];
                    for (var gi = 0; gi < 8; gi++) {
                        var p = new Uint8Array(64);
                        for (var gj = 0; gj < 4; gj++) p[gj] = gi + gj;
                        gcPlain.push(p);
                        var c = new Float64Array([gi, gi + 1, gi + 2, gi + 3]);
                        c.tag = 'k' + gi;
                        c.extra = { n: gi };
                        gcCustom.push(c);
                        var m = new Uint8Array(16);
                        m[0] = gi;
                        gcMaterialized.push(m);
                    }
                    0
                "#,
            )
            .expect("setup");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        engine.realm_mut().vm.heap.complete_sweep();
        engine
            .eval_script(
                r#"
                    var gcBuf0 = gcMaterialized[0].buffer;
                    var gcBuf3 = gcMaterialized[3].buffer;
                    var gcCustomBuf = gcCustom[1].buffer;
                    0
                "#,
            )
            .expect("materialize old");
        for round in 0..3 {
            engine
                .eval_script(
                    r#"
                        (() => {
                            for (let i = 0; i < 12; i++) {
                                const d = new Uint8Array(32);
                                d.tag = 'd' + i;
                                d.extra = { n: i };
                            }
                            return 0;
                        })()
                    "#,
                )
                .expect("churn");
            engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
            engine.realm_mut().vm.heap.complete_sweep();
            assert!(
                engine.realm().vm.heap.miscounted().is_empty(),
                "young round {round}"
            );
            engine
                .realm_mut()
                .vm
                .collect_garbage(&mut crate::DefaultHost);
            engine.realm_mut().vm.heap.complete_sweep();
            assert!(
                engine.realm().vm.heap.miscounted().is_empty(),
                "full round {round}"
            );
        }
        let plain0 = engine
            .eval_value("gcPlain[0]")
            .expect("plain0")
            .as_object()
            .expect("object");
        let custom0 = engine
            .eval_value("gcCustom[0]")
            .expect("custom0")
            .as_object()
            .expect("object");
        let custom1 = engine
            .eval_value("gcCustom[1]")
            .expect("custom1")
            .as_object()
            .expect("object");
        let mat0 = engine
            .eval_value("gcMaterialized[0]")
            .expect("mat0")
            .as_object()
            .expect("object");
        let mat1 = engine
            .eval_value("gcMaterialized[1]")
            .expect("mat1")
            .as_object()
            .expect("object");
        assert!(engine.realm().vm.heap.is_inline_typed(plain0));
        assert!(engine.realm().vm.heap.is_inline_typed(custom0));
        assert!(!engine.realm().vm.heap.is_inline_typed(custom1));
        assert!(!engine.realm().vm.heap.is_inline_typed(mat0));
        assert!(engine.realm().vm.heap.is_inline_typed(mat1));
        assert_eq!(
            engine
                .eval_script(
                    r#"(() => {
                        let ok = true;
                        for (let i = 0; i < 8; i++) {
                            const p = gcPlain[i];
                            if (p.length !== 64 || p[0] !== i || p[3] !== i + 3) ok = false;
                            for (let j = 4; j < 64; j++) if (p[j] !== 0) ok = false;
                            const c = gcCustom[i];
                            if (c.length !== 4 || c[0] !== i || c[3] !== i + 3
                                || c.tag !== 'k' + i || c.extra.n !== i) ok = false;
                            const m = gcMaterialized[i];
                            if (m.length !== 16 || m[0] !== i) ok = false;
                        }
                        if (gcMaterialized[0].buffer !== gcBuf0) ok = false;
                        if (gcMaterialized[3].buffer !== gcBuf3) ok = false;
                        if (gcCustom[1].buffer !== gcCustomBuf) ok = false;
                        if (new Uint8Array(gcBuf0)[0] !== 0) ok = false;
                        if (new Uint8Array(gcBuf3)[0] !== 3) ok = false;
                        if (new Float64Array(gcCustomBuf).join() !== '1,2,3,4') ok = false;
                        return ok ? 'ok' : 'bad';
                    })()"#,
                )
                .expect("check"),
            "ok"
        );
    }

    #[test]
    fn float64_from_packed_array_and_fallback_edge_cases() {
        let rows: &[(&str, &str)] = &[
            (
                "var out=[]; for(var i=0;i<6;i++){out.push(new Float64Array([1,2,3,4]).join());} \
                 out.join('|')",
                "1,2,3,4|1,2,3,4|1,2,3,4|1,2,3,4|1,2,3,4|1,2,3,4",
            ),
            (
                "var p=Object.getPrototypeOf([][Symbol.iterator]()); var orig=p.next; var i=0; \
                 p.next=function(){return i<2?{value:10+i++,done:false}:{value:undefined,done:true};}; \
                 var r=new Float64Array([1,2,3,4]).join(); p.next=orig; r",
                "10,11",
            ),
            (
                "Object.defineProperty(Array.prototype,1,{value:42,configurable:true}); \
                 var r=new Float64Array([1,,3,4]).join(); delete Array.prototype[1]; r",
                "1,42,3,4",
            ),
            (
                "var b=new ArrayBuffer(32,{maxByteLength:64}); \
                 var l={valueOf:function(){b.resize(8); return 4;}}; \
                 try{new Float64Array(b,0,l); 'no'}catch(e){e.name}",
                "RangeError",
            ),
            (
                "var b=new ArrayBuffer(32); var o={valueOf:function(){b.transfer(); return 0;}}; \
                 try{new Float64Array(b,o,2); 'no'}catch(e){e.name}",
                "TypeError",
            ),
            (
                "try{new Float64Array(0x40000000); 'no'}catch(e){e.name}",
                "RangeError",
            ),
            (
                "var err; try{new BigInt64Array([1,2,3,4]); err='no'}catch(e){err=e.name} \
                 err+'|'+new BigInt64Array([1n,2n,3n,4n]).join()",
                "TypeError|1,2,3,4",
            ),
            (
                "class Sub extends Float64Array { static get [Symbol.species]() { return Float32Array; } } \
                 var s=new Sub([1,2,3,4]); var c=s.slice(1,3); \
                 [s instanceof Sub, Object.getPrototypeOf(s)===Sub.prototype, s.join(), \
                  c instanceof Float32Array, c.join()].join('|')",
                "true|true|1,2,3,4|true|2,3",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(run(source), *expected, "{source}");
        }
    }

    #[test]
    fn inline_numeric_array_sources_encode_inline_and_fall_back_on_holes() {
        let mut engine = crate::Engine::new().expect("engine");
        let inline = |engine: &mut crate::Engine, source: &str| {
            let value = engine.eval_value(source).expect(source);
            let id = value.as_object().expect("object");
            engine.realm().vm.heap.is_inline_typed(id)
        };
        for source in [
            "new Float64Array([1, 2])",
            "new Float64Array([1, 2, 3, 4])",
            "Float64Array.from([1, 2, 3, 4])",
            "new Uint8ClampedArray([-1, 0.5, 255.5, 300])",
        ] {
            assert!(inline(&mut engine, source), "expected inline: {source}");
        }
        for source in [
            "new Float64Array([1, , 3])",
            "new Float64Array([1, '2', 3])",
        ] {
            assert!(!inline(&mut engine, source), "expected fallback: {source}");
        }
        let rows: &[(&str, &str)] = &[
            ("new Float64Array([1, 2]).join()", "1,2"),
            ("new Float64Array([1, 2, 3, 4]).join()", "1,2,3,4"),
            ("Float64Array.from([1, 2, 3, 4]).join()", "1,2,3,4"),
            (
                "new Uint8ClampedArray([-1, 0.5, 255.5, 300]).join()",
                "0,0,255,255",
            ),
            ("new Float64Array([1, , 3]).join()", "1,NaN,3"),
            ("new Float64Array([1, '2', 3]).join()", "1,2,3"),
        ];
        for (source, expected) in rows {
            assert_eq!(run(source), *expected, "{source}");
        }
    }

    #[test]
    fn float16_inline_numeric_array_sources_use_heap_storage_and_read_elements() {
        let mut engine = crate::Engine::new().expect("engine");
        for source in [
            "new Float16Array([1, 2])",
            "new Float16Array([1, 2, 3])",
            "new Float16Array([1, 2, 3, 4])",
            "new Float16Array([1 / undefined, NaN, Number.NaN])",
            "Float16Array.from([1, 2, 3])",
        ] {
            let value = engine.eval_value(source).expect(source);
            let id = value.as_object().expect("object");
            assert!(!engine.realm().vm.heap.is_inline_typed(id), "{source}");
        }
        let checks = [
            "const a = new Float16Array([1, 2, 3]); \
             return a[0] === 1 && a[1] === 2 && a[2] === 3;",
            "const z = new Float16Array([0, -0]); \
             return Object.is(z[0], 0) && Object.is(z[1], -0);",
            "const n = new Float16Array([1 / undefined, NaN, Number.NaN]); \
             return Number.isNaN(n[0]) && Number.isNaN(n[1]) && Number.isNaN(n[2]);",
            "const n = new Float16Array([1 / undefined, NaN, Number.NaN]); \
             const s = new Float16Array([1 / undefined, NaN, Number.NaN]).sort(); \
             return Object.is(s[0], n[0]) && Object.is(s[1], n[1]) && Object.is(s[2], n[2]);",
            "const f = new Float16Array([NaN, 1, 0, -0, -2, NaN]).sort(); \
             return f[0] === -2 && Object.is(f[1], -0) && Object.is(f[2], 0) && f[3] === 1 \
             && Number.isNaN(f[4]) && Number.isNaN(f[5]);",
        ];
        for check in checks {
            let source = format!("(() => {{ {check} }})() ? 'ok' : 'bad'");
            assert_eq!(run(&source), "ok", "{check}");
        }
    }

    #[test]
    fn small_inline_typed_arrays_sort_default_and_with_comparator_for_all_kinds() {
        let mut engine = crate::Engine::new().expect("engine");
        for ctor in [
            "Int8Array",
            "Uint8Array",
            "Uint8ClampedArray",
            "Int16Array",
            "Uint16Array",
            "Int32Array",
            "Uint32Array",
            "Float32Array",
            "Float64Array",
        ] {
            let source = format!("new {ctor}([3, 1, 4, 2])");
            let value = engine.eval_value(&source).expect(&source);
            let id = value.as_object().expect("object");
            assert!(engine.realm().vm.heap.is_inline_typed(id), "{source}");
        }
        let script = r#"(() => {
            const base = [3, 1, 4, 0, 2, 6, 5, 7];
            const names = [
                ['Int8Array', false], ['Uint8Array', false],
                ['Uint8ClampedArray', false], ['Int16Array', false],
                ['Uint16Array', false], ['Int32Array', false],
                ['Uint32Array', false], ['Float16Array', false],
                ['Float32Array', false], ['Float64Array', false],
                ['BigInt64Array', true], ['BigUint64Array', true],
            ];
            const cmp = (x, y) => (x < y ? -1 : x > y ? 1 : 0);
            const desc = (x, y) => (x < y ? 1 : x > y ? -1 : 0);
            for (const [name, isBig] of names) {
                const Ctor = globalThis[name];
                for (let len = 0; len <= 8; len++) {
                    const raw = base.slice(0, len).reverse();
                    const src = isBig ? raw.map((v) => BigInt(v)) : raw;
                    const asc = src.slice().sort(cmp);
                    const dsc = src.slice().sort(desc);
                    const a = new Ctor(src);
                    a.sort();
                    if (a.length !== len) return 'bad';
                    for (let i = 0; i < len; i++) {
                        if (!Object.is(a[i], asc[i])) return 'bad';
                    }
                    const b = new Ctor(src);
                    b.sort((x, y) => (x < y ? 1 : x > y ? -1 : 0));
                    if (b.length !== len) return 'bad';
                    for (let i = 0; i < len; i++) {
                        if (!Object.is(b[i], dsc[i])) return 'bad';
                    }
                }
            }
            for (const name of ['Float16Array', 'Float32Array', 'Float64Array']) {
                const Ctor = globalThis[name];
                const s3 = new Ctor([NaN, 0, -0]).sort();
                if (!Object.is(s3[0], -0) || !Object.is(s3[1], 0) || !Object.is(s3[2], NaN)) {
                    return 'bad';
                }
                const s4 = new Ctor([1, NaN, 0, -0]).sort();
                if (!Object.is(s4[0], -0) || !Object.is(s4[1], 0) || !Object.is(s4[2], 1)
                    || !Object.is(s4[3], NaN)) {
                    return 'bad';
                }
                const c = new Ctor([1, -2, 3, 0]);
                c.sort((x, y) => (x < y ? 1 : x > y ? -1 : 0));
                const expected = [3, 1, 0, -2];
                for (let i = 0; i < expected.length; i++) {
                    if (!Object.is(c[i], expected[i])) return 'bad';
                }
            }
            return 'ok';
        })()"#;
        assert_eq!(engine.eval_script(script).expect("check"), "ok");
    }
}
