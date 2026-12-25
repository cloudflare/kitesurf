// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fused method-only object literals: cached shape and capture plans with batched allocation.

use std::sync::Arc;

#[cfg(not(feature = "gc_zeal"))]
use core::num::NonZeroU32;

use crate::compiler::bytecode::{ChunkFlags, UpvalueDesc, decode_bx};
use crate::error::{ErrorKind, JsError};
#[cfg(not(feature = "gc_zeal"))]
use crate::heap::{ClosureData, Heap};
#[cfg(feature = "gc_zeal")]
use crate::heap::{ObjHeader, ObjectKind};
use crate::heap::SlabClass;
use crate::shape::PropertyFlags;
#[cfg(not(feature = "gc_zeal"))]
use crate::value::UpvalId;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::vm::property_cold::atom_index;

#[cfg(not(feature = "gc_zeal"))]
use super::{OpenUpvalue, capture_upvalue_in};

#[derive(Clone)]
pub(in crate::vm) struct MethodObjectPlan {
    pub(crate) shape: ShapeId,
    pub(crate) obj_class: SlabClass,
    pub(crate) captures: Box<[UpvalueDesc]>,
    pub(crate) group_spans: Box<[(u16, u16)]>,
    pub(crate) group_indices: Box<[u16]>,
    pub(crate) methods: Box<[(ChunkId, u16)]>,
}

#[inline(always)]
pub(in crate::vm) fn new_method_object_in_loop(
    vm: &mut Vm,
    reg_base: usize,
    word: u32,
    payload: u32,
) -> bool {
    create_method_object_to_reg(vm, reg_base as u32, decode_bx(word) as u8, payload)
}

crate::vm::slot::slot_dispatch! {
    fn create_method_object_to_reg -> (
        create_method_object_to_reg_slot,
        create_method_object_to_reg_slow,
        create_method_object_to_reg_body
    )(vm: &mut Vm, reg_base: u32, reg: u8, payload: u32) -> bool
}

#[inline(always)]
fn create_method_object_to_reg_body(vm: &mut Vm, reg_base: u32, reg: u8, payload: u32) -> bool {
    let Some(frame) = vm.frames.last().copied() else {
        return false;
    };
    let chunk = frame.chunk();
    let code_epoch = vm.chunks.evictions();
    let object =
        match alloc_from_cached_plan(vm, chunk, payload, code_epoch, reg_base, frame.closure()) {
            Some(object) => object,
            None => {
                let Some(object) =
                    build_and_alloc_cold(vm, chunk, payload, code_epoch, reg_base, frame.closure())
                else {
                    return false;
                };
                object
            }
        };
    if let Some(slot) = vm.regs.get_mut(reg_base as usize + usize::from(reg)) {
        *slot = Value::from_object(object);
    }
    true
}

