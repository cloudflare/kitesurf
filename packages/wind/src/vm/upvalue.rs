// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lua-style open and closed upvalues with stack-slot indirection.

use crate::atom::Atom;
use crate::builtins::function::FLAG_BOUND;
use crate::builtins::object::{CLOSURE_META_FLAG, own_entry};
use crate::compiler::bytecode::{ChunkFlags, ExtOp, UpvalueDesc, WIDE_SLOT_BASE, decode_a, decode_bx};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ClosureData, INLINE_UPVALS, ObjectKind, ObjHeader, SlabClass, UpvalueCell};
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, UpvalId, Value};

use super::Vm;
use super::call::closure_payload;
use super::property_cold::{atom_index, closure_has_prototype};

pub(super) const UPVALS_PACKED_BIT: u32 = 1 << 31;
pub(super) const UPVALS_SLOT_BIT: u32 = 1 << 30;
const UPVALS_ID_MASK: u32 = !(UPVALS_PACKED_BIT | UPVALS_SLOT_BIT);

/// One open upvalue cell pointing at a live register slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenUpvalue {
    pub upval: UpvalId,
    pub slot: u32,
    pub max_top: u32,
}

#[inline(always)]
pub(crate) fn closure_chunk(header: ObjHeader) -> Option<ChunkId> {
    core::num::NonZeroU32::new((header.payload >> 32) as u32).map(ChunkId::new)
}

#[inline(always)]
pub(crate) fn closure_chunk_of_id(vm: &Vm, id: ObjectId) -> Option<ChunkId> {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure {
        return None;
    }
    closure_chunk(header)
}

fn slot_for_raw(vm: &Vm, raw: u32) -> Option<u32> {
    let cell = vm.heap.upvalues.get_raw(raw)?;
    cell.open.then(|| cell.value.as_i32_unchecked() as u32)
}

#[inline(always)]
pub(super) fn active_upval_raw(vm: &Vm, index: usize) -> Option<u32> {
    let packed = super::slot::active_upvals_len();
    if (packed as i32) >= 0 {
        if index >= packed as usize {
            return None;
        }
        let upvals: *const UpvalId =
            core::ptr::with_exposed_provenance(super::slot::active_upvals());
        // SAFETY: non-inline frames hold a heap-backed `Box<[UpvalId]>` pointer,
        // refreshed on every frame switch and bounded by `packed`.
        return Some(unsafe { (*upvals.add(index)).raw() });
    }
    if packed & UPVALS_SLOT_BIT == 0 {
        return match index {
            0 => Some(super::slot::active_upvals() as u32),
            1 => {
                let id1 = packed & UPVALS_ID_MASK;
                (id1 != 0).then_some(id1)
            }
            _ => None,
        };
    }
    inline_slot_upval_raw(vm, index, packed)
}

#[inline(never)]
fn inline_slot_upval_raw(vm: &Vm, index: usize, packed: u32) -> Option<u32> {
    let len = (packed & UPVALS_ID_MASK) as usize;
    if index >= len {
        return None;
    }
    let slot = super::slot::active_upvals() as u32;
    match vm.heap.closures.get_raw(slot)? {
        ClosureData::Inline(ids) => (*ids.get(index)?).map(UpvalId::raw),
        ClosureData::WithHome { ids, .. } => (*ids.get(index)?).map(UpvalId::raw),
        _ => None,
    }
}

#[inline(always)]
fn capture_upvalue_in(
    upvalues: &mut crate::heap::Arena<UpvalueCell>,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    slot: u32,
) -> UpvalId {
    let idx = slot as usize;
    if let Some(&Some(upval)) = open_for_slot.get(idx) {
        return upval;
    }
    let upval = UpvalId::new(upvalues.alloc_id(UpvalueCell::open_at(slot)));
    let top = (*open_upvals_top).max(slot.saturating_add(1));
    open_upvals.push(OpenUpvalue {
        upval,
        slot,
        max_top: top,
    });
    *open_upvals_top = top;
    if open_for_slot.len() <= idx {
        grow_open_for_slot(open_for_slot, idx + 1);
    }
    open_for_slot[idx] = Some(upval);
    upval
}

