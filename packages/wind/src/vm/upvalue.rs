// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lua-style open and closed upvalues with stack-slot indirection.

use smallvec::SmallVec;

use crate::builtins::object::{CLOSURE_META_FLAG, own_entry};
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, UpvalueDesc, WIDE_SLOT_BASE};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ClosureData, ObjectKind, ObjHeader, SlabClass, UpvalueCell};
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, UpvalId, Value};

use super::Vm;
use super::property_cold::closure_has_prototype;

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

fn mark_closed(vm: &mut Vm, raw: u32) {
    if let Some(slot) = vm.open_by_upval.get_mut(raw as usize) {
        *slot = CLOSED_SLOT;
    }
    set_cell_open(vm, raw, false);
}

fn register_open(vm: &mut Vm, raw: u32, slot: u32) {
    let index = raw as usize;
    if vm.open_by_upval.len() <= index {
        vm.open_by_upval.resize(index + 1, CLOSED_SLOT);
    }
    vm.open_by_upval[index] = slot;
    set_cell_open(vm, raw, true);
}

fn set_cell_open(vm: &mut Vm, raw: u32, open: bool) {
    if let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(raw) {
        cell.open = open;
    }
}

/// Captures register `slot`, reusing an existing open cell when present.
pub(crate) fn capture_upvalue(vm: &mut Vm, slot: u32) -> UpvalId {
    if let Some(existing) = vm.open_upvals.iter().find(|entry| entry.slot == slot) {
        return existing.upval;
    }
    let value = vm
        .regs
        .get(slot as usize)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let upval = vm.heap.alloc_upvalue(UpvalueCell { value, open: true });
    let raw = upval.raw();
    register_open(vm, raw, slot);
    vm.open_upvals.push(OpenUpvalue { upval, slot });
    if slot >= vm.open_upvals_top {
        vm.open_upvals_top = slot.saturating_add(1);
    }
    upval
}

/// Reads upvalue `index` of frame `frame_index`.
pub(crate) fn read_upval(vm: &Vm, frame_index: usize, index: usize) -> Option<Value> {
    let upval = closure_upvalue(vm, frame_index, index)?;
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
    if let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(raw) {
        cell.value = value;
        return true;
    }
    false
}

/// Reads an upvalue cell through its open register slot or closed value.
pub(crate) fn read_cell(vm: &Vm, upval: UpvalId) -> Value {
    let raw = upval.raw();
    if let Some(slot) = slot_for_raw(vm, raw) {
        return vm
            .regs
            .get(slot as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED);
    }
    vm.heap
        .upvalues
        .get_raw(raw)
        .map_or(Value::UNDEFINED, |cell| cell.value)
}

/// Writes an upvalue cell, through its open register slot or closed value.
pub(crate) fn write_cell(vm: &mut Vm, upval: UpvalId, value: Value) -> bool {
    let raw = upval.raw();
    if let Some(slot) = slot_for_raw(vm, raw) {
        if let Some(reg) = vm.regs.get_mut(slot as usize) {
            *reg = value;
            return true;
        }
        return false;
    }
    if let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(raw) {
        cell.value = value;
        return true;
    }
    false
}

fn closure_upvalue(vm: &Vm, frame_index: usize, index: usize) -> Option<UpvalId> {
    let frame = vm.frames.get(frame_index)?;
    let header = vm.heap.header(frame.closure);
    let closure = vm.heap.closures.get_raw(header.payload as u32)?;
    closure.upvalues.get(index).copied()
}

