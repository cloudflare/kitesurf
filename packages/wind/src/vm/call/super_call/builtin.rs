// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! In-loop built-in subclass construction and lightweight native constructor shims.
//! These paths avoid building temporary `new_target_context` dictionaries on hot calls.

use alloc::vec;
use alloc::vec::Vec;

use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::builtins::typed_array::construct::{NumericArrayBytes, encode_plain_numeric_array};
use crate::builtins::typed_array::view::alloc_inline_typed;
use crate::compiler::bytecode::Entry;
use crate::error::JsError;
use crate::heap::{FLAG_CTOR, FLAG_IS_PROTO, ObjHeader, ObjectKind};
#[cfg(feature = "gc_zeal")]
use crate::heap::SlabClass;
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NATIVE_WORK_PER_STEP, Vm, constructor_prototype};

use super::super::leave::PackedResume;
use super::super::super::instance_of::{
    CTOR_KIND_ARRAY, CTOR_KIND_ERROR, CTOR_KIND_MAP, CTOR_KIND_OBJECT, CTOR_KIND_SET,
    cache_builtin_ctor_entry, constructor_prototype_with_header, native_proto_shape,
};
use super::{set_caller_pc, store_reg};

#[inline(always)]
fn next_hop_fuel(vm: &Vm, hops: u64) -> Option<(u64, u64)> {
    let fuel = vm.fuel;
    if hops == 0 || fuel == u64::MAX {
        return Some((fuel, vm.work_remainder));
    }
    if fuel == 0 {
        return None;
    }
    let total = vm.work_remainder.saturating_add(hops);
    if total < NATIVE_WORK_PER_STEP {
        return Some((fuel, total));
    }
    let steps = total / NATIVE_WORK_PER_STEP;
    if fuel > steps {
        Some((fuel - steps, total % NATIVE_WORK_PER_STEP))
    } else {
        None
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn alloc_empty_class0(
    vm: &mut Vm,
    kind: ObjectKind,
    shape: ShapeId,
    proto: Option<ObjectId>,
) -> ObjectId {
    vm.heap.alloc_empty_class0_fast(kind, shape, proto)
}

#[cfg(feature = "gc_zeal")]
fn alloc_empty_class0(
    vm: &mut Vm,
    kind: ObjectKind,
    shape: ShapeId,
    proto: Option<ObjectId>,
) -> ObjectId {
    let mut header = ObjHeader::new(kind);
    header.shape = shape;
    header.proto = proto;
    vm.rooted_alloc_object(SlabClass::Class0, header)
}

/// Allocates a `Class0` cell with custom payload and `aux_u32`, keeping `gc_zeal` rooted.
/// Callers must keep `proto` reachable when allocating on the non-`gc_zeal` fast path.
#[inline(always)]
pub(in crate::vm::call) fn alloc_class0_payload(
    vm: &mut Vm,
    kind: ObjectKind,
    proto: Option<ObjectId>,
    payload: u64,
    aux_u32: u32,
) -> ObjectId {
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap
            .alloc_class0_payload_fast(kind, proto, payload, aux_u32)
    }
    #[cfg(feature = "gc_zeal")]
    {
        let mut header = ObjHeader::new(kind);
        header.proto = proto;
        header.payload = payload;
        header.aux_u32 = aux_u32;
        vm.rooted_alloc_object(SlabClass::Class0, header)
    }
}

/// Constructs `new TypedArray(n)` with non-negative `i32` or omitted length inside the loop.
/// Non-integer arguments, OOM, and pending collections fall back to `ta_ctor`.
#[inline(never)]
pub(super) fn construct_typed_array_fast(
    vm: &mut Vm,
    a: u8,
    argc: u8,
    resume_pc: u32,
    code: u8,
) -> PackedResume {
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    let caller_base = caller.reg_base() as usize;
    let slot = caller_base + usize::from(a);
    let Some(kind) = crate::builtins::typed_array_ops::TypedArrayKind::from_code(code) else {
        return PackedResume::NONE;
    };
    let Some(proto) = vm.intrinsics.typed_array_protos[usize::from(code)] else {
        return PackedResume::NONE;
    };
    let len = if argc == 0 {
        0u32
    } else {
        let Some(&arg0) = vm.regs.get(slot + 1) else {
            return PackedResume::NONE;
        };
        if arg0.is_undefined() {
            0u32
        } else if let Some(n) = arg0.as_i32() {
            if n < 0 {
                return PackedResume::NONE;
            }
            n as u32
        } else if argc == 1
            && let Some(src_id) = arg0.as_object()
            && code <= crate::realm::TYPED_FLOAT64
        {
            return construct_typed_array_from_array_fast(
                vm,
                slot,
                caller_base,
                resume_pc,
                proto,
                code,
                kind,
                src_id,
            );
        } else {
            return PackedResume::NONE;
        }
    };
    let Some(byte_len) = len.checked_mul(kind.elem_size()) else {
        return PackedResume::NONE;
    };
    if byte_len > crate::heap::data::MAX_ARRAY_BUFFER_BYTES {
        return PackedResume::NONE;
    }
    if code <= crate::realm::TYPED_FLOAT64 && byte_len <= crate::heap::INLINE_TYPED_MAX_BYTES {
        return finish_inline_typed_fast(
            vm,
            slot,
            caller_base,
            resume_pc,
            proto,
            code,
            len,
            byte_len,
        );
    }
    let buffer = if (byte_len as usize) >= crate::heap::data::LAZY_BUFFER_MIN {
        if !vm.heap.array_buffers.can_add_lazy(u64::from(byte_len)) {
            return PackedResume::NONE;
        }
        crate::heap::ArrayBufferData::lazy_zero(byte_len)
    } else if byte_len == 0 {
        crate::heap::ArrayBufferData::new(Vec::new())
    } else {
        if (byte_len as usize) >= 128 * 1024 {
            vm.heap.ensure_room_below(byte_len as usize);
        }
        let Some(bytes) = crate::heap::try_alloc_zeroed_bytes(byte_len as usize) else {
            return PackedResume::NONE;
        };
        crate::heap::ArrayBufferData::new(bytes)
    };
    let buf_raw = vm.heap.array_buffers.alloc_raw(buffer);
    if vm.heap.array_buffers.has_grown() {
        vm.heap.ask_for_look();
    }
    finish_typed_array_fast(
        vm,
        slot,
        caller_base,
        resume_pc,
        proto,
        code,
        len,
        byte_len,
        buf_raw,
    )
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn finish_inline_typed_fast(
    vm: &mut Vm,
    slot: usize,
    caller_base: usize,
    resume_pc: u32,
    proto: ObjectId,
    code: u8,
    len: u32,
    byte_len: u32,
) -> PackedResume {
    let view = alloc_inline_typed(vm, proto, code, len, byte_len, None);
    store_reg(vm, slot, Value::from_object(view));
    PackedResume::same_frame(vm, caller_base, resume_pc)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn construct_typed_array_from_array_fast(
    vm: &mut Vm,
    slot: usize,
    caller_base: usize,
    resume_pc: u32,
    proto: ObjectId,
    code: u8,
    kind: crate::builtins::typed_array_ops::TypedArrayKind,
    src_id: ObjectId,
) -> PackedResume {
    let encoded = match encode_plain_numeric_array(vm, src_id, kind) {
        Some(Ok(encoded)) => encoded,
        Some(Err(_)) | None => return PackedResume::NONE,
    };
    match encoded {
        NumericArrayBytes::Inline {
            len,
            byte_len,
            words,
        } => {
            let view = alloc_inline_typed(vm, proto, code, len, byte_len, Some(&words));
            store_reg(vm, slot, Value::from_object(view));
            PackedResume::same_frame(vm, caller_base, resume_pc)
        }
        NumericArrayBytes::Heap { len, bytes } => {
            let buffer = crate::heap::ArrayBufferData::new(bytes);
            let buf_raw = vm.heap.array_buffers.alloc_raw(buffer);
            if vm.heap.array_buffers.has_grown() {
                vm.heap.ask_for_look();
            }
            let byte_len = len * kind.elem_size();
            finish_typed_array_fast(
                vm,
                slot,
                caller_base,
                resume_pc,
                proto,
                code,
                len,
                byte_len,
                buf_raw,
            )
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn finish_typed_array_fast(
    vm: &mut Vm,
    slot: usize,
    caller_base: usize,
    resume_pc: u32,
    proto: ObjectId,
    code: u8,
    len: u32,
    byte_len: u32,
    buf_raw: u32,
) -> PackedResume {
    let ab_proto = vm.intrinsics.array_buffer_proto;
    let buf = alloc_class0_payload(
        vm,
        ObjectKind::ArrayBuffer,
        ab_proto,
        u64::from(buf_raw),
        byte_len,
    );
    let view_raw = vm.heap.typed_arrays.alloc_raw(crate::heap::TypedArrayData {
        buffer: Some(buf),
        byte_offset: 0,
        length: len,
        kind: code,
        data: buf_raw,
    });
    let low = u64::from(view_raw);
    let payload = if code <= crate::realm::TYPED_FLOAT64 && buf_raw != 0 && buf_raw < (1 << 28) {
        let fast = (buf_raw << 4) | u32::from(code);
        low | (u64::from(fast) << 32)
    } else {
        low
    };
    #[cfg(feature = "gc_zeal")]
    let root_base = {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(buf));
        base
    };
    let view = alloc_class0_payload(vm, ObjectKind::TypedArray, Some(proto), payload, len);
    #[cfg(feature = "gc_zeal")]
    vm.exit_roots(root_base);
    store_reg(vm, slot, Value::from_object(view));
    PackedResume::same_frame(vm, caller_base, resume_pc)
}

/// Maps a cached built-in tag to its intrinsic prototype.
/// Used when the subclass `prototype` property is not an object.
pub(super) fn builtin_fallback_proto(vm: &Vm, tag: u8) -> Option<ObjectId> {
    match tag {
        CTOR_KIND_ARRAY => vm.intrinsics.array_proto,
        CTOR_KIND_MAP => vm.intrinsics.map_proto,
        CTOR_KIND_SET => vm.intrinsics.set_proto,
        CTOR_KIND_ERROR => vm.intrinsics.error_proto,
        CTOR_KIND_OBJECT => vm.intrinsics.object_proto,
        _ => None,
    }
}

/// Constructs a built-in subclass instance inside the interpreter loop.
/// Returns `None` when the call needs the general slow path or host work.
pub(super) fn construct_builtin_in_loop(
    vm: &mut Vm,
    tag: u8,
    proto: Option<ObjectId>,
    first: usize,
    argc: usize,
    resume_pc: u32,
) -> Option<Value> {
    match tag {
        CTOR_KIND_ARRAY => construct_array(vm, proto, first, argc),
        CTOR_KIND_MAP | CTOR_KIND_SET => construct_collection(vm, tag, proto, first, argc),
        CTOR_KIND_ERROR => construct_error(vm, proto, first, argc, resume_pc),
        CTOR_KIND_OBJECT => Some(super::instance::create_inline(vm, proto).0),
        _ => None,
    }
}

fn construct_array(
    vm: &mut Vm,
    proto: Option<ObjectId>,
    first: usize,
    argc: usize,
) -> Option<Value> {
    if argc == 0 {
        let id = alloc_empty_class0(vm, ObjectKind::Array, ShapeId::DENSE_ARRAY, proto);
        return Some(Value::from_object(id));
    }
    if argc == 1 {
        let arg0 = *vm.regs.get(first)?;
        if let Some(n) = arg0.as_i32() {
            let len = u32::try_from(n).ok()?;
            return crate::builtins::array_with_len_proto(vm, len, proto).ok();
        }
        if !arg0.is_number() {
            return crate::builtins::make_array_owned_proto(vm, vec![arg0], proto).ok();
        }
        return None;
    }
    let slice = vm.regs.get(first..first + argc)?.to_vec();
    crate::builtins::make_array_owned_proto(vm, slice, proto).ok()
}

fn construct_collection(
    vm: &mut Vm,
    tag: u8,
    proto: Option<ObjectId>,
    first: usize,
    argc: usize,
) -> Option<Value> {
    if argc == 0 || vm.regs.get(first).is_some_and(|v| v.is_nullish()) {
        let kind = if tag == CTOR_KIND_MAP {
            ObjectKind::Map
        } else {
            ObjectKind::Set
        };
        let id = alloc_empty_class0(vm, kind, ShapeId::EMPTY, proto);
        return Some(Value::from_object(id));
    }
    None
}

fn construct_error(
    vm: &mut Vm,
    proto: Option<ObjectId>,
    first: usize,
    argc: usize,
    resume_pc: u32,
) -> Option<Value> {
    if vm.proposals || argc > 1 {
        return None;
    }
    let proto_id = proto?;
    let msg = if argc == 0 {
        None
    } else {
        let v = *vm.regs.get(first)?;
        if v.is_undefined() {
            None
        } else {
            Some(v.as_string()?)
        }
    };
    set_caller_pc(vm, resume_pc);
    crate::builtins::error::stack::alloc_error_unrooted(vm, proto_id, msg).map(Value::from_object)
}

pub(in crate::vm::call) fn construct_direct_error(
    vm: &mut Vm,
    callee_id: ObjectId,
    slot: usize,
    argc: u8,
    resume_pc: u32,
) -> Option<Value> {
    if vm.proposals || argc > 1 {
        return None;
    }
    let proto = if Some(callee_id) == vm.intrinsics.error_ctor {
        vm.intrinsics.error_proto?
    } else if Some(callee_id) == vm.intrinsics.type_error_ctor {
        vm.intrinsics.type_error_proto?
    } else {
        return None;
    };
    construct_error(vm, Some(proto), slot + 1, usize::from(argc), resume_pc)
}

#[inline(never)]
pub(super) fn finish_cached_builtin_ctor(
    vm: &mut Vm,
    tag: u8,
    proto_bits: u64,
    site: u64,
    hops: u64,
) -> PackedResume {
    let Some((next_fuel, next_rem)) = next_hop_fuel(vm, hops) else {
        return PackedResume::NONE;
    };
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    let caller_base = caller.reg_base() as usize;
    let a = site as u8;
    let argc = usize::from((site >> 8) as u8);
    let resume_pc = (site >> 32) as u32;
    let slot = caller_base + usize::from(a);
    let proto = Value(proto_bits).as_object();
    let Some(value) = construct_builtin_in_loop(vm, tag, proto, slot + 1, argc, resume_pc) else {
        return PackedResume::NONE;
    };
    vm.fuel = next_fuel;
    vm.work_remainder = next_rem;
    store_reg(vm, slot, value);
    PackedResume::same_frame(vm, caller_base, resume_pc)
}

fn resolve_builtin_parent(
    vm: &mut Vm,
    direct_parent: ObjectId,
) -> Option<(u8, ObjectId, ObjectId, u32)> {
    let mut current = direct_parent;
    let mut hops = 1u32;
    while let Some((_, chunk, marks)) = super::closure_parts(vm, current) {
        if marks & FLAG_CTOR == 0 || !super::is_default_derived_ctor(vm, current, chunk) {
            return None;
        }
        hops = hops.checked_add(1)?;
        current = vm.heap.proto_of(current)?;
    }
    let (tag, proto) = [
        (
            vm.intrinsics.array_ctor,
            CTOR_KIND_ARRAY,
            vm.intrinsics.array_proto,
        ),
        (
            vm.intrinsics.map_ctor,
            CTOR_KIND_MAP,
            vm.intrinsics.map_proto,
        ),
        (
            vm.intrinsics.set_ctor,
            CTOR_KIND_SET,
            vm.intrinsics.set_proto,
        ),
        (
            vm.intrinsics.error_ctor,
            CTOR_KIND_ERROR,
            vm.intrinsics.error_proto,
        ),
        (
            vm.intrinsics.object_ctor,
            CTOR_KIND_OBJECT,
            vm.intrinsics.object_proto,
        ),
    ]
    .into_iter()
    .find_map(|(ctor, tag, proto)| (ctor == Some(current)).then_some((tag, proto)))?;
    Some((tag, current, proto?, hops))
}

/// Caches and constructs a default derived subclass of an intrinsic built-in.
/// Returns `NONE` for non-built-in parents so the ordinary constructor path runs.
#[cold]
#[inline(never)]
pub(super) fn construct_default_derived_fast(
    vm: &mut Vm,
    callee: ObjectId,
    g0: [u64; 2],
    g1: [u64; 2],
    site: u64,
) -> PackedResume {
    let Some(direct_parent) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        return PackedResume::NONE;
    };
    let Some((tag, native_ctor, fallback, hops)) = resolve_builtin_parent(vm, direct_parent) else {
        return PackedResume::NONE;
    };
    let Some(resolved) = constructor_prototype_with_header(vm, callee, g0, g1) else {
        return PackedResume::NONE;
    };
    let proto_id = match resolved {
        Some(proto_id) => {
            cache_builtin_ctor_entry(vm, callee, direct_parent, native_ctor, proto_id, tag, hops);
            proto_id
        }
        None => fallback,
    };
    finish_cached_builtin_ctor(
        vm,
        tag,
        Value::from_object(proto_id).to_bits(),
        site,
        u64::from(hops),
    )
}

/// Invokes a built-in constructor with a one-slot shaped shim instead of a dictionary context.
/// The shim is a local value so nested constructor calls stay isolated.
pub(crate) fn construct_native_with_shim(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    start_parent: ObjectId,
    args: &[Value],
    new_target: Value,
    initial_hops: u64,
) -> Option<Result<Value, JsError>> {
    let mut current = start_parent;
    let mut hops = initial_hops;
    while let Some((_, chunk, marks)) = super::closure_parts(vm, current) {
        if marks & FLAG_CTOR == 0 || !super::is_default_derived_ctor(vm, current, chunk) {
            return None;
        }
        hops = hops.saturating_add(1);
        current = vm.heap.proto_of(current)?;
    }
    let (_, fallback) = [
        (vm.intrinsics.promise.ctor, vm.intrinsics.promise.proto),
        (vm.intrinsics.map_ctor, vm.intrinsics.map_proto),
        (vm.intrinsics.set_ctor, vm.intrinsics.set_proto),
        (vm.intrinsics.error_ctor, vm.intrinsics.error_proto),
        (vm.intrinsics.array_ctor, vm.intrinsics.array_proto),
    ]
    .into_iter()
    .find(|(ctor, _)| *ctor == Some(current))?;
    let fallback = fallback?;
    let (next_fuel, next_rem) = next_hop_fuel(vm, hops)?;
    let nt_id = new_target.as_object()?;
    if !matches!(
        vm.heap.kind_of(nt_id),
        ObjectKind::Closure | ObjectKind::NativeFn
    ) {
        return None;
    }
    let resolved = constructor_prototype(vm, nt_id)?;
    let final_proto = resolved.unwrap_or(fallback);
    let native_header = vm.heap.header(current);
    if native_header.kind != ObjectKind::NativeFn
        || native_header.flags & FLAG_CTOR == 0
        || native_header.flags & FLAG_NON_CONSTRUCTIBLE != 0
    {
        return None;
    }
    let native = *vm.natives.get(native_header.aux_u32 as usize)?;
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(current));
    vm.root_temp(Value::from_object(final_proto));
    for &arg in args {
        vm.root_temp(arg);
    }
    let shape = native_proto_shape(vm);
    let mut shim_header = ObjHeader::new(ObjectKind::NativeFn);
    shim_header.shape = shape;
    shim_header.proto = native_header.proto;
    shim_header.payload = native_header.payload;
    shim_header.flags = native_header.flags & !FLAG_IS_PROTO;
    shim_header.aux_u32 = native_header.aux_u32;
    let shim = Value::from_object(vm.heap.alloc_pair_object(
        shim_header,
        Value::from_object(final_proto),
        Value::UNDEFINED,
    ));
    vm.root_temp(shim);
    vm.fuel = next_fuel;
    vm.work_remainder = next_rem;
    let result = native.invoke(vm, host, shim, args);
    vm.exit_roots(base);
    Some(result)
}

/// Enters `new Promise(executor)` inside `run_u32` for plain JS closure executors.
/// Keeps the promise in caller slot `a` and omits `reject` when the executor cannot read it.
#[inline(never)]
pub(super) fn push_construct_promise(
    vm: &mut Vm,
    limit: usize,
    a: u8,
    resume_pc: u32,
) -> PackedResume {
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let caller_base = caller.reg_base() as usize;
    let slot = caller_base + usize::from(a);
    let Some(callee) = vm.regs.get(slot).copied().and_then(Value::as_object) else {
        return PackedResume::NONE;
    };
    if Some(callee) != vm.intrinsics.promise.ctor {
        return PackedResume::NONE;
    }
    let Some(exec_id) = vm.regs.get(slot + 1).copied().and_then(Value::as_object) else {
        return PackedResume::NONE;
    };
    let Some(target) = super::find_plain(vm, exec_id) else {
        return PackedResume::NONE;
    };
    let this = if !target.entry.has(Entry::CONVERTS_THIS) {
        Value::UNDEFINED
    } else {
        vm.global_object
            .map_or(Value::UNDEFINED, Value::from_object)
    };
    let can_omit = !target
        .entry
        .has(Entry::READS_EXTRA_ARGS | Entry::CONVERTS_THIS);
    let write_argc = if can_omit {
        target.entry.parameters().min(2)
    } else {
        2
    };
    #[cfg(not(feature = "gc_zeal"))]
    let (promise, resolve, reject) = {
        let Some(proto) = vm.intrinsics.promise.proto else {
            return PackedResume::NONE;
        };
        let Some(fn_shape) = vm.intrinsics.promise.function_shape else {
            return PackedResume::NONE;
        };
        let fn_proto = vm.intrinsics.function_proto;
        let fn_index = vm.intrinsics.promise.function_index;
        let promise = vm.heap.alloc_inline_promise_fast(Some(proto));
        #[cfg(test)]
        for _ in 0..write_argc {
            crate::counters::count(crate::counters::Event::StatefulFunction);
        }
        let resolve = if write_argc >= 1 {
            Value::from_object(vm.heap.alloc_resolving_fn_fast(
                fn_shape,
                fn_proto,
                fn_index,
                promise,
                crate::heap::promise::SHORTCUT_PROMISE_RESOLVE,
            ))
        } else {
            Value::UNDEFINED
        };
        let reject = if write_argc >= 2 {
            Value::from_object(vm.heap.alloc_resolving_fn_fast(
                fn_shape,
                fn_proto,
                fn_index,
                promise,
                crate::heap::promise::SHORTCUT_PROMISE_REJECT,
            ))
        } else {
            Value::UNDEFINED
        };
        (promise, resolve, reject)
    };
    #[cfg(feature = "gc_zeal")]
    let (promise, resolve, reject, target) = {
        let root_base = vm.enter_roots();
        vm.root_temp(Value::from_object(exec_id));
        let promise = crate::builtins::promise::new_promise(vm);
        vm.root_temp(Value::from_object(promise));
        let resolve = if write_argc >= 1 {
            let r = crate::builtins::promise::alloc_resolving_inline(vm, promise, false);
            vm.root_temp(r);
            r
        } else {
            Value::UNDEFINED
        };
        let reject = if write_argc >= 2 {
            let j = crate::builtins::promise::alloc_resolving_inline(vm, promise, true);
            vm.root_temp(j);
            j
        } else {
            Value::UNDEFINED
        };
        vm.exit_roots(root_base);
        let Some(target) = super::find_plain(vm, exec_id) else {
            return PackedResume::NONE;
        };
        (promise, resolve, reject, target)
    };
    vm.regs[slot] = Value::from_object(promise);
    super::set_caller_pc(vm, resume_pc);
    let base = slot + 1;
    let place = super::Place {
        ret_dst: crate::vm::frame::PROMISE_EXEC_DST | u16::from(a),
        ..super::Place::new(base, write_argc)
    };
    let frame = super::push(vm, &target, place);
    vm.regs[base] = this;
    if write_argc >= 1 {
        vm.regs[base + 1] = resolve;
    }
    if write_argc >= 2 {
        vm.regs[base + 2] = reject;
    }
    PackedResume::some(super::Resume::at_code(vm, &frame, target.code))
}

#[cfg(test)]
#[path = "builtin_tests.rs"]
mod tests;
