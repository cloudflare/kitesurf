// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lua-style open and closed upvalues with stack-slot indirection.

use crate::atom::Atom;
use crate::builtins::function::FLAG_BOUND;
use crate::builtins::object::{CLOSURE_META_FLAG, own_entry};
use crate::compiler::bytecode::{ChunkFlags, UpvalueDesc, WIDE_SLOT_BASE};
use crate::error::JsError;
use crate::heap::{
    ClosureData, FLAG_INLINE_UPVALS, ObjectKind, ObjHeader, SlabClass, UpvalListId, UpvalueCell,
};
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, UpvalId, Value};

use super::Vm;
use super::call::closure_payload;
use super::property_cold::{atom_index, closure_has_prototype};

mod create;
pub(crate) use create::{create_closure, create_closure_with};
pub(super) use create::new_closure_in_loop;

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

/// One open upvalue cell pointing at a live register slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenUpvalue {
    pub upval: UpvalId,
    pub slot: u32,
    pub max_top: u32,
}

fn slot_for_raw(vm: &Vm, raw: u32) -> Option<u32> {
    vm.heap.upvalues.get_raw(raw)?.open_slot()
}

#[inline(always)]
pub(super) fn capture_upvalue_in(
    upvalues: &mut crate::heap::Arena<UpvalueCell>,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_for_slot: &mut Vec<Option<UpvalId>>,
    slot: u32,
) -> Option<UpvalId> {
    if *open_upvals_top > slot
        && let Some(&Some(upval)) = open_for_slot.get(slot as usize)
    {
        return Some(upval);
    }
    let upval = match upvalues.alloc_free_with(|| Some(UpvalueCell::open_at(slot))) {
        Some(raw) => UpvalId::from_raw(raw)?,
        None => alloc_open_upvalue_cold(upvalues, slot)?,
    };
    let top = (*open_upvals_top).max(slot.saturating_add(1));
    open_upvals.push(OpenUpvalue {
        upval,
        slot,
        max_top: top,
    });
    *open_upvals_top = top;
    let idx = slot as usize;
    if let Some(entry) = open_for_slot.get_mut(idx) {
        *entry = Some(upval);
    } else {
        grow_open_for_slot(open_for_slot, idx, upval);
    }
    Some(upval)
}

#[cold]
#[inline(never)]
fn alloc_open_upvalue_cold(
    upvalues: &mut crate::heap::Arena<UpvalueCell>,
    slot: u32,
) -> Option<UpvalId> {
    UpvalId::from_raw(upvalues.alloc_raw_with_bytes(UpvalueCell::open_at(slot), 0))
}

#[cold]
#[inline(never)]
fn grow_open_for_slot(open_for_slot: &mut Vec<Option<UpvalId>>, idx: usize, upval: UpvalId) {
    open_for_slot.resize(idx + 1, None);
    open_for_slot[idx] = Some(upval);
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
    .expect("arena slots are one-based")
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
    vm.heap.upvalues.get_raw(raw).map(|cell| cell.value())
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
    *cell = UpvalueCell::closed(value);
    true
}

fn closure_upvalue(vm: &Vm, frame_index: usize, index: usize) -> Option<UpvalId> {
    let frame = vm.frames.get(frame_index)?;
    let header = vm.heap.header(frame.closure());
    if header.kind != ObjectKind::Closure {
        return None;
    }
    let raw = header.payload as u32;
    let list_id = if header.flags & FLAG_INLINE_UPVALS != 0 {
        UpvalListId::from_raw(raw)?
    } else {
        vm.heap.closures.get_raw(raw)?.upvalues
    };
    vm.heap.upval_lists.slice(list_id).get(index).copied()
}

#[inline(always)]
pub(crate) fn closure_home(vm: &Vm, closure: ObjectId) -> Option<ObjectId> {
    let &[payload, word] = vm.heap.cells.get(closure.raw() as usize + 1)?;
    let index = payload as u32;
    if index == 0
        || (word >> 16) & 0xFF != ObjectKind::Closure as u64
        || (word as u16) & (FLAG_BOUND | FLAG_INLINE_UPVALS) != 0
    {
        return None;
    }
    vm.heap.closures.get_raw(index)?.home
}