#[cold]
#[inline(never)]
fn grow_open_for_slot(open_for_slot: &mut Vec<Option<UpvalId>>, needed: usize) {
    open_for_slot.resize(needed, None);
}

/// Captures register `slot`, reusing an existing open cell when present.
/// A slot-indexed table keeps each capture and scope close independent of recursion depth.
pub(crate) fn capture_upvalue(vm: &mut Vm, slot: u32) -> UpvalId {
    capture_upvalue_in(
        &mut vm.heap.upvalues,
        &mut vm.open_upvals,
        &mut vm.open_upvals_top,
        &mut vm.open_for_slot,
        slot,
    )
}

fn read_cell_opt(vm: &Vm, upval: UpvalId) -> Option<Value> {
    let raw = upval.raw();
    if let Some(slot) = slot_for_raw(vm, raw) {
        return Some(
            vm.regs
                .get(slot as usize)
                .copied()
                .unwrap_or(Value::UNDEFINED),
        );
    }
    vm.heap.upvalues.get_raw(raw).map(|cell| cell.value)
}

/// Reads upvalue `index` of frame `frame_index`.
pub(crate) fn read_upval(vm: &Vm, frame_index: usize, index: usize) -> Option<Value> {
    let upval = closure_upvalue(vm, frame_index, index)?;
    read_cell_opt(vm, upval)
}

/// Writes `value` into upvalue `index` of frame `frame_index`.
pub(crate) fn write_upval(vm: &mut Vm, frame_index: usize, index: usize, value: Value) -> bool {
    let Some(upval) = closure_upvalue(vm, frame_index, index) else {
        return false;
    };
    let raw = upval.raw();
    if let Some(slot) = slot_for_raw(vm, raw) {
        if let Some(reg) = vm.regs.get_mut(slot as usize) {
            *reg = value;
        }
        return true;
    }
    write_closed(vm, raw, value)
}

/// Reads an upvalue cell through its open register slot or closed value.
pub(crate) fn read_cell(vm: &Vm, upval: UpvalId) -> Value {
    read_cell_opt(vm, upval).unwrap_or(Value::UNDEFINED)
}

/// Writes an upvalue cell, through its open register slot or closed value.
pub(crate) fn write_cell(vm: &mut Vm, upval: UpvalId, value: Value) -> bool {
    let raw = upval.raw();
    if let Some(slot) = slot_for_raw(vm, raw) {
        let Some(reg) = vm.regs.get_mut(slot as usize) else {
            return false;
        };
        *reg = value;
        return true;
    }
    write_closed(vm, raw, value)
}

fn write_closed(vm: &mut Vm, raw: u32, value: Value) -> bool {
    let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(raw) else {
        return false;
    };
    cell.value = value;
    true
}

fn closure_upvalue(vm: &Vm, frame_index: usize, index: usize) -> Option<UpvalId> {
    let frame = vm.frames.get(frame_index)?;
    let header = vm.heap.header(frame.closure());
    let closure = vm.heap.closures.get_raw(header.payload as u32)?;
    if let ClosureData::Bound {
        this_cell, arg0, ..
    } = closure
    {
        return match index {
            0 => vm
                .intrinsics
                .bound_template
                .and_then(|id| {
                    let header = vm.heap.header(id);
                    vm.heap.closures.get_raw(header.payload as u32)
                })
                .and_then(|data| data.upval(0)),
            1 => Some(*this_cell),
            2 => *arg0,
            _ => None,
        };
    }
    closure.upval(index)
}

pub(crate) fn closure_home(vm: &Vm, closure: ObjectId) -> Option<ObjectId> {
    let header = vm.heap.header(closure);
    if header.kind != ObjectKind::Closure || header.flags & FLAG_BOUND != 0 {
        return None;
    }
    vm.heap.closures.get_raw(header.payload as u32)?.home()
}

