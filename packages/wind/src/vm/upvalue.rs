// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lua-style open and closed upvalues with stack-slot indirection.

use crate::atom::Atom;
use crate::builtins::function::FLAG_BOUND;
use crate::builtins::object::{CLOSURE_META_FLAG, own_entry};
use crate::compiler::bytecode::{
    ChunkBody, ChunkFlags, ExtOp, UpvalueDesc, WIDE_SLOT_BASE, decode_a, decode_bx,
};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ClosureData, ObjectKind, ObjHeader, SlabClass, UpvalueCell};
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, UpvalId, Value};

use super::Vm;
use super::call::closure_payload;
use super::property_cold::{atom_index, closure_has_prototype};

const CLOSED_SLOT: u32 = u32::MAX;

/// One open upvalue cell pointing at a live register slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenUpvalue {
    pub upval: UpvalId,
    pub slot: u32,
}

fn slot_for_raw(vm: &Vm, raw: u32) -> Option<u32> {
    let &slot = vm.open_by_upval.get(raw as usize)?;
    if slot == CLOSED_SLOT {
        None
    } else {
        Some(slot)
    }
}

fn register_open_in(open_by_upval: &mut Vec<u32>, raw: u32, slot: u32) {
    let index = raw as usize;
    if open_by_upval.len() <= index {
        open_by_upval.resize(index + 1, CLOSED_SLOT);
    }
    open_by_upval[index] = slot;
}

/// Adds an open cell where the order by register puts it. Recursion can leave thousands open,
/// and neither finding one nor closing those of the running function may visit the others.
fn insert_open(vm: &mut Vm, at: usize, entry: OpenUpvalue) {
    vm.open_upvals.insert(at, entry);
    vm.open_upvals_top = vm.open_upvals_top.max(entry.slot.saturating_add(1));
    register_open_in(&mut vm.open_by_upval, entry.upval.raw(), entry.slot);
}

fn insert_open_in(
    upvalues: &mut crate::heap::Arena<UpvalueCell>,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_by_upval: &mut Vec<u32>,
    at: usize,
    slot: u32,
) -> UpvalId {
    let upval = UpvalId::new(upvalues.alloc_id(UpvalueCell::open_at(slot)));
    open_upvals.insert(at, OpenUpvalue { upval, slot });
    *open_upvals_top = (*open_upvals_top).max(slot.saturating_add(1));
    register_open_in(open_by_upval, upval.raw(), slot);
    upval
}

#[inline(always)]
fn capture_upvalue_in(
    upvalues: &mut crate::heap::Arena<UpvalueCell>,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_by_upval: &mut Vec<u32>,
    slot: u32,
) -> UpvalId {
    if open_upvals.last().is_some_and(|last| slot <= last.slot) {
        let len = open_upvals.len();
        let floor = len.saturating_sub(4);
        let mut index = len;
        while index > floor {
            index -= 1;
            let entry = open_upvals[index];
            if entry.slot == slot {
                return entry.upval;
            }
            if entry.slot < slot {
                return insert_open_in(
                    upvalues,
                    open_upvals,
                    open_upvals_top,
                    open_by_upval,
                    index + 1,
                    slot,
                );
            }
        }
        return capture_upvalue_search(upvalues, open_upvals, open_upvals_top, open_by_upval, slot);
    }
    let upval = UpvalId::new(upvalues.alloc_id(UpvalueCell::open_at(slot)));
    open_upvals.push(OpenUpvalue { upval, slot });
    *open_upvals_top = slot.saturating_add(1);
    register_open_in(open_by_upval, upval.raw(), slot);
    upval
}

