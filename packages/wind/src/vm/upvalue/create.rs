// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast-path and cold-path JS closure allocation and upvalue capture resolution.

#[cfg(not(feature = "gc_zeal"))]
use core::num::NonZeroU32;
use alloc::vec::Vec;
#[cfg(feature = "gc_zeal")]
use alloc::vec;

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, UpvalueDesc, decode_bx};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ClosureData, FLAG_INLINE_UPVALS, ObjectKind, SlabClass, UpvalListId};
use crate::heap::upval_slab::UpvalSlot;
#[cfg(feature = "gc_zeal")]
use crate::heap::ObjHeader;
use crate::value::{ChunkId, ObjectId, UpvalId, Value};

use super::{OpenUpvalue, capture_upvalue_in, closure_home};
use crate::vm::Vm;
use crate::vm::call::closure_payload;
use crate::vm::dispatch_cold::Pin;

/// Runs `ExtOp::NewClosure` in the interpreter loop without going through `ext::exec`.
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
    let Some(&chunk) = pin.body(vm).child_chunks().get(usize::from(child_index)) else {
        return false;
    };
    create_closure_to_reg(vm, reg_base as u32, decode_bx(word) as u8, chunk)
}

#[inline(always)]
fn create_closure_to_reg(vm: &mut Vm, reg_base: u32, reg: u8, chunk: ChunkId) -> bool {
    if core::ptr::eq(&*vm, crate::vm::slot::addr()) {
        create_closure_to_reg_slot(vm, reg_base, reg, chunk)
    } else {
        create_closure_to_reg_slow(vm, reg_base, reg, chunk)
    }
}

#[inline(never)]
fn create_closure_to_reg_slot(vm: &mut Vm, reg_base: u32, reg: u8, chunk: ChunkId) -> bool {
    create_closure_to_reg_body(vm, reg_base, reg, chunk, true)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn create_closure_to_reg_slow(vm: &mut Vm, reg_base: u32, reg: u8, chunk: ChunkId) -> bool {
    create_closure_to_reg_body(vm, reg_base, reg, chunk, false)
}

#[inline(always)]
fn create_closure_to_reg_body(
    vm: &mut Vm,
    reg_base: u32,
    reg: u8,
    chunk: ChunkId,
    use_many_slot: bool,
) -> bool {
    let Some(closure) = create_closure_for_body(vm, reg_base, None, chunk, use_many_slot) else {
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
    create_closure_for(vm, frame.reg_base(), Some(frame.closure()), chunk)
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
    let (flags, has_slots, descriptors) = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))?;
    let (_, has_slots, descriptors, proto) = if proto_override.is_none()
        && (flags.0 & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC)) != 0
    {
        let proto = special_proto(vm, flags).or(vm.intrinsics.function_proto);
        let (flags, has_slots, descriptors) = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))?;
        (flags, has_slots, descriptors, proto)
    } else {
        let proto = proto_override.unwrap_or(vm.intrinsics.function_proto);
        (flags, has_slots, descriptors, proto)
    };
    let class = if slab_class == SlabClass::Class0 && has_slots {
        SlabClass::Class2
    } else {
        slab_class
    };
    #[cfg(not(feature = "gc_zeal"))]
    {
        if let Some(home) = home {
            return finish_closure_with_home(
                vm,
                reg_base,
                parent_closure,
                chunk,
                proto,
                home,
                class,
            )
            .ok_or_else(closure_error);
        }
        let (raw, inline_upvals) = resolve_inline_upvals(
            &mut vm.heap,
            &mut vm.open_upvals,
            &mut vm.open_upvals_top,
            &mut vm.open_for_slot,
            &vm.frames,
            (reg_base, Some(parent_closure), false),
            descriptors,
        )
        .ok_or_else(closure_error)?;
        let payload = closure_payload(raw, Some(chunk));
        if class != SlabClass::Class0 {
            return Ok(alloc_closure_cell_sized(
                &mut vm.heap,
                class,
                proto,
                payload,
                inline_upvals,
            ));
        }
        vm.heap
            .alloc_closure_cell(proto, payload, inline_upvals)
            .ok_or_else(closure_error)
    }
    #[cfg(feature = "gc_zeal")]
    {
        let _ = descriptors;
        finish_closure_zeal(vm, reg_base, parent_closure, chunk, proto, home, class)
            .ok_or_else(closure_error)
    }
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
    parent_closure: Option<ObjectId>,
    chunk: ChunkId,
) -> Option<ObjectId> {
    create_closure_for_body(vm, reg_base, parent_closure, chunk, false)
}