pub(crate) fn set_closure_home(vm: &mut Vm, closure: Value, home: Value) {
    let (Some(closure), Some(home)) = (closure.as_object(), home.as_object()) else {
        return;
    };
    let header = vm.heap.header(closure);
    if header.kind != ObjectKind::Closure {
        return;
    }
    let index = header.payload as u32;
    if index == 0 {
        let data = ClosureData::WithHome {
            home,
            ids: [None; 3],
        };
        let new_index = vm.heap.alloc_closure(data);
        vm.heap
            .set_payload(closure, closure_payload(new_index, closure_chunk(header)));
        return;
    }
    if let Some(mut data) = vm.heap.closures.get_raw_mut(index) {
        data.set_home(home);
    }
}

/// `GetSuperBase` of the running function: undefined without a `[[HomeObject]]`, otherwise
/// the home object's prototype, which may be null.
pub(crate) fn super_base(vm: &Vm) -> Value {
    let home = vm.frames.last().and_then(|f| closure_home(vm, f.closure()));
    let Some(home) = home else {
        return Value::UNDEFINED;
    };
    let proto = vm.heap.header(home).proto;
    proto.map_or(Value::NULL, Value::from_object)
}

/// Closes every open upvalue at or above register `down_to`.
pub(crate) fn close_upvalues(vm: &mut Vm, down_to: u32) {
    if vm.open_upvals_top <= down_to {
        return;
    }
    let open_upvals = &mut vm.open_upvals;
    let open_for_slot = &mut vm.open_for_slot;
    let regs = vm.regs.as_slice();
    let upvalues = &mut vm.heap.upvalues;
    let mut len = open_upvals.len();
    while len > 0 {
        let entry = open_upvals[len - 1];
        if entry.slot < down_to {
            break;
        }
        len -= 1;
        if let Some(slot_entry) = open_for_slot.get_mut(entry.slot as usize) {
            *slot_entry = None;
        }
        let value = regs
            .get(entry.slot as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        if let Some(mut cell) = upvalues.get_raw_mut_same_bytes(entry.upval.raw()) {
            *cell = UpvalueCell { value, open: false };
        }
    }
    open_upvals.truncate(len);
    vm.open_upvals_top = if len == 0 {
        0
    } else {
        open_upvals[len - 1].max_top
    };
}

/// Closes a scope's fast slots from `start` and wide slots from `wide_start` (0: every slot).
/// Wide slots below `wide_start` belong to enclosing scopes, so their captures stay open.
pub(crate) fn close_scope_upvalues(vm: &mut Vm, reg_base: u32, start: u8, wide_start: u32) {
    let down_to = reg_base.saturating_add(u32::from(start));
    if vm.open_upvals_top <= down_to {
        return;
    }
    let fast_end = reg_base.saturating_add(u32::from(WIDE_SLOT_BASE));
    let wide_from = match wide_start {
        0 => down_to,
        wide => reg_base.saturating_add(wide),
    };
    let open_upvals = &mut vm.open_upvals;
    let open_for_slot = &mut vm.open_for_slot;
    let regs = vm.regs.as_slice();
    let upvalues = &mut vm.heap.upvalues;
    let mut frame_start = open_upvals.len();
    while frame_start > 0 && open_upvals[frame_start - 1].slot >= reg_base {
        frame_start -= 1;
    }
    let mut top = if frame_start == 0 {
        0
    } else {
        open_upvals[frame_start - 1].max_top
    };
    let mut write = frame_start;
    for read in frame_start..open_upvals.len() {
        let mut entry = open_upvals[read];
        let close = entry.slot >= down_to && !(entry.slot >= fast_end && entry.slot < wide_from);
        if close {
            if let Some(slot_entry) = open_for_slot.get_mut(entry.slot as usize) {
                *slot_entry = None;
            }
            let value = regs
                .get(entry.slot as usize)
                .copied()
                .unwrap_or(Value::UNDEFINED);
            if let Some(mut cell) = upvalues.get_raw_mut_same_bytes(entry.upval.raw()) {
                *cell = UpvalueCell { value, open: false };
            }
        } else {
            top = top.max(entry.slot.saturating_add(1));
            entry.max_top = top;
            open_upvals[write] = entry;
            write += 1;
        }
    }
    open_upvals.truncate(write);
    vm.open_upvals_top = top;
}

/// Closes open upvalues at or above `frame_base`, keeping their register offsets.
pub(crate) fn suspend_upvalues(vm: &mut Vm, frame_base: u32) -> Vec<(u16, UpvalId)> {
    let mut saved = Vec::new();
    suspend_into(vm, frame_base, &mut saved);
    saved
}

/// Like `suspend_upvalues`, for a generator that has a list from its last suspension. It
/// suspends once per value, and each time would allocate another one.
pub(crate) fn suspend_into(vm: &mut Vm, frame_base: u32, saved: &mut Vec<(u16, UpvalId)>) {
    if vm.open_upvals_top <= frame_base {
        return;
    }
    let open_upvals = &mut vm.open_upvals;
    let open_for_slot = &mut vm.open_for_slot;
    let regs = vm.regs.as_slice();
    let upvalues = &mut vm.heap.upvalues;
    while let Some(&entry) = open_upvals.last() {
        if entry.slot < frame_base {
            break;
        }
        open_upvals.pop();
        let offset = (entry.slot - frame_base).min(u32::from(u16::MAX)) as u16;
        saved.push((offset, entry.upval));
        if let Some(slot_entry) = open_for_slot.get_mut(entry.slot as usize) {
            *slot_entry = None;
        }
        let value = regs
            .get(entry.slot as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        if let Some(mut cell) = upvalues.get_raw_mut_same_bytes(entry.upval.raw()) {
            *cell = UpvalueCell { value, open: false };
        }
    }
    vm.open_upvals_top = open_upvals.last().map_or(0, |entry| entry.max_top);
}

#[cold]
#[inline(never)]
fn remove_open_upvalue(vm: &mut Vm, upval: UpvalId, old_slot: u32) {
    if let Some(slot_entry) = vm.open_for_slot.get_mut(old_slot as usize) {
        *slot_entry = None;
    }
    let open_upvals = &mut vm.open_upvals;
    open_upvals.retain(|entry| entry.upval != upval);
    let mut top = 0;
    for entry in open_upvals.iter_mut() {
        top = top.max(entry.slot.saturating_add(1));
        entry.max_top = top;
    }
    vm.open_upvals_top = top;
}

/// Copies closed upvalue values back into registers and re-opens them.
pub(crate) fn resume_upvalues(vm: &mut Vm, frame_base: u32, saved: &[(u16, UpvalId)]) {
    for &(offset, upval) in saved {
        let slot = frame_base.saturating_add(u32::from(offset));
        let value = read_cell(vm, upval);
        if let Some(old_slot) = slot_for_raw(vm, upval.raw()) {
            remove_open_upvalue(vm, upval, old_slot);
        }
        if let Some(reg) = vm.regs.get_mut(slot as usize) {
            *reg = value;
        }
        if let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(upval.raw()) {
            *cell = UpvalueCell::open_at(slot);
        }
        let top = vm.open_upvals_top.max(slot.saturating_add(1));
        vm.open_upvals.push(OpenUpvalue {
            upval,
            slot,
            max_top: top,
        });
        vm.open_upvals_top = top;
        let idx = slot as usize;
        if vm.open_for_slot.len() <= idx {
            grow_open_for_slot(&mut vm.open_for_slot, idx + 1);
        }
        vm.open_for_slot[idx] = Some(upval);
    }
}

/// Runs an instruction that is only about captured variables. Loops and callbacks need them so
/// often that the way through `exec_ext` shows. Returns `false` when it has to go there.
#[inline]
pub(super) fn run_in_loop(vm: &mut Vm, word: u32, payload: u32) -> bool {
    let reg_base = vm.top_reg_base();
    let reg = decode_bx(word) as u8;
    if decode_a(word) == ExtOp::CloseUpvals as u8 {
        close_scope_upvalues(vm, reg_base as u32, reg, payload);
        return true;
    }
    // Inside `with` and next to `eval`, a closure also keeps the scopes around it, and the
    // upper half names the register they are in.
    let Ok(child_index) = u16::try_from(payload) else {
        return false;
    };
    let frame_index = vm.frames.len().saturating_sub(1);
    let Ok(closure) = create_closure(vm, frame_index, usize::from(child_index)) else {
        return false;
    };
    if let Some(slot) = vm.regs.get_mut(reg_base + usize::from(reg)) {
        *slot = Value::from_object(closure);
    }
    true
}

#[inline(always)]
fn parent_upval(
    parent_data: Option<&ClosureData>,
    parent_slice: Option<&[UpvalId]>,
    index: usize,
) -> Option<UpvalId> {
    if let Some(slice) = parent_slice {
        slice.get(index).copied()
    } else {
        parent_data.and_then(|data| data.upval(index))
    }
}

enum ResolvedClosure {
    Empty,
    Inline([Option<UpvalId>; INLINE_UPVALS]),
    WithHome {
        home: ObjectId,
        ids: [Option<UpvalId>; 3],
    },
    Spilled {
        home: Option<ObjectId>,
        upvalues: Vec<UpvalId>,
    },
}

/// Creates a closure for child chunk `child_index` of the active chunk.
pub(crate) fn create_closure(
    vm: &mut Vm,
    frame_index: usize,
    child_index: usize,
) -> Result<ObjectId, JsError> {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::Closure);
    let frame = vm
        .frames
        .get(frame_index)
        .copied()
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "no active frame for closure"))?;
    let chunk = vm
        .chunk_body(frame.chunk())?
        .child_chunks
        .get(child_index)
        .copied()
        .ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "closure child index out of range")
        })?;
    if vm
        .chunks
        .get(chunk)
        .and_then(crate::compiler::bytecode::Chunk::as_resident)
        .is_none()
    {
        vm.ensure_resident(chunk)?;
    }
    let (flags, resolved) = {
        let body = vm
            .chunks
            .get(chunk)
            .and_then(crate::compiler::bytecode::Chunk::as_resident)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))?;
        let flags = body.flags;
        let descriptors = body.upvalues.as_slice();
        let home = if flags.has(ChunkFlags::ARROW) {
            closure_home(vm, frame.closure())
        } else {
            None
        };
        let resolved = if descriptors.is_empty() && home.is_none() {
            ResolvedClosure::Empty
        } else if home.is_none() && descriptors.len() <= INLINE_UPVALS {
            let parent_index = vm.heap.kind_payload_of(frame.closure()).1;
            let closures = &vm.heap.closures;
            let parent_data = closures.get_raw(parent_index);
            let cells = &mut vm.heap.upvalues;
            let open_upvals = &mut vm.open_upvals;
            let open_upvals_top = &mut vm.open_upvals_top;
            let open_for_slot = &mut vm.open_for_slot;
            let mut ids = [None; INLINE_UPVALS];
            let mut filled = 0;
            for &descriptor in descriptors {
                let upval = if descriptor.is_local {
                    let slot = frame.reg_base().saturating_add(u32::from(descriptor.index));
                    Some(capture_upvalue_in(
                        cells,
                        open_upvals,
                        open_upvals_top,
                        open_for_slot,
                        slot,
                    ))
                } else {
                    parent_data.and_then(|data| data.upval(usize::from(descriptor.index)))
                };
                if let Some(upval) = upval {
                    ids[filled] = Some(upval);
                    filled += 1;
                }
            }
            ResolvedClosure::Inline(ids)
        } else if let Some(home) = home
            && descriptors.len() <= 3
        {
            let parent_index = vm.heap.kind_payload_of(frame.closure()).1;
            let closures = &vm.heap.closures;
            let parent_data = closures.get_raw(parent_index);
            let cells = &mut vm.heap.upvalues;
            let open_upvals = &mut vm.open_upvals;
            let open_upvals_top = &mut vm.open_upvals_top;
            let open_for_slot = &mut vm.open_for_slot;
            let mut ids = [None; 3];
            let mut filled = 0;
            for &descriptor in descriptors {
                let upval = if descriptor.is_local {
                    let slot = frame.reg_base().saturating_add(u32::from(descriptor.index));
                    Some(capture_upvalue_in(
                        cells,
                        open_upvals,
                        open_upvals_top,
                        open_for_slot,
                        slot,
                    ))
                } else {
                    parent_data.and_then(|data| data.upval(usize::from(descriptor.index)))
                };
                if let Some(upval) = upval {
                    ids[filled] = Some(upval);
                    filled += 1;
                }
            }
            ResolvedClosure::WithHome { home, ids }
        } else {
            let parent_index = vm.heap.kind_payload_of(frame.closure()).1;
            let closures = &vm.heap.closures;
            let parent_data = closures.get_raw(parent_index);
            let parent_slice = parent_data.and_then(ClosureData::heap_slice);
            let cells = &mut vm.heap.upvalues;
            let open_upvals = &mut vm.open_upvals;
            let open_upvals_top = &mut vm.open_upvals_top;
            let open_for_slot = &mut vm.open_for_slot;
            let mut upvalues = Vec::with_capacity(descriptors.len());
            for &descriptor in descriptors {
                if descriptor.is_local {
                    let slot = frame.reg_base().saturating_add(u32::from(descriptor.index));
                    upvalues.push(capture_upvalue_in(
                        cells,
                        open_upvals,
                        open_upvals_top,
                        open_for_slot,
                        slot,
                    ));
                } else {
                    let index = usize::from(descriptor.index);
                    if let Some(upval) = parent_upval(parent_data, parent_slice, index) {
                        upvalues.push(upval);
                    }
                }
            }
            ResolvedClosure::Spilled { home, upvalues }
        };
        (flags, resolved)
    };
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.flags |= crate::heap::FLAG_CALLABLE;
    header.proto = if flags.has(ChunkFlags::GENERATOR) || flags.has(ChunkFlags::ASYNC) {
        special_proto(vm, flags).or(vm.intrinsics.function_proto)
    } else {
        vm.intrinsics.function_proto
    };
    const WITHOUT: u16 = ChunkFlags::ARROW | ChunkFlags::ASYNC | ChunkFlags::METHOD;
    let class = if flags.0 & WITHOUT != 0 && !flags.has(ChunkFlags::GENERATOR) {
        SlabClass::Class1
    } else {
        SlabClass::Class2
    };
    // The running function keeps the captured cells and the home object alive: a cell is open
    // or in its own closure. So this allocation can collect without a root for any of them.
    match resolved {
        ResolvedClosure::Empty => {
            header.payload = closure_payload(0, Some(chunk));
            Ok(vm.rooted_alloc_object(class, header))
        }
        ResolvedClosure::Inline(ids) => {
            let object = vm.rooted_alloc_object(class, header);
            let index = vm.heap.alloc_closure(ClosureData::Inline(ids));
            vm.heap
                .set_payload(object, closure_payload(index, Some(chunk)));
            Ok(object)
        }
        ResolvedClosure::WithHome { home, ids } => {
            let object = vm.rooted_alloc_object(class, header);
            let index = vm.heap.alloc_closure(ClosureData::WithHome { home, ids });
            vm.heap
                .set_payload(object, closure_payload(index, Some(chunk)));
            Ok(object)
        }
        ResolvedClosure::Spilled { home, upvalues } => {
            let object = vm.rooted_alloc_object(class, header);
            let data = ClosureData::with_meta(None, home, upvalues);
            let index = vm.heap.alloc_closure(data);
            vm.heap
                .set_payload(object, closure_payload(index, Some(chunk)));
            Ok(object)
        }
    }
}