#[cold]
#[inline(never)]
fn capture_upvalue_search(
    upvalues: &mut crate::heap::Arena<UpvalueCell>,
    open_upvals: &mut Vec<OpenUpvalue>,
    open_upvals_top: &mut u32,
    open_by_upval: &mut Vec<u32>,
    slot: u32,
) -> UpvalId {
    let at = match open_upvals.binary_search_by_key(&slot, |entry| entry.slot) {
        Ok(found) => return open_upvals[found].upval,
        Err(at) => at,
    };
    insert_open_in(
        upvalues,
        open_upvals,
        open_upvals_top,
        open_by_upval,
        at,
        slot,
    )
}

/// Captures register `slot`, reusing an existing open cell when present.
/// Top-frame captures hit the tail scan instead of binary search.
pub(crate) fn capture_upvalue(vm: &mut Vm, slot: u32) -> UpvalId {
    capture_upvalue_in(
        &mut vm.heap.upvalues,
        &mut vm.open_upvals,
        &mut vm.open_upvals_top,
        &mut vm.open_by_upval,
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
    closure.upvalues.get(index).copied()
}

pub(crate) fn closure_home(vm: &Vm, closure: ObjectId) -> Option<ObjectId> {
    let header = vm.heap.header(closure);
    if header.kind != ObjectKind::Closure || header.flags & FLAG_BOUND != 0 {
        return None;
    }
    vm.heap.closures.get_raw(header.payload as u32)?.home
}

pub(crate) fn set_closure_home(vm: &mut Vm, closure: Value, home: Value) {
    let (Some(closure), Some(home)) = (closure.as_object(), home.as_object()) else {
        return;
    };
    let header = vm.heap.header(closure);
    if header.kind == ObjectKind::Closure
        && let Some(mut data) = vm.heap.closures.get_raw_mut(header.payload as u32)
    {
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
    close_upvalues_where(vm, down_to, u32::MAX, 0, None);
}

/// Closes a scope's fast slots from `start` and wide slots from `wide_start` (0: every slot).
/// Wide slots below `wide_start` belong to enclosing scopes, so their captures stay open.
pub(crate) fn close_scope_upvalues(vm: &mut Vm, reg_base: u32, start: u8, wide_start: u32) {
    let down_to = reg_base.saturating_add(u32::from(start));
    let fast_end = reg_base.saturating_add(u32::from(WIDE_SLOT_BASE));
    let wide_from = match wide_start {
        0 => down_to,
        wide => reg_base.saturating_add(wide),
    };
    close_upvalues_where(vm, down_to, fast_end, wide_from, None);
}

fn close_upvalues_where(
    vm: &mut Vm,
    down_to: u32,
    fast_end: u32,
    wide_from: u32,
    mut saved: Option<&mut Vec<(u16, UpvalId)>>,
) {
    if vm.open_upvals_top <= down_to {
        return;
    }
    for index in (0..vm.open_upvals.len()).rev() {
        let entry = vm.open_upvals[index];
        if entry.slot < down_to {
            break;
        }
        if entry.slot >= fast_end && entry.slot < wide_from {
            continue;
        }
        vm.open_upvals.remove(index);
        if let Some(saved) = saved.as_deref_mut() {
            let offset = (entry.slot - down_to).min(u32::from(u16::MAX)) as u16;
            saved.push((offset, entry.upval));
        }
        close(vm, entry);
    }
    let last = vm.open_upvals.last();
    vm.open_upvals_top = last.map_or(0, |entry| entry.slot.saturating_add(1));
}

fn close(vm: &mut Vm, entry: OpenUpvalue) {
    let value = vm
        .regs
        .get(entry.slot as usize)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let raw = entry.upval.raw();
    if let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(raw) {
        *cell = UpvalueCell { value, open: false };
    }
    if let Some(slot) = vm.open_by_upval.get_mut(raw as usize) {
        *slot = CLOSED_SLOT;
    }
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
    close_upvalues_where(vm, frame_base, u32::MAX, 0, Some(saved));
}

/// Copies closed upvalue values back into registers and re-opens them.
pub(crate) fn resume_upvalues(vm: &mut Vm, frame_base: u32, saved: &[(u16, UpvalId)]) {
    for &(offset, upval) in saved {
        let slot = frame_base.saturating_add(u32::from(offset));
        let value = read_cell(vm, upval);
        if slot_for_raw(vm, upval.raw()).is_some() {
            vm.open_upvals.retain(|entry| entry.upval != upval);
        }
        if let Some(reg) = vm.regs.get_mut(slot as usize) {
            *reg = value;
        }
        if let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(upval.raw()) {
            *cell = UpvalueCell::open_at(slot);
        }
        let at = vm.open_upvals.partition_point(|entry| entry.slot < slot);
        insert_open(vm, at, OpenUpvalue { upval, slot });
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

/// Creates a closure for child chunk `child_index` of the active chunk.
pub(crate) fn create_closure(
    vm: &mut Vm,
    frame_index: usize,
    child_index: usize,
) -> Result<ObjectId, JsError> {
    #[cfg(any(test, feature = "counters"))]
    crate::counters::count(crate::counters::Event::Closure);
    let frame = vm
        .frames
        .get(frame_index)
        .copied()
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "no active frame for closure"))?;
    let chunk = resident_body(vm, frame.chunk())?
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
    let parent_payload = vm.heap.header(frame.closure()).payload as u32;
    let flags;
    let upvalues = {
        let body = vm
            .chunks
            .get(chunk)
            .and_then(crate::compiler::bytecode::Chunk::as_resident)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))?;
        let (body_flags, descriptors) = (body.flags, body.upvalues.as_slice());
        flags = body_flags;
        let mut upvalues = vm.heap.spare_lists.take(descriptors.len());
        if !descriptors.is_empty() {
            let parent_upvals = vm
                .heap
                .closures
                .get_raw(parent_payload)
                .map(|data| data.upvalues.as_slice());
            for &descriptor in descriptors {
                if descriptor.is_local {
                    let slot = frame.reg_base().saturating_add(u32::from(descriptor.index));
                    upvalues.push(capture_upvalue_in(
                        &mut vm.heap.upvalues,
                        &mut vm.open_upvals,
                        &mut vm.open_upvals_top,
                        &mut vm.open_by_upval,
                        slot,
                    ));
                } else if let Some(&upval) =
                    parent_upvals.and_then(|list| list.get(usize::from(descriptor.index)))
                {
                    upvalues.push(upval);
                }
            }
        }
        upvalues
    };
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = special_proto(vm, flags).or(vm.intrinsics.function_proto);
    header.flags |= crate::heap::FLAG_CALLABLE;
    let home = if flags.has(ChunkFlags::ARROW) {
        closure_home(vm, frame.closure())
    } else {
        None
    };
    const WITHOUT: u16 = ChunkFlags::ARROW | ChunkFlags::ASYNC | ChunkFlags::METHOD;
    let class = if flags.0 & WITHOUT != 0 && !flags.has(ChunkFlags::GENERATOR) {
        SlabClass::Class1
    } else {
        SlabClass::Class2
    };
    // The running function keeps the captured cells and the home object alive: a cell is open
    // or in its own closure. So this allocation can collect without a root for any of them.
    let object = vm.rooted_alloc_object(class, header);
    let index = vm.heap.alloc_closure(ClosureData {
        chunk: Some(chunk),
        env: None,
        upvalues,
        home,
    });
    vm.heap
        .set_payload(object, closure_payload(index, Some(chunk)));
    Ok(object)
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

fn resident_body(vm: &mut Vm, chunk: ChunkId) -> Result<&ChunkBody, JsError> {
    vm.chunk_body(chunk)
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
                .and_then(|data| data.env);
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
fn closure_chunk_id(vm: &Vm, header: ObjHeader) -> Option<ChunkId> {
    core::num::NonZeroU32::new((header.payload >> 32) as u32)
        .map(ChunkId::new)
        .or_else(|| vm.heap.closures.get_raw(header.payload as u32)?.chunk)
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