pub(crate) fn set_closure_home(vm: &mut Vm, closure: Value, home: Value) {
    let (Some(closure), Some(home)) = (closure.as_object(), home.as_object()) else {
        return;
    };
    let mut header = vm.heap.header(closure);
    if header.kind != ObjectKind::Closure {
        return;
    }
    let index = header.payload as u32;
    let inline = header.flags & FLAG_INLINE_UPVALS != 0;
    if index == 0 || inline {
        let upvalues = if inline {
            UpvalListId::from_raw(index).unwrap_or(UpvalListId::EMPTY)
        } else {
            UpvalListId::EMPTY
        };
        let new_index = vm.heap.alloc_closure(ClosureData {
            env: None,
            upvalues,
            home: Some(home),
        });
        header.flags &= !FLAG_INLINE_UPVALS;
        header.payload = closure_payload(new_index, closure_chunk(header));
        vm.heap.set_header(closure, &header);
        return;
    }
    if let Some(mut data) = vm.heap.closures.get_raw_mut(index) {
        data.home = Some(home);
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
        if let Some(mut cell) = upvalues.get_raw_mut_storing(entry.upval.raw(), value) {
            *cell = UpvalueCell::closed(value);
        }
    }
    open_upvals.truncate(len);
    vm.open_upvals_top = if len == 0 {
        0
    } else {
        open_upvals[len - 1].max_top
    };
}

#[inline(always)]
fn close_last_open(vm: &mut Vm, reg_base: u32, down_to: u32, wide_start: u32) -> bool {
    let Some((&last, rest)) = vm.open_upvals.split_last() else {
        return false;
    };
    let prev_top = rest.last().map_or(0, |entry| entry.max_top);
    if last.slot < down_to || prev_top > down_to {
        return false;
    }
    if wide_start != 0 {
        let fast_end = reg_base.saturating_add(u32::from(WIDE_SLOT_BASE));
        let wide_from = reg_base.saturating_add(wide_start);
        if last.slot >= fast_end && last.slot < wide_from {
            return false;
        }
    }
    vm.open_upvals.pop();
    if let Some(slot_entry) = vm.open_for_slot.get_mut(last.slot as usize) {
        *slot_entry = None;
    }
    let value = vm
        .regs
        .get(last.slot as usize)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    if let Some(mut cell) = vm
        .heap
        .upvalues
        .get_raw_mut_storing(last.upval.raw(), value)
    {
        *cell = UpvalueCell::closed(value);
    }
    vm.open_upvals_top = prev_top;
    true
}

super::slot::slot_dispatch! {
    pub(crate) fn close_scope_upvalues -> (
        close_scope_upvalues_slot,
        close_scope_upvalues_slow,
        close_scope_upvalues_body
    )(vm: &mut Vm, reg_base: u32, start: u8, wide_start: u32) -> ()
}

/// Closes a scope's fast slots from `start` and wide slots from `wide_start` (0: every slot).
/// Wide slots below `wide_start` belong to enclosing scopes, so their captures stay open.
#[inline(always)]
fn close_scope_upvalues_body(vm: &mut Vm, reg_base: u32, start: u8, wide_start: u32) {
    let down_to = reg_base.saturating_add(u32::from(start));
    if vm.open_upvals_top <= down_to {
        return;
    }
    if close_last_open(vm, reg_base, down_to, wide_start) {
        return;
    }
    close_scope_upvalues_rest(vm, reg_base, down_to, wide_start);
}

fn count_open_in_range(open_for_slot: &[Option<UpvalId>], start: u32, end: u32, top: u32) -> usize {
    let lo = start as usize;
    let hi = (end.min(top) as usize).min(open_for_slot.len());
    let Some(slice) = open_for_slot.get(lo..hi) else {
        return 0;
    };
    let mut count = 0usize;
    for slot in slice {
        count += usize::from(slot.is_some());
    }
    count
}

// `max_top` is a prefix maximum over `open_upvals`, so entries before the cut stay below the
// wide threshold while `fast_remaining` guarantees no closable fast slot lies earlier.
fn scope_scan_start(
    open_upvals: &[OpenUpvalue],
    down_to: u32,
    fast_end: u32,
    wide_from: u32,
    mut fast_remaining: usize,
) -> usize {
    let mut scan = open_upvals.len();
    if wide_from <= fast_end {
        while scan > 0 && open_upvals[scan - 1].max_top > down_to {
            scan -= 1;
        }
        return scan;
    }
    while scan > 0 && (fast_remaining > 0 || open_upvals[scan - 1].max_top > wide_from) {
        scan -= 1;
        let slot = open_upvals[scan].slot;
        if fast_remaining > 0 && slot >= down_to && slot < fast_end {
            fast_remaining -= 1;
        }
    }
    scan
}