/// The prototype of generators and async functions. They do not inherit from
/// `Function.prototype` directly.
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

pub(super) fn resolve_upvalues(
    vm: &mut Vm,
    frame_index: usize,
    reg_base: u32,
    descriptors: &[UpvalueDesc],
) -> Vec<UpvalId> {
    descriptors
        .iter()
        .filter_map(|&descriptor| resolve_upvalue(vm, frame_index, reg_base, descriptor))
        .collect()
}

fn resolve_upvalue(
    vm: &mut Vm,
    frame_index: usize,
    reg_base: u32,
    descriptor: UpvalueDesc,
) -> Option<UpvalId> {
    if descriptor.is_local {
        let slot = reg_base.saturating_add(u32::from(descriptor.index));
        return Some(capture_upvalue(vm, slot));
    }
    closure_upvalue(vm, frame_index, descriptor.index as usize)
}

/// Creates a closure's own `length`, `name` and `prototype` once something observes one of them,
/// or the characters of a boxed string. Most of these objects are never asked for any.
pub(crate) fn materialize_closure_meta(vm: &mut Vm, id: ObjectId) {
    if !materialize_named_closure(vm, id, None) {
        crate::builtins::boxed_string::store_characters(vm, id);
    }
}

/// Gives a function the name of its binding. Creating the pair with it keeps the closure on
/// a shared shape, where redefining an existing name would need dictionary storage.
pub(super) fn name_function(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    name: Value,
) -> Result<bool, JsError> {
    if materialize_named_closure(vm, id, Some(name)) {
        return Ok(true);
    }
    let flags = PropertyFlags::CONFIGURABLE;
    crate::builtins::object::define_data(vm, id, atom, name, flags)
}