pub(crate) fn closure_home(vm: &Vm, closure: ObjectId) -> Option<ObjectId> {
    let header = vm.heap.header(closure);
    if header.kind != ObjectKind::Closure {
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
    let home = vm.frames.last().and_then(|f| closure_home(vm, f.closure));
    let Some(home) = home else {
        return Value::UNDEFINED;
    };
    let proto = vm.heap.header(home).proto;
    proto.map_or(Value::NULL, Value::from_object)
}

/// Closes every open upvalue at or above register `down_to`.
pub(crate) fn close_upvalues(vm: &mut Vm, down_to: u32) {
    close_upvalues_where(vm, down_to, |_| true);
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
    close_upvalues_where(vm, down_to, |slot| slot < fast_end || slot >= wide_from);
}

fn close_upvalues_where(vm: &mut Vm, down_to: u32, selected: impl Fn(u32) -> bool) {
    if vm.open_upvals_top <= down_to || vm.open_upvals.is_empty() {
        return;
    }
    let mut top = 0u32;
    let mut cursor = 0usize;
    while cursor < vm.open_upvals.len() {
        let entry = vm.open_upvals[cursor];
        if entry.slot < down_to || !selected(entry.slot) {
            top = top.max(entry.slot.saturating_add(1));
            cursor += 1;
            continue;
        }
        let value = vm
            .regs
            .get(entry.slot as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        if let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(entry.upval.raw()) {
            cell.value = value;
        }
        mark_closed(vm, entry.upval.raw());
        vm.open_upvals.swap_remove(cursor);
    }
    vm.open_upvals_top = top;
}

/// Closes open upvalues at or above `frame_base`, keeping their register offsets.
pub(crate) fn suspend_upvalues(vm: &mut Vm, frame_base: u32) -> Vec<(u16, UpvalId)> {
    if vm.open_upvals_top <= frame_base || vm.open_upvals.is_empty() {
        return Vec::new();
    }
    let mut saved = Vec::new();
    let mut top = 0u32;
    let mut cursor = 0usize;
    while cursor < vm.open_upvals.len() {
        let entry = vm.open_upvals[cursor];
        if entry.slot < frame_base {
            top = top.max(entry.slot.saturating_add(1));
            cursor += 1;
            continue;
        }
        let value = vm
            .regs
            .get(entry.slot as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        if let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(entry.upval.raw()) {
            cell.value = value;
        }
        mark_closed(vm, entry.upval.raw());
        vm.open_upvals.swap_remove(cursor);
        let offset = (entry.slot - frame_base).min(u32::from(u16::MAX)) as u16;
        saved.push((offset, entry.upval));
    }
    vm.open_upvals_top = top;
    saved
}

/// Copies closed upvalue values back into registers and re-opens them.
pub(crate) fn resume_upvalues(vm: &mut Vm, frame_base: u32, saved: &[(u16, UpvalId)]) {
    for &(offset, upval) in saved {
        let slot = frame_base.saturating_add(u32::from(offset));
        let raw = upval.raw();
        let value = match slot_for_raw(vm, raw) {
            Some(open_slot) => vm
                .regs
                .get(open_slot as usize)
                .copied()
                .unwrap_or(Value::UNDEFINED),
            None => vm
                .heap
                .upvalues
                .get_raw(raw)
                .map_or(Value::UNDEFINED, |cell| cell.value),
        };
        if let Some(reg) = vm.regs.get_mut(slot as usize) {
            *reg = value;
        }
        register_open(vm, raw, slot);
        vm.open_upvals.retain(|entry| entry.upval != upval);
        vm.open_upvals.push(OpenUpvalue { upval, slot });
        if slot >= vm.open_upvals_top {
            vm.open_upvals_top = slot.saturating_add(1);
        }
    }
}

/// Creates a closure for child chunk `child_index` of the active chunk.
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
    let parent_body = resident_body(vm, frame.chunk)?;
    let child_chunk = parent_body
        .child_chunks
        .get(child_index)
        .copied()
        .ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "closure child index out of range")
        })?;
    let child_body = resident_body(vm, child_chunk)?;
    let child_flags = child_body.flags;
    let descriptors: SmallVec<[UpvalueDesc; 8]> = child_body.upvalues.as_slice().into();
    let generator = child_flags.has(ChunkFlags::GENERATOR);
    let asynchronous = child_flags.has(ChunkFlags::ASYNC);
    let effective_proto = if generator {
        hidden_proto(
            vm,
            if asynchronous {
                "__ks_async_gen_func_proto"
            } else {
                "__ks_generator_func_proto"
            },
        )
    } else if asynchronous {
        hidden_proto(vm, "__ks_async_func_proto")
    } else {
        None
    };
    let base = vm.enter_roots();
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = effective_proto.or(vm.intrinsics.function_proto);
    header.flags |= crate::heap::FLAG_CALLABLE;
    let object = vm.heap.alloc_object(SlabClass::Class2, header);
    let object_value = Value::from_object(object);
    vm.heap.roots.push(object_value);
    let upvalues = resolve_upvalues(vm, frame_index, frame.reg_base, &descriptors);
    let arrow = child_flags.has(ChunkFlags::ARROW);
    let home = if arrow {
        closure_home(vm, frame.closure)
    } else {
        None
    };
    let data = ClosureData {
        chunk: Some(child_chunk),
        env: None,
        upvalues,
        home,
    };
    let index = vm.heap.alloc_closure(data);
    let mut patched = vm.heap.header(object);
    patched.payload = u64::from(index);
    vm.heap.set_header(object, &patched);
    vm.exit_roots(base);
    Ok(object)
}