#[inline(always)]
fn create_closure_for_body(
    vm: &mut Vm,
    reg_base: u32,
    parent_override: Option<ObjectId>,
    chunk: ChunkId,
    use_many_slot: bool,
) -> Option<ObjectId> {
    let body = match &vm.chunks.get(chunk)?.storage {
        crate::compiler::bytecode::ChunkStorage::Resident(body) => body,
        crate::compiler::bytecode::ChunkStorage::Lazy(id) => {
            return create_lazy_closure(vm, reg_base, parent_override, chunk, *id, use_many_slot);
        }
        crate::compiler::bytecode::ChunkStorage::Swapped(_)
        | crate::compiler::bytecode::ChunkStorage::Freed(_) => return None,
    };
    let flags = body.flags;
    let has_slots = body.expected_slots != 0;
    let descriptors = body.upvalues.as_slice();
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::Closure);
    if (flags.0 & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC)) != 0 {
        return create_special_closure(vm, reg_base, parent_override, chunk);
    }
    let proto = vm.intrinsics.function_proto;
    let is_ctor = flags.0 & (ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR) != 0;
    let class = if has_slots || is_ctor {
        SlabClass::Class2
    } else {
        SlabClass::Class0
    };
    #[cfg(not(feature = "gc_zeal"))]
    {
        if flags.has(ChunkFlags::ARROW) {
            let parent = match parent_override {
                Some(id) => id,
                None => vm.frames.last()?.closure(),
            };
            if let Some(home) = closure_home(vm, parent) {
                return finish_closure_with_home(vm, reg_base, parent, chunk, proto, home, class);
            }
        }
        finish_plain_closure(
            &mut vm.heap,
            &mut vm.open_upvals,
            &mut vm.open_upvals_top,
            &mut vm.open_for_slot,
            &vm.frames,
            (reg_base, parent_override, use_many_slot),
            (chunk, proto, class, descriptors),
        )
    }
    #[cfg(feature = "gc_zeal")]
    {
        let _ = (descriptors, use_many_slot);
        let parent = match parent_override {
            Some(id) => id,
            None => vm.frames.last()?.closure(),
        };
        let home = if flags.has(ChunkFlags::ARROW) {
            closure_home(vm, parent)
        } else {
            None
        };
        finish_closure_zeal(vm, reg_base, parent, chunk, proto, home, class)
    }
}