fn materialize_named_closure(vm: &mut Vm, id: ObjectId, name: Option<Value>) -> bool {
    let mut header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure || header.flags & CLOSURE_META_FLAG != 0 {
        return false;
    }
    header.flags |= CLOSURE_META_FLAG;
    vm.heap.set_header(id, &header);
    let initial = InitialMeta::of(vm, header);
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(id));
    let flags = PropertyFlags::CONFIGURABLE;
    let length = Value::from_i32(initial.length);
    define_closure_meta(vm, id, Atom::LENGTH, length, flags);
    let name = name.unwrap_or_else(|| {
        let text = vm.atoms.resolve(initial.name).unwrap_or("");
        let name = vm.heap.strings.intern_name(text);
        if initial.bound {
            return crate::builtins::function::bound_name(vm, name);
        }
        Value::from_string(name)
    });
    vm.root_temp(name);
    define_closure_meta(vm, id, Atom::NAME, name, flags);
    if closure_has_prototype(vm, header) {
        create_function_prototype(vm, id);
    }
    vm.exit_roots(base);
    true
}

/// What `length` and `name` start with. A bound function without them was made while its target
/// had none either, so they follow from the code of the target, which nothing can change.
struct InitialMeta {
    length: i32,
    name: Atom,
    bound: bool,
}