#[cfg(not(feature = "gc_zeal"))]
const MAX_STACK: usize = 16;
#[cfg(not(feature = "gc_zeal"))]
const DUMMY_UPVAL: UpvalId = UpvalId(NonZeroU32::MIN);

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn alloc_from_cached_plan(
    vm: &mut Vm,
    chunk: ChunkId,
    payload: u32,
    code_epoch: u32,
    reg_base: u32,
    parent_closure: ObjectId,
) -> Option<ObjectId> {
    let plan = vm.name_lists.find_method_plan(chunk, payload, code_epoch)?;
    #[cfg(test)]
    for _ in 0..plan.methods.len() {
        crate::counters::count(crate::counters::Event::Closure);
    }
    let object_proto = vm.intrinsics.object_proto;
    let function_proto = vm.intrinsics.function_proto;
    if plan.captures.len() > MAX_STACK || plan.group_spans.len() > MAX_STACK {
        return alloc_from_plan_many(
            &mut vm.heap,
            &mut vm.open_upvals,
            &mut vm.open_upvals_top,
            &mut vm.open_for_slot,
            object_proto,
            function_proto,
            plan,
            reg_base,
            parent_closure,
        );
    }
    let mut resolved = [DUMMY_UPVAL; MAX_STACK];
    let mut group_slots = [0u32; MAX_STACK];
    let capture_count = plan.captures.len();
    resolve_unique_into(
        &mut vm.heap,
        &mut vm.open_upvals,
        &mut vm.open_upvals_top,
        &mut vm.open_for_slot,
        (reg_base, parent_closure),
        &plan.captures,
        &mut resolved[..capture_count],
    )?;
    alloc_from_resolved(
        &mut vm.heap,
        object_proto,
        function_proto,
        plan,
        &resolved[..capture_count],
        &mut group_slots[..plan.group_spans.len()],
    )
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn alloc_from_plan_many(
    heap: &mut Heap,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    object_proto: Option<ObjectId>,
    function_proto: Option<ObjectId>,
    plan: &MethodObjectPlan,
    reg_base: u32,
    parent_closure: ObjectId,
) -> Option<ObjectId> {
    let mut resolved = vec![DUMMY_UPVAL; plan.captures.len()];
    resolve_unique_into(
        heap,
        open_upvals,
        open_upvals_top,
        open_for_slot,
        (reg_base, parent_closure),
        &plan.captures,
        &mut resolved,
    )?;
    let mut group_slots = vec![0u32; plan.group_spans.len()];
    alloc_from_resolved(
        heap,
        object_proto,
        function_proto,
        plan,
        &resolved,
        &mut group_slots,
    )
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn alloc_from_resolved(
    heap: &mut Heap,
    object_proto: Option<ObjectId>,
    function_proto: Option<ObjectId>,
    plan: &MethodObjectPlan,
    resolved: &[UpvalId],
    group_slots: &mut [u32],
) -> Option<ObjectId> {
    for (index, &(start, len)) in plan.group_spans.iter().enumerate() {
        let start = usize::from(start);
        let end = start.checked_add(usize::from(len))?;
        let indices = plan.group_indices.get(start..end)?;
        group_slots[index] = alloc_group_closure_data(heap, indices, resolved)?;
    }
    heap.alloc_method_object(
        plan.shape,
        plan.obj_class,
        object_proto,
        function_proto,
        &plan.methods,
        group_slots,
    )
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn resolve_unique_into(
    heap: &mut Heap,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    (reg_base, parent_closure): (u32, ObjectId),
    descriptors: &[UpvalueDesc],
    out: &mut [UpvalId],
) -> Option<()> {
    let mut parent_upvals: Option<Option<&[UpvalId]>> = None;
    let cells = &heap.cells;
    let closures = &heap.closures;
    let upvals = &mut heap.upvalues;
    for (index, &descriptor) in descriptors.iter().enumerate() {
        if descriptor.is_local {
            let slot = reg_base.saturating_add(u32::from(descriptor.index));
            let upval =
                capture_upvalue_in(upvals, open_upvals, open_upvals_top, open_for_slot, slot)?;
            out[index] = upval;
        } else {
            let slice = *parent_upvals.get_or_insert_with(|| {
                let raw = cells.get(parent_closure.raw() as usize + 1)?[0] as u32;
                closures.get_raw(raw).map(|data| data.upvalues.as_slice())
            });
            out[index] = *slice.and_then(|slice| slice.get(usize::from(descriptor.index)))?;
        }
    }
    Some(())
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn alloc_group_closure_data(heap: &mut Heap, indices: &[u16], resolved: &[UpvalId]) -> Option<u32> {
    if indices.len() <= 4 {
        let spare_lists = &mut heap.spare_lists;
        let allocated = heap
            .closures
            .alloc_free_with(|| build_group_closure_data(spare_lists, indices, resolved));
        if let Some(raw) = allocated {
            return Some(raw);
        }
    }
    alloc_group_closure_data_cold(heap, indices, resolved)
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn build_group_closure_data(
    spare_lists: &mut crate::heap::data::SpareLists,
    indices: &[u16],
    resolved: &[UpvalId],
) -> Option<ClosureData> {
    let mut upvalues = spare_lists.pop_with_room()?;
    if upvalues.capacity() < indices.len() {
        spare_lists.keep(upvalues);
        return None;
    }
    for &index in indices {
        let Some(&upval) = resolved.get(usize::from(index)) else {
            spare_lists.keep(upvalues);
            return None;
        };
        upvalues.push(upval);
    }
    Some(ClosureData {
        env: None,
        upvalues,
        home: None,
    })
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn alloc_group_closure_data_cold(
    heap: &mut Heap,
    indices: &[u16],
    resolved: &[UpvalId],
) -> Option<u32> {
    let mut upvalues = heap.spare_lists.take(indices.len());
    for &index in indices {
        upvalues.push(*resolved.get(usize::from(index))?);
    }
    Some(heap.closures.alloc_raw(ClosureData {
        env: None,
        upvalues,
        home: None,
    }))
}

#[cfg(feature = "gc_zeal")]
#[inline(always)]
fn alloc_from_cached_plan(
    vm: &mut Vm,
    chunk: ChunkId,
    payload: u32,
    code_epoch: u32,
    reg_base: u32,
    parent_closure: ObjectId,
) -> Option<ObjectId> {
    let plan = vm
        .name_lists
        .find_method_plan_arc(chunk, payload, code_epoch)?;
    let root_base = vm.enter_roots();
    let result = alloc_method_object_zeal(vm, &plan, reg_base, parent_closure);
    vm.exit_roots(root_base);
    result
}

#[cfg(feature = "gc_zeal")]
fn alloc_method_object_zeal(
    vm: &mut Vm,
    plan: &MethodObjectPlan,
    reg_base: u32,
    parent_closure: ObjectId,
) -> Option<ObjectId> {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = vm.intrinsics.object_proto;
    let obj = vm.rooted_alloc_object(plan.obj_class, header);
    vm.root_temp(Value::from_object(obj));
    let mut closures = Vec::with_capacity(plan.methods.len());
    for &(child, _) in plan.methods.iter() {
        let closure = super::create::create_closure_for(vm, reg_base, parent_closure, child)?;
        vm.root_temp(Value::from_object(closure));
        closures.push(closure);
    }
    let inline_cap = usize::from(plan.obj_class.inline_slots());
    let outside_count = closures.len().saturating_sub(inline_cap);
    let buffer = if outside_count > 0 {
        Some(vm.heap.reserve_outside_exact(obj, outside_count)?)
    } else {
        None
    };
    for (index, &closure) in closures.iter().enumerate() {
        let value = Value::from_object(closure);
        if index < inline_cap {
            vm.heap.set_inline_fresh(obj, index as u8, value);
        } else if let Some(buffer) = buffer {
            vm.heap
                .set_outside_at(buffer, (index - inline_cap) as u32, value);
        }
    }
    vm.heap.set_shape(obj, plan.shape);
    Some(obj)
}

#[cold]
#[inline(never)]
fn build_and_alloc_cold(
    vm: &mut Vm,
    chunk: ChunkId,
    payload: u32,
    code_epoch: u32,
    reg_base: u32,
    parent_closure: ObjectId,
) -> Option<ObjectId> {
    let plan = build_method_plan(vm, chunk, payload)?;
    vm.name_lists
        .insert_method_plan(chunk, payload, code_epoch, Arc::new(plan));
    alloc_from_cached_plan(vm, chunk, payload, code_epoch, reg_base, parent_closure)
}

fn find_group(spans: &[(u16, u16)], indices: &[u16], wanted: &[u16]) -> Option<usize> {
    spans.iter().position(|&(start, len)| {
        let start = usize::from(start);
        let end = start + usize::from(len);
        indices.get(start..end) == Some(wanted)
    })
}

fn build_method_plan(vm: &mut Vm, chunk: ChunkId, payload: u32) -> Option<MethodObjectPlan> {
    let start = usize::from(payload as u16);
    let count = usize::from((payload >> 16) as u16);
    let child_ids: Vec<ChunkId> = vm
        .chunks
        .get(chunk)?
        .as_resident()?
        .child_chunks()
        .get(start..start + count)?
        .to_vec();
    let mut names = Vec::with_capacity(count);
    let mut captures: Vec<UpvalueDesc> = Vec::new();
    let mut group_spans: Vec<(u16, u16)> = Vec::new();
    let mut group_indices: Vec<u16> = Vec::new();
    let mut methods: Vec<(ChunkId, u16)> = Vec::with_capacity(count);
    for &child_id in &child_ids {
        let body = vm.chunks.get(child_id)?.as_resident()?;
        let flags = body.flags;
        let unsupported =
            (flags.0 & (ChunkFlags::GENERATOR | ChunkFlags::ASYNC | ChunkFlags::ARROW)) != 0;
        if !flags.has(ChunkFlags::METHOD)
            || unsupported
            || body.name.is_invalid()
            || atom_index(vm, body.name).is_some()
        {
            return None;
        }
        names.push(body.name);
        let group_plus_one = if body.upvalues.is_empty() {
            0
        } else {
            let mut indices = Vec::with_capacity(body.upvalues.len());
            for &desc in &body.upvalues {
                let capture_index = match captures.iter().position(|&seen| seen == desc) {
                    Some(index) => index,
                    None => {
                        captures.push(desc);
                        captures.len() - 1
                    }
                };
                indices.push(u16::try_from(capture_index).ok()?);
            }
            match find_group(&group_spans, &group_indices, &indices) {
                Some(group) => u16::try_from(group).ok()?.checked_add(1)?,
                None => {
                    let group_start = u16::try_from(group_indices.len()).ok()?;
                    let group_len = u16::try_from(indices.len()).ok()?;
                    group_indices.extend_from_slice(&indices);
                    group_spans.push((group_start, group_len));
                    u16::try_from(group_spans.len()).ok()?
                }
            }
        };
        methods.push((child_id, group_plus_one));
    }
    let mut shape = ShapeId::EMPTY;
    for &atom in &names {
        shape = vm
            .heap
            .shapes
            .transition(shape, atom, PropertyFlags::DEFAULT);
    }
    let prop_count = vm.heap.shapes.shape(shape).map(|shape| shape.prop_count());
    if !shape.is_dynamic() || prop_count != Some(count as u16) {
        return None;
    }
    let obj_class = SlabClass::for_prop_count(count as u16);
    Some(MethodObjectPlan {
        shape,
        obj_class,
        captures: captures.into_boxed_slice(),
        group_spans: group_spans.into_boxed_slice(),
        group_indices: group_indices.into_boxed_slice(),
        methods: methods.into_boxed_slice(),
    })
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(in crate::vm) fn create_method_object_cold(
    vm: &mut Vm,
    payload: u32,
) -> Result<ObjectId, JsError> {
    let frame = vm.frames.last().copied().ok_or_else(|| {
        JsError::new(
            ErrorKind::InternalError,
            "no active frame for method object",
        )
    })?;
    let chunk = frame.chunk();
    let start = usize::from(payload as u16);
    let count = usize::from((payload >> 16) as u16);
    let children: Vec<ChunkId> = vm
        .chunk_body(chunk)?
        .child_chunks()
        .get(start..start + count)
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "method object child range"))?
        .to_vec();
    for &child in &children {
        if vm
            .chunks
            .get(child)
            .and_then(crate::compiler::bytecode::Chunk::as_resident)
            .is_none()
        {
            vm.ensure_resident(child)?;
        }
    }
    let code_epoch = vm.chunks.evictions();
    build_and_alloc_cold(
        vm,
        chunk,
        payload,
        code_epoch,
        frame.reg_base(),
        frame.closure(),
    )
    .ok_or_else(|| JsError::new(ErrorKind::InternalError, "method object allocation failed"))
}
