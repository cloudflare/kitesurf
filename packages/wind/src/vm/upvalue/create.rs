// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast-path and cold-path JS closure allocation and upvalue capture resolution.

#[cfg(not(feature = "gc_zeal"))]
use core::num::NonZeroU32;

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, UpvalueDesc, decode_bx};
use crate::error::{ErrorKind, JsError};
use crate::heap::ClosureData;
use crate::heap::{ObjectKind, ObjHeader, SlabClass};
use crate::value::{ChunkId, ObjectId, UpvalId, Value};

use super::{OpenUpvalue, capture_upvalue_in, closure_home};
use crate::vm::Vm;
use crate::vm::call::closure_payload;
use crate::vm::dispatch_cold::Pin;

/// Runs `ExtOp::NewClosure` in the interpreter loop without going through `exec_ext`.
/// Returns `false` when the closure carries a dynamic scope or its chunk is not resident.
#[inline(always)]
pub(in crate::vm) fn new_closure_in_loop(
    vm: &mut Vm,
    pin: Pin,
    reg_base: usize,
    word: u32,
    payload: u32,
) -> bool {
    let Ok(child_index) = u16::try_from(payload) else {
        return false;
    };
    let Some(&chunk) = pin.body().child_chunks().get(usize::from(child_index)) else {
        return false;
    };
    create_closure_to_reg(vm, reg_base as u32, decode_bx(word) as u8, chunk)
}

crate::vm::slot::slot_dispatch! {
    fn create_closure_to_reg -> (
        create_closure_to_reg_slot,
        create_closure_to_reg_slow,
        create_closure_to_reg_body
    )(vm: &mut Vm, reg_base: u32, reg: u8, chunk: ChunkId) -> bool
}

#[inline(always)]
fn create_closure_to_reg_body(vm: &mut Vm, reg_base: u32, reg: u8, chunk: ChunkId) -> bool {
    let Some(frame) = vm.frames.last() else {
        return false;
    };
    let Some(closure) = create_closure_for_body(vm, reg_base, frame.closure(), chunk) else {
        return false;
    };
    if let Some(slot) = vm.regs.get_mut(reg_base as usize + usize::from(reg)) {
        *slot = Value::from_object(closure);
    }
    true
}

/// Creates a closure for child chunk `child_index` of the active chunk.
/// Evicted chunks are materialized before delegating to the shared constructor.
pub(crate) fn create_closure(
    vm: &mut Vm,
    frame_index: usize,
    child_index: usize,
) -> Result<ObjectId, JsError> {
    let frame = vm
        .frames
        .get(frame_index)
        .copied()
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "no active frame for closure"))?;
    let chunk = resident_body(vm, frame.chunk())?
        .child_chunks()
        .get(child_index)
        .copied()
        .ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "closure child index out of range")
        })?;
    if vm.chunks.get(chunk).is_some_and(|c| {
        matches!(
            c.storage,
            crate::compiler::bytecode::ChunkStorage::Swapped(_)
        )
    }) {
        vm.ensure_resident(chunk)?;
    }
    create_closure_for(vm, frame.reg_base(), frame.closure(), chunk)
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))
}