impl InitialMeta {
    fn of(vm: &Vm, header: ObjHeader) -> Self {
        let mut found = Self {
            length: 0,
            name: Atom::INVALID,
            bound: false,
        };
        if header.flags & FLAG_BOUND != 0 {
            found.bound = true;
            found.length = header.aux_u32 as i32;
            let target = vm
                .heap
                .closures
                .get_raw(header.payload as u32)
                .and_then(|data| data.env());
            if let Some(entry) = target
                .and_then(|id| closure_chunk_id(vm, vm.heap.header(id)))
                .and_then(|chunk| vm.chunks.get(chunk))
            {
                found.name = entry.property_name();
            }
            return found;
        }
        if let Some(entry) = closure_chunk_id(vm, header).and_then(|c| vm.chunks.get(c)) {
            found.length = i32::from(entry.length());
            found.name = entry.property_name();
        }
        found
    }
}

#[inline(always)]
fn closure_chunk_id(_vm: &Vm, header: ObjHeader) -> Option<ChunkId> {
    closure_chunk(header)
}

/// The `length` of a function that has no properties yet. Libraries read it to find out
/// how many arguments a function takes, and need no `name` and no `prototype` for that.
#[inline(always)]
pub(super) fn unasked_length(vm: &Vm, header: ObjHeader) -> Option<Value> {
    let unasked = header.kind == ObjectKind::Closure
        && header.flags & CLOSURE_META_FLAG == 0
        && header.shape == ShapeId::EMPTY;
    if !unasked {
        return None;
    }
    if header.flags & FLAG_BOUND != 0 {
        return Some(Value::from_i32(header.aux_u32 as i32));
    }
    let length = closure_chunk_id(vm, header)
        .and_then(|chunk| vm.chunks.get(chunk))
        .map_or(0, |entry| i32::from(entry.length()));
    Some(Value::from_i32(length))
}

