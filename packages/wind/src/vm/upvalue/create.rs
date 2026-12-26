// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast-path and cold-path JS closure allocation and upvalue capture resolution.

#[cfg(not(feature = "gc_zeal"))]
use core::num::NonZeroU32;

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, UpvalueDesc, decode_bx};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ClosureData, FLAG_INLINE_UPVALS, ObjectKind, SlabClass, UpvalListId};
#[cfg(feature = "gc_zeal")]
use crate::heap::ObjHeader;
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
    let class = if slab_class == SlabClass::Class0 && has_slots {
        SlabClass::Class2
    } else {
        slab_class
    };
    let made = (reg_base, parent_closure, chunk);
    #[cfg(not(feature = "gc_zeal"))]
    let closure = finish_closure_fast(vm, made, (proto, home, class), plan);
    #[cfg(feature = "gc_zeal")]
    let closure = finish_closure_zeal(vm, made, (proto, home, class), plan);
    closure.ok_or_else(closure_error)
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
    let is_ctor = flags.0 & (ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR) != 0;
    let class = if has_slots || is_ctor {
        SlabClass::Class2
    } else {
        SlabClass::Class0
    };
    #[cfg(not(feature = "gc_zeal"))]
    {
        finish_closure_fast(
            vm,
            (reg_base, parent_closure, chunk),
            (proto, home, class),
            plan,
        )
    }
    #[cfg(feature = "gc_zeal")]
    {
        finish_closure_zeal(
            vm,
            (reg_base, parent_closure, chunk),
            (proto, home, class),
            plan,
        )
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn finish_closure_fast(
    vm: &mut Vm,
    (reg_base, parent_closure, chunk): (u32, ObjectId, ChunkId),
    (proto, home, class): (Option<ObjectId>, Option<ObjectId>, SlabClass),
    plan: CapturePlan,
) -> Option<ObjectId> {
    if home.is_some() {
        return finish_closure_with_home(
            vm,
            (reg_base, parent_closure, chunk),
            (proto, home, class),
            plan,
        );
    }
    let (raw, inline_upvals) = match plan {
        CapturePlan::SingleLocal(local_idx) => {
            let slot = reg_base.saturating_add(u32::from(local_idx));
            let upval = capture_upvalue_in(
                &mut vm.heap.upvalues,
                &mut vm.open_upvals,
                &mut vm.open_upvals_top,
                &mut vm.open_for_slot,
                slot,
            )?;
            (vm.heap.upval_lists.alloc_one(upval).raw(), true)
        }
        CapturePlan::Empty => (0, false),
        CapturePlan::Many => (
            alloc_upval_list_many(vm, reg_base, parent_closure, chunk)?.raw(),
            true,
        ),
    };
    let payload = closure_payload(raw, Some(chunk));
    if class != SlabClass::Class0 {
        return Some(alloc_closure_cell_sized(
            &mut vm.heap,
            class,
            proto,
            payload,
            inline_upvals,
        ));
    }
    vm.heap.alloc_closure_cell(proto, payload, inline_upvals)
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn finish_closure_with_home(
    vm: &mut Vm,
    (reg_base, parent_closure, chunk): (u32, ObjectId, ChunkId),
    (proto, home, class): (Option<ObjectId>, Option<ObjectId>, SlabClass),
    plan: CapturePlan,
) -> Option<ObjectId> {
    let home = home?;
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
            alloc_closure_data_one(&mut vm.heap, upval, Some(home))
        }
        CapturePlan::Empty => alloc_empty_home_closure(&mut vm.heap, home),
        CapturePlan::Many => {
            let upvalues = alloc_upval_list_many(vm, reg_base, parent_closure, chunk)?;
            let data = ClosureData {
                env: None,
                home: Some(home),
                upvalues,
            };
            match vm.heap.closures.alloc_free_zero_bytes(|| data) {
                Some(raw) => raw,
                None => alloc_closure_data_cold(&mut vm.heap, data),
            }
        }
    };
    // Outside `gc_zeal`, `alloc_closure_cell` never runs GC or sweeps `heap.closures`,
    // so the new `ClosureData` slot stays live until `payload` binds it to the cell.
    let payload = closure_payload(index, Some(chunk));
    if class != SlabClass::Class0 {
        return Some(alloc_closure_cell_sized(
            &mut vm.heap,
            class,
            proto,
            payload,
            false,
        ));
    }
    vm.heap.alloc_closure_cell(proto, payload, false)
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn alloc_closure_cell_sized(
    heap: &mut crate::heap::Heap,
    class: SlabClass,
    proto: Option<ObjectId>,
    payload: u64,
    inline_upvals: bool,
) -> ObjectId {
    let mut header = crate::heap::ObjHeader::new(crate::heap::ObjectKind::Closure);
    header.proto = proto;
    header.flags |= crate::heap::FLAG_CALLABLE;
    if inline_upvals {
        header.flags |= FLAG_INLINE_UPVALS;
    }
    header.payload = payload;
    heap.alloc_object(class, header)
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
    (proto, home, class): (Option<ObjectId>, Option<ObjectId>, SlabClass),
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
    if upvalues.is_empty() && home.is_none() {
        header.payload = closure_payload(0, Some(chunk));
        return Some(vm.rooted_alloc_object(class, header));
    }
    // Under `gc_zeal`, `rooted_alloc_object` runs GC before allocating, so the object
    // cell must be allocated first and linked to its upvalues afterward.
    let object = vm.rooted_alloc_object(class, header);
    let upvalues = vm.heap.upval_lists.alloc_slice(&upvalues);
    if home.is_none() {
        let mut updated = vm.heap.header(object);
        updated.flags |= FLAG_INLINE_UPVALS;
        updated.payload = closure_payload(upvalues.raw(), Some(chunk));
        vm.heap.set_header(object, &updated);
        return Some(object);
    }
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
    fn alloc_upval_list_many -> (
        alloc_upval_list_many_slot,
        alloc_upval_list_many_slow,
        alloc_upval_list_many_body
    )(
        vm: &mut Vm,
        reg_base: u32,
        parent_closure: ObjectId,
        chunk: ChunkId,
    ) -> Option<UpvalListId>
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn alloc_upval_list_many_body(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
) -> Option<UpvalListId> {
    let descriptors = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)?.2;
    if descriptors.len() <= 5 {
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
        Some(vm.heap.upval_lists.alloc_slice(&list[..len]))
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
        Some(vm.heap.upval_lists.alloc_slice(&list))
    }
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
                let &[payload, word] = cells.get(parent_closure.raw() as usize + 1)?;
                if (word >> 16) & 0xFF != ObjectKind::Closure as u64 {
                    return None;
                }
                let raw = payload as u32;
                let list_id = if (word as u16) & FLAG_INLINE_UPVALS != 0 {
                    UpvalListId::from_raw(raw)?
                } else {
                    closures.get_raw(raw)?.upvalues
                };
                Some(upval_lists.slice(list_id))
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
            Some((ChunkFlags(entry.chunk_flags()), false, lazy.plan_descs(*id)))
        }
        crate::compiler::bytecode::ChunkStorage::Swapped(_)
        | crate::compiler::bytecode::ChunkStorage::Freed(_) => None,
    }
}

fn resident_body(vm: &mut Vm, chunk: ChunkId) -> Result<&ChunkBody, JsError> {
    vm.chunk_body(chunk)
}