/// Out-of-line lazy path so `SmallMap` lookups in `plan_descs` neither de-inline resident
/// metadata nor force a shadow-stack sret frame onto `create_closure_to_reg_slot`.
#[inline(never)]
fn create_lazy_closure(
    vm: &mut Vm,
    reg_base: u32,
    parent_override: Option<ObjectId>,
    chunk: ChunkId,
    lazy_id: u32,
    use_many_slot: bool,
) -> Option<ObjectId> {
    let entry = vm.lazy_store.entry(lazy_id)?;
    let flags = ChunkFlags(entry.chunk_flags());
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::Closure);
    if (flags.0 & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC)) != 0 {
        return create_special_closure(vm, reg_base, parent_override, chunk);
    }
    let proto = vm.intrinsics.function_proto;
    let is_ctor = flags.0 & (ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR) != 0;
    let class = if is_ctor {
        SlabClass::Class2
    } else {
        SlabClass::Class0
    };
    #[cfg(not(feature = "gc_zeal"))]
    {
        if flags.has(ChunkFlags::ARROW) {
            let parent = match parent_override {
                Some(id) => id,
                None => vm.frames.last()?.closure(),
            };
            if let Some(home) = closure_home(vm, parent) {
                return finish_closure_with_home(vm, reg_base, parent, chunk, proto, home, class);
            }
        }
        let descriptors = vm.lazy_store.plan_descs(lazy_id);
        finish_plain_closure(
            &mut vm.heap,
            &mut vm.open_upvals,
            &mut vm.open_upvals_top,
            &mut vm.open_for_slot,
            &vm.frames,
            (reg_base, parent_override, use_many_slot),
            (chunk, proto, class, descriptors),
        )
    }
    #[cfg(feature = "gc_zeal")]
    {
        let _ = use_many_slot;
        let parent = match parent_override {
            Some(id) => id,
            None => vm.frames.last()?.closure(),
        };
        let home = if flags.has(ChunkFlags::ARROW) {
            closure_home(vm, parent)
        } else {
            None
        };
        finish_closure_zeal(vm, reg_base, parent, chunk, proto, home, class)
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn finish_plain_closure(
    heap: &mut crate::heap::Heap,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    frames: &[crate::vm::CallFrame],
    capture: (u32, Option<ObjectId>, bool),
    spec: (ChunkId, Option<ObjectId>, SlabClass, &[UpvalueDesc]),
) -> Option<ObjectId> {
    let (chunk, proto, class, descriptors) = spec;
    let (raw, inline_upvals) = resolve_inline_upvals(
        heap,
        open_upvals,
        open_upvals_top,
        open_for_slot,
        frames,
        capture,
        descriptors,
    )?;
    let payload = closure_payload(raw, Some(chunk));
    if class != SlabClass::Class0 {
        return Some(alloc_closure_cell_sized(
            heap,
            class,
            proto,
            payload,
            inline_upvals,
        ));
    }
    heap.alloc_closure_cell(proto, payload, inline_upvals)
}

#[cold]
#[inline(never)]
fn create_special_closure(
    vm: &mut Vm,
    reg_base: u32,
    parent_override: Option<ObjectId>,
    chunk: ChunkId,
) -> Option<ObjectId> {
    let (flags, has_slots, _) = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)?;
    let proto = special_proto(vm, flags).or(vm.intrinsics.function_proto);
    let parent = match parent_override {
        Some(id) => id,
        None => vm.frames.last()?.closure(),
    };
    let home = if flags.has(ChunkFlags::ARROW) {
        closure_home(vm, parent)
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
        if let Some(home) = home {
            return finish_closure_with_home(vm, reg_base, parent, chunk, proto, home, class);
        }
        let descriptors = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)?.2;
        let (raw, inline_upvals) = resolve_inline_upvals(
            &mut vm.heap,
            &mut vm.open_upvals,
            &mut vm.open_upvals_top,
            &mut vm.open_for_slot,
            &vm.frames,
            (reg_base, Some(parent), false),
            descriptors,
        )?;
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
    #[cfg(feature = "gc_zeal")]
    {
        finish_closure_zeal(vm, reg_base, parent, chunk, proto, home, class)
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn resolve_inline_upvals(
    heap: &mut crate::heap::Heap,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    frames: &[crate::vm::CallFrame],
    (reg_base, parent_override, use_many_slot): (u32, Option<ObjectId>, bool),
    descriptors: &[UpvalueDesc],
) -> Option<(u32, bool)> {
    match descriptors {
        [] => Some((0, false)),
        &[d] if d.is_local => {
            let slot = reg_base.saturating_add(u32::from(d.index));
            let upval = capture_upvalue_in(
                &mut heap.upvalues,
                open_upvals,
                open_upvals_top,
                open_for_slot,
                slot,
            )?;
            Some((heap.upval_lists.alloc_one(upval).raw(), true))
        }
        _ => {
            let parent = match parent_override {
                Some(id) => id,
                None => frames.last()?.closure(),
            };
            let list_id = if use_many_slot {
                alloc_upval_list_many_slot(
                    heap,
                    open_upvals,
                    open_upvals_top,
                    open_for_slot,
                    reg_base,
                    parent,
                    descriptors,
                )?
            } else {
                alloc_upval_list_many_slow(
                    heap,
                    open_upvals,
                    open_upvals_top,
                    open_for_slot,
                    reg_base,
                    parent,
                    descriptors,
                )?
            };
            Some((list_id.raw(), true))
        }
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn finish_closure_with_home(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
    proto: Option<ObjectId>,
    home: ObjectId,
    class: SlabClass,
) -> Option<ObjectId> {
    let descriptors = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)?.2;
    let index = match descriptors {
        [] => alloc_empty_home_closure(&mut vm.heap, home),
        &[d] if d.is_local => {
            let slot = reg_base.saturating_add(u32::from(d.index));
            let upval = capture_upvalue_in(
                &mut vm.heap.upvalues,
                &mut vm.open_upvals,
                &mut vm.open_upvals_top,
                &mut vm.open_for_slot,
                slot,
            )?;
            alloc_closure_data_one(&mut vm.heap, upval, Some(home))
        }
        _ => {
            let upvalues = alloc_upval_list_many_slow(
                &mut vm.heap,
                &mut vm.open_upvals,
                &mut vm.open_upvals_top,
                &mut vm.open_for_slot,
                reg_base,
                parent_closure,
                descriptors,
            )?;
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
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
    proto: Option<ObjectId>,
    home: Option<ObjectId>,
    class: SlabClass,
) -> Option<ObjectId> {
    let descriptors = chunk_closure_meta(&vm.chunks, &vm.lazy_store, chunk)?.2;
    let upvalues = match descriptors {
        [] => Vec::new(),
        &[d] if d.is_local => {
            let slot = reg_base.saturating_add(u32::from(d.index));
            let upval = capture_upvalue_in(
                &mut vm.heap.upvalues,
                &mut vm.open_upvals,
                &mut vm.open_upvals_top,
                &mut vm.open_for_slot,
                slot,
            )?;
            vec![upval]
        }
        _ => resolve_descriptors(
            &mut vm.heap,
            &mut vm.open_upvals,
            &mut vm.open_upvals_top,
            &mut vm.open_for_slot,
            (reg_base, parent_closure),
            descriptors,
        )?,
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
#[inline(never)]
fn alloc_upval_list_many_slot(
    heap: &mut crate::heap::Heap,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    reg_base: u32,
    parent_closure: ObjectId,
    descriptors: &[UpvalueDesc],
) -> Option<UpvalListId> {
    alloc_upval_list_many_body(
        heap,
        open_upvals,
        open_upvals_top,
        open_for_slot,
        reg_base,
        parent_closure,
        descriptors,
    )
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
#[optimize(size)]
fn alloc_upval_list_many_slow(
    heap: &mut crate::heap::Heap,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    reg_base: u32,
    parent_closure: ObjectId,
    descriptors: &[UpvalueDesc],
) -> Option<UpvalListId> {
    alloc_upval_list_many_body(
        heap,
        open_upvals,
        open_upvals_top,
        open_for_slot,
        reg_base,
        parent_closure,
        descriptors,
    )
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn alloc_upval_list_many_body(
    heap: &mut crate::heap::Heap,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    reg_base: u32,
    parent_closure: ObjectId,
    descriptors: &[UpvalueDesc],
) -> Option<UpvalListId> {
    let k = descriptors.len();
    if k == 0 {
        return Some(UpvalListId::EMPTY);
    }
    if k > 5 {
        return alloc_upval_list_large(
            heap,
            (open_upvals, open_upvals_top, open_for_slot),
            (reg_base, parent_closure),
            descriptors,
        );
    }
    let sentinel = UpvalId::new(NonZeroU32::MIN);
    let mut u0 = sentinel;
    let mut u1 = sentinel;
    let mut u2 = sentinel;
    let mut u3 = sentinel;
    let mut u4 = sentinel;
    let cells = &heap.cells;
    let closures = &heap.closures;
    let upval_lists = &heap.upval_lists;
    let upvals = &mut heap.upvalues;
    let mut parent_upvals: Option<&[UpvalSlot]> = None;
    for (i, &descriptor) in descriptors.iter().enumerate() {
        let upval = if descriptor.is_local {
            let slot = reg_base.saturating_add(u32::from(descriptor.index));
            capture_upvalue_in(upvals, open_upvals, open_upvals_top, open_for_slot, slot)?
        } else {
            let slice = if let Some(s) = parent_upvals {
                s
            } else {
                let s = parent_upval_slice(cells, closures, upval_lists, parent_closure)?;
                parent_upvals = Some(s);
                s
            };
            slice.get(usize::from(descriptor.index))?.try_get()?
        };
        match i {
            0 => u0 = upval,
            1 => u1 = upval,
            2 => u2 = upval,
            3 => u3 = upval,
            _ => u4 = upval,
        }
    }
    let (dst, id) = heap.upval_lists.reserve_small_slot(k)?;
    match dst {
        [d0] => d0.set(u0),
        [d0, d1] => {
            d0.set(u0);
            d1.set(u1);
        }
        [d0, d1, d2] => {
            d0.set(u0);
            d1.set(u1);
            d2.set(u2);
        }
        [d0, d1, d2, d3] => {
            d0.set(u0);
            d1.set(u1);
            d2.set(u2);
            d3.set(u3);
        }
        [d0, d1, d2, d3, d4] => {
            d0.set(u0);
            d1.set(u1);
            d2.set(u2);
            d3.set(u3);
            d4.set(u4);
        }
        _ => return None,
    }
    Some(id)
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(never)]
fn alloc_upval_list_large(
    heap: &mut crate::heap::Heap,
    open: (&mut Vec<OpenUpvalue>, &mut u32, &mut Vec<Option<UpvalId>>),
    parent: (u32, ObjectId),
    descriptors: &[UpvalueDesc],
) -> Option<UpvalListId> {
    if descriptors.len() > crate::heap::upval_slab::MAX_SLAB_LARGE {
        return alloc_upval_list_overflow(heap, open, parent, descriptors);
    }
    let id = heap.upval_lists.alloc_large_slot(descriptors.len());
    if fill_large_slab(heap, open, parent, descriptors, id).is_some() {
        return Some(id);
    }
    heap.upval_lists.free(id);
    None
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn alloc_upval_list_overflow(
    heap: &mut crate::heap::Heap,
    open: (&mut Vec<OpenUpvalue>, &mut u32, &mut Vec<Option<UpvalId>>),
    parent: (u32, ObjectId),
    descriptors: &[UpvalueDesc],
) -> Option<UpvalListId> {
    let mut list = Vec::with_capacity(descriptors.len());
    resolve_descriptors_each(heap, open.0, open.1, open.2, parent, descriptors, |upval| {
        list.push(UpvalSlot::new(upval));
        true
    })?;
    Some(heap.upval_lists.alloc_large_boxed(list.into_boxed_slice()))
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn fill_large_slab(
    heap: &mut crate::heap::Heap,
    open: (&mut Vec<OpenUpvalue>, &mut u32, &mut Vec<Option<UpvalId>>),
    (reg_base, parent_closure): (u32, ObjectId),
    descriptors: &[UpvalueDesc],
    id: UpvalListId,
) -> Option<()> {
    let dst = heap.upval_lists.slice_large_slab(id)?;
    let dst = (dst.len() == descriptors.len()).then_some(dst)?;
    let cells = &heap.cells;
    let closures = &heap.closures;
    let lists = &heap.upval_lists;
    let parent_upvals = parent_upval_slice(cells, closures, lists, parent_closure).unwrap_or(&[]);
    let upvals = &mut heap.upvalues;
    let (open_upvals, open_upvals_top, open_for_slot) = open;
    for (slot_dst, &descriptor) in dst.iter().zip(descriptors) {
        let raw = if descriptor.is_local {
            let slot = reg_base.saturating_add(u32::from(descriptor.index));
            capture_upvalue_in(upvals, open_upvals, open_upvals_top, open_for_slot, slot)?.raw()
        } else {
            let raw = parent_upvals.get(usize::from(descriptor.index))?.raw();
            (raw != 0).then_some(raw)?
        };
        slot_dst.set_raw(raw);
    }
    Some(())
}

#[inline(always)]
fn parent_upval_slice<'a>(
    cells: &[[u64; 2]],
    closures: &crate::heap::Arena<ClosureData>,
    upval_lists: &'a crate::heap::upval_slab::UpvalSlab,
    parent_closure: ObjectId,
) -> Option<&'a [UpvalSlot]> {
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
    let mut parent_upvals: Option<&[UpvalSlot]> = None;
    for &descriptor in descriptors {
        let upval = if descriptor.is_local {
            let slot = reg_base.saturating_add(u32::from(descriptor.index));
            capture_upvalue_in(upvals, open_upvals, open_upvals_top, open_for_slot, slot)?
        } else {
            let slice = if let Some(s) = parent_upvals {
                s
            } else {
                let s = parent_upval_slice(cells, closures, upval_lists, parent_closure)?;
                parent_upvals = Some(s);
                s
            };
            slice.get(usize::from(descriptor.index))?.try_get()?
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
    vm.hidden_global(atom)?.as_object()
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