fn define_closure_meta(vm: &mut Vm, id: ObjectId, atom: Atom, value: Value, flags: PropertyFlags) {
    if own_entry(vm, id, atom).is_some() {
        return;
    }
    if !define_plain_property(vm, id, atom, value, flags)
        && let Ok(raw) = crate::builtins::reflect::ensure_dict(vm, id)
        && let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw)
    {
        dict.insert(atom, flags, value, Value::UNDEFINED);
    }
}

/// A lookup of any of these names must see them all, and creating them moves the closure to a
/// new shape, so callers have to continue with the returned header.
pub(crate) fn observe_closure_meta(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
) -> ObjHeader {
    if !creates_on_first_use(vm, header, atom) {
        return header;
    }
    materialize_closure_meta(vm, id);
    vm.heap.header(id)
}

/// Until something looks for one of these names, the object only seems to lack it. An answer
/// cached for its shape would then come from a prototype instead.
#[inline(always)]
pub(super) fn creates_on_first_use(vm: &Vm, header: ObjHeader, atom: Atom) -> bool {
    creates_on_first_use_flags(vm, header.kind, header.flags, atom)
}

/// The same check for a header whose kind and flags were read without a full `ObjHeader`.
#[inline(always)]
pub(super) fn creates_on_first_use_flags(
    vm: &Vm,
    kind: ObjectKind,
    flags: u16,
    atom: Atom,
) -> bool {
    match kind {
        ObjectKind::Closure => {
            flags & CLOSURE_META_FLAG == 0
                && matches!(atom, Atom::LENGTH | Atom::NAME | Atom::PROTOTYPE)
        }
        ObjectKind::BoxedString => creates_boxed_string_index(vm, atom),
        _ => false,
    }
}

