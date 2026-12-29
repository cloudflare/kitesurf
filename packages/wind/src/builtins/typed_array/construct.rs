// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::builtins::{R, arg, with_roots};
use crate::heap::{DenseView, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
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

fn encode_into<T: Copy>(kind: Kind, items: &[T], bytes: &mut [u8], to_f64: impl Fn(T) -> f64) {
            for (&item, chunk) in items.iter().zip(bytes.chunks_exact_mut(4)) {
                chunk.copy_from_slice(&(to_f64(item) as f32).to_bits().to_le_bytes());
            for (&item, chunk) in items.iter().zip(bytes.chunks_exact_mut(8)) {
                chunk.copy_from_slice(&f64_le_bytes(to_f64(item)));
            for (&item, chunk) in items.iter().zip(bytes.chunks_exact_mut(2)) {
                chunk.copy_from_slice(&(to_int32(to_f64(item)) as u16).to_le_bytes());
            for (&item, chunk) in items.iter().zip(bytes.chunks_exact_mut(size)) {
                write_le(chunk, number_bits(kind, to_f64(item)).unwrap_or(0));
    let dense = vm.heap.elements.get(elem_id)?.as_dense()?;
    if let DenseView::Values(items) = dense
        && !items.iter().all(|v| v.is_number())
    {
        return None;
    }
    let len = dense.len();
    match dense {
        DenseView::Empty => {}
        DenseView::F64(items) => encode_into(kind, items, &mut bytes, |value| value),
        DenseView::Values(items) => {
            encode_into(kind, items, &mut bytes, |value| value.as_number_unchecked());
        let proto = proto_source.resolve(vm, host, kind)?;
    let proto = proto_source.resolve(vm, host, kind)?;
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
                return view_from_buffer(vm, host, args, id, kind, proto_source);
            }
                return copy_typed_source(vm, host, source, id, kind, proto_source);
            }
            let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
            let method = get_property(vm, host, source, iter_atom)?;
            if !method.is_nullish() {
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
        with_roots(vm, |vm| {
            vm.root_temp(Value::from_object(proto));
            let ab_proto = vm.intrinsics.array_buffer_proto;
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
}