pub(super) fn resolve_upvalues(
    vm: &mut Vm,
    frame_index: usize,
    reg_base: u32,
    descriptors: &[UpvalueDesc],
) -> Vec<UpvalId> {
    let mut upvalues = Vec::with_capacity(descriptors.len());
    for descriptor in descriptors {
        if descriptor.is_local {
            let slot = reg_base.saturating_add(u32::from(descriptor.index));
            upvalues.push(capture_upvalue(vm, slot));
        } else if let Some(upval) = closure_upvalue(vm, frame_index, descriptor.index as usize) {
            upvalues.push(upval);
        }
    }
    upvalues
}

fn resident_body(vm: &Vm, chunk: ChunkId) -> Result<&ChunkBody, JsError> {
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))
}

/// Creates a closure's own `length`, `name` and `prototype` once something observes one of
/// them. Most closures are only called, so creating one must not pay for the properties.
pub(crate) fn materialize_closure_meta(vm: &mut Vm, id: ObjectId) {
    materialize_named_closure(vm, id, None);
}

/// Gives a function the name of its binding. Creating the pair with it keeps the closure on
/// a shared shape, where redefining an existing name would need dictionary storage.
pub(super) fn name_function(
    vm: &mut Vm,
    id: ObjectId,
    atom: crate::atom::Atom,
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
    let (length, own_name) = vm
        .heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
        .and_then(|chunk| resident_body(vm, chunk).ok())
        .map_or((0, crate::atom::Atom::INVALID), |body| {
            (body.length, body.name)
        });
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(id));
    let length_atom = vm.atoms.intern("length");
    let flags = PropertyFlags::CONFIGURABLE;
    define_closure_meta(
        vm,
        id,
        length_atom,
        Value::from_i32(i32::from(length)),
        flags,
    );
    let name_atom = vm.atoms.intern("name");
    let name = name.unwrap_or_else(|| {
        let text = vm.atoms.resolve(own_name).unwrap_or("");
        Value::from_string(vm.heap.strings.intern_str(text))
    });
    vm.root_temp(name);
    define_closure_meta(vm, id, name_atom, name, flags);
    if closure_has_prototype(vm, header) {
        create_function_prototype(vm, id);
    }
    vm.exit_roots(base);
    true
}

fn define_closure_meta(
    vm: &mut Vm,
    id: ObjectId,
    atom: crate::atom::Atom,
    value: Value,
    flags: PropertyFlags,
) {
    if own_entry(vm, id, atom).is_some() {
        return;
    }
    let shape = vm.heap.header(id).shape;
    if vm.heap.shapes.transition(shape, atom, flags).is_dynamic() {
        define_plain_property(vm, id, atom, value, flags);
    } else if let Ok(raw) = crate::builtins::reflect::ensure_dict(vm, id)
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
    atom: crate::atom::Atom,
) -> ObjHeader {
    if !creates_on_first_use(vm, header, atom) {
        return header;
    }
    materialize_closure_meta(vm, id);
    vm.heap.header(id)
}

/// Until something looks for one of these names, the closure only seems to lack it. An answer
/// cached for its shape would then come from a prototype instead.
pub(super) fn creates_on_first_use(vm: &Vm, header: ObjHeader, atom: crate::atom::Atom) -> bool {
    header.kind == ObjectKind::Closure
        && header.flags & CLOSURE_META_FLAG == 0
        && matches!(
            vm.atoms.resolve(atom),
            Some("length" | "name" | "prototype")
        )
}

fn define_plain_property(
    vm: &mut Vm,
    id: ObjectId,
    atom: crate::atom::Atom,
    value: Value,
    flags: PropertyFlags,
) {
    let header = vm.heap.header(id);
    let next = vm.heap.shapes.transition(header.shape, atom, flags);
    if !next.is_dynamic() {
        return;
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
        let constructor = vm.atoms.intern("constructor");
        let flags = PropertyFlags::WRITABLE | PropertyFlags::CONFIGURABLE;
        let owner = Value::from_object(closure);
        define_plain_property(vm, prototype, constructor, owner, flags);
    }
    define_closure_meta(vm, closure, atom, value, PropertyFlags::WRITABLE);
}