pub(crate) fn create_closure_with(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
    proto_override: Option<Option<ObjectId>>,
    home: Option<ObjectId>,
    slab_class: SlabClass,
) -> Result<ObjectId, JsError> {
    if vm.chunks.get(chunk).is_some_and(|c| {
        matches!(
            c.storage,
            crate::compiler::bytecode::ChunkStorage::Swapped(_)
        )
    }) {
        vm.ensure_resident(chunk)?;
    }
    let (flags, has_slots, plan) = {
        let (flags, has_slots, upvalues) = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))?;
        let plan = match upvalues {
            [] => CapturePlan::Empty,
            &[d] if d.is_local => CapturePlan::SingleLocal(d.index),
            _ => CapturePlan::Many,
        };
        (flags, has_slots, plan)
    };
    let proto = proto_override.unwrap_or_else(|| {
        if (flags.0 & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC)) != 0 {
            special_proto(vm, flags).or(vm.intrinsics.function_proto)
        } else {
            vm.intrinsics.function_proto
        }
    });
    let effective_class = if slab_class == SlabClass::Class0 && has_slots {
        SlabClass::Class2
    } else {
        slab_class
    };
    #[cfg(not(feature = "gc_zeal"))]
    {
        create_closure_with_fast(
            vm,
            reg_base,
            parent_closure,
            chunk,
            proto,
            home,
            effective_class,
            plan,
        )
    }
    #[cfg(feature = "gc_zeal")]
    {
        create_closure_with_zeal(
            vm,
            reg_base,
            parent_closure,
            chunk,
            proto,
            home,
            effective_class,
            plan,
        )
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[allow(clippy::too_many_arguments)]
fn create_closure_with_fast(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
    proto: Option<ObjectId>,
    home: Option<ObjectId>,
    effective_class: SlabClass,
    plan: CapturePlan,
) -> Result<ObjectId, JsError> {
    let index = match plan {
        CapturePlan::SingleLocal(local_idx) => {
            let slot = reg_base.saturating_add(u32::from(local_idx));
            let upval = capture_upvalue_in(
                &mut vm.heap.upvalues,
                &mut vm.open_upvals,
                &mut vm.open_upvals_top,
                &mut vm.open_for_slot,
                slot,
            )
            .ok_or_else(closure_error)?;
            alloc_closure_data_one(&mut vm.heap, upval, home)
        }
        CapturePlan::Empty => match home {
            Some(home) => alloc_empty_home_closure(&mut vm.heap, home),
            None => 0,
        },
        CapturePlan::Many => alloc_closure_data_many(vm, reg_base, parent_closure, chunk, home)
            .ok_or_else(closure_error)?
            .get(),
    };
    let payload = closure_payload(index, Some(chunk));
    if effective_class == SlabClass::Class0 {
        vm.heap
            .alloc_closure_cell(proto, payload)
            .ok_or_else(closure_error)
    } else {
        let mut header = ObjHeader::new(ObjectKind::Closure);
        header.proto = proto;
        header.flags |= crate::heap::FLAG_CALLABLE;
        header.payload = payload;
        Ok(vm.heap.alloc_object(effective_class, header))
    }
}

#[cfg(feature = "gc_zeal")]
#[allow(clippy::too_many_arguments)]
fn create_closure_with_zeal(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
    proto: Option<ObjectId>,
    home: Option<ObjectId>,
    effective_class: SlabClass,
    plan: CapturePlan,
) -> Result<ObjectId, JsError> {
    let upvalues = match plan {
        CapturePlan::Empty => Vec::new(),
        CapturePlan::SingleLocal(local_idx) => {
            let slot = reg_base.saturating_add(u32::from(local_idx));
            let upval = capture_upvalue_in(
                &mut vm.heap.upvalues,
                &mut vm.open_upvals,
                &mut vm.open_upvals_top,
                &mut vm.open_for_slot,
                slot,
            )
            .ok_or_else(closure_error)?;
            vec![upval]
        }
        CapturePlan::Many => {
            let descriptors = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)
                .ok_or_else(closure_error)?
                .2;
            resolve_descriptors(
                &mut vm.heap,
                &mut vm.open_upvals,
                &mut vm.open_upvals_top,
                &mut vm.open_for_slot,
                (reg_base, parent_closure),
                descriptors,
            )
            .ok_or_else(closure_error)?
        }
    };
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = proto;
    header.flags |= crate::heap::FLAG_CALLABLE;
    if upvalues.is_empty() && home.is_none() {
        header.payload = closure_payload(0, Some(chunk));
        return Ok(vm.rooted_alloc_object(effective_class, header));
    }
    let object = vm.rooted_alloc_object(effective_class, header);
    let upvalues = vm.heap.upval_lists.alloc_slice(&upvalues);
    let index = vm.heap.closures.alloc_raw_with_bytes(
        ClosureData {
            env: None,
            upvalues,
            home,
        },
        0,
    );
    vm.heap
        .set_payload_fresh(object, closure_payload(index, Some(chunk)));
    Ok(object)
}