#[cold]
#[inline(never)]
fn close_scope_upvalues_rest(vm: &mut Vm, reg_base: u32, down_to: u32, wide_start: u32) {
    let fast_end = reg_base.saturating_add(u32::from(WIDE_SLOT_BASE));
    let wide_from = match wide_start {
        0 => down_to,
        wide => reg_base.saturating_add(wide),
    };
    let fast_remaining = if wide_from > fast_end {
        let count = count_open_in_range(&vm.open_for_slot, down_to, fast_end, vm.open_upvals_top);
        if count == 0 && vm.open_upvals_top <= wide_from {
            return;
        }
        count
    } else {
        0
    };
    let open_upvals = &mut vm.open_upvals;
    let open_for_slot = &mut vm.open_for_slot;
    let regs = vm.regs.as_slice();
    let upvalues = &mut vm.heap.upvalues;
    let scan_start = scope_scan_start(open_upvals, down_to, fast_end, wide_from, fast_remaining);
    let mut top = if scan_start == 0 {
        0
    } else {
        open_upvals[scan_start - 1].max_top
    };
    let mut write = scan_start;
    for read in scan_start..open_upvals.len() {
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
            if let Some(mut cell) = upvalues.get_raw_mut_storing(entry.upval.raw(), value) {
                *cell = UpvalueCell::closed(value);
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
        if let Some(mut cell) = upvalues.get_raw_mut_storing(entry.upval.raw(), value) {
            *cell = UpvalueCell::closed(value);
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
        if let Some(entry) = vm.open_for_slot.get_mut(idx) {
            *entry = Some(upval);
        } else {
            grow_open_for_slot(&mut vm.open_for_slot, idx, upval);
        }
    }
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

/// Records an anonymous closure's name on its shared chunk, so the closure needs no properties
/// until something reads `name` or `length`. A chunk already naming another function keeps the
/// general path, because a computed key can differ between evaluations.
pub(super) fn record_closure_name(vm: &mut Vm, id: ObjectId, name: Atom) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure
        || header.flags & CLOSURE_META_FLAG != 0
        || header.shape != ShapeId::EMPTY
        || name.is_invalid()
    {
        return false;
    }
    let Some(chunk) = closure_chunk(header) else {
        return false;
    };
    let Some(current) = vm.chunks.get(chunk).map(|entry| entry.property_name()) else {
        return false;
    };
    if current == name {
        return true;
    }
    if !current.is_invalid() {
        return false;
    }
    let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_resident_mut())
    else {
        return false;
    };
    if !body.property_name().is_invalid() {
        return false;
    }
    body.inferred_name = name;
    true
}

/// Creates a closure's own `length`, `name` and `prototype` once something observes one of them,
/// or the characters of a boxed string. Most of these objects are never asked for any.
pub(crate) fn materialize_closure_meta(vm: &mut Vm, id: ObjectId) -> Result<(), JsError> {
    if materialize_named_closure(vm, id, None) {
        return Ok(());
    }
    crate::builtins::boxed_string::store_characters(vm, id)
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

fn plain_closure(vm: &Vm, header: ObjHeader, initial: &InitialMeta) -> bool {
    if header.kind != ObjectKind::Closure
        || header.shape != ShapeId::EMPTY
        || header.aux != 0
        || header.flags & CLOSURE_META_FLAG != 0
        || !(header.inline_cap == 0 || header.inline_cap >= 3)
        || initial.bound
        || !closure_has_prototype(vm, header)
    {
        return false;
    }
    let Some(chunk_flags) = super::call::closure_flags(vm, header) else {
        return false;
    };
    chunk_flags.0 & (ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR | ChunkFlags::GENERATOR)
        == 0
}

fn materialize_named_closure(vm: &mut Vm, id: ObjectId, name: Option<Value>) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure || header.flags & CLOSURE_META_FLAG != 0 {
        return false;
    }
    let initial = InitialMeta::of(vm, header);
    if plain_closure(vm, header, &initial)
        && materialize_plain_closure(vm, id, &initial, name).is_some()
    {
        return true;
    }
    let mut header = header;
    header.flags |= CLOSURE_META_FLAG;
    vm.heap.set_header(id, &header);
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

pub(super) fn read_unmaterialized_prototype(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
) -> Option<Value> {
    let initial = InitialMeta::of(vm, header);
    if !plain_closure(vm, header, &initial) {
        return None;
    }
    materialize_plain_closure(vm, id, &initial, None)
}

fn materialize_plain_closure(
    vm: &mut Vm,
    id: ObjectId,
    initial: &InitialMeta,
    name: Option<Value>,
) -> Option<Value> {
    let proto_shape = super::instance_of::fn_proto_shape(vm);
    let fn_shape = super::instance_of::closure_proto_shape(vm);
    if !proto_shape.is_dynamic() || !fn_shape.is_dynamic() {
        return None;
    }
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(id));
    let name = name.unwrap_or_else(|| {
        let text = vm.atoms.resolve(initial.name).unwrap_or("");
        Value::from_string(vm.heap.strings.intern_name(text))
    });
    vm.root_temp(name);
    let length = Value::from_i32(initial.length);
    let mut proto_header = ObjHeader::new(ObjectKind::Ordinary);
    proto_header.shape = ShapeId::EMPTY;
    proto_header.proto = vm.intrinsics.object_proto;
    proto_header.flags |= crate::heap::FLAG_IS_PROTO;
    let prototype = vm.rooted_alloc_object(SlabClass::Class1, proto_header);
    vm.heap
        .set_inline_value(prototype, 0, Value::from_object(id));
    vm.heap.set_shape(prototype, proto_shape);
    let proto_value = Value::from_object(prototype);
    vm.root_temp(proto_value);
    let mut updated = vm.heap.header(id);
    updated.flags |= CLOSURE_META_FLAG;
    updated.shape = fn_shape;
    if updated.inline_cap >= 3 {
        vm.heap.set_inline_value(id, 0, length);
        vm.heap.set_inline_value(id, 1, name);
        vm.heap.set_inline_value(id, 2, proto_value);
        vm.heap.set_header(id, &updated);
    } else {
        let buffer = vm.heap.alloc_overflow(&[length, name, proto_value]);
        updated.aux = buffer.raw();
        vm.heap.set_header(id, &updated);
        note_closure_overflow(vm, id);
    }
    vm.exit_roots(base);
    Some(proto_value)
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
                .and_then(|data| data.env);
            if let Some(chunk) = target.and_then(|id| closure_chunk(vm.heap.header(id))) {
                found.name = vm.chunk_property_name(chunk);
            }
            return found;
        }
        if let Some(chunk) = closure_chunk(header) {
            found.length = i32::from(vm.chunk_length(chunk));
            found.name = vm.chunk_property_name(chunk);
        }
        found
    }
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
    let length = closure_chunk(header).map_or(0, |chunk| i32::from(vm.chunk_length(chunk)));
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
) -> Result<ObjHeader, JsError> {
    if !creates_on_first_use(vm, header, atom) {
        return Ok(header);
    }
    materialize_closure_meta(vm, id)?;
    Ok(vm.heap.header(id))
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

/// Marks a closure's chunk as needing inline property slots after its first property write.
/// Later closures from the same chunk use `Class2`, keeping `prototype` and static writes inline.
#[cold]
#[inline(never)]
pub(super) fn note_closure_overflow(vm: &mut Vm, id: ObjectId) {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Closure
        && let Some(chunk) = closure_chunk(header)
        && let Some(body) = vm
            .chunks
            .get_mut(chunk)
            .and_then(|entry| entry.as_resident_mut())
    {
        body.expected_slots = 4;
    }
}

/// Materializes `length`, `name`, and `prototype = value` on an empty closure in one step.
/// Avoids allocating a throwaway `{ constructor }` object that `fn.prototype = v` overwrites.
pub(super) fn assign_unmaterialized_prototype(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    value: Value,
) -> bool {
    const BLOCKED: u16 = CLOSURE_META_FLAG
        | crate::heap::FLAG_IS_PROTO
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED;
    if header.kind != ObjectKind::Closure
        || header.shape != ShapeId::EMPTY
        || header.aux != 0
        || header.flags & BLOCKED != 0
        || !header.is_extensible()
        || !closure_has_prototype(vm, header)
    {
        return false;
    }
    let Some(flags) = super::call::closure_flags(vm, header) else {
        return false;
    };
    if flags.has(ChunkFlags::CONSTRUCTOR) || flags.has(ChunkFlags::DERIVED_CTOR) {
        return false;
    }
    let shape = super::instance_of::closure_proto_shape(vm);
    if !shape.is_dynamic() {
        return false;
    }
    let initial = InitialMeta::of(vm, header);
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(id));
    vm.root_temp(value);
    let text = vm.atoms.resolve(initial.name).unwrap_or("");
    let name = Value::from_string(vm.heap.strings.intern_name(text));
    vm.root_temp(name);
    let length = Value::from_i32(initial.length);
    let mut updated = vm.heap.header(id);
    updated.flags |= CLOSURE_META_FLAG;
    updated.shape = shape;
    if updated.inline_cap == 0 {
        let buffer = vm.heap.alloc_overflow(&[length, name, value]);
        updated.aux = buffer.raw();
        vm.heap.set_header(id, &updated);
        note_closure_overflow(vm, id);
    } else if updated.inline_cap >= 3 {
        vm.heap.set_header(id, &updated);
        let _ = super::property::write_own_slot(vm, id, 0, length);
        let _ = super::property::write_own_slot(vm, id, 1, name);
        let _ = super::property::write_own_slot(vm, id, 2, value);
    } else {
        vm.exit_roots(base);
        return false;
    }
    vm.exit_roots(base);
    true
}

#[cfg(test)]
#[path = "upvalue_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "upvalue_inline_tests.rs"]
mod inline_tests;