#[cold]
#[inline(never)]
fn creates_boxed_string_index(vm: &Vm, atom: Atom) -> bool {
    atom_index(vm, atom).is_some()
}

fn define_plain_property(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    value: Value,
    flags: PropertyFlags,
) -> bool {
    let header = vm.heap.header(id);
    let next = vm.heap.shapes.transition(header.shape, atom, flags);
    if !next.is_dynamic() {
        return false;
    }
    let offset = vm
        .heap
        .shapes
        .shape(next)
        .map(|shape| shape.prop_count().saturating_sub(1))
        .unwrap_or(0);
    let mut updated = header;
    updated.shape = next;
    vm.heap.set_header(id, &updated);
    let _ = super::property::write_own_slot(vm, id, offset, value);
    true
}

fn hidden_proto(vm: &mut Vm, name: &str) -> Option<ObjectId> {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom)
        .and_then(|binding| binding.value.as_object())
}

/// Classes stay out: they define the `prototype` of their constructor themselves, read-only
/// and on top of the parent's.
fn create_function_prototype(vm: &mut Vm, closure: ObjectId) {
    let atom = vm.atom_prototype;
    let Some(flags) = super::call::closure_flags(vm, vm.heap.header(closure)) else {
        return;
    };
    let class = flags.has(ChunkFlags::CONSTRUCTOR) || flags.has(ChunkFlags::DERIVED_CTOR);
    if class || own_entry(vm, closure, atom).is_some() {
        return;
    }
    let generator = flags.has(ChunkFlags::GENERATOR);
    let parent = if generator {
        let name = if flags.has(ChunkFlags::ASYNC) {
            "__ks_async_gen_proto"
        } else {
            crate::builtins::generator::GENERATOR_PROTO_GLOBAL
        };
        hidden_proto(vm, name).or(vm.intrinsics.object_proto)
    } else {
        vm.intrinsics.object_proto
    };
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::EMPTY;
    header.proto = parent;
    header.flags |= crate::heap::FLAG_IS_PROTO;
    let prototype = vm.heap.alloc_object(SlabClass::Class1, header);
    let value = Value::from_object(prototype);
    vm.root_temp(value);
    if !generator {
        let flags = PropertyFlags::WRITABLE | PropertyFlags::CONFIGURABLE;
        let owner = Value::from_object(closure);
        define_plain_property(vm, prototype, Atom::CONSTRUCTOR, owner, flags);
    }
    define_closure_meta(vm, closure, atom, value, PropertyFlags::WRITABLE);
}

#[cfg(test)]
#[path = "upvalue_tests.rs"]
mod tests;