#[cold]
fn closure_error() -> JsError {
    JsError::new(ErrorKind::InternalError, "closure allocation failed")
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn create_closure_for(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
) -> Option<ObjectId> {
    create_closure_for_body(vm, reg_base, parent_closure, chunk)
}

#[derive(Clone, Copy)]
enum CapturePlan {
    Empty,
    SingleLocal(u16),
    Many,
}

#[inline(always)]
fn create_closure_for_body(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
) -> Option<ObjectId> {
    let (flags, has_slots, plan) = {
        let (flags, has_slots, upvalues) = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)?;
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::Closure);
        let plan = match upvalues {
            [] => CapturePlan::Empty,
            &[d] if d.is_local => CapturePlan::SingleLocal(d.index),
            _ => CapturePlan::Many,
        };
        (flags, has_slots, plan)
    };
    let proto = if (flags.0 & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC)) != 0 {
        special_proto(vm, flags).or(vm.intrinsics.function_proto)
    } else {
        vm.intrinsics.function_proto
    };
    let home = if flags.has(ChunkFlags::ARROW) {
        closure_home(vm, parent_closure)
    } else {
        None
    };
    let needs_inline =
        has_slots || flags.0 & (ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR) != 0;
    #[cfg(not(feature = "gc_zeal"))]
    {
        finish_closure_fast(
            vm,
            (reg_base, parent_closure, chunk),
            (proto, home, needs_inline),
            plan,
        )
    }
    #[cfg(feature = "gc_zeal")]
    {
        finish_closure_zeal(
            vm,
            (reg_base, parent_closure, chunk),
            (proto, home, needs_inline),
            plan,
        )
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn finish_closure_fast(
    vm: &mut Vm,
    (reg_base, parent_closure, chunk): (u32, ObjectId, ChunkId),
    (proto, home, needs_inline): (Option<ObjectId>, Option<ObjectId>, bool),
    plan: CapturePlan,
) -> Option<ObjectId> {
    let index = match plan {
        CapturePlan::SingleLocal(local_idx) => {
            let slot = reg_base.saturating_add(u32::from(local_idx));
            let upval = capture_upvalue_in(
                &mut vm.heap.upvalues,
                &mut vm.open_upvals,
                &mut vm.open_upvals_top,
                &mut vm.open_for_slot,
                slot,
            )?;
            alloc_closure_data_one(&mut vm.heap, upval, home)
        }
        CapturePlan::Empty => match home {
            Some(home) => alloc_empty_home_closure(&mut vm.heap, home),
            None => 0,
        },
        CapturePlan::Many => {
            alloc_closure_data_many(vm, reg_base, parent_closure, chunk, home)?.get()
        }
    };
    // Outside `gc_zeal`, `alloc_closure_cell` never runs GC or sweeps `heap.closures`,
    // so the new `ClosureData` slot stays live until `payload` binds it to the cell.
    let payload = closure_payload(index, Some(chunk));
    if needs_inline {
        return Some(alloc_closure_cell_class2(&mut vm.heap, proto, payload));
    }
    vm.heap.alloc_closure_cell(proto, payload)
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn alloc_closure_cell_class2(
    heap: &mut crate::heap::Heap,
    proto: Option<ObjectId>,
    payload: u64,
) -> ObjectId {
    let mut header = crate::heap::ObjHeader::new(crate::heap::ObjectKind::Closure);
    header.proto = proto;
    header.flags |= crate::heap::FLAG_CALLABLE;
    header.payload = payload;
    heap.alloc_object(crate::heap::SlabClass::Class2, header)
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn alloc_closure_data_one(
    heap: &mut crate::heap::Heap,
    upval: UpvalId,
    home: Option<ObjectId>,
) -> u32 {
    let upvalues = heap.upval_lists.alloc_one(upval);
    let data = ClosureData {
        env: None,
        home,
        upvalues,
    };
    match heap.closures.alloc_free_zero_bytes(|| data) {
        Some(raw) => raw,
        None => alloc_closure_data_cold(heap, data),
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn alloc_closure_data_cold(heap: &mut crate::heap::Heap, data: ClosureData) -> u32 {
    heap.closures.alloc_raw_with_bytes(data, 0)
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn alloc_empty_home_closure(heap: &mut crate::heap::Heap, home: ObjectId) -> u32 {
    heap.closures.alloc_raw_with_bytes(
        ClosureData {
            env: None,
            upvalues: crate::heap::UpvalListId::EMPTY,
            home: Some(home),
        },
        0,
    )
}

#[cfg(feature = "gc_zeal")]
fn finish_closure_zeal(
    vm: &mut Vm,
    (reg_base, parent_closure, chunk): (u32, ObjectId, ChunkId),
    (proto, home, needs_inline): (Option<ObjectId>, Option<ObjectId>, bool),
    plan: CapturePlan,
) -> Option<ObjectId> {
    let upvalues = match plan {
        CapturePlan::Empty => Vec::new(),
        CapturePlan::SingleLocal(local_idx) => {
            let slot = reg_base.saturating_add(u32::from(local_idx));
            let upval = capture_upvalue_in(
                &mut vm.heap.upvalues,
                &mut vm.open_upvals,
                &mut vm.open_upvals_top,
                &mut vm.open_for_slot,
                slot,
            )?;
            vec![upval]
        }
        CapturePlan::Many => {
            let descriptors = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)?.2;
            resolve_descriptors(
                &mut vm.heap,
                &mut vm.open_upvals,
                &mut vm.open_upvals_top,
                &mut vm.open_for_slot,
                (reg_base, parent_closure),
                descriptors,
            )?
        }
    };
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = proto;
    header.flags |= crate::heap::FLAG_CALLABLE;
    let class = if needs_inline {
        SlabClass::Class2
    } else {
        SlabClass::Class0
    };
    if upvalues.is_empty() && home.is_none() {
        header.payload = closure_payload(0, Some(chunk));
        return Some(vm.rooted_alloc_object(class, header));
    }
    // Under `gc_zeal`, `rooted_alloc_object` runs GC before allocating, so the object
    // cell must be allocated first and linked to `ClosureData` afterward.
    let object = vm.rooted_alloc_object(class, header);
    let upvalues = vm.heap.upval_lists.alloc_slice(&upvalues);
    let index = vm.heap.closures.alloc_raw_with_bytes(
        ClosureData {
            env: None,
            upvalues,
            home,
        },
        0,
    );
    vm.heap
        .set_payload_fresh(object, closure_payload(index, Some(chunk)));
    Some(object)
}

#[cfg(not(feature = "gc_zeal"))]
crate::vm::slot::slot_dispatch! {
    fn alloc_closure_data_many -> (
        alloc_closure_data_many_slot,
        alloc_closure_data_many_slow,
        alloc_closure_data_many_body
    )(
        vm: &mut Vm,
        reg_base: u32,
        parent_closure: ObjectId,
        chunk: ChunkId,
        home: Option<ObjectId>,
    ) -> Option<NonZeroU32>
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn alloc_closure_data_many_body(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
    home: Option<ObjectId>,
) -> Option<NonZeroU32> {
    let descriptors = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)?.2;
    let data = if descriptors.len() <= 5 {
        let mut list = [UpvalId::new(NonZeroU32::MIN); 5];
        let mut len = 0usize;
        resolve_descriptors_each(
            &mut vm.heap,
            &mut vm.open_upvals,
            &mut vm.open_upvals_top,
            &mut vm.open_for_slot,
            (reg_base, parent_closure),
            descriptors,
            |upval| {
                list[len] = upval;
                len += 1;
                true
            },
        )?;
        let upvalues = vm.heap.upval_lists.alloc_slice(&list[..len]);
        ClosureData {
            env: None,
            home,
            upvalues,
        }
    } else {
        let mut list = Vec::with_capacity(descriptors.len());
        resolve_descriptors_each(
            &mut vm.heap,
            &mut vm.open_upvals,
            &mut vm.open_upvals_top,
            &mut vm.open_for_slot,
            (reg_base, parent_closure),
            descriptors,
            |upval| {
                list.push(upval);
                true
            },
        )?;
        let upvalues = vm.heap.upval_lists.alloc_slice(&list);
        ClosureData {
            env: None,
            home,
            upvalues,
        }
    };
    let raw = match vm.heap.closures.alloc_free_zero_bytes(|| data) {
        Some(raw) => raw,
        None => alloc_closure_data_cold(&mut vm.heap, data),
    };
    NonZeroU32::new(raw)
}

#[inline(always)]
fn resolve_descriptors_each(
    heap: &mut crate::heap::Heap,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    (reg_base, parent_closure): (u32, ObjectId),
    descriptors: &[UpvalueDesc],
    mut push: impl FnMut(UpvalId) -> bool,
) -> Option<()> {
    let cells = &heap.cells;
    let closures = &heap.closures;
    let upval_lists = &heap.upval_lists;
    let upvals = &mut heap.upvalues;
    let mut parent_upvals: Option<Option<&[UpvalId]>> = None;
    for &descriptor in descriptors {
        let upval = if descriptor.is_local {
            let slot = reg_base.saturating_add(u32::from(descriptor.index));
            capture_upvalue_in(upvals, open_upvals, open_upvals_top, open_for_slot, slot)?
        } else {
            let slice = *parent_upvals.get_or_insert_with(|| {
                let raw = cells.get(parent_closure.raw() as usize + 1)?[0] as u32;
                closures
                    .get_raw(raw)
                    .map(|data| upval_lists.slice(data.upvalues))
            });
            *slice?.get(usize::from(descriptor.index))?
        };
        if !push(upval) {
            return None;
        }
    }
    Some(())
}

#[cfg(feature = "gc_zeal")]
fn resolve_descriptors(
    heap: &mut crate::heap::Heap,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    parent: (u32, ObjectId),
    descriptors: &[UpvalueDesc],
) -> Option<Vec<UpvalId>> {
    let mut list = Vec::with_capacity(descriptors.len());
    resolve_descriptors_each(
        heap,
        open_upvals,
        open_upvals_top,
        open_for_slot,
        parent,
        descriptors,
        |upval| {
            list.push(upval);
            true
        },
    )?;
    Some(list)
}

/// The prototype of generators and async functions. They do not inherit from
/// `Function.prototype` directly.
#[cold]
#[inline(never)]
fn special_proto(vm: &mut Vm, flags: ChunkFlags) -> Option<ObjectId> {
    let atom = match (
        flags.has(ChunkFlags::GENERATOR),
        flags.has(ChunkFlags::ASYNC),
    ) {
        (false, false) => return None,
        (false, true) => Atom::ASYNC_FUNCTION_PROTO,
        (true, false) => vm.atoms.intern("__ks_generator_func_proto"),
        (true, true) => vm.atoms.intern("__ks_async_gen_func_proto"),
    };
    vm.global_binding(atom)?.value.as_object()
}

#[inline]
fn chunk_closure_meta<'a>(
    chunks: &'a crate::compiler::bytecode::ChunkArena,
    lazy: &'a crate::compiler::lazy_store::LazyStore,
    chunk: ChunkId,
) -> Option<(
    ChunkFlags,
    bool,
    &'a [crate::compiler::bytecode::UpvalueDesc],
)> {
    match &chunks.get(chunk)?.storage {
        crate::compiler::bytecode::ChunkStorage::Resident(body) => Some((
            body.flags,
            body.expected_slots != 0,
            body.upvalues.as_slice(),
        )),
        crate::compiler::bytecode::ChunkStorage::Lazy(id) => {
            let entry = lazy.entry(*id)?;
            Some((
                ChunkFlags(entry.chunk_flags),
                false,
                lazy.plan_descs_of(entry),
            ))
        }
        crate::compiler::bytecode::ChunkStorage::Swapped(_)
        | crate::compiler::bytecode::ChunkStorage::Freed(_) => None,
    }
}

fn resident_body(vm: &mut Vm, chunk: ChunkId) -> Result<&ChunkBody, JsError> {
    vm.chunk_body(chunk)
}
